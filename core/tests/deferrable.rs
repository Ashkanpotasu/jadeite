//! Ograniczenia DEFERRABLE: klucze obce i UNIQUE sprawdzane przy zatwierdzaniu transakcji.

use std::collections::BTreeMap;

use jadeite::{Db, Error, Result, Transaction, Value};

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    for sql in setup {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db
}

#[track_caller]
fn fails<T>(r: Result<T>, code: &str, text: &str) {
    let e = r.err().unwrap_or_else(|| panic!("expected {code} {text}"));
    assert!(e.sqlstate() == code && e.to_string().contains(text), "{} {e}", e.sqlstate());
}

/// Wykonuje instrukcje w jednej transakcji i ją zatwierdza.
fn commit(db: &Db, sql: &[&str]) -> Result<()> {
    let mut tx = db.begin()?;
    for s in sql {
        tx.execute(s, &[]).unwrap_or_else(|e| panic!("{s}: {e}"));
    }
    tx.commit()
}

fn count(db: &Db, table: &str) -> i64 {
    let row = db.query(&format!("SELECT count(*) FROM {table}"), &[]).unwrap().next().unwrap().unwrap();
    match row[0] {
        Value::BigInt(n) => n,
        ref v => panic!("{v}"),
    }
}

const FAMILY: &[&str] = &[
    "CREATE TABLE p (id INT PRIMARY KEY, name TEXT)",
    "CREATE TABLE c (id INT PRIMARY KEY, p INT CONSTRAINT c_p REFERENCES p DEFERRABLE INITIALLY DEFERRED)",
];

#[test]
fn foreign_key_waits_for_commit() {
    let db = db(FAMILY);
    commit(&db, &["INSERT INTO c VALUES (1, 10)", "INSERT INTO p VALUES (10)"]).unwrap();
    let e = commit(&db, &["INSERT INTO c VALUES (2, 20)"]).unwrap_err();
    assert_eq!(e.sqlstate(), "23503");
    let Error::Sql(e) = e else { panic!() };
    assert_eq!(e.message, "insert or update on table \"c\" violates foreign key constraint \"c_p\"");
    assert_eq!(e.detail.as_deref(), Some("Key (p)=(20) is not present in table \"p\"."));
    assert_eq!(count(&db, "c"), 1); // transakcja wycofana

    // naprawione przed końcem: wiersz zniknął, zmienił się albo wskazuje na NULL
    commit(&db, &["INSERT INTO c VALUES (2, 20)", "DELETE FROM c WHERE id = 2"]).unwrap();
    commit(&db, &["INSERT INTO c VALUES (2, 20)", "UPDATE c SET p = 10 WHERE id = 2"]).unwrap();
    commit(&db, &["INSERT INTO c VALUES (3, 30)", "UPDATE c SET p = NULL WHERE id = 3"]).unwrap();

    // usunięty wiersz nadrzędny może wrócić
    commit(&db, &["DELETE FROM p", "INSERT INTO p VALUES (10, 'nowy')"]).unwrap();
    fails(commit(&db, &["UPDATE p SET id = 11"]), "23503", "update or delete on table \"p\" violates foreign key constraint \"c_p\" on table \"c\"");
    commit(&db, &["UPDATE p SET id = 11", "UPDATE c SET p = 11 WHERE p = 10"]).unwrap();

    // autocommit: koniec instrukcji to koniec transakcji
    fails(db.execute("INSERT INTO c VALUES (9, 90)", &[]), "23503", "c_p");
    fails(db.execute("DELETE FROM p", &[]), "23503", "c_p");
    db.execute("WITH x AS (INSERT INTO c VALUES (9, 90)) INSERT INTO p VALUES (90)", &[]).unwrap();
    db.check_integrity().unwrap();
}

