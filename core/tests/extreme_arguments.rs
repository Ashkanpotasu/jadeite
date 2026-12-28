//! Funkcje wbudowane, operatory i rzutowania z losowymi argumentami ze skrajów zakresów (audyt 0.11.0): każde wywołanie kończy się
//! wynikiem albo zwykłym błędem. W debug panikę daje też każde przepełnienie liczby.
//!
//! Nazwy funkcji to wszystkie napisy z kodu silnika, które dają się wywołać, więc nowa funkcja trafia tu sama. Rundy (wywołania)
//! i ziarno: `JADEITE_CALLS_ROUNDS`, `JADEITE_CALLS_SEED`.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::{Duration, Instant};

use jadeite::{Db, Session};

/// Najdłuższe wywołanie (z zapasem na wolne maszyny CI): samo liczenie z tych argumentów trwa milisekundy.
const PATIENCE: Duration = Duration::from_secs(15);

#[rustfmt::skip]
const VALUES: &[&str] = &[
    "NULL", "0", "1", "-1", "2", "7", "2147483647", "-2147483647-1", "9223372036854775807", "-9223372036854775807-1", "32767::smallint",
    "(-32768)::smallint", "1e100", "-1e100", "1e-100", "0.0000001", "1.5", "-2.5", "1e308::float8", "-1e308::float8", "'NaN'::float8",
    "'Infinity'::float8", "'-Infinity'::float8", "1e-320::float8", "'1e38'::real", "'NaN'::real", "''", "'a'", "' '", "'żółć'", "'a\\b%_'", "'abc'",
    "'{}'", "'{1,2}'", "'YYYY-MM-DD HH24:MI:SS.US TZ'", "'9999.99S'", "'hex'", "'g'", "'year'", "'epoch'", "'UTC'", "'Europe/Warsaw'", "'NFC'",
    "'(a|b)*'", "'$.a[*]'", "'$'", "'english'", "repeat('ab', 300)", "E'\\x01'", "'\u{1F600}'", "date '0001-01-01'", "date '5000000-01-01'",
    "date '2024-02-29'", "date '4713-01-01 BC'", "timestamp '0001-01-01'", "timestamp '294276-12-31 23:59:59.999999'", "timestamp '2024-02-29 12:00'",
    "timestamptz '294276-12-31 23:59:59Z'", "timestamptz '0001-01-01 00:00Z'", "time '24:00'", "time '00:00'", "interval '0'",
    "interval '178000000 years'", "interval '-178000000 years'", "interval '1 mon -1 day'", "interval '1 microsecond'", "interval '2147483647 days'",
    "make_interval(hours => 2147483647)", "'NaN'::numeric", "'Infinity'::numeric", "'-Infinity'::numeric", "date 'infinity'", "date '-infinity'", "timestamp 'infinity'",
    "timestamp '-infinity'", "timestamptz 'infinity'", "timestamptz '-infinity'", "interval 'infinity'", "interval '-infinity'", "'[2024-01-01,infinity]'::daterange",
    "'(-infinity,infinity)'::tstzrange", "'[-Infinity,NaN]'::numrange", "'today'", "'now'", "'January 8, 1999 04:05 PM PST'", "'\\x'::bytea", "'\\x00ff80'::bytea", "true", "false", "'{}'::int[]", "ARRAY[1,NULL,3]",
    "ARRAY[[1,2],[3,4]]", "'[2147483646:2147483647]={1,2}'::int[]", "'[-2147483648:-2147483647]={1,2}'::int[]", "ARRAY['a',NULL]",
    "ARRAY[0.5,1]::float8[]", "'{}'::text[]", "'{}'::jsonb", "'null'::jsonb", "'[1,[2,{\"a\":null}]]'::jsonb", "'{\"a\":1e400,\"b\":[1]}'::jsonb",
    "'{\"a\":1}'::json", "'$.a'::jsonpath", "'$[*] ? (@ > 1)'::jsonpath", "B''", "B'10110'", "B'1'::bit(1)", "'[1,2,3]'::vector", "'[0,0,0]'::vector",
    "'[3e38,3e38,3e38]'::vector", "'[1,2,3]'::halfvec", "'{1:1}/3'::sparsevec", "'{}/3'::sparsevec", "'a:1A b:2'::tsvector", "''::tsvector",
    "'a & !b'::tsquery", "''::tsquery", "'a <16384> b'::tsquery", "gen_random_uuid()", "'ab  '::char(4)", "(1, 'a')", "ROW()", "'english'::regconfig",
    "'empty'::int4range", "'(,)'::int4range", "'[-2147483648,2147483647)'::int4range", "int8range(9223372036854775806, NULL)", "'[1e100,1e200]'::numrange",
    "'[2024-01-01,5000000-01-01)'::daterange", "'(,2024-02-29 12:00]'::tsrange", "'[2024-01-01,)'::tstzrange", "'{}'::int4multirange", "'{(,1),[3,5),[9,)}'::int4multirange",
    "timetz '24:00-15:59'", "timetz '00:00+15:59'", "inet '255.255.255.255'", "inet '0.0.0.0/0'", "inet '::/0'", "inet 'ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff'", "cidr '10/8'",
    "point '(1,2)'", "point '(NaN,Infinity)'", "point '(1e308,-1e308)'", "lseg '[(0,0),(1,1)]'", "lseg '[(1,1),(1,1)]'", "path '[(0,0),(1e308,1),(2,NaN)]'", "path '((0,0),(1,1),(2,0))'", "box '(1e308,1e308),(-1e308,-1e308)'",
    "box '(1,2),(1,2)'", "polygon '((0,0),(4,0),(0,4))'", "polygon '((1,1))'", "line '{1,-1,0}'", "line '{NaN,1,1e308}'", "circle '<(1,2),3>'", "circle '<(0,0),1e308>'", "circle '<(0,0),0>'", "'{(1,1),(0,0);(2,2),(1,1)}'::box[]",
    "99999999999999999999999999999999999999.99", "0::oid", "4294967295::oid", "'pg_class'::regclass", "'pg_class'::regclass::oid", "'t'::regclass", "'t'::regclass::oid",
    "'int4[]'::regtype", "1043::oid", "'pg_catalog'::regnamespace", "'lower(text)'::regprocedure", "'{1,4294967295}'::oid[]", "(SELECT oid FROM pg_constraint LIMIT 1)",
    "'92233720368547758.07'::money", "'-92233720368547758.08'::money", "'0.01'::money", "'{$1,-2}'::money[]", "'<a xmlns:p=\"u\"><b c=\"1\">x</b><p:b/>&amp;</a>'::xml", "'text'::xml",
    "'<?xml version=\"1.0\" standalone=\"yes\"?><a/>'::xml", "''::xml", "'//b[@c > 0]/text()'", "'count(//*) div 0'", "'//p:b'", "'{{p,u}}'::text[]",
    "(SELECT max(oid) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid)", "'t'",
    "''::hstore", "'a=>1, b=>NULL'::hstore", "'\"a\\\"b\"=>\"c\\\\d\"'::hstore", "ARRAY['a=>1'::hstore, NULL]",
    "''::ltree", "'Top.Science.Astronomy'::ltree", "'foo-bar.baz_1'::ltree", "ARRAY['a.b'::ltree, NULL]",
    "'Top.*{1,2}.sport*@'::lquery", "'foo_bar%*%'::lquery", "'a & !b | c*'::ltxtquery", "ARRAY['a.*'::lquery, NULL]",
];

