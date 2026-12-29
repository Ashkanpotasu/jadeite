//! Wczytywanie skryptów i plików `pg_dump` (0.11.0, 23g3): podział na instrukcje w każdym miejscu, dane `COPY`, numery linii,
//! wszystko albo nic, pomijanie błędów, `RUNSCRIPT`.

use std::io::{self, Read};

use jadeite::__ffi::Loader;
use jadeite::{Db, ImportOptions, Imported, Result, Session, collect_notices};

fn skip_errors() -> ImportOptions {
    ImportOptions::default().continue_on_error(true)
}

fn load(db: &Db, sql: &str) -> Result<Imported> {
    db.import_dump(sql.as_bytes(), ImportOptions::default())
}

fn all(s: &Session, sql: &str) -> String {
    let rows = s.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows.map(|r| r.unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join("; ")
}

/// `kod @ kontekst`
fn error<T>(r: Result<T>) -> String {
    match r.map(drop).unwrap_err() {
        jadeite::Error::Sql(e) => format!("{} @ {}", e.code, e.context.unwrap_or_default().replace('\n', " / ")),
        e => format!("{e:?}"),
    }
}

fn skipped(r: &Imported) -> Vec<String> {
    r.skipped.iter().map(|s| format!("{}: {} [{}]", s.line, s.statement, s.code)).collect()
}

/// Taki plik zapisuje `pg_dump` 19.
const DUMP: &str = r#"--
-- PostgreSQL database dump
--

\restrict aB3dE6fG9

-- Dumped from database version 19.0
SET statement_timeout = 0;
SET client_encoding = 'UTF8';
SET standard_conforming_strings = on;
SELECT pg_catalog.set_config('search_path', '', false);
SET check_function_bodies = false;
SET row_security = off;

CREATE FUNCTION public.next_label(n integer) RETURNS text
    LANGUAGE plpgsql
    AS $_$
BEGIN
  -- średnik; w treści; i $$ w środku
  RETURN 'no; ' || n;
END;
$_$;

ALTER FUNCTION public.next_label(n integer) OWNER TO app;

CREATE FUNCTION public.total(x integer) RETURNS bigint
    LANGUAGE sql
    BEGIN ATOMIC
 SELECT CASE WHEN (x > 0) THEN sum(id) ELSE 0 END FROM public.note;
 SELECT count(*) + 100 FROM public.note;
END;

CREATE TABLE public.note (
    id integer NOT NULL,
    parent integer,
    body text DEFAULT 'a;b'::text,
    CONSTRAINT "odd;name" CHECK ((id > 0))
);
ALTER TABLE public.note OWNER TO app;
COMMENT ON TABLE public.note IS 'It''s; a /* note';

CREATE SEQUENCE public.note_id_seq START WITH 1 INCREMENT BY 1 NO MINVALUE NO MAXVALUE CACHE 1;
ALTER SEQUENCE public.note_id_seq OWNED BY public.note.id;
ALTER TABLE ONLY public.note ALTER COLUMN id SET DEFAULT nextval('public.note_id_seq'::regclass);

COPY public.note (id, parent, body) FROM stdin;
1	\N	first; line
2	1	tab\there, backslash \\ and zażółć
3	1	$$ ' " -- /*
\.


SELECT pg_catalog.setval('public.note_id_seq', 3, true);

ALTER TABLE ONLY public.note
    ADD CONSTRAINT note_pkey PRIMARY KEY (id);
ALTER TABLE ONLY public.note
    ADD CONSTRAINT note_parent_fkey FOREIGN KEY (parent) REFERENCES public.note(id) ON DELETE CASCADE;

ALTER TABLE public.note ENABLE ROW LEVEL SECURITY;
CREATE POLICY mine ON public.note USING ((body = CURRENT_USER));
GRANT SELECT ON TABLE public.note TO reader;
ALTER DEFAULT PRIVILEGES FOR ROLE app IN SCHEMA public GRANT SELECT ON TABLES TO reader;

--
-- PostgreSQL database dump complete
--

\unrestrict aB3dE6fG9
"#;

fn check_dump(db: &Db, r: &Imported) {
    assert_eq!((r.rows, r.skipped_count), (3, 2));
    assert!(skipped(r)[0].contains(": GRANT SELECT ON TABLE public.note TO reader"), "{:?}", skipped(r));
    let s = db.session();
    assert_eq!(all(&s, "SELECT * FROM note ORDER BY id"), "1|NULL|first; line; 2|1|tab\there, backslash \\ and zażółć; 3|1|$$ ' \" -- /*");
    assert_eq!(all(&s, "SELECT next_label(7), total(1), nextval('note_id_seq')"), "no; 7|103|4");
    assert_eq!(all(&s, "SELECT constraint_name FROM information_schema.table_constraints WHERE constraint_type <> 'NOT NULL' ORDER BY 1"), "note_parent_fkey; note_pkey; odd;name");
    db.check_integrity().unwrap();
}

#[test]
fn a_dump_loads_and_restores_session_settings() {
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("SET search_path TO public, pg_catalog", &[]).unwrap();
    let r = s.import_dump(DUMP.as_bytes(), ImportOptions::default()).unwrap();
    check_dump(&db, &r);
    assert_eq!(all(&s, "SHOW search_path"), "public, pg_catalog");
    assert_eq!(all(&s, "SHOW check_function_bodies"), "on");
}

/// Kawałek może się skończyć w każdym miejscu pliku, także w środku litery, znacznika `$_$` i `\.`.
#[test]
fn chunks_may_end_anywhere() {
    let bytes = DUMP.as_bytes();
    let run = |cuts: &[usize]| {
        let db = Db::memory().unwrap();
        let s = db.session();
        let mut tx = s.begin().unwrap();
        let mut l = Loader::new(ImportOptions::default());
        let mut from = 0;
        for &c in cuts.iter().chain([&bytes.len()]) {
            l.feed(&mut tx, &bytes[from..c]).unwrap_or_else(|e| panic!("cut at {cuts:?}: {e}"));
            from = c;
        }
        let r = l.finish(&mut tx).unwrap_or_else(|e| panic!("cut at {cuts:?}: {e}"));
        tx.commit().unwrap();
        drop(s);
        (r, db)
    };
    let (whole, _) = run(&[]);
    let step = if cfg!(debug_assertions) { 7 } else { 1 };
    for c in (0..=bytes.len()).step_by(step) {
        assert_eq!(run(&[c]).0, whole, "cut at {c}");
    }
    let (single, db) = run(&(1..bytes.len()).collect::<Vec<_>>());
    assert_eq!(single, whole);
    check_dump(&db, &single);
    // końce linii z Windowsa
    let db = Db::memory().unwrap();
    check_dump(&db, &load(&db, &DUMP.replace('\n', "\r\n")).unwrap());
}

#[test]
fn statements_are_split_like_in_psql() {
    let db = Db::memory().unwrap();
    let r = load(&db, "\u{feff}/* a; /* nested; */ b; */ CREATE TABLE t (a text);;\n; -- x;\n\
        INSERT INTO t VALUES (E'it\\'s; \\\\'), ('back\\'), (E'a''b\\';'), ($a$ $b$; $ $a$), ($$;$$);\n\
        INSERT INTO t SELECT CASE WHEN true THEN 'end;' END -- bez średnika na końcu").unwrap();
    assert_eq!((r.statements, r.rows), (3, 6));
    assert_eq!(all(&db.session(), "SELECT * FROM t"), "it's; \\; back\\; a'b';;  $b$; $ ; ;; end;");
    // `begin` i `end` jako zwykłe nazwy poza treścią funkcji
    let r = load(&db, "CREATE TABLE \"begin\" (\"end\" int); CREATE TABLE u (begin_at int, \"case\" int); SELECT 1;").unwrap();
    assert_eq!(r.statements, 3);
    assert_eq!(load(&db, "").unwrap(), load(&db, "  -- nic\n").unwrap());
}

#[test]
fn errors_name_the_line_and_undo_everything() {
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("CREATE TABLE old (id int PRIMARY KEY)", &[]).unwrap();
    for (script, want) in [
        ("CREATE TABLE a (id int);\n\nINSERT INTO a\nVALUES (1),\n(missing);", "42703 @ script line 5"),
        ("INSERT INTO old VALUES (1);\nINSERT INTO old VALUES (1);", "23505 @ script line 2"),
        ("CREATE TABLE a (id int);\nCOPY a FROM stdin;\n1\n2\nx\n\\.\n", "22P02 @ COPY a, line 3, column id: \"x\" / script line 5"),
        ("\nCOPY missing FROM stdin;\n1\n\\.\n", "42P01 @ script line 2"),
        ("INSERT INTO old VALUES (1);\nCOPY old FROM stdin;\n5\n", "22P04 @ script line 2"),
        ("INSERT INTO old VALUES (1);\nCOPY old FROM stdin;", "22P04 @ script line 2"),
        ("INSERT INTO old VALUES (1);\nSELECT 'x;\n\n", "42601 @ script line 2"),
        ("INSERT INTO old VALUES (1);\nSELECT (1;\n\n", "42601 @ script line 2"),
        ("INSERT INTO old VALUES (1);\n\n/* x", "42601 @ script line 3"),
        ("INSERT INTO old VALUES (1);\nCOPY old FROM stdin; SELECT 1;\n2\n\\.\n", "42601 @ script line 2"),
        ("INSERT INTO old VALUES (1);\n\\i other.sql\n", "0A000 @ script line 2"),
        ("INSERT INTO old VALUES (1);\nROLLBACK;", "0A000 @ script line 2"),
        ("INSERT INTO old VALUES (1);\nSAVEPOINT a;", "0A000 @ script line 2"),
        ("INSERT INTO old VALUES (1);\nCREATE DATABASE x;", "0A000 @ script line 2"),
        ("INSERT INTO old VALUES (1);\nRUNSCRIPT FROM 'x';", "0A000 @ script line 2"),
        ("INSERT INTO old VALUES (1);\nBACKUP TO 'x';", "25001 @ script line 2"),
        ("PGDMP\u{1}\u{2}aaaaaaa", "22P04 @ "),
    ] {
        assert_eq!(error(load(&db, script)), want, "{script}");
        assert_eq!(all(&s, "SELECT count(*) FROM old"), "0", "{script}");
        assert_eq!(all(&s, "SELECT count(*) FROM information_schema.tables WHERE table_name = 'a'"), "0", "{script}");
    }
    let e = error(db.import_dump(&b"INSERT INTO old VALUES (1);\nSELECT 'a\n\xb1';"[..], ImportOptions::default()));
    assert_eq!(e, "22021 @ script line 3");
    // plik, którego nie da się doczytać
    struct Broken(bool);
    impl Read for Broken {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            if std::mem::replace(&mut self.0, true) {
                return Err(io::Error::other("cable"));
            }
            let s = b"INSERT INTO old VALUES (1);";
            b[..s.len()].copy_from_slice(s);
            Ok(s.len())
        }
    }
    assert!(error(db.import_dump(Broken(false), ImportOptions::default())).starts_with("58030"));
    assert_eq!(all(&s, "SELECT count(*) FROM old"), "0");
    db.check_integrity().unwrap();
}