#[test]
fn unique_waits_for_commit() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, list INT, pos INT, CONSTRAINT t_pos UNIQUE (list, pos) DEFERRABLE INITIALLY DEFERRED)",
        "INSERT INTO t VALUES (1, 1, 1), (2, 1, 2), (3, 1, 3), (4, 1, NULL), (5, 1, NULL)",
    ]);
    // zamiana miejsc dwoma instrukcjami
    commit(&db, &["UPDATE t SET pos = 2 WHERE id = 1", "UPDATE t SET pos = 1 WHERE id = 2"]).unwrap();
    let e = commit(&db, &["UPDATE t SET pos = 3 WHERE id = 1"]).unwrap_err();
    assert_eq!(e.sqlstate(), "23505");
    let Error::Sql(e) = e else { panic!() };
    assert_eq!(e.message, "duplicate key value violates unique constraint \"t_pos\"");
    assert_eq!(e.detail.as_deref(), Some("Key (list, pos)=(1, 3) already exists."));
    commit(&db, &["INSERT INTO t VALUES (6, 1, 3)", "DELETE FROM t WHERE id = 3"]).unwrap();
    fails(db.execute("INSERT INTO t VALUES (7, 1, 3)", &[]), "23505", "t_pos");
    fails(db.execute("MERGE INTO t USING (VALUES (8)) v(x) ON t.id = v.x WHEN NOT MATCHED THEN INSERT VALUES (8, 1, 3)", &[]), "23505", "t_pos");
    db.execute("UPDATE t SET pos = pos + 1", &[]).unwrap();
    assert!(db.indexes().unwrap().iter().any(|ix| ix.name == "t_pos" && ix.unique));
    db.check_integrity().unwrap();
}

#[test]
fn unique_with_collation_and_text() {
    let db = db(&[
        "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
        "CREATE TABLE t (id INT PRIMARY KEY, name TEXT COLLATE ci UNIQUE DEFERRABLE)",
        "INSERT INTO t VALUES (1, 'Ala'), (2, 'Al')",
    ]);
    fails(db.execute("INSERT INTO t VALUES (3, 'ALA')", &[]), "23505", "t_name_key");
    commit(&db, &["SET CONSTRAINTS ALL DEFERRED", "INSERT INTO t VALUES (3, 'ALA')", "UPDATE t SET name = 'Ola' WHERE id = 1"]).unwrap();
    fails(commit(&db, &["SET CONSTRAINTS ALL DEFERRED", "INSERT INTO t VALUES (4, 'ola')"]), "23505", "t_name_key");
    db.check_integrity().unwrap();
}

#[test]
fn set_constraints() {
    let db = db(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, a INT CONSTRAINT ca REFERENCES p DEFERRABLE, b INT CONSTRAINT cb REFERENCES p DEFERRABLE INITIALLY DEFERRED, \
         d INT CONSTRAINT cd REFERENCES p, CONSTRAINT pos CHECK (id > 0))",
    ]);
    let run = |tx: &mut Transaction, sql: &str| tx.execute(sql, &[]).map(|_| ());
    // INITIALLY IMMEDIATE: od razu, chyba że transakcja zmieni tryb
    fails(run(&mut db.begin().unwrap(), "INSERT INTO c VALUES (1, 1)"), "23503", "ca");
    commit(&db, &["SET CONSTRAINTS ca DEFERRED", "INSERT INTO c VALUES (1, 1)", "INSERT INTO p VALUES (1)"]).unwrap();
    commit(&db, &["SET CONSTRAINTS public.ca, cb DEFERRED", "INSERT INTO c VALUES (2, 2, 2)", "INSERT INTO p VALUES (2)"]).unwrap();
    // tryb kończy się z transakcją
    fails(run(&mut db.begin().unwrap(), "INSERT INTO c VALUES (3, 3)"), "23503", "ca");
    // ALL nie rusza zwykłych ograniczeń
    let mut tx = db.begin().unwrap();
    run(&mut tx, "SET CONSTRAINTS ALL DEFERRED").unwrap();
    fails(run(&mut tx, "INSERT INTO c VALUES (3, 1, 1, 3)"), "23503", "cd");
    // IMMEDIATE sprawdza zaległe klucze tylko wskazanych ograniczeń
    let mut tx = db.begin().unwrap();
    run(&mut tx, "SET CONSTRAINTS ALL DEFERRED").unwrap();
    run(&mut tx, "INSERT INTO c VALUES (3, 3, 4)").unwrap();
    run(&mut tx, "INSERT INTO p VALUES (3)").unwrap();
    run(&mut tx, "SET CONSTRAINTS ca IMMEDIATE").unwrap();
    tx.savepoint("s").unwrap();
    fails(run(&mut tx, "SET CONSTRAINTS ALL IMMEDIATE"), "23503", "cb");
    tx.rollback_to("s").unwrap();
    fails(run(&mut tx, "INSERT INTO c VALUES (4, 4)"), "23503", "ca");
    tx.rollback_to("s").unwrap();
    run(&mut tx, "INSERT INTO p VALUES (4)").unwrap();
    tx.commit().unwrap();

    for (sql, code, text) in [
        ("SET CONSTRAINTS cd DEFERRED", "42809", "constraint \"cd\" is not deferrable"),
        ("SET CONSTRAINTS pos DEFERRED", "42809", "constraint \"pos\" is not deferrable"),
        ("SET CONSTRAINTS c_pkey DEFERRED", "42809", "constraint \"c_pkey\" is not deferrable"),
        ("SET CONSTRAINTS nope IMMEDIATE", "42704", "constraint \"nope\" does not exist"),
        ("SET CONSTRAINTS ALL", "42601", ""),
        ("SET LOCAL CONSTRAINTS ALL DEFERRED", "42601", ""),
    ] {
        fails(db.execute(sql, &[]), code, text);
    }
    assert_eq!(db.execute("SET CONSTRAINTS cd IMMEDIATE", &[]).unwrap(), 0);
    assert_eq!(db.execute("SET CONSTRAINTS ALL DEFERRED", &[]).unwrap(), 0);
    db.check_integrity().unwrap();
}

