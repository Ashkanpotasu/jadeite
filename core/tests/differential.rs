//! Testy różnicowe (bez wzorca z zewnątrz): te same losowe dane i zapytania w dwóch postaciach, które muszą dać to samo.
//!
//! - Planer: tabela z indeksami (zwykłe, wielokolumnowe, na wyrażeniach, częściowe, GIN) i ta sama tabela bez indeksów
//!   ani klucza głównego. Każdy sposób dostępu (klucz, zakres, `IN`, indeks, kolejność z drzewa z `LIMIT`, złączenie
//!   przez indeks, podzapytanie zależne) musi zwrócić to samo co pełny skan. Typy z „równymi, choć różnie zapisanymi”
//!   wartościami (`interval`, `numeric`, `-0`, `jsonb` 1 i 1.0), stałe innych typów, NULL-e, NaN.
//! - `WITH CHECK OPTION`: zapis przez łańcuch widoków porównany z modelem reguł PostgreSQL liczonym na tabeli bliźniaczej.
//! - Zmiany danych: losowe `INSERT ... ON CONFLICT`, `MERGE`, `UPDATE ... FROM`, `DELETE ... USING`, zmiany w `WITH`, klucze obce,
//!   savepointy i rollbacki na bazie z indeksami i maleńkim cache (strony wypychane do WAL) oraz na bazie bez indeksów z dużym cache.
//!
//! Liczbę rund i ziarno zmieniają `JADEITE_DIFF_ROUNDS` i `JADEITE_DIFF_SEED` (dłuższe przebiegi przy zmianach planera).

use jadeite::{Db, Error, Options, Transaction, Value};

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545F4914F6CDD1D) % n as u64) as usize
    }

    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len())]
    }
}

fn rounds(debug: u64, release: u64) -> (u64, u64) {
    let env = |name: &str| std::env::var(name).ok().and_then(|s| s.parse().ok());
    let rounds = env("JADEITE_DIFF_ROUNDS").unwrap_or(if cfg!(debug_assertions) { debug } else { release });
    (rounds, env("JADEITE_DIFF_SEED").unwrap_or(0x5EED_D1FF))
}

fn round_rng(seed: u64, round: u64) -> Rng {
    Rng(seed.wrapping_add(round).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
}

struct Col {
    name: &'static str,
    ty: &'static str,
    values: &'static [&'static str],
    /// Stałe do porównań – także innych typów (dostęp przez indeks musi je zamienić jak porównanie na wierszu).
    consts: &'static [&'static str],
}

/// Kolumny, w których równe wartości mają różny zapis: `min`/`max` i klucz grupy zależą wtedy od kolejności wierszy
/// (w PostgreSQL też), więc zapytania pokazują je tylko pośrednio.
fn inexact(c: &Col) -> bool {
    matches!(c.name, "iv" | "n" | "r" | "d" | "j" | "sc" | "ac")
}

const COLS: &[Col] = &[
    Col {
        name: "a",
        ty: "INT",
        values: &["NULL", "0", "1", "-1", "2", "7", "100", "-100", "2147483647", "-2147483648"],
        consts: &["0", "1", "-1", "2", "7", "100", "2147483647", "-2147483648", "1.5", "-0.5", "2147483648", "'7'", "1::bigint", "1.5::real", "0.1::float8", "7.0", "6.99999", "NULL", "2::smallint", "-2147483649"],
    },
    Col {
        name: "b",
        ty: "BIGINT",
        values: &["NULL", "0", "1", "-1", "2147483648", "-2147483649", "9223372036854775807", "-9223372036854775808", "5"],
        consts: &["0", "1", "5", "2147483648", "9223372036854775807", "-9223372036854775808", "4.5", "5.0", "1e19", "-1e19", "'5'", "5::int", "4.9999::float8", "9223372036854775807.5", "NULL"],
    },
    Col {
        name: "r",
        ty: "REAL",
        values: &["NULL", "0", "'-0'", "0.1", "1.5", "-2.5", "'NaN'", "'Infinity'", "'-Infinity'", "3.4e38", "1e-45"],
        consts: &["0", "0.1", "0.1::real", "0.1::float8", "1.5", "-2.5", "'NaN'::real", "'NaN'::float8", "'Infinity'::real", "'-Infinity'::float8", "3.4e38", "1", "'0.1'", "1e-45", "NULL", "'-0'::real"],
    },
    Col {
        name: "d",
        ty: "DOUBLE PRECISION",
        values: &["NULL", "0", "'-0'", "0.1", "0.30000000000000004", "1e308", "'NaN'", "'Infinity'", "'-Infinity'", "5e-324", "1.5"],
        consts: &["0", "0.1", "0.3", "0.1::real", "1.5::real", "'NaN'::float8", "'Infinity'::float8", "1e308", "5e-324", "1", "'1.5'", "NULL", "'-0'::float8", "0.30000000000000004"],
    },
    Col {
        name: "n",
        ty: "NUMERIC(10,2)",
        values: &["NULL", "0", "0.01", "-0.01", "1.5", "99999999.99", "-99999999.99", "2", "2.00", "1.005", "'NaN'"],
        consts: &["0", "0.01", "1.5", "1.50", "2", "1.01", "1.005", "1", "1.5::float8", "'2'", "NULL", "99999999.99", "-0.010", "0.1::real", "'NaN'", "'Infinity'::numeric", "'-Infinity'::float8"],
    },
    Col {
        name: "s",
        ty: "TEXT",
        values: &["NULL", "''", "'a'", "'A'", "'ab'", "'ab '", "'b'", "'żółw'", "'a%'", "'a_b'", "'abc'", "' '"],
        consts: &["''", "'a'", "'ab'", "'ab '", "'b'", "'żółw'", "'a%'", "'abc'", "' '", "'a'::char(3)", "'ab'::varchar", "NULL", "'ż'"],
    },
    Col {
        name: "c",
        ty: "CHAR(3)",
        values: &["NULL", "''", "'a'", "'a '", "'ab'", "'abc'", "' '", "'b'"],
        consts: &["''", "'a'", "'a '", "'ab'", "'abc'", "' '", "'b'", "'a'::text", "'a  '::text", "'ab'::varchar", "NULL", "'a'::char(1)"],
    },
    Col {
        name: "dt",
        ty: "DATE",
        values: &["NULL", "'2024-01-01'", "'2024-02-29'", "'1970-01-01'", "'0001-01-01'", "'9999-12-31'", "'2000-01-01'", "'infinity'", "'-infinity'"],
        consts: &["'2024-01-01'", "'2024-02-29'", "'1970-01-01'", "'2000-01-01'", "'2024-01-01 00:00:01'::timestamp", "'2024-01-01'::timestamp", "'2023-12-31 23:59:59'::timestamptz", "NULL", "'0001-01-01'", "'infinity'", "'-infinity'::timestamp"],
    },
    Col {
        name: "ts",
        ty: "TIMESTAMP",
        values: &["NULL", "'2024-01-01 00:00:00'", "'2024-01-01 00:00:00.000001'", "'1970-01-01'", "'2024-01-01 12:30'", "'0001-01-01 00:00'", "'infinity'", "'-infinity'"],
        consts: &["'2024-01-01'", "'2024-01-01 00:00:00.000001'", "'2024-01-01'::date", "'1970-01-01'::date", "'2024-01-01 12:30'", "'2024-01-01 12:30+00'::timestamptz", "NULL", "'infinity'::date", "'-infinity'"],
    },
    Col {
        name: "iv",
        ty: "INTERVAL",
        values: &["NULL", "'1 day'", "'24 hours'", "'1 mon'", "'30 days'", "'0'", "'-1 day'", "'1 year'", "'1 mon -30 days'", "'720 hours'", "'infinity'", "'-infinity'"],
        consts: &["'1 day'", "'24 hours'", "'1 mon'", "'30 days'", "'0'", "'-1 day'", "'1 year'", "'12 mons'", "'360 days'", "NULL", "'infinity'"],
    },
    Col {
        name: "u",
        ty: "BOOLEAN",
        values: &["NULL", "true", "false"],
        consts: &["true", "false", "NULL", "'t'", "'no'"],
    },
    Col {
        name: "j",
        ty: "JSONB",
        values: &["NULL", "'{\"k\": \"a\"}'", "'{\"k\": \"b\"}'", "'{\"k\": 1}'", "'{\"k\": 1.0}'", "'{\"k\": null}'", "'{}'", "'[1, 2]'", "'\"k\"'", "'{\"k\": \"A\"}'", "'null'"],
        consts: &["'{\"k\": \"a\"}'", "'{\"k\": 1}'", "'{\"k\": 1.00}'", "'{}'", "'[1, 2]'", "'\"k\"'", "'null'", "NULL", "'[]'"],
    },
    Col {
        name: "ar",
        ty: "INT[]",
        values: &["NULL", "'{}'", "'{1}'", "'{1,2}'", "'{2,3}'", "'{1,NULL}'", "'{NULL}'", "'{{1,2},{3,4}}'", "'[0:1]={1,2}'", "'{3,1}'"],
        consts: &["'{}'::int[]", "'{1}'::int[]", "'{1,2}'::int[]", "'{2,3}'::int[]", "'{1,NULL}'::int[]", "'{NULL}'::int[]", "'[0:1]={1,2}'::int[]", "NULL::int[]"],
    },
    Col {
        name: "rg",
        ty: "INT4RANGE",
        values: &["NULL", "'empty'", "'(,)'", "'[1,3)'", "'[1,2]'", "'(0,5)'", "'[3,)'", "'(,1]'", "'[2,2]'"],
        consts: &["'empty'", "'(,)'", "'[1,3)'", "'(0,5)'", "'[3,)'", "int4range(1, 3)", "int4range(NULL, 2)", "NULL::int4range"],
    },
    Col {
        name: "ur",
        ty: "WORDS",
        values: &["NULL", "'empty'", "'(,)'", "'[a,C)'", "'[a,b]'", "'(A,b]'", "'[b,)'", "'(,A]'", "'[b,b]'"],
        consts: &["'empty'", "'(,)'", "'[a,c)'", "'[A,b]'", "'(a,b]'", "'[B,)'", "words('a', 'C')", "words(NULL, 'B')", "NULL::words"],
    },
    Col {
        name: "ip",
        ty: "INET",
        values: &["NULL", "'10.0.0.1'", "'10.0.0.1/8'", "'10.0.0.0/8'", "'10.0.0.0/16'", "'::1'", "'::1/64'", "'0.0.0.0/0'"],
        consts: &["'10.0.0.1'", "'10.0.0.0/8'", "'::1'", "'::/0'", "cidr '10/8'", "inet '10.0.0.1/8'", "NULL::inet"],
    },
    Col {
        name: "ma",
        ty: "MACADDR",
        values: &["NULL", "'08:00:2b:01:02:03'", "'08:00:2b:01:02:04'", "'00:00:00:00:00:00'", "'ff:ff:ff:ff:ff:ff'", "'08:00:2b:00:00:00'"],
        consts: &["'08:00:2b:01:02:03'", "'00:00:00:00:00:00'", "macaddr 'ff-ff-ff-ff-ff-ff'", "trunc(macaddr '08:00:2b:01:02:03')", "NULL::macaddr"],
    },
    Col {
        name: "mo",
        ty: "MONEY",
        values: &["NULL", "0", "'0.01'", "'-0.01'", "'$1,000.00'", "'1000'", "'-5'", "'92233720368547758.07'"],
        consts: &["'0'", "'$1,000.00'", "'-0.01'", "1000::money", "2.5::money", "'-92233720368547758.08'", "NULL::money"],
    },
    Col {
        name: "tz",
        ty: "TIMETZ",
        values: &["NULL", "'10:00+00'", "'10:00+02'", "'08:00+00'", "'24:00+00'", "'00:00-05'", "'12:00+04'"],
        consts: &["'10:00+00'", "'10:00+02'", "'08:00+00'", "time '10:00'", "timetz '00:00+00'", "NULL::timetz"],
    },
    Col {
        name: "sc",
        ty: "TEXT COLLATE ci",
        values: CASED,
        consts: CASED_CONSTS,
    },
    Col {
        name: "sp",
        ty: "VARCHAR(20) COLLATE \"pl-x-icu\"",
        values: CASED,
        consts: CASED_CONSTS,
    },
    Col {
        name: "ac",
        ty: "TEXT[] COLLATE ci",
        values: &["NULL", "'{}'", "'{a}'", "'{A}'", "'{a,B}'", "'{A,b}'", "'{NULL,a}'", "'{b}'"],
        consts: &["'{}'::text[]", "'{a}'::text[]", "'{A}'::text[]", "'{A,B}'::text[]", "'{a}'::text[] COLLATE \"C\"", "NULL::text[]"],
    },
    Col {
        name: "hs",
        ty: "hstore",
        values: &["NULL", "''", "'a=>1'", "'a=>1, b=>NULL'", "'a=>2, c=>x'", "'b=>NULL'"],
        consts: &["''::hstore", "'a=>1'::hstore", "'b=>NULL'::hstore", "'a=>1, b=>NULL'::hstore", "NULL::hstore"],
    },
    Col {
        name: "lt",
        ty: "ltree",
        values: &["NULL", "''", "'a'", "'a.b'", "'a.b.c'", "'a.c'", "'b.x'"],
        consts: &["''::ltree", "'a'::ltree", "'a.b'::ltree", "'a.c'::ltree", "'b'::ltree", "NULL::ltree"],
    },
];