#[test]
fn transaction_commands_in_the_script_do_nothing() {
    let db = Db::memory().unwrap();
    let r = load(&db, "BEGIN;\nCREATE TABLE a (id int);\nCOMMIT;\nSTART TRANSACTION;\nINSERT INTO a VALUES (1);\nEND;\nVACUUM ANALYZE a;").unwrap();
    assert_eq!((r.statements, r.rows, r.skipped_count), (2, 1, 1));
    assert!(error(load(&db, "BEGIN;\nINSERT INTO a VALUES (2);\nCOMMIT;\nSELECT 1/0;")).starts_with("22012"));
    assert_eq!(all(&db.session(), "SELECT * FROM a"), "1");
}

#[test]
fn errors_can_be_skipped() {
    let db = Db::memory().unwrap();
    let script = "CREATE TABLE a (id int PRIMARY KEY, x text);\n\
        INSERT INTO a VALUES (1, 'one');\n\
        INSERT INTO a VALUES (1, 'twice');\n\
        CREATE OPERATOR === (LEFTARG = int);\n\
        INSERT INTO a\n  VALUES (2, missing);\n\
        INSERT INTO a VALUES (2, 'two');\n\
        COPY a FROM stdin;\n3\tthree\n1\tagain\n4\tfour\n\\.\n\
        COPY nothing (id) FROM stdin;\n5; SELECT 1/0;\n\\.\n\
        COPY a FROM stdin;\n6\tsix\n\\.\n\
        \\connect other\n\
        GRANT ALL ON a TO b;\n\
        INSERT INTO a VALUES (7, 'seven');\n";
    let r = db.import_dump(script.as_bytes(), skip_errors()).unwrap();
    assert_eq!(skipped(&r), [
        "3: INSERT INTO a VALUES (1, 'twice') [23505]",
        "4: CREATE OPERATOR === (LEFTARG = int) [42P13]",
        "6: INSERT INTO a VALUES (2, missing) [42703]",
        "10: COPY a FROM stdin [23505]",
        "13: COPY nothing (id) FROM stdin [42P01]",
        "19: \\connect other [0A000]",
        "20: GRANT ALL ON a TO b [00000]",
    ]);
    assert_eq!((r.statements, r.rows, r.skipped_count), (5, 4, 7));
    assert_eq!(all(&db.session(), "SELECT * FROM a ORDER BY id"), "1|one; 2|two; 6|six; 7|seven");
    db.check_integrity().unwrap();
}