#[test]
fn savepoints_keep_their_checks() {
    let db = db(FAMILY);
    let mut tx = db.begin().unwrap();
    tx.savepoint("a").unwrap();
    tx.execute("INSERT INTO c VALUES (1, 1)", &[]).unwrap();
    tx.rollback_to("a").unwrap(); // sprawdzenie znika razem z wierszem
    tx.execute("INSERT INTO c VALUES (2, 2)", &[]).unwrap();
    tx.savepoint("b").unwrap();
    tx.execute("INSERT INTO p VALUES (2)", &[]).unwrap();
    tx.execute("SET CONSTRAINTS ALL IMMEDIATE", &[]).unwrap(); // lista opróżniona...
    tx.rollback_to("b").unwrap(); // ...ale powrót ją odtwarza
    fails(tx.commit(), "23503", "c_p");
    assert_eq!(count(&db, "c"), 0);

    // dużo savepointów: łańcuch paczek nie może przepełnić stosu
    let mut tx = db.begin().unwrap();
    for i in 0..20_000 {
        tx.savepoint("s").unwrap();
        tx.execute("INSERT INTO c VALUES ($1, 1)", &[Value::Integer(i)]).unwrap();
    }
    drop(tx);
    let mut tx = db.begin().unwrap();
    for i in 0..20_000 {
        tx.savepoint("s").unwrap();
        tx.execute("INSERT INTO c VALUES ($1, 1)", &[Value::Integer(i)]).unwrap();
        tx.release("s").unwrap();
    }
    tx.execute("INSERT INTO p VALUES (1)", &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(count(&db, "c"), 20_000);
}

#[test]
fn actions_are_never_deferred() {
    let db = db(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE r (p INT REFERENCES p ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED)",
        "CREATE TABLE k (p INT REFERENCES p ON DELETE CASCADE ON UPDATE SET NULL DEFERRABLE INITIALLY DEFERRED)",
        "INSERT INTO p VALUES (1), (2)",
        "INSERT INTO r VALUES (1)",
        "INSERT INTO k VALUES (2)",
    ]);
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO r VALUES (5)", &[]).unwrap(); // sam wpis wolno odłożyć
    fails(tx.execute("DELETE FROM p WHERE id = 1", &[]), "23503", "r_p_fkey");
    let mut tx = db.begin().unwrap();
    tx.execute("DELETE FROM p WHERE id = 2", &[]).unwrap();
    assert!(tx.query("SELECT * FROM k", &[]).unwrap().next().is_none());
}

