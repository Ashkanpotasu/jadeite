//! `LISTEN`, `UNLISTEN`, `NOTIFY` i `pg_notify` (0.12.0, 24e).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use jadeite::{Db, Error, Session};

const NOW: Duration = Duration::ZERO;

#[track_caller]
fn code<T>(r: Result<T, Error>) -> &'static str {
    r.err().expect("an error was expected").sqlstate()
}

/// Odebrane powiadomienia jako `kanał:treść`.
fn got(s: &Session) -> Vec<String> {
    s.notifications(NOW).into_iter().map(|n| format!("{}:{}", n.channel, n.payload)).collect()
}

fn run(s: &Session, list: &[&str]) {
    for sql in list {
        s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

fn text(s: &Session, sql: &str) -> Vec<String> {
    s.query(sql, &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect()
}

#[test]
fn listening_sessions_get_notifications() {
    let db = Db::memory().unwrap();
    let (a, b, c) = (db.session(), db.session(), db.session());
    run(&a, &["LISTEN orders", "LISTEN orders", "listen Mail"]);
    run(&b, &["LISTEN orders"]);
    run(&c, &["NOTIFY orders", "NOTIFY orders, 'ą'", "NOTIFY mail, 'x'", "NOTIFY nobody, 'x'"]);
    assert_eq!(got(&a), ["orders:", "orders:ą", "mail:x"]);
    assert_eq!(got(&b), ["orders:", "orders:ą"]);
    assert_eq!(got(&a), [""; 0], "every notification comes once");
    // także własne
    run(&a, &["NOTIFY orders, 'mine'"]);
    assert_eq!(got(&a), ["orders:mine"]);
    assert_eq!(text(&a, "SELECT * FROM pg_listening_channels()"), ["orders", "mail"]);
    assert_eq!(text(&a, "SELECT pg_listening_channels()"), ["orders", "mail"]);
    assert_eq!(text(&c, "SELECT count(*) FROM pg_listening_channels()"), ["0"]);
    run(&a, &["UNLISTEN orders", "UNLISTEN unknown"]);
    run(&c, &["NOTIFY orders, '1'", "NOTIFY mail, '2'"]);
    assert_eq!(got(&a), ["mail:2"]);
    assert_eq!(got(&b), ["orders:mine", "orders:1"]);
    run(&a, &["UNLISTEN *", "NOTIFY mail"]);
    assert_eq!(got(&a), [""; 0]);
    // koniec sesji = koniec słuchania
    drop(b);
    run(&c, &["NOTIFY orders"]);
    // nazwa w cudzysłowie zachowuje wielkość liter
    run(&a, &["LISTEN \"Big\"", "NOTIFY big", "NOTIFY \"Big\", 'yes'"]);
    assert_eq!(got(&a), ["Big:yes"]);
}

#[test]
fn notifications_belong_to_the_transaction() {
    let db = Db::memory().unwrap();
    let (a, b) = (db.session(), db.session());
    run(&a, &["LISTEN c", "CREATE TABLE t (id INT PRIMARY KEY)"]);
    let mut tx = b.begin().unwrap();
    for sql in ["NOTIFY c, '1'", "NOTIFY c, '1'", "SAVEPOINT s", "NOTIFY c, '2'", "NOTIFY c, '1'", "ROLLBACK TO s", "NOTIFY c, '3'", "INSERT INTO t VALUES (1)"] {
        tx.execute(sql, &[]).unwrap();
    }
    tx.query("SELECT pg_notify('c', '2')", &[]).unwrap();
    assert_eq!(got(&a), [""; 0], "nothing before the commit");
    tx.commit().unwrap();
    assert_eq!(got(&a), ["c:1", "c:3", "c:2"]);

    let mut tx = b.begin().unwrap();
    tx.execute("NOTIFY c, 'lost'", &[]).unwrap();
    tx.execute("LISTEN c", &[]).unwrap();
    tx.rollback();
    let mut tx = b.begin().unwrap();
    tx.execute("NOTIFY c, 'lost'", &[]).unwrap();
    assert_eq!(code(tx.execute("INSERT INTO t VALUES (1)", &[])), "23505");
    drop(tx);
    run(&b, &["NOTIFY c, 'later'"]);
    assert_eq!(got(&a), ["c:later"]);
    assert_eq!(got(&b), [""; 0]);

    // LISTEN działa od commitu, ale widzi NOTIFY z tej samej transakcji, w dowolnej kolejności
    let mut tx = b.begin().unwrap();
    tx.execute("NOTIFY c, 'same'", &[]).unwrap();
    tx.execute("LISTEN c", &[]).unwrap();
    assert_eq!(text(&a, "SELECT * FROM pg_listening_channels()"), ["c"]);
    tx.commit().unwrap();
    assert_eq!(got(&b), ["c:same"]);

    // w trakcie transakcji sesja nic nie dostaje
    let tx = b.begin().unwrap();
    a.query("SELECT pg_notify('c', 'during')", &[]).unwrap();
    assert_eq!(got(&b), [""; 0]);
    drop(tx);
    assert_eq!(got(&b), ["c:during"]);
}

#[test]
fn autocommit_statements_notify_only_when_they_succeed() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, &[
        "LISTEN c",
        "CREATE TABLE t (id INT PRIMARY KEY, name TEXT)",
        "CREATE FUNCTION changed() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
            PERFORM pg_notify('c', TG_OP || ' ' || coalesce(NEW.id, OLD.id));
            RETURN NULL;
         END $$",
        "CREATE TRIGGER t_changed AFTER INSERT OR UPDATE OR DELETE ON t FOR EACH ROW EXECUTE FUNCTION changed()",
        "INSERT INTO t VALUES (1, 'a'), (2, 'b')",
        "UPDATE t SET name = 'x' WHERE id = 2",
    ]);
    assert_eq!(got(&s), ["c:INSERT 1", "c:INSERT 2", "c:UPDATE 2"]);
    // błąd w dalszym wierszu cofa całą instrukcję, razem z powiadomieniami
    assert_eq!(code(s.execute("INSERT INTO t VALUES (3, 'c'), (1, 'd')", &[])), "23505");
    assert_eq!(code(s.query("SELECT pg_notify('c', id::text), 1 / (2 - id) FROM t", &[])), "22012");
    // błąd w wyniku czytanym po wierszu
    run(&s, &["CREATE FUNCTION say(i INT) RETURNS INT LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_notify('c', 'say ' || i); RETURN 1 / (2 - i); END $$"]);
    let rows: Vec<_> = s.query("SELECT say(id) FROM t ORDER BY id", &[]).unwrap().collect();
    assert!(rows[0].is_ok() && rows[1].is_err());
    assert_eq!(got(&s), [""; 0]);
    assert_eq!(text(&s, "SELECT say(id) FROM t WHERE id = 1"), ["1"]);
    assert_eq!(got(&s), ["c:say 1"]);
    // wyniku nikt nie czyta, a powiadomienia i tak idą
    drop(s.query("SELECT pg_notify('c', id::text) FROM t", &[]).unwrap());
    assert_eq!(got(&s), ["c:1", "c:2"]);
    assert_eq!(text(&s, "SELECT pg_notify(NULL, 'x') IS NULL WHERE false"), [""; 0]);
    drop(s.query("SELECT pg_notify('c', NULL)", &[]).unwrap());
    assert_eq!(got(&s), ["c:"]);
}

#[test]
fn functions_procedures_and_exception_blocks() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, &[
        "LISTEN c",
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "DO $$ BEGIN
            NOTIFY c, 'kept';
            BEGIN
                NOTIFY c, 'undone';
                RAISE EXCEPTION 'x';
            EXCEPTION WHEN raise_exception THEN
                PERFORM pg_notify('c', 'handled');
            END;
            EXECUTE 'NOTIFY c, ''dynamic''';
         END $$",
    ]);
    assert_eq!(got(&s), ["c:kept", "c:handled", "c:dynamic"]);
    run(&s, &[
        "CREATE PROCEDURE steps() LANGUAGE plpgsql AS $$ BEGIN
            INSERT INTO t VALUES (1);
            NOTIFY c, 'first';
            COMMIT;
            NOTIFY c, 'lost';
            ROLLBACK;
            NOTIFY c, 'first';
            INSERT INTO t VALUES (2);
         END $$",
        "CALL steps()",
    ]);
    assert_eq!(got(&s), ["c:first", "c:first"]);
    // procedura padła po COMMIT: zatwierdzona część już poszła
    assert_eq!(code(s.execute("CALL steps()", &[])), "23505");
    run(&s, &["DELETE FROM t"]);
    run(&s, &["CREATE PROCEDURE half() LANGUAGE plpgsql AS $$ BEGIN NOTIFY c, 'a'; COMMIT; NOTIFY c, 'b'; RAISE EXCEPTION 'x'; END $$"]);
    assert_eq!(code(s.execute("CALL half()", &[])), "P0001");
    assert_eq!(got(&s), ["c:a"]);
    run(&s, &["CREATE FUNCTION listen_too() RETURNS void LANGUAGE sql AS $$ LISTEN other; NOTIFY other, 'sql'; $$"]);
    drop(s.query("SELECT listen_too()", &[]).unwrap());
    assert_eq!(text(&s, "SELECT * FROM pg_listening_channels()"), ["c", "other"]);
}