/// Pomijanie błędów wraca do savepointu sprzed całej serii i ją powtarza; wynik ma być taki, jakby błędnych instrukcji nie było.
#[test]
fn skipping_errors_equals_a_script_without_them() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for round in 0..12 {
        let mut script = String::from("CREATE TABLE t (id int PRIMARY KEY, v int CHECK (v < 90), s bigint GENERATED BY DEFAULT AS IDENTITY);\n");
        let mut model = std::collections::BTreeMap::new();
        let (mut wrong, mut rows) = (0, 0);
        for _ in 0..1500 {
            let (id, v) = (random(700), random(if round % 3 == 0 { 91 } else { 120 }));
            if random(40) == 0 {
                script.push_str("COPY t (id, v) FROM stdin;\n");
                let part: Vec<_> = (0..random(5)).map(|_| (random(9000) + 700, random(92))).collect();
                part.iter().for_each(|(id, v)| script.push_str(&format!("{id}\t{v}\n")));
                script.push_str("\\.\n");
                let mut copy = model.clone();
                if part.iter().all(|&(id, v)| v < 90 && copy.insert(id, v).is_none()) {
                    model = copy;
                    rows += part.len() as u64;
                } else {
                    wrong += 1;
                }
            } else if random(6) == 0 {
                script.push_str(&format!("DELETE FROM t WHERE id = {id};\n"));
                rows += u64::from(model.remove(&id).is_some());
            } else {
                script.push_str(&format!("INSERT INTO t (id, v) VALUES ({id}, {v});\n"));
                if v < 90 && !model.contains_key(&id) {
                    model.insert(id, v);
                    rows += 1;
                } else {
                    wrong += 1;
                }
            }
        }
        let db = Db::memory().unwrap();
        let r = db.import_dump(script.as_bytes(), skip_errors()).unwrap();
        assert_eq!((r.skipped_count, r.rows), (wrong, rows));
        assert_eq!(r.skipped.len(), wrong.min(1000) as usize);
        let want: Vec<_> = model.iter().map(|(id, v)| format!("{id}|{v}")).collect();
        assert_eq!(all(&db.session(), "SELECT id, v FROM t ORDER BY id"), want.join("; "));
        db.check_integrity().unwrap();
    }
}