#[test]
fn schema_changes() {
    let db = db(FAMILY);
    let pending = |sql: &str, text: &str| {
        let mut tx = db.begin().unwrap();
        tx.execute("INSERT INTO c VALUES (1, 1)", &[]).unwrap();
        fails(tx.execute(sql, &[]), "55006", text);
    };
    pending("ALTER TABLE c ADD COLUMN x INT", "cannot ALTER TABLE \"c\" because it has pending trigger events");
    pending("ALTER TABLE p RENAME TO q", "cannot ALTER TABLE \"p\"");
    pending("DROP TABLE c", "cannot DROP TABLE \"c\"");
    pending("DROP TABLE p CASCADE", "cannot DROP TABLE \"p\"");
    pending("TRUNCATE p CASCADE", "cannot TRUNCATE \"p\"");
    // inne zmiany schematu nie przeszkadzają, a klucze trafiają w nowy opis tabeli
    commit(&db, &["INSERT INTO c VALUES (1, 1)", "CREATE INDEX c_i ON c (p)", "REINDEX TABLE c", "CREATE TABLE z (a INT)", "INSERT INTO p VALUES (1)"]).unwrap();
    commit(&db, &["DROP INDEX c_i", "DELETE FROM p", "INSERT INTO p VALUES (1)"]).unwrap();

    // ALTER CONSTRAINT
    db.execute("ALTER TABLE c ALTER CONSTRAINT c_p NOT DEFERRABLE", &[]).unwrap();
    fails(db.begin().unwrap().execute("INSERT INTO c VALUES (2, 2)", &[]), "23503", "c_p");
    db.execute("ALTER TABLE c ALTER CONSTRAINT c_p INITIALLY DEFERRED", &[]).unwrap();
    commit(&db, &["INSERT INTO c VALUES (2, 2)", "INSERT INTO p VALUES (2)"]).unwrap();
    fails(db.execute("ALTER TABLE c ALTER CONSTRAINT x DEFERRABLE", &[]), "42704", "constraint \"x\" of relation \"c\" does not exist");
    fails(db.execute("ALTER TABLE c ALTER CONSTRAINT c_pkey DEFERRABLE", &[]), "42809", "is not a foreign key constraint");
    fails(db.execute("ALTER TABLE c ALTER CONSTRAINT c_p", &[]), "42601", "");

    // dodanie ograniczenia i przepisanie tabeli sprawdzają istniejące wiersze od razu
    db.execute("CREATE TABLE t (id INT PRIMARY KEY, a NUMERIC)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, 1.1), (2, 1.2), (3, NULL), (4, NULL)", &[]).unwrap();
    db.execute("ALTER TABLE t ADD CONSTRAINT u UNIQUE (a) INITIALLY DEFERRED", &[]).unwrap();
    fails(db.execute("ALTER TABLE t ALTER COLUMN a TYPE INT", &[]), "23505", "could not create unique index \"u\"");
    db.execute("ALTER TABLE t DROP CONSTRAINT u", &[]).unwrap();
    db.execute("UPDATE t SET a = 5 WHERE id < 3", &[]).unwrap();
    fails(db.execute("ALTER TABLE t ADD UNIQUE (a) DEFERRABLE", &[]), "23505", "could not create unique index");
    db.check_integrity().unwrap();
}