/// Teksty równe dopiero po pominięciu wielkości liter albo akcentów.
const CASED: &[&str] = &["NULL", "''", "'a'", "'A'", "'ab'", "'AB'", "'Ab '", "'b'", "'B'", "'ą'", "'Ą'", "'żółw'", "'ŻÓŁW'", "'zolw'", "'e\u{301}'", "'é'"];
const CASED_CONSTS: &[&str] = &[
    "''", "'a'", "'A'", "'aB'", "'b'", "'Ą'", "'Żółw'", "'É'", "'a'::char(3)", "NULL", "'A' COLLATE \"C\"", "'A' COLLATE ci", "'A' COLLATE ai", "'ab' COLLATE \"pl-x-icu\"",
];

const INDEXES: &[&str] = &[
    "CREATE INDEX ON {T} (a)",
    "CREATE INDEX ON {T} (b)",
    "CREATE INDEX ON {T} (r)",
    "CREATE INDEX ON {T} (d)",
    "CREATE INDEX ON {T} (n)",
    "CREATE INDEX ON {T} (s)",
    "CREATE INDEX ON {T} (c)",
    "CREATE INDEX ON {T} (dt)",
    "CREATE INDEX ON {T} (ts)",
    "CREATE INDEX ON {T} (iv)",
    "CREATE INDEX ON {T} (u)",
    "CREATE INDEX ON {T} (j)",
    "CREATE INDEX ON {T} (a, s)",
    "CREATE INDEX ON {T} (s, a)",
    "CREATE INDEX ON {T} (dt, ts)",
    "CREATE INDEX ON {T} (lower(s))",
    "CREATE INDEX ON {T} ((j->>'k'))",
    "CREATE INDEX ON {T} (JSON_VALUE(j, '$.k'))",
    "CREATE INDEX ON {T} (JSON_VALUE(j, '$.k' RETURNING numeric), id) WHERE JSON_EXISTS(j, '$.k')",
    "CREATE INDEX ON {T} ((a::bigint + 1))",
    "CREATE INDEX ON {T} (b) WHERE a > 0",
    "CREATE INDEX ON {T} (s) WHERE s IS NOT NULL",
    "CREATE INDEX ON {T} (n) WHERE u",
    "CREATE INDEX ON {T} (rg)",
    "CREATE INDEX ON {T} USING gist (rg)",
    "CREATE INDEX ON {T} USING gist (a, rg)",
    "CREATE INDEX ON {T} USING gist (s, rg) WHERE a > 0",
    "CREATE INDEX ON {T} (ur)",
    "CREATE INDEX ON {T} USING gist (ur, a)",
    "CREATE INDEX ON {T} (sc)",
    "CREATE INDEX ON {T} (sp)",
    "CREATE INDEX ON {T} (ac)",
    "CREATE INDEX ON {T} (s COLLATE ci)",
    "CREATE INDEX ON {T} (sc COLLATE \"C\", a)",
    "CREATE INDEX ON {T} (sp COLLATE ai DESC)",
    "CREATE INDEX ON {T} (lower(sp))",
    "CREATE INDEX ON {T} (sp text_pattern_ops)",
    "CREATE INDEX ON {T} (a, s DESC)",
    "CREATE INDEX ON {T} USING hash (s)",
    "CREATE INDEX ON {T} (a) WHERE sc = 'A'",
    "CREATE INDEX ON {T} (a) WHERE a > 1",
    "CREATE INDEX ON {T} (b) WHERE b <= 5 AND b <> 1",
    "CREATE INDEX ON {T} (d) WHERE d < 1.5 OR d > 1e100",
    "CREATE INDEX ON {T} (r) WHERE r >= 0.1",
    "CREATE INDEX ON {T} (n) WHERE n BETWEEN 0 AND 2",
    "CREATE INDEX ON {T} (s) WHERE s IN ('a', 'ab', 'b')",
    "CREATE INDEX ON {T} (c) WHERE c <> 'ab'",
    "CREATE INDEX ON {T} (sc) WHERE sc >= 'a'",
    "CREATE INDEX ON {T} (sp) WHERE sp < 'b'",
    "CREATE INDEX ON {T} (ts) WHERE ts > '2000-01-01'",
    "CREATE INDEX ON {T} (iv) WHERE iv >= '30 days'",
    "CREATE INDEX ON {T} USING gin (j)",
    "CREATE INDEX ON {T} USING gin (ar)",
    "CREATE INDEX ON {T} USING gin (a, s, ar, j jsonb_path_ops, sc, ts)",
    "CREATE INDEX ON {T} USING gin (n, d, r, c, b) WHERE a > 0",
    "CREATE INDEX ON {T} USING gin (sp, iv, tz, ip)",
    "CREATE INDEX ON {T} USING gin (s gin_trgm_ops, a)",
    "CREATE INDEX ON {T} USING gin (sp gin_trgm_ops, sc gin_trgm_ops)",
    "CREATE INDEX ON {T} USING gin (hs gin_hstore_ops)",
    "CREATE INDEX ON {T} (hs)",
    "CREATE INDEX ON {T} USING gist (lt gist_ltree_ops)",
    "CREATE INDEX ON {T} (lt)",
];


fn atom(rng: &mut Rng, q: &str) -> String {
    if rng.below(8) == 0 {
        let e = rng.pick(&["lower(s)", "j->>'k'", "JSON_VALUE(j, '$.k')", "JSON_VALUE(j, '$.k' RETURNING numeric)", "a::bigint + 1", "j->'k'"]);
        let k = match e {
            "lower(s)" => rng.pick(&["'a'", "'ab'", "'żółw'", "'A'", "''"]),
            "JSON_VALUE(j, '$.k' RETURNING numeric)" => rng.pick(&["1", "1.00", "0", "'1'", "NULL"]),
            "j->>'k'" | "JSON_VALUE(j, '$.k')" => rng.pick(&["'a'", "'1'", "'1.0'", "'b'", "NULL"]),
            "a::bigint + 1" => rng.pick(&["1", "2", "8", "0", "101", "2.5"]),
            _ => rng.pick(&["'\"a\"'", "'1'", "'null'"]),
        };
        let e = e.replace("s)", &format!("{q}s)")).replace("j-", &format!("{q}j-")).replace("(j,", &format!("({q}j,")).replace("a::", &format!("{q}a::"));
        return format!("{e} {} {k}", rng.pick(&["=", "<", ">=", "<>"]));
    }
    if rng.below(8) == 0 {
        let c = rng.pick(&["s", "sc", "sp", "c"]);
        let coll = rng.pick(&["ci", "ai", "\"C\"", "\"pl-x-icu\""]);
        let k = |rng: &mut Rng| rng.pick(&["'a'", "'A'", "'AB'", "'b'", "'Ż'", "''", "'zółw'"]);
        return match rng.below(6) {
            0 => format!("{q}{c} COLLATE {coll} IN ({}, {})", k(rng), k(rng)),
            1 => format!("{q}{c} COLLATE {coll} LIKE {}", rng.pick(&["'A%'", "'_b%'", "'%W'", "'a'", "'%ó%'"])),
            2 => format!("{q}{c} COLLATE {coll} = ANY (ARRAY[{}, {}])", k(rng), k(rng)),
            3 => format!("({q}{c} COLLATE {coll}, {q}a) {} ({}, 1)", rng.pick(&["=", "<", ">="]), k(rng)),
            _ => format!("{q}{c} {} {} COLLATE {coll}", rng.pick(&["=", "<", ">=", "<>", "<=", ">"]), k(rng)),
        };
    }
    if rng.below(10) == 0 {
        let ops = [
            "j @> '{\"k\": \"a\"}'", "j ? 'k'", "j @> '{\"k\": 1}'", "j ?| '{k,x}'", "j @> '[1]'", "j <@ '{\"k\": \"a\", \"x\": 1}'",
            "ar @> '{1}'", "ar @> '{1,2}'", "ar @> '{}'", "ar @> '{1,NULL}'",
            "ar <@ '{1,2,3}'", "ar <@ '{}'", "ar && '{2,3}'", "ar && '{}'",
            "ar = '{1,2}'", "ar = '{}'", "ar = '{NULL}'", "'{1,2,3}'::int[] @> ar", "'{1}'::int[] <@ ar",
        ];
        let expr = rng.pick(&ops);
        return if expr.starts_with('\'') {
            expr.replace(" ar", &format!(" {q}ar"))
        } else {
            format!("{q}{expr}")
        };
    }
    if rng.below(12) == 0 {
        // krotka z dwóch kolumn; stałe do każdej z nich
        let (c, d) = (&COLS[rng.below(COLS.len())], &COLS[rng.below(COLS.len())]);
        let row = |rng: &mut Rng| format!("({}, {})", rng.pick(c.consts), rng.pick(d.consts));
        let left = format!("({q}{}, {q}{})", c.name, d.name);
        return match rng.below(4) {
            0 => format!("{left} IN ({}, {}, {})", row(rng), row(rng), row(rng)),
            1 => format!("{left} NOT IN ({}, {})", row(rng), row(rng)),
            2 => format!("{left} IS NOT DISTINCT FROM {}", row(rng)),
            _ if c.name == "hs" || d.name == "hs" => format!("{left} {} {}", rng.pick(&["=", "<>"]), row(rng)),
            _ => format!("{left} {} {}", rng.pick(&["=", "<>", "<", "<=", ">", ">="]), row(rng)),
        };
    }
    let c = &COLS[rng.below(COLS.len())];
    let name = format!("{q}{}", c.name);
    let k = |rng: &mut Rng| rng.pick(c.consts);
    match rng.below(12) {
        0..=5 if c.name == "hs" => format!("{name} {} {}", rng.pick(&["=", "<>"]), k(rng)),
        0..=5 => format!("{name} {} {}", rng.pick(&["=", "<>", "<", "<=", ">", ">="]), k(rng)),
        6 => format!("{name} IN ({}, {}, {})", k(rng), k(rng), k(rng)),
        7 => format!("{name} NOT IN ({}, {})", k(rng), k(rng)),
        8 if c.name == "hs" => format!("{name} {} {}", rng.pick(&["=", "<>"]), k(rng)),
        8 => format!("{name} BETWEEN {}{} AND {}", rng.pick(&["", "SYMMETRIC "]), k(rng), k(rng)),
        9 => format!("{name} IS {}NULL", rng.pick(&["", "NOT "])),
        10 => format!("{name} IS {}DISTINCT FROM {}", rng.pick(&["", "NOT "]), k(rng)),
        _ if c.name == "hs" && rng.below(3) == 0 => format!("{name} {} {}", rng.pick(&["@>", "<@"]), k(rng)),
        _ if c.name == "hs" && rng.below(2) == 0 => format!("{name} ? {}", rng.pick(&["'a'", "'b'", "'c'", "'z'", "NULL"])),
        _ if c.name == "hs" => format!("{name} {} {}", rng.pick(&["?|", "?&"]), rng.pick(&["ARRAY['a','b']", "ARRAY['b','c']", "ARRAY[]::text[]", "ARRAY['a',NULL]"])),
        _ if c.name == "lt" && rng.below(3) == 0 => format!("{name} {} {}", rng.pick(&["@>", "<@"]), k(rng)),
        _ if c.name == "lt" && rng.below(2) == 0 => format!("{name} ~ {}", rng.pick(&["'a.*'::lquery", "'*.b'::lquery", "'a.!b'::lquery", "'a.b|c'::lquery", "NULL::lquery"])),
        _ if c.name == "lt" => format!("{name} @ {}", rng.pick(&["'a & b'::ltxtquery", "'a | b'::ltxtquery", "'!c'::ltxtquery", "NULL::ltxtquery"])),
        _ if matches!(c.name, "s" | "sc" | "sp") && rng.below(4) == 0 => format!("({name} LIKE 'a%' AND {name} {} {})", rng.pick(&["<", ">", ">="]), k(rng)),
        _ if matches!(c.name, "s" | "sc" | "sp") => format!("{name} LIKE {}", rng.pick(&["'a%'", "'ab%'", "'a\\_%'", "'%'", "'ż%'", "'a'", "'_'", "'A_%'", "'a|%%' ESCAPE '|'", "'ó' || '%'", "NULL::text"])),
        _ => format!("{name} = {}", k(rng)),
    }
}