/// Dane większe niż porcja (16 MiB) idą w kilku częściach; numery linii i liczba wierszy są wspólne.
#[test]
fn large_tables_load_in_pieces() {
    let wide = "x".repeat(4000);
    let row = |i: u32| format!("{i}\t{}\t{wide}\n", i.saturating_sub(1));
    let data = |n: u32| (1..=n).map(row).collect::<String>();
    let n = 9000; // ok. 36 MB
    let table = "CREATE TABLE t (id int PRIMARY KEY, prev int, body text";
    let db = Db::memory().unwrap();
    let r = load(&db, &format!("{table});\nCOPY t FROM stdin;\n{}\\.\nSELECT 1;", data(n))).unwrap();
    assert_eq!((r.statements, r.rows), (3, n.into()));
    assert_eq!(all(&db.session(), "SELECT count(*), sum(id), max(length(body)) FROM t"), format!("{n}|{}|4000", n * (n + 1) / 2));
    // błąd w ostatniej porcji cofa poprzednie
    let bad = format!("{table});\nCOPY t FROM stdin;\n{}x\ty\tz\n\\.\nCREATE TABLE after (id int);", data(n));
    let db = Db::memory().unwrap();
    let e = error(load(&db, &bad));
    assert_eq!(e, format!("22P02 @ COPY t, line {}, column id: \"x\" / script line {}", n + 1, n + 3));
    let r = db.import_dump(bad.as_bytes(), skip_errors()).unwrap();
    assert_eq!((r.rows, r.skipped[0].line), (0, u64::from(n) + 3));
    assert_eq!(all(&db.session(), "SELECT (SELECT count(*) FROM t), (SELECT count(*) FROM after)"), "0|0");
    // klucz obcy do tej samej tabeli i wyzwalacze wymagają jednej instrukcji: wiersz może wskazywać na późniejszy
    let db = Db::memory().unwrap();
    let forward = format!("{n}\t\\N\t{wide}\n{}", (1..n).map(|i| format!("{i}\t{}\t{wide}\n", i + 1)).collect::<String>());
    load(&db, &format!("{table}, FOREIGN KEY (prev) REFERENCES t (id));\nCOPY t FROM stdin;\n{forward}\\.\n")).unwrap();
    let db = Db::memory().unwrap();
    load(&db, &format!("{table});\nCREATE TABLE log (n bigint);\n\
        CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN INSERT INTO log SELECT count(*) FROM t; RETURN NULL; END$$;\n\
        CREATE TRIGGER g AFTER INSERT ON t EXECUTE FUNCTION f();\nCOPY t FROM stdin;\n{}\\.\n", data(n))).unwrap();
    assert_eq!(all(&db.session(), "SELECT n FROM log"), n.to_string());
}