#[test]
fn syntax_and_limits() {
    let db = db(&["CREATE TABLE p (id INT PRIMARY KEY, u INT UNIQUE DEFERRABLE)"]);
    for sql in [
        "CREATE TABLE a1 (x INT REFERENCES p NOT DEFERRABLE INITIALLY IMMEDIATE NOT NULL)",
        "CREATE TABLE a2 (x INT UNIQUE INITIALLY IMMEDIATE DEFERRABLE REFERENCES p INITIALLY DEFERRED DEFERRABLE NOT NULL)",
        "CREATE TABLE a3 (x INT PRIMARY KEY NOT DEFERRABLE, CHECK (x > 0) NOT DEFERRABLE, UNIQUE (x) NOT DEFERRABLE)",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    for (sql, code, text) in [
        ("CREATE TABLE b (x INT PRIMARY KEY DEFERRABLE)", "0A000", "DEFERRABLE primary key"),
        ("CREATE TABLE b (x INT, PRIMARY KEY (x) INITIALLY DEFERRED)", "0A000", "DEFERRABLE primary key"),
        ("CREATE TABLE b (x INT, CHECK (x > 0) DEFERRABLE)", "0A000", "CHECK constraints cannot be marked DEFERRABLE"),
        ("CREATE TABLE b (x INT CHECK (x > 0) DEFERRABLE)", "42601", "misplaced DEFERRABLE clause"),
        ("CREATE TABLE b (x INT NOT NULL NOT DEFERRABLE)", "42601", "misplaced NOT DEFERRABLE clause"),
        ("CREATE TABLE b (x INT INITIALLY DEFERRED)", "42601", "misplaced INITIALLY"),
        ("CREATE TABLE b (x INT REFERENCES p NOT DEFERRABLE INITIALLY DEFERRED)", "42601", "must be DEFERRABLE"),
        ("CREATE TABLE b (x INT REFERENCES p DEFERRABLE NOT DEFERRABLE)", "42601", ""),
        ("CREATE TABLE b (x INT REFERENCES p (u))", "55000", "cannot use a deferrable unique constraint for referenced table \"p\""),
        ("INSERT INTO p VALUES (1, 1) ON CONFLICT (u) DO NOTHING", "55000", "ON CONFLICT does not support deferrable"),
        ("INSERT INTO p VALUES (1, 1) ON CONFLICT ON CONSTRAINT p_u_key DO NOTHING", "55000", "ON CONFLICT does not support deferrable"),
        ("INSERT INTO p VALUES (1, 1) ON CONFLICT DO NOTHING", "55000", "ON CONFLICT does not support deferrable"),
    ] {
        fails(db.execute(sql, &[]), code, text);
    }
    db.execute("INSERT INTO p VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET u = 2", &[]).unwrap();
    db.execute("INSERT INTO p VALUES (2, 2)", &[]).unwrap();
    fails(db.execute("INSERT INTO p VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET u = 2", &[]), "23505", "p_u_key");
    let rows = db.query("SELECT constraint_name, is_deferrable, initially_deferred FROM information_schema.table_constraints WHERE table_name = 'a2' ORDER BY 1", &[]);
    let rows: Vec<String> = rows.unwrap().map(|r| r.map(|r| format!("{} {} {}", r[0], r[1], r[2])).unwrap()).collect();
    assert_eq!(rows, ["a2_x_fkey YES YES", "a2_x_key YES NO"]);
}

#[test]
fn survives_reopening() {
    let path = std::env::temp_dir().join(format!("jadeite-deferrable-{}.jdt", std::process::id()));
    let remove = || {
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    };
    remove();
    {
        let db = Db::open(&path).unwrap();
        for sql in FAMILY {
            db.execute(sql, &[]).unwrap();
        }
        db.execute("CREATE TABLE t (id INT PRIMARY KEY, a INT, UNIQUE (a) DEFERRABLE)", &[]).unwrap();
        db.execute("INSERT INTO t VALUES (1, 1), (2, 2)", &[]).unwrap();
    }
    let db = Db::open(&path).unwrap();
    commit(&db, &["INSERT INTO c VALUES (1, 1)", "INSERT INTO p VALUES (1)"]).unwrap();
    fails(db.begin().unwrap().execute("UPDATE t SET a = 1", &[]), "23505", "t_a_key");
    commit(&db, &["SET CONSTRAINTS t_a_key DEFERRED", "UPDATE t SET a = 2", "UPDATE t SET a = id"]).unwrap();
    db.check_integrity().unwrap();
    drop(db);
    remove();
}

fn fixture() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format23_deferrable.jdt")
}

/// Tworzy plik formatu 23 z ograniczeniami DEFERRABLE (uruchamiać tylko ręcznie, gdy plik ma powstać od nowa).
#[test]
#[ignore]
fn write_format23_fixture() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    for sql in FAMILY {
        db.execute(sql, &[]).unwrap();
    }
    db.execute("CREATE TABLE t (id INT PRIMARY KEY, a INT, c INT REFERENCES c DEFERRABLE, UNIQUE (a) DEFERRABLE)", &[]).unwrap();
    db.execute("INSERT INTO p VALUES (1, 'x')", &[]).unwrap();
    db.execute("INSERT INTO c VALUES (1, 1)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, 1, 1), (2, 2, NULL)", &[]).unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format23_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-deferrable-23-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    let rows = db.query("SELECT constraint_name || is_deferrable || initially_deferred FROM information_schema.table_constraints ORDER BY 1", &[]);
    let rows: Vec<String> = rows.unwrap().map(|r| r.unwrap()[0].to_string()).collect();
    assert_eq!(rows, ["c_pYESYES", "c_pkeyNONO", "p_pkeyNONO", "t_a_keyYESNO", "t_c_fkeyYESNO", "t_pkeyNONO"]);
    commit(&db, &["INSERT INTO c VALUES (2, 2)", "INSERT INTO p VALUES (2)", "SET CONSTRAINTS ALL DEFERRED", "UPDATE t SET a = 1", "UPDATE t SET a = id"]).unwrap();
    drop(db);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(&path);
}