/// Warunek z kolumnami z przedrostkiem `q` (`""`, `"x."`, `"y."`).
fn pred(rng: &mut Rng, depth: u32, q: &str) -> String {
    if depth == 0 || rng.below(3) == 0 {
        return atom(rng, q);
    }
    match rng.below(4) {
        0 => format!("({} AND {})", pred(rng, depth - 1, q), pred(rng, depth - 1, q)),
        1 => format!("({} OR {})", pred(rng, depth - 1, q), pred(rng, depth - 1, q)),
        2 => format!("NOT ({})", pred(rng, depth - 1, q)),
        _ => format!("({} AND {} AND {})", atom(rng, q), atom(rng, q), pred(rng, depth - 1, q)),
    }
}

/// Warunek na tabeli ze złożonym kluczem głównym `(x, y)`.
fn pk_pred(rng: &mut Rng) -> String {
    let atom = |rng: &mut Rng| match rng.below(3) {
        0 => format!("x {} {}", rng.pick(&["=", "<", ">=", "<>"]), rng.pick(&["-3", "0", "2", "7", "2.5", "NULL"])),
        1 => format!("y {} {}", rng.pick(&["=", "<", ">=", ">"]), rng.pick(&["''", "'a'", "'ab'", "'b'", "'c'", "'ż'", "'ba'"])),
        _ => format!("z {} {}", rng.pick(&["=", "<", "IS NOT DISTINCT FROM"]), rng.pick(&["0", "1", "NULL"])),
    };
    let row = |rng: &mut Rng| format!("({}, {})", rng.pick(&["-3", "0", "2", "7", "NULL"]), rng.pick(&["''", "'a'", "'ab'", "'b'", "NULL"]));
    match rng.below(7) {
        0 => atom(rng),
        1 => format!("{} AND {}", atom(rng), atom(rng)),
        2 => format!("(x, y) {}IN ({}, {}, {})", rng.pick(&["", "NOT "]), row(rng), row(rng), row(rng)),
        3 => format!("(x, y) {} {} AND {}", rng.pick(&["=", "<", "<=", ">", ">=", "<>"]), row(rng), atom(rng)),
        4 => format!("(x, y) {}IN (SELECT x, y FROM {{P}} WHERE {})", rng.pick(&["", "NOT "]), atom(rng)),
        // dokładnie jeden wiersz (z NULL-ami, gdy nic nie pasuje)
        5 => format!("(x, y) {} (SELECT max(x), min(y) FROM {{P}} WHERE {})", rng.pick(&["=", "<", ">=", "<>"]), atom(rng)),
        _ => format!("({} OR {}) AND {}", atom(rng), atom(rng), atom(rng)),
    }
}