#[test]
fn errors() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let long = "x".repeat(64);
    run(&s, &[&format!("LISTEN {long}")]); // nazwa w SQL jest skracana do 63 znaków, jak każda
    assert_eq!(text(&s, "SELECT length(c) FROM pg_listening_channels() c"), ["63"]);
    assert_eq!(code(s.query("SELECT pg_notify('', 'x')", &[])), "22023");
    assert_eq!(code(s.query("SELECT pg_notify(NULL, 'x')", &[])), "22023");
    assert_eq!(code(s.query(&format!("SELECT pg_notify('{long}', 'x')"), &[])), "22023");
    assert_eq!(code(s.query("SELECT pg_notify('c', repeat('x', 8000))", &[])), "22023");
    assert!(s.query("SELECT pg_notify('c', repeat('x', 7999))", &[]).is_ok());
    for sql in ["LISTEN", "LISTEN *", "LISTEN a.b", "NOTIFY", "NOTIFY c,", "NOTIFY c, 5", "NOTIFY c, $1", "UNLISTEN", "LISTEN 'c'"] {
        assert_eq!(code(s.execute(sql, &[])), "42601", "{sql}");
    }
    // powiadomienia należą do sesji
    assert_eq!(code(db.execute("LISTEN c", &[])), "0A000");
    assert_eq!(code(db.execute("NOTIFY c", &[])), "0A000");
    assert_eq!(code(db.query("SELECT pg_notify('c', '')", &[])), "0A000");
    let mut tx = db.begin().unwrap();
    assert_eq!(code(tx.execute("NOTIFY c", &[])), "0A000");
}