const OPERATORS: &[&str] = &[
    "+", "-", "*", "/", "%", "^", "||", "&&", "@>", "<@", "->", "->>", "#>", "#>>", "#-", "@@", "@?", "?", "?|", "<->", "<#>", "<=>", "<+>", "<~>", "<%>",
    "<<", ">>", "&", "|", "#", "~", "~*", "=", "<", "IS DISTINCT FROM", "LIKE", "SIMILAR TO", "AT TIME ZONE", "&<", "&>", "-|-", "<<|", "|>>", "&<|", "|&>", "##", "?#", "?-", "?-|", "?||", "~=", "<^", ">^", "@@", "+", "*", "/", "<<=", ">>=",
    "<%", "%>", "<<%", "%>>", "<<->", "<->>", "<<<->", "<->>>",
    "#=", "%%", "%#",
    "@", "?@>", "?<@", "?~", "?@",
];

const TYPES: &[&str] = &[
    "smallint", "int", "bigint", "numeric", "numeric(5,2)", "real", "float8", "text", "varchar(3)", "char(3)", "bytea", "boolean", "uuid", "date", "time(2)",
    "timestamp(0)", "timestamptz(1)", "interval", "interval(0)", "interval year", "int[]", "text[]", "json", "jsonb", "jsonpath", "bit(3)", "varbit(70)",
    "bit(64)", "vector(3)", "halfvec", "sparsevec", "tsvector", "tsquery",
    "int4range", "int8range", "numrange", "daterange", "tsrange", "tstzrange", "int4multirange", "datemultirange", "int4range[]", "timetz(0)", "inet", "cidr", "cidr[]", "oid", "oid[]",
    "regclass", "regtype", "regproc", "regprocedure", "regnamespace", "regrole", "regcollation", "name", "\"char\"", "money", "money[]", "xml", "xml[]",
    "point", "lseg", "path", "box", "polygon", "line", "circle", "box[]", "hstore", "hstore[]", "ltree", "ltree[]", "lquery", "lquery[]", "ltxtquery",
];