fn run(db: &Db, sql: &str) -> Result<Vec<String>, String> {
    let rows = db.query(sql, &[]).map_err(code)?;
    rows.map(|r| r.map(|r| r.values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|")).map_err(code)).collect()
}

/// `EXPLAIN ANALYZE` musi wykonać to samo co zapytanie (tyle samo wierszy albo ten sam błąd), a sam `EXPLAIN` pokazać to samo drzewo.
fn explained(db: &Db, sql: &str, want: &Result<Vec<String>, String>) -> Result<(), String> {
    let real = run(db, &format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) {sql}"));
    match (&real, want) {
        (Err(a), Err(b)) if a == b => return Ok(()),
        (Ok(plan), Ok(rows)) if plan[0].ends_with(&format!(" (actual rows={}.00 loops=1)", rows.len())) => {}
        _ => return Err(format!("EXPLAIN ANALYZE: {real:?}\n  result: {want:?}")),
    }
    let tree: Vec<String> = real.iter().flatten().filter(|l| !l.trim_start().starts_with("Rows Removed")).map(|l| l.split(" (actual").next().unwrap().replace(" (never executed)", "")).collect();
    let plain = run(db, &format!("EXPLAIN (COSTS OFF) {sql}"));
    if plain.as_ref() == Ok(&tree) { Ok(()) } else { Err(format!("EXPLAIN: {plain:?}\n  ANALYZE: {tree:?}")) }
}

/// Kursor (z ukrytymi kluczami wierszy) daje te same wiersze co zapytanie: od początku porcjami i od końca.
fn through_cursor(db: &Db, sql: &str, want: &Result<Vec<String>, String>) -> Result<(), String> {
    let s = db.session();
    let mut tx = s.begin().map_err(code)?;
    let declared = tx.execute(&format!("DECLARE c SCROLL CURSOR FOR {sql}"), &[]).map_err(code);
    let mut fetch = |how: &str| -> Result<Vec<String>, String> {
        let rows = tx.query(&format!("FETCH {how} FROM c"), &[]).map_err(code)?;
        rows.map(|r| r.map(|r| r.values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|")).map_err(code)).collect()
    };
    let got = declared.and_then(|_| {
        let mut rows = fetch("3")?;
        rows.extend(fetch("ALL")?);
        let mut back = fetch("BACKWARD ALL")?;
        back.reverse();
        if back == rows { Ok(rows) } else { Err(format!("backward: {back:?}")) }
    });
    if got == *want { Ok(()) } else { Err(format!("CURSOR: {got:?}\n  result: {want:?}")) }
}

fn code(e: Error) -> String {
    match e {
        Error::Sql(e) => format!("{} {}", e.code, e.message),
        e => e.to_string(),
    }
}

fn row_values(rng: &mut Rng, id: usize) -> String {
    let mut vals = vec![(id as i64 - 50).to_string()];
    vals.extend(COLS.iter().map(|c| rng.pick(c.values).to_string()));
    vals.join(", ")
}

/// Zapytanie w postaci ogólnej: `{T}` – tabela z wierszami, `{V}` – widok na niej, `{P}` – tabela ze złożonym kluczem.
fn random_query(rng: &mut Rng) -> String {
    let p = pred(rng, 2, "");
    let px = pred(rng, 2, "x.");
    let py = pred(rng, 1, "y.");
    let p2 = pred(rng, 1, "");
    let c = &COLS[rng.below(COLS.len())];
    let c2 = if rng.below(2) == 0 { c } else { &COLS[rng.below(COLS.len())] };
    let (a, b) = (c.name, c2.name);
    let limit = 1 + rng.below(20);
    match rng.below(44) {
        0 => format!("SELECT id FROM {{T}} WHERE {p} ORDER BY id"),
        1 => format!("SELECT id FROM {{T}} WHERE {a} = {} AND {p} ORDER BY id", rng.pick(c.consts)),
        2 => format!("SELECT id FROM {{T}} WHERE {p} ORDER BY {a}, id LIMIT {limit}"),
        3 => format!("SELECT id FROM {{T}} WHERE {p} ORDER BY {a} DESC, id DESC LIMIT {limit}"),
        4 if inexact(c) => format!("SELECT count(*), count(DISTINCT {a}), min({a}) = max({a}) FROM {{T}} WHERE {p}"),
        4 => format!("SELECT count(*), min({a}), max({a}) FROM {{T}} WHERE {p}"),
        5 => format!("SELECT min(id), count(*) FROM {{T}} WHERE {p} GROUP BY {a} ORDER BY 1"),
        6 => format!("SELECT x.id, y.id FROM {{T}} x JOIN {{T}} y ON x.{a} = y.{b} WHERE {px} ORDER BY 1, 2 LIMIT 200"),
        7 => {
            let w = rng.pick(&["y.id IS NULL", "y.a > 0 OR y.a IS NULL", "x.a > 0", "y.s >= 'b'", "true", "NOT (y.u)", "coalesce(y.b, 0) = 0"]);
            format!("SELECT x.id, y.id FROM {{T}} x LEFT JOIN {{T}} y ON x.{a} = y.{b} AND {py} WHERE {w} ORDER BY 1, 2 LIMIT 300")
        }
        8 => format!("SELECT x.id FROM {{T}} x WHERE EXISTS (SELECT 1 FROM {{T}} y WHERE y.{b} = x.{a} AND {py}) AND {px} ORDER BY 1"),
        9 => format!("SELECT id FROM {{T}} WHERE {a} IN (SELECT {b} FROM {{T}} WHERE {p2}) AND {p} ORDER BY id"),
        10 => format!("SELECT x.id, (SELECT count(*) FROM {{T}} y WHERE y.{b} = x.{a} AND {py}) FROM {{T}} x WHERE {px} ORDER BY 1"),
        11 => format!("SELECT id FROM {{V}} WHERE {p} ORDER BY id"),
        12 => format!("SELECT x, y, z FROM {{P}} WHERE {} ORDER BY x, y", pk_pred(rng)),
        13 => format!("SELECT x, y FROM {{P}} WHERE {} ORDER BY x DESC, y DESC LIMIT {limit}", pk_pred(rng)),
        14 if !inexact(c) => format!("SELECT {a} FROM {{T}} WHERE {p} UNION SELECT {a} FROM {{T}} WHERE {p2} ORDER BY 1"),
        15 => format!("SELECT id, row_number() OVER (PARTITION BY {a} ORDER BY id) FROM {{T}} WHERE {p} ORDER BY id"),
        // kolejność z pierwszej tabeli JOIN-a (wynik pokazuje tylko ją, bo kolejność par jednego wiersza jest dowolna)
        18 | 19 => {
            let dir = rng.pick(&["", " DESC"]);
            let join = match rng.below(5) {
                0 => format!("{{T}} x JOIN {{T}} y ON x.{a} = y.{b}"),
                1 => format!("{{T}} y JOIN {{T}} x ON x.{a} = y.{b} AND {py}"),
                2 => format!("{{T}} x LEFT JOIN {{T}} y ON x.{a} = y.{b} AND {py}"),
                3 => "{T} y JOIN {T} x ON x.id = y.id JOIN {P} p ON p.x = x.a".to_string(),
                _ => "{P} p RIGHT JOIN {T} x ON p.x = x.a LEFT JOIN {T} y ON y.id = x.id".to_string(),
            };
            let k = COLS[rng.below(COLS.len())].name;
            let order = rng.pick(&["x.id{D}", "x.{K}{D}, x.id{D}", "x.{K}{D}, x.id", "x.{K} NULLS FIRST, x.id", "lower(x.s){D}, x.id{D}", "x.s COLLATE ci{D}, x.id{D}", "x.sp COLLATE \"C\"{D}, x.id{D}"]);
            let tail = if rng.below(4) == 0 { String::new() } else { format!(" LIMIT {limit} OFFSET {}", rng.below(5)) };
            format!("SELECT x.id FROM {join} WHERE {px} ORDER BY {}{tail}", order.replace("{K}", k).replace("{D}", dir))
        }
        20 => format!("SELECT DISTINCT x.id FROM {{T}} y JOIN {{T}} x ON x.{a} = y.{b} WHERE {px} ORDER BY x.id LIMIT {limit}"),
        // kolumny wyniku z różnych miejsc JOIN-a: zapytanie czyta z tabel tylko te, których potrzebuje
        21 => {
            let (d, e) = (COLS[rng.below(COLS.len())].name, COLS[rng.below(COLS.len())].name);
            let join = rng.pick(&["JOIN", "LEFT JOIN", "FULL JOIN", "RIGHT JOIN"]);
            format!("SELECT x.id, y.id, x.{d}, y.{e}, p.y FROM {{T}} x {join} {{T}} y ON x.{a} = y.{b} AND {py} JOIN {{P}} p ON p.x = x.id % 7 ORDER BY 1, 2, 5 LIMIT 300")
        }
        22 => format!("SELECT x.id, l.n, l.m FROM {{T}} x JOIN LATERAL (SELECT count(*) n, min(y.id) m FROM {{T}} y WHERE y.{b} = x.{a}) l ON l.n >= 0 WHERE {px} ORDER BY 1"),
        23 => format!("SELECT x.id, y.id, sum(y.id) OVER (PARTITION BY y.{b} ORDER BY x.id, y.id) FROM {{T}} x JOIN {{T}} y ON x.{a} = y.{a} ORDER BY 1, 2 LIMIT 300"),
        24 => format!("SELECT y.id, count(*), count(x.{b}), min(x.id) FROM {{T}} y JOIN {{T}} x ON x.{a} = y.{a} WHERE {px} GROUP BY y.id HAVING count(y.{b}) >= 0 ORDER BY 1"),
        25 => "SELECT x.id, (SELECT count(*) FROM {P} p WHERE p.x = x.a OR p.z = y.b) FROM {T} x JOIN {T} y ON y.id = x.id + 3 ORDER BY 1".to_string(),
        // funkcje zwracające wiersze w liście SELECT: kolejność z indeksu, warunki wchodzące do podzapytania, grupowanie i okna
        26 => {
            let order = rng.pick(&["id", "id DESC", "{K}, id", "{K} DESC, id", "g, id", "id, g DESC"]).replace("{K}", a);
            format!("SELECT id, generate_series(1, id % 4) AS g FROM {{T}} WHERE {p} ORDER BY {order} LIMIT {limit}")
        }
        27 => {
            let cols: Vec<&str> = COLS.iter().map(|c| c.name).collect();
            format!("SELECT * FROM (SELECT id, {}, generate_series(1, id % 3) AS g, id % 5 AS m FROM {{T}}) x WHERE {px} AND g > m - 3 ORDER BY x.id, g", cols.join(", "))
        }
        28 => format!("SELECT generate_series(0, id % 4) AS g, count(*), min(id), count({a}) FROM {{T}} WHERE {p} GROUP BY g ORDER BY 1"),
        29 => format!("SELECT x.id, row_number() OVER (ORDER BY x.id), generate_series(1, (y.id % 3)) FROM {{T}} x JOIN {{T}} y ON x.{a} = y.{b} AND y.id = x.id WHERE {px} ORDER BY 1, 3"),
        16 => format!("WITH w AS (SELECT * FROM {{T}} WHERE {p}) SELECT id FROM w WHERE {p2} ORDER BY id"),
        30 => format!("SELECT DISTINCT ON ({a}) id, {a} FROM {{T}} WHERE {p} ORDER BY {a}{}, id LIMIT {limit}", rng.pick(&["", " DESC", " NULLS FIRST"])),
        32 => format!("SELECT DISTINCT ON ({a}) id, generate_series(1, id % 3) AS g FROM {{T}} WHERE {p} ORDER BY {a}, id LIMIT {limit}"),
        31 => format!("SELECT DISTINCT ON (y.id) y.id, x.id, x.{b} FROM {{T}} y JOIN {{T}} x ON x.{a} = y.{a} WHERE {px} ORDER BY y.id DESC, x.id"),
        // raporty (0.11.0): kilka zestawów kluczy, ostatni wiersz z równymi mu, wartości posortowane w grupie
        33 => format!("SELECT count({a}), min(id), count(*), grouping({a}, {b}) AS g FROM {{T}} WHERE {p} GROUP BY {} ORDER BY 4, 2, 3, 1", {
            rng.pick(&["ROLLUP ({A}, {B})", "CUBE ({A}, {B})", "GROUPING SETS ({A}, {B}, ())", "{B}, ROLLUP ({A})"]).replace("{A}", a).replace("{B}", b)
        }),
        34 if !inexact(c) => format!("SELECT {a} FROM {{T}} WHERE {p} ORDER BY {a}{} FETCH FIRST {limit} ROWS WITH TIES", rng.pick(&["", " DESC", " NULLS FIRST"])),
        35 => format!("SELECT x.id FROM {{T}} x JOIN {{T}} y ON x.{a} = y.{b} WHERE {px} ORDER BY x.id DESC OFFSET {} FETCH FIRST {limit} ROWS WITH TIES", rng.below(5)),
        // wiersz jako wartość (0.11.0): pola z całego wiersza, łączenie, grupowanie i sortowanie po wierszu
        37 => format!("SELECT x.id, (x).{a}, (y).id, y IS NULL FROM {{T}} x LEFT JOIN {{T}} y ON (x).{a} = (y).{b} AND {py} WHERE {px} ORDER BY 1, 3 LIMIT 300"),
        38 => format!("SELECT x, count(y), (min(y)).id FROM (SELECT id % 5 AS k, a % 3 AS a FROM {{T}} WHERE {p}) x JOIN (SELECT id % 5 AS k, a % 3 AS a, id FROM {{T}} WHERE {p2}) y ON x = ROW(y.k, y.a) GROUP BY x ORDER BY x"),
        39 => format!("SELECT r, (r).f1 FROM (SELECT ROW({a}, id) AS r FROM {{T}} WHERE {p}) q ORDER BY r{} LIMIT {limit}", rng.pick(&["", " DESC"])),
        40 => format!("SELECT id, g FROM {{T}} x, ROWS FROM (generate_series(1, x.id % 3), generate_series(x.id, x.id + 1)) AS g(a, b) WHERE {px} ORDER BY id, g LIMIT {limit}"),
        // SQL/JSON (0.11.0): indeksy na wyrażeniach, rozwijanie dokumentu wiersz po wierszu, dokument jako wiersz
        41 => format!("SELECT id, JSON_VALUE(j, '$.k' RETURNING numeric) AS v FROM {{T}} WHERE JSON_EXISTS(j, '$.k') AND {p} ORDER BY v{}, id LIMIT {limit}", rng.pick(&["", " DESC"])),
        42 => format!("SELECT x.id, t.* FROM {{T}} x LEFT JOIN JSON_TABLE(x.j, '$[*]' COLUMNS (n FOR ORDINALITY, k text, v int PATH '$')) t ON t.k = x.s OR {px} ORDER BY x.id, t.n LIMIT 300"),
        43 => format!("SELECT x.id, r.k, y.id FROM {{T}} x, jsonb_to_recordset(JSON_ARRAY(x.j RETURNING jsonb)) AS r(k text), {{T}} y WHERE jsonb_typeof(x.j) = 'object' AND y.s = r.k AND {px} ORDER BY 1, 3 LIMIT 300"),
        36 => format!("SELECT percentile_disc(0.3) WITHIN GROUP (ORDER BY id DESC), rank(20) WITHIN GROUP (ORDER BY id), mode() WITHIN GROUP (ORDER BY id) FROM {{T}} WHERE {p}"),
        _ => format!("SELECT id FROM {{T}} WHERE {p} ORDER BY id"),
    }
}

/// Partycje tabeli `t` z losowymi granicami na kolumnach `keys` (każda z listą wartości), na końcu domyślna. Nachodzące granice odpadają.
fn random_partitions(db: &Db, rng: &mut Rng, t: &str, strategy: &str, keys: &[&[&str]]) {
    if strategy == "HASH" {
        for i in 0..3 {
            db.execute(&format!("CREATE TABLE {t}_{i} PARTITION OF {t} FOR VALUES WITH (MODULUS 3, REMAINDER {i})"), &[]).unwrap();
        }
        return;
    }
    for i in 0..5 {
        let limits = |rng: &mut Rng, end: &str| keys.iter().map(|k| if rng.below(6) == 0 { end.to_string() } else { rng.pick(k).to_string() }).collect::<Vec<_>>().join(", ");
        let bounds = match strategy {
            "LIST" => format!("IN ({})", (0..1 + rng.below(3)).map(|_| rng.pick(keys[0])).collect::<Vec<_>>().join(", ")),
            _ => format!("FROM ({}) TO ({})", limits(rng, "MINVALUE"), limits(rng, "MAXVALUE")),
        };
        if let Err(e) = db.execute(&format!("CREATE TABLE {t}_{i} PARTITION OF {t} FOR VALUES {bounds}"), &[]) {
            assert!(["22", "42"].iter().any(|c| e.sqlstate().starts_with(c)), "{bounds}: {} {e}", e.sqlstate());
        }
    }
    db.execute(&format!("CREATE TABLE {t}_rest PARTITION OF {t} DEFAULT"), &[]).unwrap();
}

#[test]
fn random_queries_match_tables_without_indexes() {
    let (rounds, seed) = rounds(2, 6);
    let mut failures: Vec<String> = Vec::new();
    for round in 0..rounds {
        let mut rng = round_rng(seed, round);
        let db = Db::memory().unwrap();
        for (name, level) in [("ci", 2), ("ai", 1)] {
            let sql = format!("CREATE COLLATION {name} (provider = icu, locale = 'und-u-ks-level{level}', deterministic = false)");
            db.execute(&sql, &[]).unwrap();
        }
        db.execute("CREATE EXTENSION pg_trgm", &[]).unwrap();
        db.execute("CREATE EXTENSION hstore", &[]).unwrap();
        db.execute("CREATE EXTENSION ltree", &[]).unwrap();
        db.execute("CREATE TYPE words AS RANGE (subtype = text, collation = ci)", &[]).unwrap();
        let cols: Vec<String> = COLS.iter().map(|c| format!("{} {}", c.name, c.ty)).collect();
        // co druga runda: tabela z indeksami jest też podzielona na partycje
        let split = rng.below(2) == 0;
        if split {
            let strategy = rng.pick(&["LIST", "RANGE", "RANGE", "HASH"]);
            let count = if strategy == "LIST" { 1 } else { 1 + rng.below(2) };
            let keys: Vec<&Col> = (0..count).map(|_| &COLS[rng.below(COLS.len())]).collect();
            let names: Vec<&str> = keys.iter().map(|c| c.name).collect();
            db.execute(&format!("CREATE TABLE ti (id INT NOT NULL, {}) PARTITION BY {strategy} ({})", cols.join(", "), names.join(", ")), &[]).unwrap();
            db.execute("CREATE INDEX ON ti (id)", &[]).unwrap();
            random_partitions(&db, &mut rng, "ti", strategy, &keys.iter().map(|c| c.values).collect::<Vec<_>>());
        } else {
            db.execute(&format!("CREATE TABLE ti (id INT PRIMARY KEY, {})", cols.join(", ")), &[]).unwrap();
        }
        // a co trzecia z pozostałych ma dzieci: jedno z własnymi kolumnami, drugie z kolumnami w odwrotnej kolejności
        let heirs: &[&str] = if !split && rng.below(3) == 0 {
            let back: Vec<String> = cols.iter().rev().cloned().collect();
            for sql in [
                "CREATE TABLE ti_1 (own INT DEFAULT 1, PRIMARY KEY (id)) INHERITS (ti)".to_string(),
                format!("CREATE TABLE ti_2 ({}, own TEXT, id INT PRIMARY KEY)", back.join(", ")),
                "ALTER TABLE ti_2 INHERIT ti".to_string(),
            ] {
                db.execute(&sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
            }
            &["ti", "ti_1", "ti_2"]
        } else {
            &["ti"]
        };
        // Przy ponad 64 kolumnach zapytanie czyta zawsze wszystkie, więc porównanie sprawdza też pomijanie niepotrzebnych.
        let filler: String = (0..65).map(|i| format!(", f{i} INT")).collect();
        db.execute(&format!("CREATE TABLE tn (id INT, {}{filler})", cols.join(", ")), &[]).unwrap();
        for ix in INDEXES {
            if rng.below(4) != 0 {
                for t in heirs {
                    db.execute(&ix.replace("{T}", t), &[]).unwrap();
                }
            }
        }
        // losowe kierunki i kolejność części; `id` (klucz główny) może stać w każdym miejscu
        for _ in 0..6 {
            let mut parts: Vec<&str> = (0..1 + rng.below(2)).map(|_| COLS[rng.below(COLS.len())].name).collect();
            parts.dedup();
            let id = rng.below(parts.len() + 2);
            if id <= parts.len() {
                parts.insert(id, "id");
            }
            let key: Vec<String> = parts.iter().map(|c| format!("{c}{}{}{}", if matches!(*c, "s" | "sc" | "sp" | "c") { rng.pick(&["", " COLLATE ci", " COLLATE \"C\"", " COLLATE \"pl-x-icu\""]) } else { "" }, rng.pick(&["", " DESC"]), rng.pick(&["", "", " NULLS FIRST", " NULLS LAST"]))).collect();
            let unique = if !split && parts.contains(&"id") { rng.pick(&["", "UNIQUE "]) } else { "" };
            let include = rng.pick(&["", "", " INCLUDE (s, n)"]);
            for t in heirs {
                let sql = format!("CREATE {unique}INDEX ON {t} ({}){}", key.join(", "), include);
                db.execute(&sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
            }
        }
        let n = 20 + rng.below(150);
        for id in 0..n {
            let v = row_values(&mut rng, id * 3);
            let names = COLS.iter().map(|c| c.name).collect::<Vec<_>>().join(", ");
            for t in [heirs[rng.below(heirs.len())], "tn"] {
                db.execute(&format!("INSERT INTO {t} (id, {names}) VALUES ({v})"), &[]).unwrap();
            }
        }
        for (t, v) in [("ti", "vi"), ("tn", "vn")] {
            db.execute(&format!("CREATE VIEW {v} AS SELECT * FROM {t} WHERE a IS NOT NULL OR s > 'a'"), &[]).unwrap();
        }
        let coll = rng.pick(&["", " COLLATE ci", " COLLATE \"pl-x-icu\""]);
        let (by, keys): (&str, &[&[&str]]) = match rng.below(5) {
            0 => ("LIST (x)", &[&["1", "2", "0", "7"]]),
            1 => ("RANGE (x, y)", &[&["-1", "2", "5"], &["'a'", "'b'", "'żółw'"]]),
            2 => ("RANGE (y)", &[&["''", "'ab'", "'B'"]]),
            3 => ("HASH (x, y)", &[]),
            _ => ("", &[]),
        };
        let clause = if by.is_empty() { String::new() } else { format!(" PARTITION BY {by}") };
        db.execute(&format!("CREATE TABLE pi (x INT, y TEXT{coll}, z INT, PRIMARY KEY (x, y)){clause}"), &[]).unwrap();
        if !by.is_empty() {
            random_partitions(&db, &mut rng, "pi", by.split(' ').next().unwrap(), keys);
        }
        db.execute(&format!("CREATE TABLE pn (x INT, y TEXT{coll}, z INT)"), &[]).unwrap();
        if rng.below(2) == 0 {
            let key = rng.pick(&["z", "y DESC", "z, y DESC", "x DESC, z", "y, x", "y DESC, z, x DESC"]);
            db.execute(&format!("CREATE INDEX ON pi ({key})"), &[]).unwrap();
        }
        for x in -3..8 {
            for y in ["", "a", "ab", "b", "ba", "c", "żółw"] {
                if rng.below(3) != 0 {
                    let z = rng.pick(&["NULL", "0", "1", "2", "-5"]);
                    for t in ["pi", "pn"] {
                        db.execute(&format!("INSERT INTO {t} VALUES ({x}, '{y}', {z})"), &[]).unwrap();
                    }
                }
            }
        }
        let mut next = n * 3;
        for step in 0..400 {
            if step % 10 == 9 {
                // zmiana danych w obu tabelach (indeksy muszą nadążać)
                let p = pred(&mut rng, 1, "");
                let sql = match rng.below(3) {
                    0 => {
                        let c = &COLS[rng.below(COLS.len())];
                        format!("UPDATE {{T}} SET {} = {} WHERE {p}", c.name, rng.pick(c.values))
                    }
                    1 => format!("DELETE FROM {{T}} WHERE {p}"),
                    _ => {
                        next += 1;
                        format!("INSERT INTO {{T}} VALUES ({})", row_values(&mut rng, next))
                    }
                };
                let a = db.execute(&sql.replace("{T}", "ti"), &[]).map_err(code);
                let b = db.execute(&sql.replace("{T}", "tn"), &[]).map_err(code);
                if a != b {
                    failures.push(format!("round {round} step {step}: {sql}\n  indexed: {a:?}\n  plain:   {b:?}"));
                }
                continue;
            }
            let sql = random_query(&mut rng);
            let on = |t: &str| sql.replace("{T}", t).replace("{V}", &t.replace('t', "v")).replace("{P}", &t.replace('t', "p"));
            let indexed = run(&db, &on("ti"));
            let again = run(&db, &on("ti")); // drugi raz z pamięci planów
            let plain = run(&db, &on("tn"));
            if let Err(e) = explained(&db, &on("ti"), &indexed).and_then(|()| through_cursor(&db, &on("ti"), &indexed)) {
                failures.push(format!("round {round} step {step}: {sql}\n  {e}"));
            }
            if indexed != plain || indexed != again {
                let plan = run(&db, &format!("EXPLAIN {}", on("ti"))).map(|p| p.join(" / ")).unwrap_or_default();
                failures.push(format!(
                    "round {round} step {step}: {sql}\n  indexed: {indexed:?}\n  again:   {again:?}\n  plain:   {plain:?}\n  plan: {plan}"
                ));
            }
        }
        let names = COLS.iter().map(|c| c.name).collect::<Vec<_>>().join(", ");
        let all = |t: &str| run(&db, &format!("SELECT id, {names} FROM {t} ORDER BY id")).unwrap();
        if all("ti") != all("tn") {
            failures.push(format!("round {round}: table contents differ"));
        }
        db.check_integrity().unwrap();
    }
    assert!(failures.is_empty(), "{} differences, first:\n{}", failures.len(), failures[..failures.len().min(5)].join("\n"));
}

/// Zapis przez łańcuch 1–3 widoków z losowymi `CHECK OPTION` porównany z modelem reguł PostgreSQL: warunek widoku jest
/// sprawdzany, gdy widok ma opcję albo leży pod widokiem z `CASCADED` (do widoku, do którego piszemy); liczy się wynik
/// TRUE (NULL to naruszenie); błąd zgłasza najgłębszy naruszony widok, a instrukcja nie zmienia niczego.
#[test]
fn random_check_options_match_model() {
    let (rounds, seed) = rounds(10, 40);
    let conds = [
        "a > 3", "a < 8", "b <> 2", "b IS NOT NULL", "s LIKE 'x%'", "a + b > 6", "coalesce(b, 0) < 5", "a IS NULL OR a > 1",
        "s >= 'm'", "NOT (a = 5)", "b BETWEEN 1 AND 6",
    ];
    for round in 0..rounds {
        let mut rng = round_rng(seed, round);
        let real = Db::memory().unwrap();
        let twin = Db::memory().unwrap();
        for db in [&real, &twin] {
            db.execute("CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, s TEXT)", &[]).unwrap();
        }
        if rng.below(2) == 0 {
            real.execute("CREATE INDEX ON t (a)", &[]).unwrap();
        }
        // (nazwa, warunek, opcja: 0 brak, 1 LOCAL, 2 CASCADED); v1 na tabeli, każdy następny na poprzednim
        let mut views: Vec<(String, &str, usize)> = Vec::new();
        for i in 0..1 + rng.below(3) {
            let (cond, opt) = (rng.pick(&conds), rng.below(3));
            let from = if i == 0 { "t".to_string() } else { format!("v{i}") };
            let option = ["", " WITH LOCAL CHECK OPTION", " WITH CASCADED CHECK OPTION"][opt];
            real.execute(&format!("CREATE VIEW v{} AS SELECT * FROM {from} WHERE {cond}{option}", i + 1), &[]).unwrap();
            views.push((format!("v{}", i + 1), cond, opt));
        }
        let vals = |rng: &mut Rng| {
            let a = rng.pick(&["NULL", "0", "2", "4", "5", "7", "9"]);
            let b = rng.pick(&["NULL", "0", "1", "2", "5", "7"]);
            let s = rng.pick(&["NULL", "'x1'", "'a'", "'mm'", "'xz'", "'z'"]);
            format!("{a}, {b}, {s}")
        };
        let mut next = 0;
        for _ in 0..30 {
            next += 1;
            let row = vals(&mut rng);
            for db in [&real, &twin] {
                db.execute(&format!("INSERT INTO t VALUES ({next}, {row})"), &[]).unwrap();
            }
        }
        for step in 0..200 {
            let n = 1 + rng.below(views.len()); // zapis do v{n}
            let checked: Vec<usize> = (0..n).filter(|&i| views[i].2 != 0 || views[i + 1..n].iter().any(|v| v.2 == 2)).collect();
            // instrukcja przez widok i jej odpowiednik na tabeli bliźniaczej (lista zmienionych wierszy)
            let mut tx = twin.begin().unwrap();
            let (stmt, direct) = if rng.below(2) == 0 {
                let rows: Vec<String> = (0..1 + rng.below(3))
                    .map(|_| {
                        next += 1;
                        format!("({next}, {})", vals(&mut rng))
                    })
                    .collect();
                (format!("INSERT INTO v{n} VALUES {}", rows.join(", ")), format!("INSERT INTO t VALUES {} RETURNING id", rows.join(", ")))
            } else {
                let set = rng.pick(&["a = a + 1", "a = NULL", "b = b - 2", "s = 'q'", "a = 5, b = 3", "s = 'x' || s", "b = 7"]);
                let p = rng.pick(&["id % 3 = 0", "id < 10", "true", "a = 4", "s IS NULL", "b > 1"]);
                let conds: Vec<String> = views[..n].iter().map(|v| format!("({})", v.1)).collect();
                let ids = format!("SELECT id FROM t WHERE {} AND ({p})", conds.join(" AND "));
                let ids: Vec<String> = tx.query(&ids, &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
                let ids = if ids.is_empty() { "NULL".to_string() } else { ids.join(", ") };
                (format!("UPDATE v{n} SET {set} WHERE {p}"), format!("UPDATE t SET {set} WHERE id IN ({ids}) RETURNING id"))
            };
            let changed: Vec<String> = tx.query(&direct, &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
            // dla każdego zmienionego wiersza: najgłębszy sprawdzany widok, którego warunek nie jest TRUE
            let mut failing = Vec::new();
            for id in &changed {
                let first = checked.iter().find(|&&i| {
                    let sql = format!("SELECT ({}) IS TRUE FROM t WHERE id = {id}", views[i].1);
                    tx.query(&sql, &[]).unwrap().next().unwrap().unwrap()[0] != jadeite::Value::Boolean(true)
                });
                failing.extend(first.map(|&i| views[i].0.clone()));
            }
            if failing.is_empty() {
                tx.commit().unwrap();
            } else {
                tx.rollback();
            }
            let got = real.execute(&stmt, &[]);
            let ok = match (&got, failing.is_empty()) {
                (Ok(_), true) => true,
                (Err(Error::Sql(e)), false) => {
                    e.code == "44000" && failing.iter().any(|v| e.message == format!("new row violates check option for view \"{v}\""))
                }
                _ => false,
            };
            let views_text: Vec<String> = views.iter().map(|v| format!("{} WHERE {} option {}", v.0, v.1, v.2)).collect();
            assert!(ok, "round {round} step {step}: {stmt}\n  views: {views_text:?}\n  expected violations: {failing:?}\n  got: {:?}", got.map_err(code));
            assert_eq!(run(&real, "SELECT * FROM t ORDER BY id"), run(&twin, "SELECT * FROM t ORDER BY id"), "round {round} step {step}: {stmt}");
        }
    }
}

/// Wyrażenie liczbowe nad kolumnami `q` (np. `t.a`), bez przepełnienia.
fn number(rng: &mut Rng, q: &str) -> String {
    match rng.below(7) {
        0 => format!("{q}a"),
        1 => format!("{q}b"),
        2 => format!("({q}a + {}) % 50", rng.below(9)),
        3 => format!("coalesce({q}b, {}) % 40", rng.below(9)),
        4 => "NULL".into(),
        _ => format!("{}", rng.below(60)),
    }
}

fn change_filter(rng: &mut Rng, q: &str) -> String {
    let n = rng.below(60);
    match rng.below(10) {
        0 => format!("{q}id = {}", rng.below(400)),
        1 => format!("{q}id BETWEEN {} AND {}", n * 6, n * 6 + rng.below(40)),
        2 => format!("{q}a = {n}"),
        3 => format!("{q}b > {n} AND {q}a < 30"),
        4 => format!("{q}k IN ('k{}', 'k{}', 'k{}')", rng.below(400), rng.below(400), rng.below(400)),
        5 => format!("lower({q}k) = 'k{}'", rng.below(400)),
        6 => format!("{q}a IS NULL AND {q}id < {}", rng.below(400)),
        7 => format!("{q}tags @> '{{{}}}'", rng.below(8)),
        8 => format!("{q}b = {n} OR {q}id = {}", rng.below(400)),
        _ => format!("{q}s = 's{}' AND {q}a > 0", rng.below(10)),
    }
}

/// Instrukcja i jej parametry. Wynik nie może zależeć od kolejności czytania wierszy, bo każda baza czyta je inaczej.
fn random_change(rng: &mut Rng) -> (String, Vec<Value>) {
    let int = |n: usize| Value::Integer(n as i32);
    let returning = if rng.below(3) == 0 { rng.pick(&[" RETURNING *", " RETURNING old.*, new.*", " RETURNING WITH (OLD AS was, NEW AS now) was.id, now.id, coalesce(now.a, was.a), was.a"]) } else { "" };
    let (id, n) = (rng.below(400), rng.below(60));
    let from = rng.below(380);
    let source = format!(
        "(SELECT g AS id, 'k' || (g * 7 % 400) AS k, g % 50 AS a, (g * 3 % 40)::bigint AS b FROM generate_series({from}, {}) g)",
        from + rng.below(40)
    );
    let sql = match rng.below(22) {
        // te same teksty z parametrami: druga i kolejne drogą planu z pamięci
        0 => return ("UPDATE t SET a = $1, s = 's' || $2 WHERE id = $3".into(), vec![int(n), int(n % 10), int(id)]),
        1 => return ("UPDATE t SET b = b + 1 WHERE a = $1".into(), vec![int(n)]),
        2 => return ("DELETE FROM t WHERE id = $1".into(), vec![int(id)]),
        3 => return ("DELETE FROM t WHERE a = $1 AND id > $2".into(), vec![int(n), int(id)]),
        4 if rng.below(2) == 0 => format!(
            "INSERT INTO t AS o SELECT id, k, a, b FROM {source} x ON CONFLICT (id) DO SELECT{} WHERE {} RETURNING old.*, new.id, o.k",
            rng.pick(&["", " FOR UPDATE", " FOR KEY SHARE"]),
            change_filter(rng, "o.")
        ),
        4 => format!("INSERT INTO t SELECT id, k, a, b, 's' || a % 10, repeat('p', a * 5), ARRAY[a % 8, b::int % 8] FROM {source} x ON CONFLICT DO NOTHING{returning}"),
        5 => format!(
            "INSERT INTO t AS o SELECT id, k, a, b, 's1', repeat('q', a * 4), '{{1}}' FROM {source} x ON CONFLICT (id) DO UPDATE SET a = {}, b = EXCLUDED.b, pad = EXCLUDED.pad WHERE {}{returning}",
            number(rng, "o."),
            change_filter(rng, "o.")
        ),
        6 => format!("INSERT INTO t VALUES ({id}, 'k{}', {n}, {n}, 's2', '', NULL) ON CONFLICT (k) DO UPDATE SET id = EXCLUDED.id, a = t.a + 1{returning}", rng.below(400)),
        7 => format!(
            "MERGE INTO t USING {source} x ON t.id = x.id WHEN MATCHED AND {} THEN DELETE WHEN MATCHED THEN UPDATE SET a = {}, pad = repeat('m', x.a * 6) WHEN NOT MATCHED THEN INSERT (id, k, a) VALUES (x.id, 'm' || x.id, x.a){}",
            change_filter(rng, "t."),
            number(rng, "x."),
            if returning.is_empty() { "" } else { " RETURNING merge_action(), t.*, old.*, new.a" }
        ),
        8 => format!("MERGE INTO t USING {source} x ON t.k = x.k WHEN NOT MATCHED BY SOURCE AND {} THEN UPDATE SET b = t.b + 1 WHEN MATCHED THEN DO NOTHING", change_filter(rng, "t.")),
        9 => format!("UPDATE t SET a = x.a, tags = ARRAY[x.b::int % 8] FROM {source} x WHERE t.id = x.id AND {}{returning}", change_filter(rng, "t.")),
        10 => format!("DELETE FROM t USING c WHERE c.pid = t.id AND c.n = {}{}", rng.below(30), if returning.is_empty() { "" } else { " RETURNING t.*, old.a, new.a" }),
        11 => format!(
            "WITH gone AS (DELETE FROM t WHERE {} RETURNING id, a), more AS (UPDATE t SET b = {n} WHERE id = {id} AND NOT ({}) RETURNING id) SELECT (SELECT count(*) FROM gone), (SELECT sum(a) FROM gone), count(*), sum(a), (SELECT count(*) FROM more) FROM t",
            format_args!("a = {}", n % 50),
            format_args!("coalesce(a, -1) = {}", n % 50)
        ),
        12 if rng.below(2) == 0 => format!("UPDATE t SET (b, a) = (SELECT max(n), count(*)::int % 50 FROM c WHERE c.pid = t.id AND c.n > {}) WHERE {}{returning}", rng.below(30), change_filter(rng, "")),
        12 => format!("UPDATE t SET id = id + {} WHERE {}{returning}", 1 + rng.below(3), change_filter(rng, "")),
        13 => format!("UPDATE t SET {} = {}, s = 's{}' WHERE {}{returning}", rng.pick(&["a", "b"]), number(rng, ""), rng.below(10), change_filter(rng, "")),
        14 => format!("INSERT INTO c SELECT {} + row_number() OVER (ORDER BY id), id, id % 30 FROM t WHERE {} ON CONFLICT (id) DO UPDATE SET n = c.n + 1", rng.below(300), change_filter(rng, "")),
        15 => format!("DELETE FROM t WHERE {}{returning}", change_filter(rng, "")),
        // kilka zmian w jednej instrukcji, także tych samych wierszy: zmienia je tylko pierwsza
        16..=20 => {
            let part = |rng: &mut Rng| match rng.below(7) {
                0 => format!("DELETE FROM t WHERE {} RETURNING id", change_filter(rng, "")),
                1 => format!("INSERT INTO t SELECT id, k, a, b FROM {source} x WHERE id % 3 = {} ON CONFLICT DO NOTHING RETURNING id", rng.below(3)),
                2 => format!("INSERT INTO t SELECT id, k, a, b FROM {source} x WHERE id % 5 = {} ON CONFLICT (id) DO UPDATE SET b = 7 RETURNING id", rng.below(5)),
                3 => format!("UPDATE c SET n = n + 1, pid = {} WHERE n = {} RETURNING id", rng.below(300), rng.below(30)),
                4 => format!("DELETE FROM c WHERE n = {} RETURNING id", rng.below(30)),
                5 => format!(
                    "MERGE INTO t USING {source} x ON t.id = x.id WHEN MATCHED AND {} THEN DELETE WHEN MATCHED AND x.a < 20 THEN UPDATE SET a = x.a, b = (SELECT count(*) FROM t i WHERE i.a = x.a) WHEN NOT MATCHED THEN INSERT (id, k, a) VALUES (x.id, 'm' || x.id, x.a) RETURNING t.id",
                    change_filter(rng, "t.")
                ),
                _ => format!("UPDATE t SET {} = {} WHERE {} RETURNING id", rng.pick(&["a", "b"]), number(rng, ""), change_filter(rng, "")),
            };
            let (x, y, z) = (part(rng), part(rng), part(rng));
            // ostatnia bywa główną instrukcją i czyta wtedy z pierwszej (tylko `x` wykonuje się przed nią)
            match rng.below(5) {
                0 => return (format!("WITH x AS ({x}), y AS ({y}) {z}"), Vec::new()),
                1 => return (format!("WITH x AS ({x}), y AS ({y}) UPDATE t SET b = 1000 + (SELECT count(*) FROM x) FROM c WHERE c.pid = t.id AND c.id IN (SELECT id FROM x) RETURNING t.*"), Vec::new()),
                _ => {}
            }
            format!("WITH x AS ({x}), y AS ({y}), z AS ({z}) SELECT 'x', id FROM x UNION ALL SELECT 'y', id FROM y UNION ALL SELECT 'z', id FROM z")
        }
        _ => format!("UPDATE c SET pid = {id}, n = {} WHERE id = {}", rng.below(30), rng.below(400)),
    };
    (sql, Vec::new())
}

/// Wynik instrukcji: wiersze (posortowane) albo liczba zmienionych, albo kod błędu.
fn changed(tx: &mut Transaction, sql: &str, params: &[Value]) -> Result<Vec<String>, String> {
    if sql.contains("RETURNING") || sql.starts_with("WITH") {
        let mut rows = tx.query(sql, params).and_then(|rows| rows.map(|r| r.map(|r| format!("{:?}", r.values()))).collect::<Result<Vec<_>, _>>()).map_err(code)?;
        rows.sort();
        return Ok(rows);
    }
    tx.execute(sql, params).map(|n| vec![n.to_string()]).map_err(code)
}

#[test]
fn random_changes_match_between_configurations() {
    let (rounds, seed) = rounds(6, 40);
    let mut spread = std::collections::BTreeMap::<String, u32>::new();
    for round in 0..rounds {
        let mut rng = round_rng(seed, round);
        // w co trzeciej rundzie klucz UNIQUE nie odróżnia wielkości liter, a część instrukcji pisze go wielką literą
        let cased = round % 3 == 1;
        let small = Db::memory_with(Options { cache_pages: 16, ..Default::default() }).unwrap();
        let plain = Db::memory().unwrap();
        for db in [&small, &plain] {
            db.execute("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)", &[]).unwrap();
            let coll = if cased { " COLLATE ci" } else { "" };
            db.execute(&format!("CREATE TABLE t (id INT PRIMARY KEY, k TEXT{coll} UNIQUE, a INT, b BIGINT, s TEXT, pad TEXT, tags INT[], CHECK (a < 55))"), &[]).unwrap();
            let action = ["CASCADE", "SET NULL"][(round % 2) as usize];
            db.execute(&format!("CREATE TABLE c (id INT PRIMARY KEY, pid INT REFERENCES t ON DELETE {action} ON UPDATE CASCADE, n INT)"), &[]).unwrap();
            db.execute("INSERT INTO t SELECT g, 'k' || g, g % 50, g % 40, 's' || g % 10, repeat('x', g % 300), ARRAY[g % 8, g % 5] FROM generate_series(0, 300) g", &[]).unwrap();
            db.execute("INSERT INTO c SELECT g, g * 2 % 300, g % 30 FROM generate_series(0, 200) g", &[]).unwrap();
        }
        for ix in ["t (a)", "t (b DESC, a) INCLUDE (s)", "t (lower(k))", "t (s) WHERE a > 0", "t USING gin (tags)", "c (pid)"] {
            small.execute(&format!("CREATE INDEX ON {ix}"), &[]).unwrap();
        }
        let content = |db: &Db| (run(db, "SELECT * FROM t ORDER BY id"), run(db, "SELECT * FROM c ORDER BY id"));
        for _ in 0..12 {
            let (mut x, mut y) = (small.begin().unwrap(), plain.begin().unwrap());
            for _ in 0..1 + rng.below(14) {
                for tx in [&mut x, &mut y] {
                    tx.execute("SAVEPOINT s", &[]).unwrap();
                }
                let (mut sql, params) = random_change(&mut rng);
                if cased && rng.below(3) == 0 {
                    sql = sql.replace("'k", "'K");
                }
                let (got, want) = if rng.below(4) == 0 {
                    // EXPLAIN ANALYZE zmienia dane tak samo jak instrukcja; wyniki porówna zawartość tabel
                    let plain = x.query(&format!("EXPLAIN {sql}"), &params).map(drop).map_err(code);
                    let done = x.query(&format!("EXPLAIN ANALYZE {sql}"), &params).map(|r| r.map(|r| r.unwrap()[0].to_string()).collect::<Vec<_>>()).map_err(code);
                    let want = changed(&mut y, &sql, &params);
                    if want.is_ok() {
                        plain.unwrap_or_else(|e| panic!("round {round} (seed {seed}): EXPLAIN {sql}: {e}"));
                    }
                    if let (Ok(plan), Ok(rows), true) = (&done, &want, sql.contains("RETURNING") || sql.starts_with("WITH")) {
                        assert!(plan[0].contains(&format!(" rows={}.00 loops=1)", rows.len())), "round {round} (seed {seed}): {sql}: {plan:?}, {} rows", rows.len());
                    }
                    (done.map(|_| Vec::new()), want.map(|_| Vec::new()))
                } else {
                    (changed(&mut x, &sql, &params), changed(&mut y, &sql, &params))
                };
                assert_eq!(got, want, "round {round} (seed {seed}): {sql} {params:?}");
                *spread.entry(got.as_ref().err().cloned().unwrap_or_else(|| "ok".into())).or_default() += 1;
                if got.is_err() || rng.below(6) == 0 {
                    for tx in [&mut x, &mut y] {
                        tx.execute("ROLLBACK TO SAVEPOINT s", &[]).unwrap();
                    }
                }
            }
            if rng.below(4) == 0 {
                x.rollback();
                y.rollback();
            } else {
                x.commit().unwrap();
                y.commit().unwrap();
            }
            assert_eq!(content(&small), content(&plain), "round {round} (seed {seed})");
            small.check_integrity().unwrap();
            plain.check_integrity().unwrap();
        }
    }
    let ok = spread.get("ok").copied().unwrap_or(0);
    let all: u32 = spread.values().sum();
    assert!(ok * 10 > all * 6, "too many failing statements: {spread:?}");

}

/// Losowy test różnicowy wszystkich dróg zapisu z wyzwalaczami (21i): szybkie drogi (`patch_rows`, zapamiętane
/// `SharedChange` rozgrzane przed `CREATE TRIGGER`, `DELETE` bez `WHERE`, `ON CONFLICT`, `MERGE`, `WITH`, `UPDATE FROM`,
/// `DELETE USING`, widok modyfikowalny, PL/pgSQL, kaskady FK, `TRUNCATE`, savepointy) muszą dać dokładnie taki sam stan
/// tabeli i dziennik wyzwalaczy jak zwykły zapis.
#[test]
fn triggers_match_across_all_write_paths() {
    let (count, seed) = rounds(10, 30);
    let schema = [
        "CREATE TABLE p (id INT PRIMARY KEY, note TEXT)",
        "CREATE TABLE t (id INT PRIMARY KEY, pid INT REFERENCES p ON DELETE CASCADE ON UPDATE CASCADE, v INT)",
        "CREATE INDEX t_v ON t (v)",
        "CREATE VIEW tv AS SELECT id, pid, v FROM t",
        "CREATE TABLE audit (seq INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, op TEXT, old_id INT, old_v INT, new_id INT, new_v INT)",
        "CREATE TABLE stmt_audit (seq INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, op TEXT, old_n INT, new_n INT)",
        "CREATE TABLE trunc_audit (seq INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, timing TEXT)",
        "CREATE FUNCTION t_bs() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NULL; END $$",
        "CREATE FUNCTION t_br() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF TG_OP = 'DELETE' THEN
                 IF OLD.v = 99 THEN RETURN NULL; END IF;
                 RETURN OLD;
             END IF;
             IF NEW.v = -1 THEN RETURN NULL; END IF;
             IF NEW.v IS NOT NULL AND NEW.v % 2 = 1 THEN NEW.v := NEW.v + 100; END IF;
             RETURN NEW;
         END $$",
        "CREATE FUNCTION t_ar() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF TG_OP = 'INSERT' THEN
                 INSERT INTO audit (op, old_id, old_v, new_id, new_v) VALUES ('I', NULL, NULL, NEW.id, NEW.v);
             ELSIF TG_OP = 'UPDATE' THEN
                 INSERT INTO audit (op, old_id, old_v, new_id, new_v) VALUES ('U', OLD.id, OLD.v, NEW.id, NEW.v);
             ELSE
                 INSERT INTO audit (op, old_id, old_v, new_id, new_v) VALUES ('D', OLD.id, OLD.v, NULL, NULL);
             END IF;
             RETURN NULL;
         END $$",
        "CREATE FUNCTION t_as_i() RETURNS trigger LANGUAGE plpgsql AS $$
         DECLARE n int;
         BEGIN SELECT count(*) INTO n FROM new_rows; INSERT INTO stmt_audit (op, old_n, new_n) VALUES ('I', 0, n); RETURN NULL; END $$",
        "CREATE FUNCTION t_as_u() RETURNS trigger LANGUAGE plpgsql AS $$
         DECLARE o int; n int;
         BEGIN SELECT count(*) INTO o FROM old_rows; SELECT count(*) INTO n FROM new_rows; INSERT INTO stmt_audit (op, old_n, new_n) VALUES ('U', o, n); RETURN NULL; END $$",
        "CREATE FUNCTION t_as_d() RETURNS trigger LANGUAGE plpgsql AS $$
         DECLARE o int;
         BEGIN SELECT count(*) INTO o FROM old_rows; INSERT INTO stmt_audit (op, old_n, new_n) VALUES ('D', o, 0); RETURN NULL; END $$",
        "CREATE FUNCTION t_tr_b() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO trunc_audit (timing) VALUES ('B'); RETURN NULL; END $$",
        "CREATE FUNCTION t_tr_a() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO trunc_audit (timing) VALUES ('A'); RETURN NULL; END $$",
        "CREATE FUNCTION fn_put(a int, b int, c int) RETURNS void LANGUAGE plpgsql AS $$
         BEGIN INSERT INTO t VALUES (a, b, c) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v; END $$",
        "CREATE PROCEDURE pr_del(a int) LANGUAGE plpgsql AS $$
         BEGIN DELETE FROM t WHERE id = a; END $$",
    ];
    let triggers = [
        "CREATE TRIGGER bs BEFORE INSERT OR UPDATE OR DELETE ON t FOR EACH STATEMENT EXECUTE FUNCTION t_bs()",
        "CREATE TRIGGER br BEFORE INSERT OR UPDATE OR DELETE ON t FOR EACH ROW EXECUTE FUNCTION t_br()",
        "CREATE TRIGGER ar AFTER INSERT OR UPDATE OR DELETE ON t FOR EACH ROW EXECUTE FUNCTION t_ar()",
        "CREATE TRIGGER asi AFTER INSERT ON t REFERENCING NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION t_as_i()",
        "CREATE TRIGGER asu AFTER UPDATE ON t REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION t_as_u()",
        "CREATE TRIGGER asd AFTER DELETE ON t REFERENCING OLD TABLE AS old_rows FOR EACH STATEMENT EXECUTE FUNCTION t_as_d()",
        "CREATE TRIGGER trb BEFORE TRUNCATE ON t FOR EACH STATEMENT EXECUTE FUNCTION t_tr_b()",
        "CREATE TRIGGER tra AFTER TRUNCATE ON t FOR EACH STATEMENT EXECUTE FUNCTION t_tr_a()",
    ];
    let snapshot = |db: &Db, with_stmt: bool| {
        let rows = |sql: &str| -> Vec<String> {
            db.query(sql, &[]).unwrap().map(|r| r.unwrap().values().iter().map(ToString::to_string).collect::<Vec<_>>().join("|")).collect()
        };
        let stmt = if with_stmt { rows("SELECT op, old_n, new_n FROM stmt_audit ORDER BY seq") } else { Vec::new() };
        (
            rows("SELECT id, v FROM t ORDER BY id"),
            rows("SELECT op, old_id, old_v, new_id, new_v FROM audit ORDER BY seq"),
            stmt,
            rows("SELECT timing FROM trunc_audit ORDER BY seq"),
        )
    };
    let check_eq = |a: &Db, b: &Db, with_stmt: bool, ctx: &str| {
        assert_eq!(snapshot(a, with_stmt), snapshot(b, with_stmt), "{ctx}");
        a.check_integrity().unwrap();
        b.check_integrity().unwrap();
    };
    let exec_err = |db: &Db, sql: &str, params: &[Value]| db.execute(sql, params).map_err(|e| e.sqlstate());
    let exec_tx_err = |tx: &mut Transaction, sql: &str, params: &[Value]| tx.execute(sql, params).map_err(|e| e.sqlstate());
    let val = |rng: &mut Rng| -> i32 {
        match rng.below(6) {
            0 => -1, // pomijane przez BEFORE INSERT/UPDATE
            1 => 99, // pomijane przez BEFORE DELETE
            2 => rng.below(10) as i32 * 2 + 1, // modyfikowane +100
            _ => rng.below(20) as i32,
        }
    };

    for round in 0..count {
        let mut rng = round_rng(seed, round);
        let a = Db::memory_with(Options { cache_pages: 16, ..Options::default() }).unwrap();
        let b = Db::memory().unwrap();
        for s in schema {
            a.execute(s, &[]).unwrap();
            b.execute(s, &[]).unwrap();
        }
        // rozgrzej pamięć prostych planów `SharedChange` / `patch_rows` NA BAZIE A zanim powstaną wyzwalacze
        for i in 1..=5 {
            a.execute("INSERT INTO p VALUES ($1, 'init')", &[Value::Integer(i)]).unwrap();
            a.execute("INSERT INTO t VALUES ($1, $1, 10)", &[Value::Integer(i)]).unwrap();
            a.execute("UPDATE t SET v = $1 WHERE id = $2", &[Value::Integer(11), Value::Integer(i)]).unwrap();
            a.execute("DELETE FROM t WHERE id = $1", &[Value::Integer(i)]).unwrap();
            b.execute("INSERT INTO p VALUES ($1, 'init')", &[Value::Integer(i)]).unwrap();
        }
        for s in triggers {
            a.execute(s, &[]).unwrap();
            b.execute(s, &[]).unwrap();
        }
        for step in 0..25 {
            let ctx = format!("round {round} step {step} (seed {seed})");
            let id = 1 + rng.below(5) as i32;
            let pid = 1 + rng.below(5) as i32;
            let v = val(&mut rng);
            match rng.below(13) {
                0 => {
                    // pojedynczy i wielowierszowy INSERT (w tym RETURNING)
                    let v2 = val(&mut rng);
                    let id2 = 1 + (id % 5);
                    let sql = format!("INSERT INTO t VALUES ({id}, {pid}, {v}), ({id2}, {pid}, {v2})");
                    assert_eq!(exec_err(&a, &sql, &[]), exec_err(&b, &sql, &[]), "{ctx}: {sql}");
                }
                1 => {
                    // ON CONFLICT DO UPDATE / DO NOTHING
                    let sql = if rng.below(2) == 0 {
                        format!("INSERT INTO t VALUES ({id}, {pid}, {v}) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v")
                    } else {
                        format!("INSERT INTO t VALUES ({id}, {pid}, {v}) ON CONFLICT (id) DO NOTHING")
                    };
                    assert_eq!(exec_err(&a, &sql, &[]), exec_err(&b, &sql, &[]), "{ctx}: {sql}");
                }
                2 => {
                    // zapamiętany UPDATE (SharedChange/patch_rows) vs zwykły UPDATE z warunkiem zawsze prawdziwym
                    let pa = [Value::Integer(v), Value::Integer(id)];
                    let ra = exec_err(&a, "UPDATE t SET v = $1 WHERE id = $2", &pa);
                    let rb = exec_err(&b, "UPDATE t SET v = $1 WHERE id = $2 AND (v IS NULL OR v IS NOT NULL)", &pa);
                    assert_eq!(ra, rb, "{ctx}: cached UPDATE");
                }
                3 => {
                    // UPDATE ... FROM
                    let sql = format!("UPDATE t SET v = s.nv FROM (VALUES ({id}, {v})) AS s(sid, nv) WHERE t.id = s.sid");
                    assert_eq!(exec_err(&a, &sql, &[]), exec_err(&b, &sql, &[]), "{ctx}: {sql}");
                }
                4 => {
                    // DELETE bez WHERE (szybka droga) vs DELETE z warunkiem
                    let ra = exec_err(&a, "DELETE FROM t", &[]);
                    let rb = exec_err(&b, "DELETE FROM t WHERE id >= 0", &[]);
                    assert_eq!(ra, rb, "{ctx}: DELETE all");
                }
                5 => {
                    // zapamiętany DELETE vs zwykły DELETE
                    let pa = [Value::Integer(id)];
                    let ra = exec_err(&a, "DELETE FROM t WHERE id = $1", &pa);
                    let rb = exec_err(&b, "DELETE FROM t WHERE id = $1 AND (v IS NULL OR v IS NOT NULL)", &pa);
                    assert_eq!(ra, rb, "{ctx}: cached DELETE");
                }
                6 => {
                    // DELETE ... USING
                    let sql = format!("DELETE FROM t USING (VALUES ({id})) AS s(sid) WHERE t.id = s.sid");
                    assert_eq!(exec_err(&a, &sql, &[]), exec_err(&b, &sql, &[]), "{ctx}: {sql}");
                }
                7 => {
                    // MERGE (porównujemy tabelę i dziennik wierszy względem równoważnych instrukcji)
                    let v2 = val(&mut rng);
                    let id2 = 1 + (id % 5);
                    let sql = format!(
                        "MERGE INTO t USING (VALUES ({id}, {pid}, {v}), ({id2}, {pid}, {v2})) AS s(sid, spid, sv) ON t.id = s.sid \
                         WHEN MATCHED AND s.sv = 99 THEN DELETE \
                         WHEN MATCHED THEN UPDATE SET v = s.sv \
                         WHEN NOT MATCHED THEN INSERT VALUES (s.sid, s.spid, s.sv)"
                    );
                    let exists = |db: &Db, k: i32| db.query(&format!("SELECT 1 FROM t WHERE id = {k}"), &[]).unwrap().next().is_some();
                    let ra = a.execute(&sql, &[]);
                    if ra.is_ok() {
                        for (k, p, nv) in [(id, pid, v), (id2, pid, v2)] {
                            if exists(&b, k) {
                                if nv == 99 {
                                    b.execute(&format!("DELETE FROM t WHERE id = {k}"), &[]).unwrap();
                                } else {
                                    b.execute(&format!("UPDATE t SET v = {nv} WHERE id = {k}"), &[]).unwrap();
                                }
                            } else {
                                b.execute(&format!("INSERT INTO t VALUES ({k}, {p}, {nv})"), &[]).unwrap();
                            }
                        }
                    }
                    // przy 21000 (powtórzony wiersz w MERGE) obie bazy zostają bez zmian
                    if let Err(e) = ra {
                        assert_eq!(e.sqlstate(), "21000", "{ctx}: {sql}: {e}");
                    }
                    check_eq(&a, &b, false, &ctx);
                    a.execute("DELETE FROM stmt_audit", &[]).unwrap();
                    b.execute("DELETE FROM stmt_audit", &[]).unwrap();
                    continue;
                }
                8 => {
                    // WITH ... INSERT / DELETE
                    let sql = format!("WITH x AS (SELECT {id} AS id, {pid} AS pid, {v} AS v) INSERT INTO t SELECT id, pid, v FROM x ON CONFLICT (id) DO NOTHING");
                    assert_eq!(exec_err(&a, &sql, &[]), exec_err(&b, &sql, &[]), "{ctx}: {sql}");
                }
                9 => {
                    // widok modyfikowalny
                    let sql = format!("INSERT INTO tv VALUES ({id}, {pid}, {v})");
                    assert_eq!(exec_err(&a, &sql, &[]), exec_err(&b, &sql, &[]), "{ctx}: {sql}");
                }
                10 => {
                    // funkcja PL/pgSQL i procedura
                    let sql = if rng.below(2) == 0 {
                        format!("SELECT fn_put({id}, {pid}, {v})")
                    } else {
                        format!("CALL pr_del({id})")
                    };
                    let ra = a.execute(&sql, &[]).or_else(|_| a.query(&sql, &[]).map(|r| r.count() as u64)).map_err(|e| e.sqlstate());
                    let rb = b.execute(&sql, &[]).or_else(|_| b.query(&sql, &[]).map(|r| r.count() as u64)).map_err(|e| e.sqlstate());
                    assert_eq!(ra, rb, "{ctx}: {sql}");
                }
                11 => {
                    // kaskada klucza obcego i TRUNCATE
                    if rng.below(2) == 0 {
                        let sql = format!("DELETE FROM p WHERE id = {pid}");
                        assert_eq!(exec_err(&a, &sql, &[]), exec_err(&b, &sql, &[]), "{ctx}: {sql}");
                        let restore = format!("INSERT INTO p VALUES ({pid}, 'back')");
                        a.execute(&restore, &[]).unwrap();
                        b.execute(&restore, &[]).unwrap();
                    } else {
                        assert_eq!(exec_err(&a, "TRUNCATE t", &[]), exec_err(&b, "TRUNCATE t", &[]), "{ctx}: TRUNCATE");
                    }
                }
                _ => {
                    // SAVEPOINT + ROLLBACK TO / ROLLBACK
                    let mut ta = a.begin().unwrap();
                    let mut tb = b.begin().unwrap();
                    ta.execute("SAVEPOINT s1", &[]).unwrap();
                    tb.execute("SAVEPOINT s1", &[]).unwrap();
                    let sql = format!("INSERT INTO t VALUES ({id}, {pid}, {v}) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v");
                    assert_eq!(exec_tx_err(&mut ta, &sql, &[]), exec_tx_err(&mut tb, &sql, &[]), "{ctx}: tx");
                    ta.execute("ROLLBACK TO SAVEPOINT s1", &[]).unwrap();
                    tb.execute("ROLLBACK TO SAVEPOINT s1", &[]).unwrap();
                    if rng.below(2) == 0 {
                        ta.rollback();
                        tb.rollback();
                    } else {
                        ta.commit().unwrap();
                        tb.commit().unwrap();
                    }
                }
            }
            check_eq(&a, &b, true, &ctx);
        }
    }
}

/// `MERGE` czytający z celu tylko wiersze o kluczach ze źródła wobec tego samego `MERGE`, który musi przeczytać całą tabelę
/// (dodatkowe `WHEN NOT MATCHED BY SOURCE`, które nic nie robi): te same wiersze, kolejność `RETURNING`, liczby i błędy.
#[test]
fn merge_by_key_matches_merge_by_scan() {
    let (rounds, seed) = rounds(3, 20);
    let mut by_key = 0;
    for round in 0..rounds {
        let mut rng = round_rng(seed, round);
        let dbs = [Db::memory().unwrap(), Db::memory().unwrap()];
        let both = |sql: &str| for db in &dbs {
            db.execute(sql, &[]).unwrap();
        };
        both("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)");
        both("CREATE TABLE t (id INT PRIMARY KEY, a INT, b BIGINT, s TEXT, sc TEXT COLLATE ci, n NUMERIC, h INT NOT NULL DEFAULT 0, UNIQUE (a, b))");
        for ix in ["t (a, s)", "t (b DESC) INCLUDE (n)", "t (lower(s))", "t (sc)", "t (n) WHERE a > 5", "t (n, id)"] {
            if rng.below(3) > 0 {
                both(&format!("CREATE INDEX ON {ix}"));
            }
        }
        both("CREATE VIEW v AS SELECT id, a, b, s, sc, n, h, a + 1 AS more FROM t WHERE id % 7 <> 0 WITH CHECK OPTION");
        both(
            "INSERT INTO t SELECT g, nullif(g % 40, 3), g, chr(65 + g % 30) || (g % 9), CASE g % 3 WHEN 0 THEN 'A' ELSE 'a' END || (g % 90), nullif(g % 80, 7) / 2.0 \
             FROM generate_series(1, 900) g",
        );
        for step in 0..60 {
            let on = rng.pick(&[
                "t.id = s.k", "t.id = s.k AND t.a > 5", "s.k = t.id AND t.a = s.a", "t.a = s.a AND t.b = s.k", "t.b = s.k", "t.a = 4 AND t.s = s.x", "t.id = s.k + 0.0",
                "lower(t.s) = lower(s.x)", "t.sc = s.x", "t.sc = s.x COLLATE \"C\"", "t.n = s.d", "t.n = s.d AND t.a > 6", "t.n = s.d AND t.a > 5 AND t.id < 700", "t.id = s.k AND s.a > 10",
                "t.id > s.k AND t.b = s.k + 1", "t.id = s.k OR t.b = s.a", "t.id = (SELECT max(k) FROM (VALUES (s.k)) q(k))", "t.id::text = s.k::text", "t.id = s.d", "t.a = s.a",
            ]);
            let row = |rng: &mut Rng| {
                let k = if rng.below(8) == 0 { "NULL".into() } else { rng.below(1000).to_string() };
                let a = rng.pick(&["NULL", "4", "6", "39", "12"]);
                let x = format!("'{}{}'", rng.pick(&["A", "a", "b", "Z"]), rng.below(9));
                format!("({k}, {a}, {x}, {})", rng.pick(&["0.5", "3.0", "20", "NULL", "39.50"]))
            };
            let most = if rng.below(5) == 0 { 200 } else { 6 };
            let n = 1 + rng.below(most);
            let source = (0..n).map(|_| row(&mut rng)).collect::<Vec<_>>().join(", ");
            let matched = rng.pick(&[
                "WHEN MATCHED THEN UPDATE SET h = t.h + 1", "WHEN MATCHED AND s.k % 2 = 0 THEN DELETE WHEN MATCHED THEN UPDATE SET n = s.d, s = s.x", "WHEN MATCHED THEN DO NOTHING",
                "WHEN MATCHED THEN DELETE", "WHEN MATCHED THEN UPDATE SET id = t.id + 1000, a = NULL", "WHEN MATCHED THEN UPDATE SET b = t.b + 1",
            ]);
            let missing = rng.pick(&[
                "", "WHEN NOT MATCHED THEN DO NOTHING", "WHEN NOT MATCHED AND s.k IS NOT NULL THEN INSERT (id, a, b, s, sc, n) VALUES (s.k + 5000, NULL, s.k, s.x, s.x, s.d)",
                "WHEN NOT MATCHED THEN INSERT (id, b) VALUES (s.k, s.k)",
            ]);
            let target = if rng.below(5) == 0 { "v" } else { "t" };
            let sql = format!("MERGE INTO {target} t USING (VALUES (0, 0, '', 0.0), {source}) AS s(k, a, x, d) ON {on} {matched} {missing}");
            let end = " RETURNING merge_action(), t.*, s.*";
            let short = run(&dbs[0], &format!("{sql}{end}"));
            let full = run(&dbs[1], &format!("{sql} WHEN NOT MATCHED BY SOURCE AND false THEN DO NOTHING{end}"));
            assert_eq!(short, full, "round {round} step {step}: {sql}");
            by_key += usize::from(short.is_ok_and(|r| !r.is_empty()));
            if step % 20 == 19 {
                let all = |db: &Db| run(db, "SELECT * FROM t ORDER BY id").unwrap();
                assert_eq!(all(&dbs[0]), all(&dbs[1]), "round {round} step {step}");
                dbs[0].check_integrity().unwrap();
            }
        }
    }
    assert!(by_key as u64 > rounds * 15, "{by_key}");
}