/// Role i uprawnienia są wykonywane, a pomijane tylko te, które mówią o nieznanej roli.
#[test]
fn roles_are_not_skipped() {
    let db = Db::memory().unwrap();
    let r = load(&db, "CREATE ROLE a;\nCREATE ROLE b;\nGRANT a TO b;\nCREATE TABLE t (id int);\nGRANT SELECT ON t TO b;\nREVOKE ALL ON t FROM a;\nGRANT SELECT ON t TO nobody;").unwrap();
    assert_eq!((r.statements, r.skipped_count), (6, 1));
    assert_eq!(all(&db.session(), "SELECT pg_has_role('b', 'a', 'MEMBER'), has_table_privilege('b', 't', 'SELECT')"), "true|true");
}

#[test]
fn runscript_reads_a_file() {
    let dir = std::env::temp_dir().join(format!("jadeite-script-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("dump.sql");
    std::fs::write(&file, DUMP).unwrap();
    let path = file.to_str().unwrap().replace('\'', "''");
    let db = Db::memory().unwrap();
    let s = db.session();
    let (n, notices) = collect_notices(|| s.execute(&format!("RUNSCRIPT FROM '{path}'"), &[]).unwrap());
    assert_eq!(n, 3);
    let messages: Vec<_> = notices.iter().map(|n| n.message.as_str()).collect();
    assert!(messages.iter().any(|m| m.contains("skipped GRANT SELECT ON TABLE public.note TO reader: role \"reader\" does not exist in this database")), "{messages:?}");
    let owner = messages.iter().filter(|m| m.contains("OWNER TO")).count();
    assert_eq!(owner, 1, "the same warning once: {messages:?}");

    std::fs::write(&file, "CREATE TABLE b (id int);\nSELECT nothing;\nINSERT INTO b VALUES (1), (2);").unwrap();
    assert!(error(db.execute("RUNSCRIPT FROM $1", &[file.to_str().unwrap().into()])).starts_with("42703 @ script line 2"));
    // w transakcji: razem z nią zatwierdzany albo wycofywany
    let mut tx = s.begin().unwrap();
    assert_eq!(tx.execute(&format!("RUNSCRIPT FROM '{path}' WITH (CONTINUE_ON_ERROR)"), &[]).unwrap(), 2);
    tx.rollback();
    assert!(s.query("SELECT * FROM b", &[]).is_err());
    assert_eq!(s.execute(&format!("RUNSCRIPT FROM '{path}' (continue_on_error true)"), &[]).unwrap(), 2);
    let mut tx = s.begin().unwrap();
    assert!(tx.execute(&format!("RUNSCRIPT FROM '{path}'"), &[]).is_err());
    assert!(matches!(tx.execute("SELECT 1", &[]), Err(jadeite::Error::TransactionAborted)));
    drop(tx);
    let mut tx = s.begin().unwrap();
    tx.savepoint("mine").unwrap();
    assert!(tx.execute(&format!("RUNSCRIPT FROM '{path}'"), &[]).is_err());
    tx.rollback_to("mine").unwrap();
    tx.execute("INSERT INTO b VALUES (3)", &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(all(&s, "SELECT * FROM b"), "1; 2; 3");

    let mut plain = db.begin().unwrap();
    assert_eq!(plain.execute(&format!("RUNSCRIPT FROM '{path}' (continue_on_error)"), &[]).unwrap(), 2); // bez sesji działa skrypt bez SET
    drop(plain);
    for (sql, code) in [
        ("RUNSCRIPT FROM 'no such file.sql'", "58P01"), ("RUNSCRIPT FROM ''", "22023"), ("RUNSCRIPT 'x'", "42601"), ("RUNSCRIPT FROM x", "42601"),
        ("RUNSCRIPT FROM 'x' (other)", "42601"), ("RUNSCRIPT FROM 'x' WITH", "42601"), ("RUNSCRIPT FROM 'x' (continue_on_error 5)", "42601"),
        ("DO $$BEGIN EXECUTE 'RUNSCRIPT FROM ''x'''; END$$", "0A000"),
    ] {
        assert!(error(s.execute(sql, &[])).starts_with(code), "{sql}: {}", error(s.execute(sql, &[])));
    }
    assert!(error(s.execute("RUNSCRIPT FROM $1", &[jadeite::Value::Null])).starts_with("22004"));
    assert!(error(s.execute(&format!("RUNSCRIPT FROM '{}'", dir.to_str().unwrap()), &[])).starts_with("42809"));
    // plik bazy to nie skrypt
    let other = dir.join("x.jdt");
    Db::open(&other).unwrap().close().unwrap();
    assert!(error(s.execute("RUNSCRIPT FROM $1", &[other.to_str().unwrap().into()])).starts_with("42809"));
    let info = db.describe("RUNSCRIPT FROM $1").unwrap();
    assert!(info.writes && !info.returns_rows && info.params == 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn temporary_tables_and_settings_after_a_script() {
    let db = Db::memory().unwrap();
    let s = db.session();
    s.import_dump(&b"CREATE TEMP TABLE x (id int); INSERT INTO x VALUES (5); SET app.user = 'jan'; SET TIME ZONE 'Asia/Tokyo';"[..], ImportOptions::default()).unwrap();
    assert_eq!(all(&s, "SELECT * FROM x"), "5");
    assert_eq!(all(&s, "SHOW TimeZone"), "UTC");
    assert!(db.query("SELECT * FROM x", &[]).is_err());
    // sesja po nieudanym skrypcie: ustawienia sprzed niego
    s.execute("SET TIME ZONE 'Europe/Warsaw'", &[]).unwrap();
    assert!(s.import_dump(&b"SET TIME ZONE 'Asia/Tokyo'; SELECT 1/0;"[..], ImportOptions::default()).is_err());
    assert_eq!(all(&s, "SHOW TimeZone"), "Europe/Warsaw");
}

/// Uszkodzony skrypt: najwyżej błąd, nigdy panika ani uszkodzona baza.
#[test]
fn damaged_scripts_never_panic() {
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut random = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let rounds = std::env::var("JADEITE_SCRIPT_ROUNDS").ok().and_then(|s| s.parse().ok()).unwrap_or(if cfg!(debug_assertions) { 40 } else { 400 });
    let extra: &[&[u8]] = &[b"'", b"\"", b"$$", b"$_$", b";", b"\\.", b"\n\\.\n", b"/*", b"*/", b"--", b"(", b")", b"\\", b"\xff", b"\0", b"BEGIN ", b"END;", b"COPY public.note FROM stdin;\n"];
    for round in 0..rounds {
        let mut text = DUMP.as_bytes().to_vec();
        for _ in 0..=random(4) {
            let at = random(text.len());
            match random(4) {
                0 => text.truncate(at.max(1)),
                1 => drop(text.drain(at..(at + random(60)).min(text.len()))),
                2 => text[at] = random(256) as u8,
                _ => drop(text.splice(at..at, extra[random(extra.len())].iter().copied())),
            }
            if text.is_empty() {
                text.push(b' ');
            }
        }
        let db = Db::memory().unwrap();
        let options = ImportOptions::default().continue_on_error(round % 2 == 0);
        let failed = db.import_dump(&text[..], options).is_err();
        db.check_integrity().unwrap_or_else(|e| panic!("round {round}: {e}\n{}", String::from_utf8_lossy(&text)));
        if failed {
            assert_eq!(all(&db.session(), "SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public'"), "0");
        }
    }
}

/// Role z `pg_dumpall --globals-only`, a potem baza z `pg_dump`: hasła, członkostwa, ustawienia, właściciele i uprawnienia.
#[test]
fn roles_from_pg_dumpall() {
    const GLOBALS: &str = r#"--
-- PostgreSQL database cluster dump
--

\restrict abc

SET default_transaction_read_only = off;

SET client_encoding = 'UTF8';
SET standard_conforming_strings = on;

--
-- Roles
--

CREATE ROLE app;
ALTER ROLE app WITH NOSUPERUSER INHERIT NOCREATEROLE NOCREATEDB LOGIN NOREPLICATION NOBYPASSRLS PASSWORD 'SCRAM-SHA-256$4096:W22ZaJ0SNY7soEsUEjb6gQ==$WG5d8oPm3OtcPnkdi4Uo7BkeZkBFzpcXkuLmtbsT4qY=:wfPLwcE6nTWhTAmQ7tl2KeoiWGPlZqQxSrmfPwDl2dU=';
CREATE ROLE postgres;
ALTER ROLE postgres WITH SUPERUSER INHERIT CREATEROLE CREATEDB LOGIN REPLICATION BYPASSRLS CONNECTION LIMIT 5 VALID UNTIL '2099-01-01 00:00:00+00';
CREATE ROLE staff;
ALTER ROLE staff WITH NOSUPERUSER INHERIT NOCREATEROLE NOCREATEDB NOLOGIN NOREPLICATION NOBYPASSRLS;
COMMENT ON ROLE staff IS 'ludzie';

--
-- User Configurations
--

--
-- User Config "app"
--

ALTER ROLE app SET "TimeZone" TO 'Europe/Warsaw';
ALTER ROLE app SET search_path TO 'public', 'x';


--
-- Role memberships
--

GRANT staff TO app WITH ADMIN OPTION, INHERIT TRUE GRANTED BY postgres;
GRANT pg_read_all_data TO app WITH INHERIT TRUE GRANTED BY postgres;


\unrestrict abc
"#;
    let db = Db::memory().unwrap();
    let r = load(&db, GLOBALS).unwrap();
    assert_eq!(skipped(&r), ["41: GRANT pg_read_all_data TO app WITH INHERIT TRUE GRANTED BY postgres [00000]"]);
    let s = db.session();
    assert_eq!(all(&s, "SELECT pg_has_role('app', 'staff', 'usage with admin option'), pg_has_role('app', 'postgres', 'member')"), "true|false");
    load(&db, "CREATE TABLE public.note (id integer, body text);\nALTER TABLE public.note OWNER TO postgres;\nCOPY public.note (id, body) FROM stdin;\n1\ta\n\\.\n\
        ALTER TABLE public.note ENABLE ROW LEVEL SECURITY;\nCREATE POLICY small ON public.note FOR SELECT TO staff USING ((id < 5));\n\
        GRANT SELECT ON TABLE public.note TO staff;\n").unwrap();
    let app = db.login("app", "pencil").unwrap();
    assert_eq!(all(&app, "SELECT current_setting('TimeZone'), current_setting('search_path'), (SELECT string_agg(body, ',') FROM note)"), "Europe/Warsaw|public, x|a");
    assert_eq!(app.execute("DELETE FROM note", &[]).unwrap_err().sqlstate(), "42501");
    assert_eq!(db.login("postgres", "").err().unwrap().sqlstate(), "28P01"); // bez hasła nikt się nie zaloguje
}

/// Tabela partycjonowana w zapisie `pg_dump`: partycje są zwykłymi tabelami dołączanymi przez ATTACH, a indeksy powstają osobno w każdej.
#[test]
fn partitions_from_pg_dump() {
    let dump = r#"
CREATE TABLE public.m (
    id integer NOT NULL,
    day date NOT NULL,
    note text DEFAULT 'x'::text
)
PARTITION BY RANGE (day);
ALTER TABLE public.m OWNER TO postgres;
ALTER TABLE public.m ALTER COLUMN id ADD GENERATED BY DEFAULT AS IDENTITY (
    SEQUENCE NAME public.m_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1
);
CREATE TABLE public.m1 (
    id integer NOT NULL,
    day date NOT NULL,
    note text DEFAULT 'x'::text
);
CREATE TABLE public.m2 (
    id integer NOT NULL,
    day date NOT NULL,
    note text DEFAULT 'x'::text
);
ALTER TABLE ONLY public.m ATTACH PARTITION public.m1 FOR VALUES FROM ('2025-01-01') TO ('2026-01-01');
ALTER TABLE ONLY public.m ATTACH PARTITION public.m2 DEFAULT;
COPY public.m1 (id, day, note) FROM stdin;
1	2025-02-03	a
2	2025-02-04	\N
\.
COPY public.m2 (id, day, note) FROM stdin;
3	2026-02-04	b
\.
SELECT pg_catalog.setval('public.m_id_seq', 3, true);
ALTER TABLE ONLY public.m
    ADD CONSTRAINT m_pkey PRIMARY KEY (id, day);
ALTER TABLE ONLY public.m1
    ADD CONSTRAINT m1_pkey PRIMARY KEY (id, day);
ALTER TABLE ONLY public.m2
    ADD CONSTRAINT m2_pkey PRIMARY KEY (id, day);
CREATE INDEX m_note ON ONLY public.m USING btree (note);
CREATE INDEX m1_note_idx ON public.m1 USING btree (note);
CREATE INDEX m2_note_idx ON public.m2 USING btree (note);
ALTER INDEX public.m_pkey ATTACH PARTITION public.m1_pkey;
ALTER INDEX public.m_note ATTACH PARTITION public.m1_note_idx;
ALTER INDEX public.m_pkey ATTACH PARTITION public.m2_pkey;
ALTER INDEX public.m_note ATTACH PARTITION public.m2_note_idx;
"#;
    let db = Db::memory().unwrap();
    load(&db, dump).unwrap();
    let s = db.session();
    assert_eq!(all(&s, "SELECT * FROM m ORDER BY id"), "1|2025-02-03|a; 2|2025-02-04|NULL; 3|2026-02-04|b");
    assert_eq!(all(&s, "INSERT INTO m (id, day) VALUES (1, '2025-02-03') ON CONFLICT (id, day) DO UPDATE SET note = 'again' RETURNING *"), "1|2025-02-03|again");
    assert_eq!(all(&s, "INSERT INTO m (day) VALUES ('2027-01-01') RETURNING id, note"), "4|x");
    assert_eq!(s.execute("DROP INDEX m1_note_idx", &[]).unwrap_err().sqlstate(), "2BP01");
    db.check_integrity().unwrap();
}