struct Rng(u64);

impl Rng {
    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// Napisy z kodu silnika, które wyglądają jak nazwa funkcji.
fn names(dir: &Path, out: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            names(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let source = std::fs::read_to_string(&path).unwrap();
            let is_name = |s: &&str| s.len() > 1 && s.starts_with(|c: char| c.is_ascii_lowercase()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
            out.extend(source.split('"').filter(is_name).map(String::from));
        }
    }
}

/// Kod błędu; najwyżej 3000 wierszy, bo `generate_series` ze skrajnymi liczbami nie ma końca.
fn run(s: &Session, sql: &str) -> Result<(), String> {
    let code = |e: jadeite::Error| e.sqlstate().to_string();
    s.query(sql, &[]).map_err(code)?.take(3000).try_for_each(|r| r.map(drop).map_err(code))
}

enum Target {
    Function(String, usize),
    Operator(&'static str),
    Cast(&'static str),
}

#[test]
fn extreme_arguments_give_results_or_errors() {
    let env = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let rounds = env("JADEITE_CALLS_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 60_000 } else { 400_000 });
    let mut rng = Rng(env("JADEITE_CALLS_SEED").unwrap_or(1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let db = Db::memory().unwrap();
    let s = db.session();
    for e in ["fuzzystrmatch", "uuid-ossp", "tablefunc", "unaccent", "pgcrypto", "citext", "pg_trgm", "hstore", "ltree"] {
        s.execute(&format!("CREATE EXTENSION \"{e}\""), &[]).unwrap();
    }
    let mut list = BTreeSet::new();
    names(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/sql"), &mut list);
    let mut targets: Vec<Target> = OPERATORS.iter().map(|o| Target::Operator(o)).chain(TYPES.iter().map(|t| Target::Cast(t))).collect();
    // `pg_sleep` naprawdę czeka, a blokada doradcza trzymana przez tę samą sesję nic tu nie sprawdza
    for name in list.into_iter().filter(|n| !n.contains("sleep") && !n.contains("advisory")) {
        for n in 0..=6 {
            match run(&s, &format!("SELECT {name}({})", vec!["NULL"; n].join(", "))) {
                Err(code) if ["42883", "42601", "0A000"].contains(&code.as_str()) => {}
                _ => targets.push(Target::Function(name.clone(), n)),
            }
        }
    }
    assert!(targets.len() > 600, "only {} functions found", targets.len());
    let mut good = 0;
    for _ in 0..rounds {
        let mut value = || match rng.below(6) {
            0 => format!("({})::{}", rng.pick(VALUES), rng.pick(TYPES)),
            _ => format!("({})", rng.pick(VALUES)),
        };
        let mut args = Vec::new();
        for _ in 0..6 {
            args.push(value());
        }
        let sql = match &targets[rng.below(targets.len())] {
            Target::Function(name, n) => format!("SELECT {name}({})", args[..*n].join(", ")),
            Target::Operator(op) => format!("SELECT {} {op} {}", args[0], args[1]),
            Target::Cast(ty) => format!("SELECT {}::{ty}", args[0]),
        };
        let start = Instant::now();
        let result = catch_unwind(AssertUnwindSafe(|| run(&s, &sql))).unwrap_or_else(|_| panic!("panic in {sql}"));
        assert!(start.elapsed() < PATIENCE, "{sql} took {:?}", start.elapsed());
        match result {
            Ok(()) => good += 1,
            Err(code) => assert!(code != "XX001" && code != "58030", "{sql} gives {code}"),
        }
    }
    assert!(good * 20 > rounds, "too few calls succeed: {good} of {rounds}");
}