#[test]
fn a_full_queue_refuses_new_notifications() {
    let db = Db::memory().unwrap();
    let (slow, s) = (db.session(), db.session());
    run(&slow, &["LISTEN c"]);
    let send = "SELECT count(pg_notify('c', i || repeat('x', 7000))) FROM generate_series(1, 3000) i";
    let error = (0..10).find_map(|_| s.query(send, &[]).err()).expect("the queue has a limit");
    assert_eq!(error.sqlstate(), "54000");
    run(&s, &["NOTIFY other"]); // inne kanały działają dalej
    assert!(slow.notifications(NOW).len() >= 3000);
    assert!(s.query(send, &[]).is_ok());
}

#[test]
fn waiting_ends_with_the_first_notification() {
    let db = Db::memory().unwrap();
    let listener = db.session();
    run(&listener, &["LISTEN c"]);
    let start = Instant::now();
    assert!(listener.notifications(Duration::from_millis(50)).is_empty());
    assert!(start.elapsed() >= Duration::from_millis(50));
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| listener.notifications(Duration::from_secs(60)));
        std::thread::sleep(Duration::from_millis(30));
        run(&db.session(), &["NOTIFY c, 'now'"]);
        assert_eq!(waiting.join().unwrap()[0].payload, "now");
    });
    assert!(start.elapsed() < Duration::from_secs(30));
}

/// Kto dostał powiadomienie o wierszu, ten już go widzi, a powiadomienia przychodzą w kolejności commitów i żadne nie ginie.
#[test]
fn notifications_follow_the_order_of_commits() {
    let db = Arc::new(Db::memory().unwrap());
    run(&db.session(), &["CREATE TABLE log (n INT PRIMARY KEY)", "CREATE TABLE last (id INT PRIMARY KEY, n INT)", "INSERT INTO last VALUES (1, 0)", "CREATE SEQUENCE plain"]);
    let done = AtomicBool::new(false);
    const EACH: usize = 150;
    let ready = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let s = db.session();
            run(&s, &["LISTEN rows", "LISTEN free"]);
            ready.wait();
            let (mut rows, mut free) = (Vec::new(), BTreeSet::new());
            loop {
                let finished = done.load(Ordering::SeqCst);
                let list = s.notifications(Duration::from_millis(20));
                if finished && list.is_empty() {
                    return (rows, free);
                }
                for n in list {
                    if n.channel == "free" {
                        free.insert(n.payload);
                        continue;
                    }
                    let id: i64 = n.payload.parse().unwrap();
                    assert_eq!(text(&s, &format!("SELECT count(*) FROM log WHERE n = {id}")), ["1"], "the row is visible");
                    rows.push(id);
                }
            }
        });
        ready.wait();
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let db = &db;
                scope.spawn(move || {
                    let s = db.session();
                    for i in 0..EACH {
                        if i % 3 == 0 {
                            drop(s.query(&format!("SELECT pg_notify('free', '{w} {i}')"), &[]).unwrap());
                        }
                        let mut tx = s.begin().unwrap();
                        let n = tx.query("UPDATE last SET n = n + 1 RETURNING n", &[]).unwrap().next().unwrap().unwrap()[0].to_string();
                        tx.execute(&format!("INSERT INTO log VALUES ({n})"), &[]).unwrap();
                        tx.query(&format!("SELECT pg_notify('rows', '{n}')"), &[]).unwrap();
                        if i % 10 == 9 { tx.rollback() } else { tx.commit().unwrap() }
                    }
                })
            })
            .collect();
        writers.into_iter().for_each(|w| w.join().unwrap());
        done.store(true, Ordering::SeqCst);
        let (rows, free) = reader.join().unwrap();
        let committed = (4 * (EACH - EACH / 10)) as i64;
        assert_eq!(rows, (1..=committed).collect::<Vec<_>>());
        assert_eq!(free.len(), 4 * EACH / 3);
    });
}