/// Losowe transakcje z odłożonymi ograniczeniami wobec modelu: zatwierdzenie ma się udać dokładnie wtedy, gdy stan
/// na końcu jest poprawny, a po porażce zostaje stan sprzed transakcji.
#[test]
fn random_transactions_match_the_model() {
    #[derive(Clone, Default, PartialEq, Debug)]
    struct Model {
        parents: BTreeMap<i32, ()>,
        /// id → (rodzic, pozycja)
        children: BTreeMap<i32, (Option<i32>, Option<i32>)>,
    }
    impl Model {
        fn valid(&self) -> bool {
            let mut seen = std::collections::HashSet::new();
            self.children.values().all(|(p, pos)| p.is_none_or(|p| self.parents.contains_key(&p)) && pos.is_none_or(|x| seen.insert(x)))
        }
    }
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut rnd = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n) as i32
    };
    for index in [false, true] {
        let db = db(&[
            "CREATE TABLE p (id INT PRIMARY KEY)",
            "CREATE TABLE c (id INT PRIMARY KEY, p INT REFERENCES p DEFERRABLE INITIALLY DEFERRED, pos INT UNIQUE DEFERRABLE INITIALLY DEFERRED)",
        ]);
        if index {
            db.execute("CREATE INDEX ON c (p)", &[]).unwrap();
        }
        let mut model = Model::default();
        let (mut good, mut bad) = (0, 0);
        for round in 0..1500 {
            let mut now = model.clone();
            let mut mark: Option<Model> = None;
            let mut tx = db.begin().unwrap();
            for _ in 0..rnd(8) + 1 {
                let (id, p, pos) = (rnd(12), rnd(6), rnd(14));
                let (pv, posv) = ((p != 0).then_some(p), (pos != 0).then_some(pos));
                let int = |v: Option<i32>| v.map_or(Value::Null, Value::Integer);
                let sql = match rnd(9) {
                    0 | 1 if !now.parents.contains_key(&p) => {
                        now.parents.insert(p, ());
                        ("INSERT INTO p VALUES ($1)", vec![Value::Integer(p)])
                    }
                    2 => {
                        now.parents.remove(&p);
                        ("DELETE FROM p WHERE id = $1", vec![Value::Integer(p)])
                    }
                    3 | 4 if !now.children.contains_key(&id) => {
                        now.children.insert(id, (pv, posv));
                        ("INSERT INTO c VALUES ($1, $2, $3)", vec![Value::Integer(id), int(pv), int(posv)])
                    }
                    5 => {
                        now.children.remove(&id);
                        ("DELETE FROM c WHERE id = $1", vec![Value::Integer(id)])
                    }
                    6 => {
                        now.children.values_mut().filter(|c| c.1 >= posv && posv.is_some()).for_each(|c| c.1 = c.1.map(|x| x + 1));
                        ("UPDATE c SET pos = pos + 1 WHERE pos >= $1", vec![int(posv)])
                    }
                    7 => {
                        now.children.values_mut().filter(|c| c.0 == pv && pv.is_some()).for_each(|c| c.0 = Some(p / 2));
                        ("UPDATE c SET p = $2 WHERE p = $1", vec![int(pv), Value::Integer(p / 2)])
                    }
                    _ if mark.is_some() && rnd(2) == 0 => {
                        now = mark.clone().unwrap();
                        ("ROLLBACK TO s", vec![])
                    }
                    _ => {
                        mark = Some(now.clone());
                        ("SAVEPOINT s", vec![])
                    }
                };
                tx.execute(sql.0, &sql.1).unwrap_or_else(|e| panic!("{round} {sql:?}: {e}"));
            }
            match tx.commit() {
                Ok(()) => {
                    assert!(now.valid(), "{round}: committed {now:?}");
                    model = now;
                    good += 1;
                }
                Err(e) => {
                    assert!(!now.valid() && ["23503", "23505"].contains(&e.sqlstate()), "{round}: {e} {now:?}");
                    bad += 1;
                }
            }
            if round % 100 == 0 {
                db.check_integrity().unwrap();
                let rows = db.query("SELECT id, p, pos FROM c ORDER BY id", &[]).unwrap();
                let int = |v: &Value| if let Value::Integer(n) = v { Some(*n) } else { None };
                let rows: BTreeMap<_, _> = rows.map(|r| r.map(|r| (int(&r[0]).unwrap(), (int(&r[1]), int(&r[2])))).unwrap()).collect();
                assert_eq!(rows, model.children);
            }
        }
        assert!(good > 200 && bad > 200, "{good} {bad}");
    }
}
