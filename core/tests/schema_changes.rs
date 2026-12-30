//! Losowe zmiany schematu na powiązanych ze sobą obiektach (audyt 0.10.0): tabele, widoki, funkcje, wyzwalacze, typy, domeny,
//! sekwencje i indeksy w trzech schematach. Zapisane wyrażenia odwołują się do siebie nawzajem, więc każda zmiana nazwy, schematu,
//! typu albo usunięcie może zepsuć coś, czego nie dotyka wprost.
//!
//! Po każdej instrukcji: każdą tabelę i widok da się odczytać, a nieudana albo wycofana instrukcja niczego nie zmienia.
//! Co jakiś czas baza jest otwierana od nowa i musi wyglądać tak samo. `JADEITE_DDL_ROUNDS` i `JADEITE_DDL_SEED` jak w innych
//! testach losowych, `JADEITE_DDL_LOG=1` wypisuje każdą instrukcję przed wykonaniem.

use jadeite::{Db, Error, Options, Session, SyncMode};
use std::fmt::Write;
use std::path::PathBuf;

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.next(list.len())]
    }
}

const SCHEMAS: &[&str] = &["public", "s1", "s2"];

const SETUP: &[&str] = &[
    "CREATE SCHEMA s1",
    "CREATE SCHEMA s2",
    "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')",
    "CREATE DOMAIN pos AS int CHECK (VALUE > 0)",
    "CREATE TYPE pair AS (p pos, m mood, s text)",
    "CREATE TYPE s1.duo AS (one pair, list pair[])",
    "CREATE SEQUENCE sq",
    "CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * 2'",
    "CREATE FUNCTION s1.g(x int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN x + 1; END $$",
    "CREATE FUNCTION tr() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
    "CREATE FUNCTION put(s int, x int, y int DEFAULT f(3)) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT coalesce(s, 0) + x + y'",
    "CREATE FUNCTION add2(s int, x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT coalesce(s, 0) + x'",
    "CREATE AGGREGATE agg(int) (SFUNC = add2, STYPE = int, FINALFUNC = f)",
    "CREATE AGGREGATE s1.moods(mood) (SFUNC = array_append, STYPE = mood[], INITCOND = '{ok}')",
    "CREATE OPERATOR <+> (LEFTARG = int, RIGHTARG = int, FUNCTION = add2, COMMUTATOR = <+>)",
    "CREATE OPERATOR s1.@+ (RIGHTARG = int, FUNCTION = f)",
    "CREATE FUNCTION first(x pair, y pair) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT (x).p + (y).p'",
    "CREATE OPERATOR + (LEFTARG = pair, RIGHTARG = pair, FUNCTION = first)",
    "CREATE TABLE t (id int PRIMARY KEY, a int DEFAULT 5, b text, m mood DEFAULT 'ok', CHECK (a > 0))",
    "CREATE TABLE s1.u (id int DEFAULT nextval('sq') PRIMARY KEY, a pos, b text UNIQUE, r int REFERENCES t ON DELETE CASCADE, g int GENERATED ALWAYS AS (f(a)) STORED)",
    "INSERT INTO t (id, b) VALUES (1, 'x'), (2, 'y'), (3, NULL)",
    "INSERT INTO s1.u (a, b, r) VALUES (1, 'p', 1), (7, 'q', 2)",
    "CREATE INDEX ti ON t (f(a), lower(b)) WHERE m <> 'sad'",
    "CREATE VIEW v AS SELECT id, a, b AS bb FROM t WHERE a > 1",
    "CREATE VIEW s2.w AS SELECT v.id, u.a, f(u.a) AS fa, m FROM v JOIN s1.u ON u.r = v.id JOIN t ON t.id = v.id",
    "CREATE MATERIALIZED VIEW mv AS SELECT m, count(*) AS n FROM t GROUP BY m",
    "CREATE VIEW n AS WITH x AS (SELECT a, m FROM t) SELECT a, (SELECT max(u.a) FROM s1.u WHERE u.a > x.a) AS top FROM x WHERE EXISTS (SELECT 1 FROM t WHERE t.a = x.a) ORDER BY a DESC",
    "CREATE VIEW s1.gr AS SELECT a, count(*) AS n FROM t GROUP BY a UNION SELECT id, f(id) FROM s1.u ORDER BY a",
    "CREATE COLLATION s1.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
    "CREATE DOMAIN s2.nick AS text COLLATE s1.ci CHECK (VALUE <> 'ROOT')",
    "CREATE TABLE s2.nicks (id int PRIMARY KEY, n s2.nick UNIQUE)",
    "INSERT INTO s2.nicks VALUES (1, 'Al'), (2, 'bo')",
    "CREATE TABLE s2.k (id int, name text COLLATE s1.ci, moods mood[] DEFAULT ARRAY['ok']::mood[], p pos[], PRIMARY KEY (id) DEFERRABLE)",
    "INSERT INTO s2.k (id, name, p) VALUES (1, 'Ab', '{1,2}'), (2, 'cd', NULL)",
    "CREATE INDEX ki ON s2.k (name, lower(name COLLATE s1.ci)) INCLUDE (moods)",
    "CREATE INDEX kg ON s2.k USING gin (moods, name, (moods[1]))",
    "CREATE VIEW s2.kv AS SELECT k.id, name, moods[1] AS first, 'ok'::mood = ANY (moods) AS has FROM s2.k WHERE name = 'AB' COLLATE s1.ci OR id > 1",
    "CREATE TABLE s1.docs (id int PRIMARY KEY, a jsonb DEFAULT '{\"n\": 3, \"m\": \"ok\"}', b int DEFAULT JSON_VALUE('5', '$' RETURNING pos), m mood GENERATED ALWAYS AS (JSON_VALUE(a, '$.m' RETURNING mood DEFAULT 'sad' ON EMPTY)) STORED, CHECK (a IS JSON OBJECT))",
    "INSERT INTO s1.docs (id) VALUES (1), (2)",
    "CREATE INDEX di ON s1.docs (JSON_VALUE(a, '$.n' RETURNING pos), JSON_QUERY(a, '$.m' RETURNING mood OMIT QUOTES))",
    "CREATE VIEW s2.jt AS SELECT d.id, x.n, x.m, x.p FROM s1.docs d, JSON_TABLE(d.a, '$' COLUMNS (n FOR ORDINALITY, m mood PATH '$.m' DEFAULT 'sad' ON ERROR, p pos PATH '$.n')) x",
    "CREATE VIEW jr AS SELECT r.m, (jsonb_populate_record(NULL::t, '{\"m\": \"ok\"}')).b, q.id FROM jsonb_to_record('{\"m\": \"ok\"}') AS r(m mood, p pos, s text COLLATE s1.ci), jsonb_populate_recordset(NULL::s1.u, '[{\"id\": 4}]') q",
    "CREATE FUNCTION ins() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
    "CREATE TRIGGER vt INSTEAD OF INSERT ON v FOR EACH ROW EXECUTE FUNCTION ins()",
    "CREATE TABLE s1.pairs (id int PRIMARY KEY, a pair DEFAULT '(1,ok,x)', b s1.duo, m int GENERATED ALWAYS AS (length((a).s)) STORED, UNIQUE (a), CHECK ((a).p < 90))",
    "INSERT INTO s1.pairs (id, a, b) VALUES (1, ROW(1, 'ok', 'a'), ROW(ROW(2, 'sad', NULL), ARRAY[ROW(3, 'ok', 'z')::pair])), (2, NULL, NULL)",
    "CREATE INDEX pi ON s1.pairs (((b).one.s), ((a).m)) WHERE (a).m <> 'sad'",
    "CREATE VIEW s2.pv AS SELECT id, (a).p AS b, (b).one, ((b).list[1]).m, a = '(1,ok,a)' AS c FROM s1.pairs ORDER BY (a).s",
    "CREATE VIEW ps AS SELECT (p.a).*, p.id FROM s1.pairs p",
    "CREATE DOMAIN s2.dp AS pair CHECK ((VALUE).p <> 13)",
    "CREATE FUNCTION mk(x int) RETURNS pair LANGUAGE sql IMMUTABLE AS 'SELECT x, NULL::mood, NULL::text'",
    "CREATE FUNCTION rows_of() RETURNS SETOF t LANGUAGE sql AS 'SELECT * FROM t'",
    "CREATE TABLE s1.span (id int PRIMARY KEY, a int4range DEFAULT '[1,3]' UNIQUE, b daterange[], m int GENERATED ALWAYS AS (upper(a) - lower(a)) STORED, CHECK (a <@ '(,900)'::int4range), CONSTRAINT alone EXCLUDE USING gist (id WITH =, a WITH &&))",
    "INSERT INTO s1.span (id, b) VALUES (1, ARRAY[daterange('2026-01-01', NULL)])",
    "CREATE VIEW s2.sv AS SELECT id, a * '[1,9)' AS a, lower(a) AS b, unnest(b) AS c FROM s1.span",
    "CREATE TABLE s1.net (id int PRIMARY KEY, a inet UNIQUE, b cidr GENERATED ALWAYS AS (network(a)) STORED, m timetz DEFAULT '10:00+02', CHECK (a << '0/0' OR family(a) = 6))",
    "INSERT INTO s1.net VALUES (1, '10.1.2.3/8')",
    "CREATE TABLE s2.film (id int PRIMARY KEY, a text, b varchar(90) COLLATE s1.ci, c tsvector)",
    "CREATE TRIGGER words BEFORE INSERT OR UPDATE ON s2.film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(c, 'pg_catalog.english', a, b)",
    "INSERT INTO s2.film VALUES (1, 'The Cats', 'and dogs'), (2, NULL, 'x')",
    "CREATE INDEX fw ON s2.film USING gist (c, b)",
    "CREATE TRIGGER tg BEFORE UPDATE OF a ON t FOR EACH ROW WHEN (OLD.a <> NEW.a) EXECUTE FUNCTION tr()",
    "CREATE TABLE s1.m (id int GENERATED BY DEFAULT AS IDENTITY, a pos DEFAULT 3, b text, c int GENERATED ALWAYS AS (f(a)) STORED, m mood, k int NOT NULL DEFAULT 1, PRIMARY KEY (id, k), CHECK (f(a) < 2000)) PARTITION BY RANGE (k)",
    "CREATE TABLE s2.m1 PARTITION OF s1.m FOR VALUES FROM (0) TO (10)",
    "CREATE TABLE m2 PARTITION OF s1.m (b DEFAULT 'two', CHECK (id < 5000)) FOR VALUES FROM (10) TO (20) PARTITION BY LIST (k)",
    "CREATE TABLE m20 PARTITION OF m2 FOR VALUES IN (12)",
    "CREATE TABLE s2.m21 PARTITION OF m2 DEFAULT",
    "CREATE INDEX mi ON s1.m (f(a), b) WHERE m = 'ok'",
    "CREATE TRIGGER mt BEFORE INSERT ON s1.m FOR EACH ROW WHEN (NEW.id > 0) EXECUTE FUNCTION tr()",
    "INSERT INTO s1.m (b, m, k) VALUES ('x', 'ok', 1), ('y', 'sad', 12), ('z', NULL, 13)",
    "CREATE TABLE mr (id int PRIMARY KEY, a int, k int, FOREIGN KEY (a, k) REFERENCES s1.m ON DELETE CASCADE)",
    "INSERT INTO mr VALUES (1, 1, 1)",
    "CREATE TABLE s1.h (id int NOT NULL, a pos DEFAULT 3, b text, c int GENERATED ALWAYS AS (f(a)) STORED, m mood DEFAULT 'sad', k int, CONSTRAINT hc CHECK (f(id) < 2000), CHECK (k < 90) NO INHERIT)",
    "CREATE TABLE s2.h1 (k int, extra text COLLATE s1.ci, id int DEFAULT 5, UNIQUE (id, k)) INHERITS (s1.h)",
    "CREATE TABLE h2 (b text, a pos NOT NULL, w mood, CONSTRAINT hc CHECK (f(id) < 2000), id int NOT NULL)",
    "CREATE TABLE h3 (CHECK (extra <> 'no')) INHERITS (s2.h1, h2)",
    "CREATE INDEX hi ON s2.h1 (f(a), b) WHERE m = 'ok'",
    "INSERT INTO s1.h VALUES (1, 2, 'x', DEFAULT, 'ok', 3)",
    "INSERT INTO s2.h1 (id, k, b, extra) VALUES (2, 7, 'y', 'e')",
    "INSERT INTO h3 (id, b, w, a) VALUES (3, 'z', 'ok', 9)",
    "CREATE VIEW hv AS SELECT id, b, m FROM s1.h WHERE m IS NOT NULL",
    "CREATE TABLE me (id int, k int, a text) PARTITION BY RANGE ((k % 2), upper(a))",
    "CREATE TABLE me1 PARTITION OF me FOR VALUES FROM (0, 'A') TO (1, 'M') PARTITION BY HASH (a)",
    "CREATE TABLE me11 PARTITION OF me1 FOR VALUES WITH (MODULUS 1, REMAINDER 0)",
    "INSERT INTO me VALUES (1, 4, 'b')",
    "CREATE TABLE s1.keyed (id int, a pair, name text, m mood[], k int) PARTITION BY RANGE (a, name COLLATE s1.ci)",
    "CREATE TABLE s2.keyed1 PARTITION OF s1.keyed FOR VALUES FROM ('(1,ok,a)', 'B') TO ('(9,sad,)', 'c') PARTITION BY LIST (m)",
    "CREATE TABLE keyed2 PARTITION OF s2.keyed1 FOR VALUES IN ('{ok,sad}', NULL) PARTITION BY HASH (m, f(k))",
    "CREATE TABLE keyed3 PARTITION OF keyed2 FOR VALUES WITH (MODULUS 1, REMAINDER 0)",
    "INSERT INTO s1.keyed VALUES (1, '(2,sad,x)', 'q', '{ok,sad}', 1), (2, '(1,ok,a)', 'b', NULL, 2)",
    "CREATE TABLE s1.called (id int, a int, m mood) PARTITION BY RANGE (f(a), (m::text::mood))",
    "CREATE TABLE called1 PARTITION OF s1.called FOR VALUES FROM (0, 'sad') TO (5000, 'ok')",
    "INSERT INTO s1.called VALUES (1, 1, 'ok'), (2, 3, 'sad')",
    "CREATE TABLE s1.bill (id int PRIMARY KEY, a money UNIQUE, k xml, b text GENERATED ALWAYS AS (cash_words(a)) STORED, CHECK (a > '-5'))",
    "INSERT INTO s1.bill VALUES (1, 2.5, '<a/>'), (2, NULL, NULL)",
    "CREATE VIEW xv AS SELECT id, xmlelement(name e, xmlattributes(a, id AS n), k) AS k, xmlforest(b, a) AS a FROM s1.bill",
    "CREATE VIEW s1.us AS SELECT id, t.a, u.b, g, r FROM t JOIN s1.u USING (id) NATURAL JOIN (SELECT 1 AS id) q",
    "CREATE VIEW s2.al AS SELECT k.one, two, a FROM t AS k(one, two) JOIN s1.u AS z(one) USING (one)",
    "ALTER VIEW v ALTER COLUMN a SET DEFAULT f(4)",
    "ALTER VIEW v ALTER COLUMN bb SET DEFAULT 'ok'::mood::text",
    "CREATE TABLE s2.mac (id int PRIMARY KEY, a macaddr UNIQUE, b macaddr8 GENERATED ALWAYS AS (a::macaddr8) STORED, CHECK (trunc(a) <> '0:0:0:0:0:0'))",
    "INSERT INTO s2.mac VALUES (1, '08:00:2b:01:02:03'), (2, NULL)",
    "CREATE TABLE s1.place (id int PRIMARY KEY, a point, k polygon, b box GENERATED ALWAYS AS (box(k)) STORED, m circle[], c float8 GENERATED ALWAYS AS (a[0]), CHECK (a <> '(0,0)' OR id > 5))",
    "INSERT INTO s1.place VALUES (1, '(1,2)', '((0,0),(4,0),(0,4))', DEFAULT, '{\"<(1,2),3>\"}'), (2, NULL, NULL, DEFAULT, NULL)",
    "CREATE INDEX place_k ON s1.place USING gist (k, box(a, @@ k))",
    "ALTER TABLE s1.place ADD CONSTRAINT apart EXCLUDE USING gist (b WITH &&, id WITH =)",
    "CREATE INDEX place_far ON s1.place ((a <-> point '(0,0)')) WHERE k @> a",
    "CREATE VIEW placed AS SELECT id, a[1] AS b, @@ k AS c, a <-> lseg(b) AS m FROM s1.place WHERE a << '(9,9)'",
    "CREATE VIEW mw AS SELECT id, a, k, f(a) AS b FROM s1.m WHERE k > 0",
    "CREATE TABLE s1.price (id int, a int4range, k int, PRIMARY KEY (id, a WITHOUT OVERLAPS))",
    "INSERT INTO s1.price VALUES (1, '[1,5)', 1), (1, '[5,9)', 2), (2, '(,)', 3)",
    "CREATE TABLE s2.sale (id int PRIMARY KEY, k int, a int4range, b int4range, FOREIGN KEY (k, PERIOD a) REFERENCES s1.price (id, PERIOD a), UNIQUE (k, b WITHOUT OVERLAPS) DEFERRABLE)",
    "INSERT INTO s2.sale VALUES (1, 1, '[2,8)', '[1,2)'), (2, 2, '(,)', NULL), (3, NULL, NULL, '[1,2)')",
    "CREATE TYPE moods AS RANGE (subtype = mood)",
    "CREATE TYPE s1.posrange AS RANGE (subtype = pos, multirange_type_name = s2.posits)",
    "CREATE TYPE s2.names AS RANGE (subtype = text, collation = s1.ci)",
    "CREATE TYPE pairrange AS RANGE (subtype = pair)",
    "CREATE TABLE s2.own (id int PRIMARY KEY, a s1.posrange DEFAULT s1.posrange(1, 9), m moods UNIQUE, b s2.posits GENERATED ALWAYS AS (s2.posits(a)) STORED, k s2.names[], c pairrange, CHECK (m <> '[ok,happy)'), CHECK (a && s1.posrange(1, 900)), EXCLUDE USING gist (c WITH &&))",
    "INSERT INTO s2.own (id, m, k, c) VALUES (1, '[sad,ok]', ARRAY[s2.names('a', 'B')], '[\"(1,ok,a)\",\"(2,ok,)\")'), (2, NULL, NULL, NULL)",
    "CREATE INDEX og ON s2.own USING gist (a)",
    "CREATE INDEX oe ON s2.own ((moods('sad', upper(m))), (upper(k[1]))) WHERE k[1] <> s2.names('x', 'y')",
    "CREATE VIEW s1.ov AS SELECT id, moods('sad', 'ok', '[]') * m AS m, a, s1.posrange(lower(a), 7) AS b, unnest(b) AS c, (lower(c)).s FROM s2.own WHERE m <> '[ok,ok]' OR id > 0",
    "CREATE FUNCTION span(x int) RETURNS s1.posrange LANGUAGE sql IMMUTABLE AS 'SELECT s1.posrange(x, x + 1)'",
    "CREATE TEXT SEARCH DICTIONARY s1.swap (TEMPLATE = synonym, SynonymList = 'ok fine, sad blue')",
    "CREATE TEXT SEARCH DICTIONARY few (TEMPLATE = simple, StopWordList = 'the, x')",
    "CREATE TEXT SEARCH DICTIONARY s2.phrases (TEMPLATE = thesaurus, ThesaurusList = 'big cat : lion', Dictionary = few)",
    "CREATE TEXT SEARCH DICTIONARY s1.forms (TEMPLATE = ispell, DictList = 'dog/S', AffList = 'SFX S Y 1\nSFX S 0 s .')",
    "CREATE TEXT SEARCH CONFIGURATION s1.tc (COPY = english)",
    "ALTER TEXT SEARCH CONFIGURATION s1.tc ALTER MAPPING FOR asciiword WITH s2.phrases, s1.swap, s1.forms, few",
    "CREATE TEXT SEARCH CONFIGURATION tc (COPY = s1.tc)",
    "CREATE TABLE s2.txt (id int PRIMARY KEY, a regconfig DEFAULT 's1.tc', b text CHECK (NOT to_tsvector('tc', b) @@ 'never'), c tsvector GENERATED ALWAYS AS (to_tsvector('s1.tc', b)) STORED, k regdictionary)",
    "INSERT INTO s2.txt VALUES (1, 's1.tc', 'the big cat'), (2, 'simple', 'ok sad'), (3, 'tc', NULL)",
    "CREATE INDEX tx ON s2.txt USING gin (to_tsvector(a, b), c)",
    "CREATE INDEX ty ON t (length(to_tsvector('tc', b))) WHERE ts_lexize('few', b) IS NOT NULL",
    "CREATE VIEW s1.tw AS SELECT id, to_tsvector('s1.tc', b) @@ to_tsquery('public.tc', 'lion') AS a, ts_headline('tc', b, to_tsquery('cat')) AS b, ts_lexize('s1.swap', 'ok') AS c FROM s2.txt",
];

/// `{t}` tabela, `{v}` widok, `{r}` dowolna relacja, `{c}` kolumna, `{n}` nowa nazwa, `{s}` schemat, `{f}` funkcja, `{e}` typ, `{d}` domena,
/// `{q}` sekwencja, `{y}` typ kolumny, `{x}` wyrażenie z kolumnami, `{j}` konfiguracja i `{p}` słownik pełnego tekstu, `{b}` warunek, `{k}` CASCADE albo nic.
const CHANGES: &[&str] = &[
    "ALTER TABLE {t} RENAME TO {n}",
    "ALTER TABLE {t} RENAME COLUMN {c} TO {c}",
    "ALTER TABLE {t} RENAME COLUMN {c} TO {c}",
    "ALTER TABLE {t} SET SCHEMA {s}",
    "ALTER TABLE {t} ADD COLUMN {c} {y}",
    "ALTER TABLE {t} ADD COLUMN {c} {y} DEFAULT {x}",
    "ALTER TABLE {t} ADD COLUMN {c} int GENERATED ALWAYS AS ({x}) STORED",
    "ALTER TABLE {t} ADD COLUMN {c} int GENERATED ALWAYS AS ({x}) VIRTUAL",
    "ALTER TABLE {t} ADD COLUMN {c} int GENERATED ALWAYS AS (id + 1)",
    "ALTER TABLE {t} ALTER COLUMN {c} SET EXPRESSION AS (id * 2)",
    "ALTER TABLE {t} DROP COLUMN {c}{k}",
    "ALTER TABLE {t} ALTER COLUMN {c} TYPE {y}",
    "ALTER TABLE {t} ALTER COLUMN {c} TYPE {y} USING {x}",
    "ALTER TABLE {t} ALTER COLUMN {c} SET DEFAULT {x}",
    "ALTER TABLE {t} ALTER COLUMN {c} DROP DEFAULT",
    "ALTER TABLE {t} ALTER COLUMN {c} SET NOT NULL",
    "ALTER TABLE {t} ADD CHECK ({b})",
    "ALTER TABLE {t} ADD UNIQUE ({c})",
    "ALTER TABLE {t} ADD UNIQUE NULLS NOT DISTINCT ({c}, id)",
    "ALTER TABLE {t} ADD FOREIGN KEY ({c}) REFERENCES {t} ({c}) ON DELETE CASCADE",
    "ALTER TABLE {t} DROP CONSTRAINT {n}{k}",
    "CREATE INDEX {n} ON {t} ({c})",
    "CREATE INDEX ON {t} (({x})) WHERE {b}",
    "CREATE UNIQUE INDEX ON {t} ({c}, id) INCLUDE ({c})",
    "DROP INDEX {n}",
    "DROP TABLE {t}{k}",
    "CREATE TABLE {s}.{n} (id int PRIMARY KEY, {c} {y}, {c} {y}, CHECK ({b}))",
    "CREATE TABLE {s}.{n} AS SELECT * FROM {r}",
    "CREATE TABLE {s}.{n} (LIKE {r} INCLUDING ALL)",
    "CREATE TABLE {s}.{n} (extra int, LIKE {r} INCLUDING ALL EXCLUDING GENERATED EXCLUDING IDENTITY)",
    "CREATE VIEW {s}.{n} AS SELECT * FROM {r}",
    "CREATE VIEW {s}.{n} AS SELECT id, {c} FROM {t} GROUP BY id",
    "ALTER TABLE t DROP CONSTRAINT t_pkey{k}",
    "CREATE VIEW {s}.{n} AS SELECT {x} AS a, x.* FROM {t} x WHERE {b}",
    "CREATE VIEW {s}.{n} AS SELECT x.id, y.{c} FROM {r} x JOIN {r} y USING (id)",
    "CREATE VIEW {s}.{n} AS SELECT to_jsonb(x) AS a, (x).{c}, (x.*) IS NULL AS b FROM {r} x",
    "CREATE VIEW {s}.{n} AS SELECT (q.w).id, (q.w).{c}, q.n FROM (SELECT x AS w, count(*) AS n FROM {r} x GROUP BY x) q",
    "CREATE VIEW {s}.{n} AS SELECT * FROM {r} x NATURAL JOIN {r} y",
    "CREATE VIEW {s}.{n} AS SELECT * FROM {r} NATURAL LEFT JOIN (SELECT id, {c} FROM {r} z) y",
    "CREATE VIEW {s}.{n} AS SELECT x.{c}, y.k1, id FROM {r} AS x JOIN {r} AS y(k1, k2) USING ({c})",
    "CREATE VIEW {s}.{n} AS SELECT x.*, k1 FROM {r} x JOIN {t} AS y(id, k1) USING (id) JOIN {t} z USING (id)",
    "CREATE RECURSIVE VIEW {s}.{n} (id, a) AS SELECT id, 1 FROM {r} UNION SELECT q.id, a + 1 FROM {n} q JOIN {r} USING (id) WHERE a < 3",
    "CREATE OR REPLACE VIEW {v} AS SELECT * FROM {r}",
    "ALTER VIEW {v} ALTER COLUMN {c} SET DEFAULT {x0}",
    "ALTER VIEW {v} ALTER COLUMN {c} SET DEFAULT {x0}",
    "ALTER VIEW {v} ALTER COLUMN {c} SET DEFAULT nextval('{q}')",
    "ALTER VIEW {v} ALTER {c} DROP DEFAULT",
    "INSERT INTO {v} (id) VALUES (21)",
    "ALTER TABLE {t} ADD UNIQUE USING INDEX {n}",
    "ALTER TABLE {t} ADD CONSTRAINT {n} UNIQUE USING INDEX {n} DEFERRABLE",
    "ALTER TABLE {t} ADD CONSTRAINT {n} PRIMARY KEY USING INDEX {n}",
    "CREATE UNIQUE INDEX {n} ON {t} (id)",
    "CREATE UNIQUE INDEX {n} ON {t} ({c}, id)",
    "CREATE MATERIALIZED VIEW {s}.{n} AS SELECT {x} AS z, count(*) AS n FROM {t} GROUP BY 1",
    "DROP VIEW {v}{k}",
    "DROP MATERIALIZED VIEW {v}{k}",
    "ALTER VIEW {v} RENAME TO {n}",
    "ALTER VIEW {v} SET SCHEMA {s}",
    "ALTER MATERIALIZED VIEW {v} RENAME TO {n}",
    "ALTER MATERIALIZED VIEW {v} SET SCHEMA {s}",
    "ALTER TYPE {e} RENAME TO {n}",
    "ALTER TYPE {e} SET SCHEMA {s}",
    "ALTER TYPE {e} RENAME VALUE '{l}' TO '{l}'",
    "ALTER TYPE {e} ADD VALUE '{l}' BEFORE '{l}'",
    "DROP TYPE {e}{k}",
    "CREATE TYPE {s}.{n} AS ENUM ('ok', 'sad', 'it''s')",
    "ALTER TYPE {o} RENAME TO {n}",
    "ALTER TYPE {o} SET SCHEMA {s}",
    "ALTER TYPE {o} RENAME ATTRIBUTE {i} TO {i}",
    "ALTER TYPE {o} RENAME ATTRIBUTE {i} TO {i}",
    "ALTER TYPE {o} ADD ATTRIBUTE {i} {y}",
    "ALTER TYPE {o} ADD ATTRIBUTE {i} {o}[]",
    "ALTER TYPE {o} DROP ATTRIBUTE {i}{k}",
    "ALTER TYPE {o} ALTER ATTRIBUTE {i} TYPE {y}",
    "CREATE TYPE {s}.{n} AS ({i} {y}, list {o}[])",
    "ALTER TYPE {w} RENAME TO {n}",
    "ALTER TYPE {w} SET SCHEMA {s}",
    "ALTER TYPE {w} OWNER TO other",
    "DROP TYPE {w}{k}",
    "COMMENT ON TYPE {w} IS 'w'",
    "REVOKE USAGE ON TYPE {w} FROM PUBLIC",
    "CREATE TYPE {s}.{n} AS RANGE (subtype = {y})",
    "CREATE TYPE {s}.{n} AS RANGE (subtype = {y}, multirange_type_name = {s}.{n})",
    "CREATE VIEW {s}.{n} AS SELECT id, {w}(id, id + 9) AS a, '[1,2)'::{w} AS b FROM {t}",
    "CREATE VIEW {s}.{n} AS SELECT * FROM {w}(3, 4) x",
    "CREATE INDEX ON {t} (({w}(id, 90)))",
    "ALTER TABLE {t} ADD CHECK ({w}(id, 9000) IS NOT NULL)",
    "ALTER TABLE {t} ADD COLUMN {c} {w} DEFAULT {w}(1, 2)",
    "ALTER TABLE {t} ADD COLUMN {c} {w}[]",
    "ALTER TABLE {t} ADD EXCLUDE USING gist (a WITH &&)",
    "INSERT INTO s2.own (id, m) VALUES (50, moods('{l}', NULL)) ON CONFLICT DO NOTHING",
    "CREATE FUNCTION {s}.{n}(x int, y int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + y'",
    "CREATE DOMAIN {s}.{n} AS {w} CHECK (NOT isempty(VALUE))",
    "ALTER FUNCTION span(int) SET SCHEMA {s}",
    "DROP TYPE {o}{k}",
    "COMMENT ON COLUMN {o}.{i} IS 'i'",
    "UPDATE s1.pairs SET a.{i} = NULL, b.one.{i} = '5'",
    "INSERT INTO s1.pairs (id, a.{i}, b.one.{i}, a.p) VALUES (77, '5', 'ok', 3) ON CONFLICT DO NOTHING",
    "INSERT INTO s1.pairs (id, a.{i}, b.list[2].{i}) SELECT max(id) + 1, 'ok', '7' FROM s1.pairs",
    "CREATE VIEW {s}.{n} AS SELECT (a).{i}, id FROM s1.pairs WHERE (b).one.{i} IS NULL",
    "ALTER TABLE s1.pairs ADD CHECK ((a).{i} IS NOT NULL OR id > 0)",
    "CREATE INDEX {n} ON s1.pairs (((a).{i}))",
    "ALTER FUNCTION mk(int) SET SCHEMA {s}",
    "ALTER DOMAIN {d} RENAME TO {n}",
    "ALTER DOMAIN {d} SET SCHEMA {s}",
    "ALTER DOMAIN {d} ADD CHECK (f(VALUE) < 1000)",
    "ALTER DOMAIN {d} SET DEFAULT 3",
    "DROP DOMAIN {d}{k}",
    "CREATE DOMAIN {s}.{n} AS int DEFAULT 4 CHECK (VALUE < 100)",
    "CREATE OR REPLACE FUNCTION {f}(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * 3'",
    "CREATE FUNCTION {s}.{n}(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 7'",
    "CREATE FUNCTION {s}.f(x bigint) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x - 7'",
    "ALTER FUNCTION {f}(int) RENAME TO {n}",
    "ALTER FUNCTION {f}(int) SET SCHEMA {s}",
    "ALTER FUNCTION tr() SET SCHEMA {s}",
    "CREATE VIEW {s}.{n} AS SELECT {g}(id) AS x, s1.moods(m), put(a, b), f(a) FROM t GROUP BY a, b",
    "CREATE VIEW {s}.{n} AS SELECT put(a, 1) AS x, {g}(a) OVER (ORDER BY id) FROM t",
    "CREATE OR REPLACE AGGREGATE {g}(int) (SFUNC = add2, STYPE = int, INITCOND = 7)",
    "CREATE AGGREGATE {s}.{n}(int) (SFUNC = {f}, STYPE = int)",
    "CREATE AGGREGATE {s}.{n}(int) (SFUNC = add2, STYPE = {d}, FINALFUNC = {f})",
    "ALTER AGGREGATE {g}(int) SET SCHEMA {s}",
    "ALTER AGGREGATE {g}(int) RENAME TO {n}",
    "ALTER ROUTINE tr() RENAME TO {n}",
    "ALTER FUNCTION rows_of() RENAME TO {n}",
    "CREATE VIEW {s}.{n} AS SELECT * FROM {f}(3) CROSS JOIN (SELECT {f}(4), {g}(id)::text AS y FROM t) q",
    "CREATE VIEW {s}.{n} AS SELECT * FROM {f}(3) WITH ORDINALITY",
    "CREATE VIEW {s}.{n} AS SELECT x FROM {f}(1) x, ROWS FROM ({f}(1), s1.g(2)) z",
    "COMMENT ON AGGREGATE {g}(int) IS 'agg'",
    "DROP AGGREGATE {g}(int){k}",
    "CREATE TEXT SEARCH CONFIGURATION {s}.{n} (COPY = {j})",
    "CREATE TEXT SEARCH CONFIGURATION {s}.{n} (PARSER = default)",
    "ALTER TEXT SEARCH CONFIGURATION {j} ALTER MAPPING FOR asciiword, word WITH {p}, simple",
    "ALTER TEXT SEARCH CONFIGURATION {j} ADD MAPPING FOR asciiword WITH {p}",
    "ALTER TEXT SEARCH CONFIGURATION {j} ALTER MAPPING REPLACE {p} WITH {p}",
    "ALTER TEXT SEARCH CONFIGURATION {j} DROP MAPPING IF EXISTS FOR asciiword",
    "ALTER TEXT SEARCH CONFIGURATION {j} RENAME TO {n}",
    "ALTER TEXT SEARCH CONFIGURATION {j} SET SCHEMA {s}",
    "COMMENT ON TEXT SEARCH CONFIGURATION {j} IS 'words'",
    "DROP TEXT SEARCH CONFIGURATION {j}{k}",
    "CREATE TEXT SEARCH DICTIONARY {s}.{n} (TEMPLATE = simple, StopWordList = '{l}')",
    "CREATE TEXT SEARCH DICTIONARY {s}.{n} (TEMPLATE = thesaurus, ThesaurusList = '{l} : big', Dictionary = {p})",
    "CREATE TEXT SEARCH DICTIONARY {s}.{n} (TEMPLATE = ispell, DictList = '{l}/S', AffList = 'SFX S Y 1\nSFX S 0 s .')",
    "ALTER TEXT SEARCH DICTIONARY {p} (DictList = '{l}/S\ncat/S')",
    "ALTER TEXT SEARCH DICTIONARY {p} (StopWordList = '{l}, cat')",
    "ALTER TEXT SEARCH DICTIONARY {p} (SynonymList = 'cat {l}')",
    "ALTER TEXT SEARCH DICTIONARY {p} RENAME TO {n}",
    "ALTER TEXT SEARCH DICTIONARY {p} SET SCHEMA {s}",
    "COMMENT ON TEXT SEARCH DICTIONARY {p} IS 'a list'",
    "DROP TEXT SEARCH DICTIONARY {p}{k}",
    "ALTER TABLE {t} ADD COLUMN {c} regconfig DEFAULT '{j}'",
    "ALTER TABLE {t} ADD CHECK (NOT to_tsvector('{j}', {c}::text) @@ to_tsquery('{j}', 'never'))",
    "ALTER TABLE {t} ADD COLUMN {c} tsvector GENERATED ALWAYS AS (to_tsvector('{j}', id::text)) STORED",
    "CREATE INDEX ON {t} (to_tsvector('{j}', {c}::text)) WHERE ts_lexize('{p}', 'ok') <> ARRAY['ok']",
    "CREATE VIEW {s}.{n} AS SELECT id, to_tsvector('{j}', b) AS a, d.alias FROM t, ts_debug('{j}', b) d WHERE ts_lexize('{p}', 'x') IS NOT NULL",
    "CREATE EXTENSION {a} SCHEMA {s}",
    "CREATE EXTENSION IF NOT EXISTS {a}",
    "ALTER EXTENSION {a} SET SCHEMA {s}",
    "COMMENT ON EXTENSION {a} IS 'ext'",
    "DROP EXTENSION {a}{k}",
    "ALTER FUNCTION {u} SET SCHEMA {s}",
    "ALTER FUNCTION {u} RENAME TO {n}",
    "DROP FUNCTION {u}{k}",
    "CREATE FUNCTION {s}.levenshtein(text, int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT $2'",
    "CREATE OPERATOR {s}.{z} (LEFTARG = text, RIGHTARG = text, FUNCTION = {u})",
    "ALTER TABLE {t} ADD CHECK (coalesce({u}(b::text, 'x')::text, 'x') <> 'never')",
    "ALTER TABLE {t} ADD COLUMN {c} text GENERATED ALWAYS AS (coalesce({u}(id::text, 'x')::text, 'x')) STORED",
    "ALTER TABLE {t} ADD COLUMN {c} uuid DEFAULT {u}()",
    "CREATE INDEX ON {t} (({u}(id::text, 'x')))",
    "CREATE INDEX ON {t} (({u}(id::text)))",
    "CREATE VIEW {s}.{n} AS SELECT id, {u}(b, 'x') AS a, {u}() AS b FROM t",
    "CREATE VIEW {s}.{n} AS SELECT id, {u}(b) AS a FROM t",
    "CREATE VIEW {s}.{n} AS SELECT * FROM {u}('SELECT id, id, id FROM public.t') AS c(a int, b int)",
    "CREATE TABLE {s}.{n} (id int, x tablefunc_crosstab_2)",
    "CREATE TEXT SEARCH DICTIONARY {s}.{n} (TEMPLATE = {s}.unaccent, RuleList = 'a b')",
    "CREATE VIEW {s}.{n} AS SELECT id, {u}(b, 'x') FROM t",
    "CREATE FUNCTION {s}.{n}(x text DEFAULT {u}('Anna')) RETURNS text LANGUAGE sql AS 'SELECT x'",
    "CREATE OPERATOR {s}.{z} (LEFTARG = int, RIGHTARG = int, FUNCTION = add2, COMMUTATOR = ===)",
    "CREATE OPERATOR {s}.{z} (LEFTARG = int, RIGHTARG = int, FUNCTION = {f}, COMMUTATOR = OPERATOR({s}.{z}))",
    "CREATE OPERATOR {s}.{z} (RIGHTARG = int, FUNCTION = {f})",
    "CREATE OPERATOR {s}.{z} (LEFTARG = {y}, RIGHTARG = {y}, FUNCTION = {f})",
    "ALTER OPERATOR {h} SET SCHEMA {s}",
    "ALTER OPERATOR {h} SET (RESTRICT = eqsel, JOIN = NONE)",
    "COMMENT ON OPERATOR {h} IS 'op'",
    "DROP OPERATOR {h}{k}",
    "CREATE OR REPLACE VIEW {s}.{n} AS SELECT id, id <+> 1 AS a, OPERATOR(s1.@+) id AS b FROM t",
    "DROP FUNCTION add2(int, int){k}",
    "ALTER FUNCTION add2(int, int) SET SCHEMA {s}",
    "ALTER FUNCTION add2(int, int) RENAME TO {n}",
    "DROP FUNCTION {f}(int){k}",
    "ALTER SEQUENCE {q} RENAME TO {n}",
    "ALTER SEQUENCE {q} SET SCHEMA {s}",
    "DROP SEQUENCE {q}{k}",
    "CREATE SEQUENCE {s}.{n}",
    "ALTER SCHEMA {s} RENAME TO s3",
    "ALTER SCHEMA s3 RENAME TO {s}",
    "CREATE SCHEMA {s}",
    "DROP SCHEMA {s}{k}",
    "CREATE TRIGGER {n} BEFORE INSERT OR UPDATE OF {c} ON {t} FOR EACH ROW WHEN (NEW.{c} IS NOT NULL) EXECUTE FUNCTION tr()",
    "CREATE TRIGGER {n} BEFORE UPDATE ON {t} FOR EACH ROW WHEN (OLD.* IS DISTINCT FROM NEW.*) EXECUTE FUNCTION tr()",
    "ALTER TRIGGER tg ON {t} RENAME TO {n}",
    "DROP TRIGGER tg ON {t}",
    "CREATE TRIGGER {n} INSTEAD OF UPDATE ON {v} FOR EACH ROW EXECUTE FUNCTION ins()",
    "ALTER FUNCTION ins() SET SCHEMA {s}",
    "ALTER TRIGGER vt ON {v} RENAME TO {n}",
    "ALTER TABLE {t} DISABLE TRIGGER ALL",
    "ALTER COLLATION {s}.ci SET SCHEMA {s}",
    "DROP COLLATION {s}.ci{k}",
    "ALTER TABLE {t} ALTER COLUMN {c} TYPE text COLLATE s1.ci",
    "ALTER TABLE {t} ALTER COLUMN {c} DROP NOT NULL",
    "ALTER TABLE {t} ADD COLUMN {c} {y}[]",
    "ALTER TABLE {t} DROP CONSTRAINT k_pkey{k}",
    "ALTER TABLE {t} ADD PRIMARY KEY (id)",
    "ALTER TABLE {t} ALTER COLUMN {c} DROP EXPRESSION",
    "ALTER TABLE {t} ALTER COLUMN {c} ADD GENERATED ALWAYS AS IDENTITY",
    "ALTER TABLE {t} RENAME CONSTRAINT t_a_check TO {n}",
    "ALTER INDEX {n} RENAME TO {n}",
    "CREATE SEQUENCE {s}.{n} OWNED BY {t}.{c}",
    "ALTER SEQUENCE {q} OWNED BY {t}.{c}",
    "ALTER SEQUENCE {q} OWNED BY {t}.{c}",
    "ALTER SEQUENCE {q} OWNED BY NONE",
    "ALTER TABLE {t} ALTER COLUMN {c} SET DEFAULT nextval('{q}')",
    "ALTER TABLE {t} ALTER COLUMN {c} DROP DEFAULT",
    "ALTER TABLE {t} ALTER COLUMN {c} ADD GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME {s}.{n} START 5)",
    "ALTER TABLE {t} ADD CONSTRAINT {n} CHECK ({b}) NOT VALID",
    "ALTER TABLE {t} VALIDATE CONSTRAINT {n}",
    "CREATE INDEX {n} ON {t} USING hash ({c})",
    "CREATE INDEX {n} ON {t} USING gist ({c})",
    "CREATE INDEX {n} ON {t} USING gin ({c}, id, ({x}))",
    "CREATE INDEX {n} ON {t} USING gin (({x}::text) gin_trgm_ops, {c})",
    "CREATE INDEX {n} ON {t} USING gist ({c} gist_trgm_ops) WHERE ({b})",
    "CREATE INDEX {n} ON {t} USING gin ({c} gin_hstore_ops)",
    "CREATE INDEX {n} ON {t} USING gist ({c} gist_hstore_ops) WHERE ({b})",
    "CREATE INDEX {n} ON {t} USING gist ({c} gist_ltree_ops) WHERE ({b})",
    "CREATE INDEX {n} ON {t} USING gist ({c} gist__ltree_ops) WHERE ({b})",
    "ALTER TABLE {t} ADD CHECK ({c}::text OPERATOR({s}.<->) 'x' >= 0)",
    "CREATE VIEW {s}.{n} AS SELECT id, {c}::text OPERATOR({s}.<->) 'x' AS a FROM {t} WHERE {c}::text OPERATOR({s}.%) 'sad'",
    "ALTER TABLE {t} ADD CONSTRAINT {n} EXCLUDE USING gist ({c} WITH =, id WITH <>)",
    "ALTER TABLE {t} ADD CONSTRAINT {n} EXCLUDE USING gist (point(id, 1) WITH ~=, {c} WITH &&) WHERE ({b})",
    "CREATE INDEX {n} ON {t} USING gist (point(id, 2), {c})",
    "ALTER TABLE {t} ADD EXCLUDE USING gist (int4range(id, id + 1) WITH &&, ({x}) WITH =) WHERE ({b}) DEFERRABLE",
    "CREATE INDEX {n} ON {t} ({c} text_pattern_ops)",
    "ALTER TABLE {t} ADD UNIQUE (id, {c} WITHOUT OVERLAPS)",
    "ALTER TABLE {t} ADD PRIMARY KEY ({c}, a WITHOUT OVERLAPS)",
    "ALTER TABLE {t} ADD FOREIGN KEY ({c}, PERIOD a) REFERENCES s1.price",
    "ALTER TABLE s2.sale ADD FOREIGN KEY (k, PERIOD b) REFERENCES {t} NOT VALID",
    "CREATE FUNCTION {s}.{n}(x int) RETURNS int IMMUTABLE RETURN x + 9",
    "ALTER DOMAIN {d} DROP CONSTRAINT pos_check",
    "ALTER DOMAIN {d} SET NOT NULL",
    "CREATE DOMAIN {s}.{n} AS {d} CHECK (VALUE <> 50)",
    "CREATE DOMAIN {s}.{n} AS {e} DEFAULT 'ok' CHECK (VALUE <> 'happy')",
    "CREATE TEMP TABLE {n} (id {d}, m {e} DEFAULT 'ok', c int DEFAULT f(2))",
    "CREATE TEMP VIEW {n} AS SELECT * FROM {r}",
    "TRUNCATE {t} CASCADE",
    "REINDEX TABLE {t}",
    "CREATE OR REPLACE FUNCTION tr() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.a := f(NEW.id); RETURN NEW; END $$",
    "INSERT INTO {t} SELECT * FROM {t} ON CONFLICT DO NOTHING",
    "COMMENT ON COLUMN {t}.{c} IS 'c'",
    "COMMENT ON VIEW {v} IS 'v'",
    "INSERT INTO {t} (id, {c}) VALUES (9, {x0})",
    "INSERT INTO {t} (id) VALUES (10), (11)",
    "UPDATE {t} SET {c} = DEFAULT",
    "UPDATE {t} SET {c} = {x}",
    "DELETE FROM {t} WHERE {b}",
    "REFRESH MATERIALIZED VIEW {v}",
    "GRANT SELECT, UPDATE ({c}), INSERT (id, {c}) ON {r} TO other",
    "GRANT ALL ON {t}, {v} TO other WITH GRANT OPTION",
    "REVOKE ALL ON {r} FROM other, PUBLIC",
    "GRANT SELECT ON ALL TABLES IN SCHEMA {s} TO PUBLIC",
    "GRANT CREATE, USAGE ON SCHEMA {s} TO other",
    "REVOKE EXECUTE ON FUNCTION {f}(int) FROM PUBLIC",
    "REVOKE USAGE ON TYPE {e}, {o}, {d} FROM PUBLIC",
    "GRANT USAGE ON SEQUENCE {q} TO other",
    "ALTER TABLE {t} OWNER TO other",
    "ALTER FUNCTION {f}(int) OWNER TO other",
    "ALTER TYPE {e} OWNER TO other",
    "ALTER DOMAIN {d} OWNER TO other",
    "ALTER SEQUENCE {q} OWNER TO other",
    "ALTER SCHEMA {s} OWNER TO other",
    "ALTER DEFAULT PRIVILEGES GRANT SELECT, DELETE ON TABLES TO other",
    "ALTER DEFAULT PRIVILEGES IN SCHEMA {s} GRANT INSERT ON TABLES TO PUBLIC",
    "ALTER DEFAULT PRIVILEGES IN SCHEMA {s} GRANT USAGE ON SEQUENCES TO other WITH GRANT OPTION",
    "ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC",
    "ALTER DEFAULT PRIVILEGES REVOKE ALL ON TABLES FROM other",
    "REASSIGN OWNED BY other TO dev",
    "DROP OWNED BY other{k}",
    "ALTER FUNCTION {f}(int) SECURITY DEFINER",
    "ALTER FUNCTION {f}(int) SECURITY INVOKER STRICT",
    "ALTER FUNCTION {f}(int) CALLED ON NULL INPUT",
    "ALTER FUNCTION {f}(int) VOLATILE",
    "ALTER FUNCTION {f}(int) IMMUTABLE",
    "ALTER VIEW {v} SET (security_invoker = true)",
    "ALTER VIEW {v} RESET (security_invoker, check_option)",
    "ALTER VIEW {v} SET (check_option = local)",
    "CREATE VIEW {s}.{n} WITH (security_invoker) AS SELECT * FROM {r}",
    "CREATE POLICY p1 ON {t} USING ({b})",
    "CREATE POLICY p2 ON {t} AS RESTRICTIVE FOR UPDATE TO other, dev USING ({c} IS NOT NULL) WITH CHECK ({b})",
    "CREATE POLICY p3 ON {t} FOR SELECT TO PUBLIC USING (EXISTS (SELECT 1 FROM {r} x WHERE x.id = {f}(1)))",
    "CREATE POLICY {n} ON {t} FOR INSERT WITH CHECK ({b} OR current_user = 'other')",
    "ALTER POLICY p1 ON {t} TO dev USING ({c} IS NULL) WITH CHECK (id > 0)",
    "ALTER POLICY p1 ON {t} RENAME TO p2",
    "DROP POLICY p1 ON {t}",
    "DROP POLICY IF EXISTS p2 ON {t}",
    "COMMENT ON POLICY p1 ON {t} IS 'p'",
    "ALTER TABLE {t} ENABLE ROW LEVEL SECURITY",
    "ALTER TABLE {t} DISABLE ROW LEVEL SECURITY",
    "ALTER TABLE {t} ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY",
    "ALTER TABLE {t} NO FORCE ROW LEVEL SECURITY",
    "CREATE TABLE {s}.{n} PARTITION OF {t} DEFAULT",
    "CREATE TABLE {s}.{n} PARTITION OF {t} FOR VALUES FROM (20) TO (30)",
    "CREATE TABLE {s}.{n} PARTITION OF {t} FOR VALUES IN (5, 6) PARTITION BY HASH (id)",
    "CREATE TABLE {s}.{n} PARTITION OF {t} FOR VALUES WITH (MODULUS 2, REMAINDER 1)",
    "CREATE TABLE {s}.{n} (LIKE {t}) PARTITION BY LIST ({c})",
    "CREATE TABLE {s}.{n} (id int, k int, a {y}, b int DEFAULT f(1), PRIMARY KEY (id, k)) PARTITION BY HASH (k, ({x}))",
    "ALTER TABLE {t} DETACH PARTITION {t}",
    "ALTER TABLE s1.m DETACH PARTITION s2.m1",
    "ALTER TABLE s1.m ATTACH PARTITION s2.m1 FOR VALUES FROM (0) TO (10)",
    "ALTER TABLE s1.m DETACH PARTITION m2",
    "ALTER TABLE s1.m ATTACH PARTITION m2 FOR VALUES FROM (10) TO (20)",
    "ALTER TABLE {t} ATTACH PARTITION {t} DEFAULT",
    "CREATE TABLE {s}.{n} () INHERITS ({t})",
    "CREATE TABLE {s}.{n} ({c} {y}, more int DEFAULT f(2)) INHERITS ({t}, {t})",
    "CREATE TABLE {s}.{n} (z int, CHECK (z > 0)) INHERITS (s1.h)",
    "ALTER TABLE {t} INHERIT {t}",
    "ALTER TABLE {t} NO INHERIT {t}",
    "ALTER TABLE h2 INHERIT s1.h",
    "ALTER TABLE h3 NO INHERIT h2",
    "ALTER TABLE h3 INHERIT h2",
    "ALTER TABLE s2.h1 NO INHERIT s1.h",
    "ALTER TABLE s2.h1 INHERIT s1.h",
    "ALTER TABLE s1.h ADD COLUMN {c} {y}",
    "ALTER TABLE s1.h ADD COLUMN {n} int DEFAULT 4 NOT NULL CHECK ({n} > 3)",
    "ALTER TABLE s1.h ADD CONSTRAINT {n} CHECK ({b})",
    "ALTER TABLE ONLY s1.h ADD CHECK ({b}) NO INHERIT",
    "ALTER TABLE s1.h DROP COLUMN {c}{k}",
    "ALTER TABLE ONLY s1.h DROP COLUMN {c}{k}",
    "ALTER TABLE h2 DROP COLUMN {c}{k}",
    "ALTER TABLE s1.h RENAME COLUMN {c} TO {c}",
    "ALTER TABLE s1.h ALTER COLUMN {c} TYPE {y}",
    "ALTER TABLE s1.h ALTER COLUMN {c} SET NOT NULL",
    "ALTER TABLE s1.h ALTER COLUMN {c} DROP NOT NULL",
    "ALTER TABLE s1.h ALTER COLUMN {c} SET DEFAULT {x}",
    "ALTER TABLE s1.h ALTER COLUMN c DROP EXPRESSION",
    "ALTER TABLE s1.h DROP CONSTRAINT hc",
    "ALTER TABLE ONLY s1.h DROP CONSTRAINT hc",
    "ALTER TABLE s1.h RENAME CONSTRAINT hc TO {n}",
    "ALTER TABLE s1.h SET SCHEMA {s}",
    "ALTER TABLE s1.h RENAME TO {n}",
    "UPDATE s1.h SET b = 'u', a = 4",
    "ALTER TABLE ONLY {t} ADD UNIQUE ({c}, k)",
    "CREATE INDEX {n} ON ONLY {t} ({c})",
    "ALTER INDEX {n} ATTACH PARTITION {n}",
    "ALTER TABLE s1.m ADD CONSTRAINT {n} CHECK ({b})",
    "ALTER TABLE s1.m ADD FOREIGN KEY ({c}) REFERENCES {t}",
    "ALTER TABLE s1.m ADD COLUMN {c} {y}",
    "ALTER TABLE s1.m DROP COLUMN {c}{k}",
    "ALTER TABLE s1.m RENAME COLUMN {c} TO {c}",
    "ALTER TABLE s1.m ALTER COLUMN {c} TYPE {y}",
    "ALTER TABLE s1.m SET SCHEMA {s}",
    "ALTER TABLE s1.m DROP CONSTRAINT {n}{k}",
    "INSERT INTO s1.m (b, k) VALUES ('q', 2), ('r', 14)",
    "UPDATE s1.m SET k = 12, b = 'moved' WHERE k = 1",
    "SET search_path = {s}, public",
    "SET search_path = {s}",
    "RESET search_path",
];

/// Pierwsza kolumna każdego wiersza.
fn column(s: &Session, sql: &str) -> Vec<String> {
    s.query(sql, &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect()
}

struct Names { tables: Vec<String>, views: Vec<String>, functions: Vec<String>, aggregates: Vec<String>, composites: Vec<String>, enums: Vec<String>, domains: Vec<String>, sequences: Vec<String>, ranges: Vec<String>, operators: Vec<String>, configs: Vec<String>, dictionaries: Vec<String>, natives: Vec<String> }

fn names(s: &Session) -> Names {
    let list = |sql: &str| column(s, sql);
    let user = "NOT IN ('information_schema', 'pg_catalog')";
    Names {
        tables: list(&format!("SELECT table_schema || '.' || quote FROM (SELECT table_schema, table_name AS quote FROM information_schema.tables WHERE table_type = 'BASE TABLE' AND table_schema {user}) x ORDER BY 1")),
        views: list(&format!("SELECT table_schema || '.' || table_name FROM information_schema.views WHERE table_schema {user} ORDER BY 1")),
        functions: list(&format!("SELECT routine_schema || '.' || routine_name FROM information_schema.routines WHERE routine_schema {user} AND data_type = 'integer' AND routine_type IS NOT NULL ORDER BY 1")),
        aggregates: list(&format!("SELECT routine_schema || '.' || routine_name FROM information_schema.routines WHERE routine_schema {user} AND routine_type IS NULL ORDER BY 1")),
        composites: list(&format!("SELECT user_defined_type_schema || '.' || user_defined_type_name FROM information_schema.user_defined_types WHERE user_defined_type_category = 'STRUCTURED' AND user_defined_type_schema {user} ORDER BY 1")),
        enums: list(&format!("SELECT DISTINCT udt_schema || '.' || udt_name FROM information_schema.columns WHERE data_type = 'USER-DEFINED' AND table_schema {user} ORDER BY 1")),
        domains: list(&format!("SELECT domain_schema || '.' || domain_name FROM information_schema.domains WHERE domain_schema {user} ORDER BY 1")),
        ranges: list("SELECT nspname || '.' || typname FROM pg_type JOIN pg_namespace n ON n.oid = typnamespace WHERE typtype IN ('r', 'm') AND nspname <> 'pg_catalog' ORDER BY 1"),
        configs: list("SELECT nspname || '.' || quote_ident(cfgname) FROM pg_ts_config JOIN pg_namespace n ON n.oid = cfgnamespace WHERE nspname <> 'pg_catalog' ORDER BY 1"),
        dictionaries: list("SELECT nspname || '.' || quote_ident(dictname) FROM pg_ts_dict JOIN pg_namespace n ON n.oid = dictnamespace WHERE nspname <> 'pg_catalog' ORDER BY 1"),
        operators: list("SELECT nspname || '.' || oprname || ' (' || CASE oprleft WHEN 0 THEN 'NONE' ELSE format_type(oprleft, NULL) END || ', ' || format_type(oprright, NULL) || ')' \
            FROM pg_operator JOIN pg_namespace n ON n.oid = oprnamespace WHERE nspname <> 'pg_catalog' ORDER BY 1"),
        // bez zmiennych: widok z `pgp_sym_encrypt` (losowa sól) przy każdym odczycie wygląda inaczej
        natives: list("SELECT nspname || '.' || quote_ident(proname) FROM pg_proc JOIN pg_namespace n ON n.oid = pronamespace WHERE prolang = 13 AND provolatile <> 'v' AND nspname <> 'pg_catalog' \
            AND (pronargs = 0 OR proargtypes[0] = 25 AND pronargs < 3 AND proargtypes[pronargs - 1] = 25) ORDER BY 1"),
        sequences: list(&format!("SELECT sequence_schema || '.' || sequence_name FROM information_schema.sequences WHERE sequence_schema {user} ORDER BY 1")),
    }
}

fn expression(rng: &mut Rng, depth: usize, constant: bool) -> String {
    let c = if constant { rng.pick(&["1", "2", "5"]) } else { rng.pick(&["a", "b", "id", "c", "m"]) };
    match rng.next(if depth == 0 { 3 } else { 14 }) {
        0 | 1 => c.to_string(),
        2 => rng.pick(&["1", "'ok'", "NULL", "nextval('sq')", "'sad'"]).to_string(),
        3 => format!("f({})", expression(rng, depth - 1, constant)),
        4 => format!("s1.g({})", expression(rng, depth - 1, constant)),
        5 => format!("{} + 1", expression(rng, depth - 1, constant)),
        6 => format!("length({}::text)", expression(rng, depth - 1, constant)),
        7 => format!("({})::public.pos", expression(rng, depth - 1, constant)),
        8 => format!("JSON_VALUE(to_jsonb({}), '$' RETURNING {} DEFAULT 1 ON ERROR)", expression(rng, depth - 1, constant), rng.pick(&["int", "public.pos"])),
        10 => format!("({} <+> {c})", expression(rng, depth - 1, constant)),
        11 => format!("(OPERATOR(s1.@+) {})", expression(rng, depth - 1, constant)),
        12 => format!("(ROW({}, 'ok', 'x')::public.pair + ROW(1, 'ok', 'x')::public.pair)", expression(rng, depth - 1, constant)),
        9 => format!("length(JSON_VALUE(JSON_OBJECT('a': {c} RETURNING jsonb), '$.a' RETURNING public.mood DEFAULT 'ok' ON ERROR)::text)"),
        _ => format!("CASE WHEN {c} IS NULL THEN 1 ELSE {} END", expression(rng, depth - 1, constant)),
    }
}

fn condition(rng: &mut Rng) -> String {
    match rng.next(5) {
        0 => "m <> 'sad'".into(),
        1 => "m = 'ok'::mood OR a > 0".into(),
        2 => format!("{} IS NOT NULL", expression(rng, 1, false)),
        3 => format!("f(id) > {}", rng.next(4)),
        _ => format!("{} > 0", expression(rng, 1, false)),
    }
}

fn fill(rng: &mut Rng, template: &str, n: &Names) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        out += &rest[..at];
        let end = at + rest[at..].find('}').unwrap();
        let of = |rng: &mut Rng, list: &[String]| if list.is_empty() { "public.t".to_string() } else { list[rng.next(list.len())].clone() };
        out += &match &rest[at + 1..end] {
            "t" => of(rng, &n.tables),
            "v" => of(rng, &n.views),
            "r" => if rng.next(2) == 0 { of(rng, &n.tables) } else { of(rng, &n.views) },
            "f" => of(rng, &n.functions),
            "g" => of(rng, &n.aggregates),
            "h" => if n.operators.is_empty() { "<+> (int, int)".into() } else { of(rng, &n.operators) },
            "j" => if n.configs.is_empty() { "simple".into() } else { of(rng, &n.configs) },
            "p" => if n.dictionaries.is_empty() { "simple".into() } else { of(rng, &n.dictionaries) },
            "a" => rng.pick(&["fuzzystrmatch", "\"uuid-ossp\"", "tablefunc", "unaccent", "pgcrypto", "citext", "citext", "pg_trgm", "pg_trgm", "hstore", "hstore", "ltree", "ltree", "ltree"]).to_string(),
            "u" => if n.natives.is_empty() { "public.soundex".into() } else { of(rng, &n.natives) },
            "z" => rng.pick(&["<+>", "@+", "===", "+", "-"]).to_string(),
            "e" => of(rng, &n.enums),
            "o" => of(rng, &n.composites),
            "w" => of(rng, &n.ranges),
            "i" => rng.pick(&["p", "m", "s", "one", "\"X y\""]).to_string(),
            "d" => of(rng, &n.domains),
            "q" => of(rng, &n.sequences),
            "c" => rng.pick(&["a", "b", "c", "m", "id", "\"order\"", "g", "\"X y\""]).to_string(),
            "n" => rng.pick(&["t", "u", "v", "w", "x", "f", "g", "sq", "mood", "pos", "\"user\"", "ti", "\"A b\"", "tg", "u_b_key", "t_a_check"]).to_string(),
            "s" => rng.pick(SCHEMAS).to_string(),
            "l" => rng.pick(&["sad", "ok", "happy", "new", "it''s"]).to_string(),
            "y" => match rng.next(13) {
                // nazwa istnieje tylko, gdy rozszerzenie jest włączone
                12 => rng.pick(&["ltree", "public.ltree", "s1.ltree", "ltree[]", "lquery", "lquery[]", "ltxtquery"]).to_string(),
                11 => rng.pick(&["hstore", "public.hstore", "s1.hstore", "hstore[]"]).to_string(),
                10 => rng.pick(&["citext", "public.citext", "s1.citext", "citext[]"]).to_string(),
                9 => of(rng, &n.ranges),
                8 => rng.pick(&["int4range", "tstzrange", "datemultirange", "inet", "macaddr", "macaddr8", "point", "box", "timetz", "money", "xml"]).to_string(),
                7 => of(rng, &n.composites),
                0 => of(rng, &n.enums),
                1 | 2 => of(rng, &n.domains),
                3 => "bigint".into(),
                4 => "varchar(20)".into(),
                5 => "int".into(),
                _ => "text".into(),
            },
            "x" => expression(rng, 2, false),
            "x0" => expression(rng, 1, true),
            "b" => condition(rng),
            "k" => rng.pick(&["", " CASCADE"]).to_string(),
            other => panic!("unknown placeholder {other}"),
        };
        rest = &rest[end + 1..];
    }
    out + rest
}

/// `schemat.nazwa` z cudzysłowami tam, gdzie trzeba: `information_schema` podaje nazwy bez nich.
fn quoted(name: &str) -> String {
    let (schema, name) = name.split_once('.').unwrap();
    format!("{schema}.\"{name}\"")
}

/// Wszystko, co widać w bazie: opisy obiektów, teksty wyrażeń, indeksy i wiersze. Relacja, której nie da się odczytać, przerywa test.
fn dump(db: &Db, s: &Session) -> Result<String, String> {
    let mut out = String::new();
    for (table, columns) in [
        ("schemata", "schema_name"),
        ("columns", "table_schema, table_name, ordinal_position, column_name, column_default, is_nullable, data_type, udt_schema, udt_name, domain_schema, domain_name, generation_expression"),
        ("views", "table_schema, table_name, view_definition"),
        ("check_constraints", "constraint_schema, constraint_name, check_clause"),
        ("table_constraints", "table_schema, table_name, constraint_schema, constraint_name, constraint_type"),
        ("domains", "domain_schema, domain_name, domain_default, data_type"),
        ("sequences", "sequence_schema, sequence_name"),
        ("routines", "routine_schema, routine_name, specific_name, data_type"),
        ("table_privileges", "grantor, grantee, table_schema, table_name, privilege_type, is_grantable"),
        ("column_privileges", "grantor, grantee, table_schema, table_name, column_name, privilege_type"),
        ("usage_privileges", "grantee, object_schema, object_name, object_type"),
        ("routine_privileges", "grantee, specific_schema, specific_name"),
        ("triggers", "trigger_schema, trigger_name, event_manipulation, event_object_table, action_condition, action_statement"),
    ] {
        // tabele systemowe się nie zmieniają
        let own = if matches!(table, "tables" | "columns") { " WHERE table_schema NOT IN ('pg_catalog', 'information_schema')" } else { "" };
        let rows = s.query(&format!("SELECT {columns} FROM information_schema.{table}{own}"), &[]).map_err(|e| format!("{table}: {e}"))?;
        let mut lines = Vec::new();
        for r in rows {
            lines.push(format!("{table}: {:?}", r.map_err(|e| format!("{table}: {e}"))?.values()));
        }
        lines.sort();
        out += &lines.join("\n");
        out.push('\n');
    }
    writeln!(out, "{:?}", db.indexes().map_err(|e| format!("indexes: {e}"))?).unwrap();
    let n = names(s);
    for name in n.tables.iter().chain(&n.views) {
        let name = quoted(name);
        let rows = match s.query(&format!("SELECT * FROM {name}"), &[]) {
            Ok(rows) => rows,
            // polityki, które czytają się nawzajem; błąd widać dopiero przy użyciu
            Err(e) if e.sqlstate() == "42P17" => {
                writeln!(out, "{name}: 42P17").unwrap();
                continue;
            }
            Err(e) => return Err(format!("{name} cannot be read: {} {e}", e.sqlstate())),
        };
        let mut lines = Vec::new();
        for r in rows {
            match r {
                Ok(r) => lines.push(format!("{:?}", r.values())),
                // widok może liczyć coś, co na nowych danych się nie udaje (np. tekst nie jest liczbą)
                Err(Error::Sql(e)) if ["22", "23"].iter().any(|c| e.code.starts_with(c)) => {
                    lines = vec![e.code.to_string()];
                    break;
                }
                // `crosstab*(b)` parsuje wartość z kolumny jako SQL – niepoprawny tekst daje 42601 w czasie wykonania
                Err(Error::Sql(e)) if e.code == "42601" && {
                    let short = name.split('.').next_back().unwrap_or(&name).trim_matches('"');
                    let defs = column(s, &format!("SELECT view_definition FROM information_schema.views WHERE table_name = '{}'", short.replace('\'', "''")));
                    defs.iter().any(|d| d.contains("crosstab"))
                } => {
                    lines = vec![e.code.to_string()];
                    break;
                }
                Err(e) => return Err(format!("{name} cannot be read: {} {e}", e.sqlstate())),
            }
        }
        lines.sort();
        writeln!(out, "{name}: {lines:?}").unwrap();
    }
    Ok(out)
}

/// Nazwy kolumn i wiersze widoków, bez nazw samych widoków. Dodanie kolumny, zmiana nazwy albo schematu nie może ich zmienić. Widoki z całym
/// wierszem tabeli (JSON z nazwami kolumn, `IS NULL`) zmieniają się słusznie, więc wtedy `None`.
fn views(s: &Session) -> Option<Vec<String>> {
    if !column(s, "SELECT table_name FROM information_schema.views WHERE view_definition LIKE '%to_jsonb(x)%' OR view_definition LIKE '%rows_of%'").is_empty() {
        return None;
    }
    let mut out: Vec<String> = names(s).views.iter().map(|v| {
        let v = quoted(v);
        let columns = column(s, &format!("SELECT string_agg(attname, ',' ORDER BY attnum) FROM pg_attribute WHERE attrelid = '{}'::regclass", v.replace('\'', "''")));
        let mut rows = read(s, &format!("SELECT * FROM {v}")).unwrap_or_default();
        // `regconfig` pokazuje nazwę, a ta po `RENAME` słusznie jest inna; numer ma zostać ten sam
        for row in &mut rows {
            while let Some(from) = row.find(", text: \"") {
                let to = row[from..].find("\" })").expect("end of a reg value");
                row.replace_range(from..from + to + 1, "");
            }
        }
        rows.sort();
        format!("{columns:?} {rows:?}")
    }).collect();
    out.sort();
    Some(out)
}

fn read(s: &Session, sql: &str) -> Result<Vec<String>, String> {
    let rows = s.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map_err(|e| format!("{sql}: {} {e}", e.sqlstate()))?;
    Ok(rows.iter().map(|r| format!("{:?}", r.values())).collect())
}

/// Katalogi zgadzają się między sobą: każdy numer jest jeden i wskazuje coś, co istnieje.
fn check_catalog(s: &Session) -> Result<(), String> {
    for wrong in [
        "SELECT 'twice', oid::text FROM (SELECT 1 AS c, oid FROM pg_class UNION ALL SELECT 2, oid FROM pg_type UNION ALL SELECT 3, oid FROM pg_proc \
         UNION ALL SELECT 4, oid FROM pg_constraint UNION ALL SELECT 5, oid FROM pg_trigger UNION ALL SELECT 6, oid FROM pg_namespace) x GROUP BY c, oid HAVING count(*) > 1",
        "SELECT relname FROM pg_class c WHERE relnamespace NOT IN (SELECT oid FROM pg_namespace) OR relowner NOT IN (SELECT oid FROM pg_roles)",
        "SELECT c.oid, c.relnatts, count(a.attrelid) FROM pg_class c LEFT JOIN pg_attribute a ON a.attrelid = c.oid GROUP BY c.oid, c.relnatts HAVING c.relnatts <> count(a.attrelid)",
        "SELECT attrelid, attname FROM pg_attribute WHERE atttypid NOT IN (SELECT oid FROM pg_type) OR attrelid NOT IN (SELECT oid FROM pg_class)",
        "SELECT indexrelid FROM pg_index WHERE indexrelid NOT IN (SELECT oid FROM pg_class WHERE relkind IN ('i', 'I')) OR indrelid NOT IN (SELECT oid FROM pg_class) \
         OR EXISTS (SELECT 1 FROM unnest(indclass) c WHERE c NOT IN (SELECT oid FROM pg_opclass))",
        "SELECT conname FROM pg_constraint WHERE conrelid <> 0 AND conrelid NOT IN (SELECT oid FROM pg_class) OR contype IN ('p', 'u', 'x', 'f') AND conindid NOT IN (SELECT oid FROM pg_class) \
         OR contypid <> 0 AND contypid NOT IN (SELECT oid FROM pg_type) OR pg_get_constraintdef(oid) IS NULL",
        "SELECT typname FROM pg_type WHERE typrelid <> 0 AND typrelid NOT IN (SELECT oid FROM pg_class) OR typbasetype <> 0 AND typbasetype NOT IN (SELECT oid FROM pg_type)",
        "SELECT proname FROM pg_proc WHERE prorettype NOT IN (SELECT oid FROM pg_type) OR EXISTS (SELECT 1 FROM unnest(proargtypes) t WHERE t NOT IN (SELECT oid FROM pg_type))",
        "SELECT oprname FROM pg_operator o WHERE oprresult NOT IN (SELECT oid FROM pg_type) OR oprright NOT IN (SELECT oid FROM pg_type) OR oprleft <> 0 AND oprleft NOT IN (SELECT oid FROM pg_type) \
         OR oid > 16383 AND oprcode NOT IN (SELECT oid FROM pg_proc) OR oprcom <> 0 AND NOT EXISTS (SELECT 1 FROM pg_operator c WHERE c.oid = o.oprcom AND c.oprcom = o.oid) \
         OR oprnegate <> 0 AND NOT EXISTS (SELECT 1 FROM pg_operator c WHERE c.oid = o.oprnegate AND c.oprnegate = o.oid)",
        "SELECT proname FROM pg_proc p WHERE prolang = 13 AND oid > 16383 AND NOT EXISTS (SELECT 1 FROM pg_depend d JOIN pg_extension e ON e.oid = refobjid WHERE classid = 1255 AND objid = p.oid AND refclassid = 3079)",
        "SELECT extname FROM pg_extension WHERE extnamespace NOT IN (SELECT oid FROM pg_namespace) OR extowner NOT IN (SELECT oid FROM pg_roles)",
        "SELECT mapcfg FROM pg_ts_config_map WHERE mapcfg NOT IN (SELECT oid FROM pg_ts_config) OR mapdict NOT IN (SELECT oid FROM pg_ts_dict)",
        "SELECT dictname FROM pg_ts_dict WHERE dicttemplate NOT IN (SELECT oid FROM pg_ts_template) OR dictnamespace NOT IN (SELECT oid FROM pg_namespace)",
        "SELECT cfgname FROM pg_ts_config WHERE oid > 16383 AND oid::regconfig::text::regconfig <> oid::regconfig",
        "SELECT tgname FROM pg_trigger WHERE tgrelid NOT IN (SELECT oid FROM pg_class) OR tgfoid NOT IN (SELECT oid FROM pg_proc)",
        "SELECT polname FROM pg_policy WHERE polrelid NOT IN (SELECT oid FROM pg_class)",
        "SELECT adrelid FROM pg_attrdef d WHERE NOT EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = d.adrelid AND a.attnum = d.adnum AND a.atthasdef)",
        "SELECT inhrelid FROM pg_inherits WHERE inhrelid NOT IN (SELECT oid FROM pg_class) OR inhparent NOT IN (SELECT oid FROM pg_class)",
        "SELECT * FROM pg_depend WHERE classid = 1259 AND objid NOT IN (SELECT oid FROM pg_class) OR refclassid = 1259 AND refobjid NOT IN (SELECT oid FROM pg_class) \
         OR refclassid = 2606 AND refobjid NOT IN (SELECT oid FROM pg_constraint) OR refclassid = 1255 AND refobjid NOT IN (SELECT oid FROM pg_proc)",
        "SELECT * FROM pg_description WHERE classoid = 1259 AND objoid NOT IN (SELECT oid FROM pg_class) OR classoid = 1247 AND objoid NOT IN (SELECT oid FROM pg_type)",
        "SELECT table_name FROM information_schema.tables t WHERE NOT EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = relnamespace WHERE relname = table_name AND nspname = table_schema)",
        "SELECT c.oid::regclass FROM pg_class c WHERE relkind <> 'c' AND c.oid::regclass::text::regclass <> c.oid",
        "SELECT c.oid::regtype FROM pg_type c WHERE typtype NOT IN ('p', 'c') AND typelem NOT IN (SELECT oid FROM pg_type WHERE typtype = 'c') AND typname <> 'char' AND c.oid::regtype::text::regtype <> c.oid AND c.oid > 16383",
    ] {
        if let Some(r) = read(s, wrong)?.first() {
            return Err(format!("pg_catalog does not agree with itself: {r}\n  {wrong}"));
        }
    }
    Ok(())
}

/// Numery wszystkich obiektów. NOT NULL nie ma u nas nazwy, więc jego numer zależy od kolumny.
fn numbers(s: &Session) -> Result<std::collections::BTreeSet<String>, String> {
    let list = "SELECT 'c', oid, relkind::text FROM pg_class UNION ALL SELECT 't', oid, typtype::text FROM pg_type UNION ALL SELECT 'p', oid, prokind::text FROM pg_proc \
                UNION ALL SELECT 'r', oid, contype::text FROM pg_constraint WHERE contype <> 'n' UNION ALL SELECT 'g', oid, '' FROM pg_trigger \
                UNION ALL SELECT 'n', oid, '' FROM pg_namespace UNION ALL SELECT 'l', oid, '' FROM pg_collation UNION ALL SELECT 'y', oid, '' FROM pg_policy UNION ALL SELECT 'o', oid, '' FROM pg_operator \
                UNION ALL SELECT 'e', oid, '' FROM pg_extension WHERE oid > 16383 UNION ALL SELECT 'f', oid, '' FROM pg_ts_config UNION ALL SELECT 'd', oid, '' FROM pg_ts_dict";
    Ok(read(s, list)?.into_iter().collect())
}

/// Zmiana nazwy albo schematu nie rusza numerów, a inna zmiana nie odbiera numeru niczemu, co zostało.
fn check_numbers(sql: &str, before: &std::collections::BTreeSet<String>, after: &std::collections::BTreeSet<String>) -> Result<(), String> {
    let renames = sql.starts_with("ALTER") && ["RENAME", "SET SCHEMA"].iter().any(|w| sql.contains(w));
    let removes = ["DROP", "CASCADE", "DETACH"].iter().any(|w| sql.contains(w));
    if !removes && !before.is_subset(after) || renames && before != after || sql.starts_with("DROP") && !after.is_subset(before) {
        let gone: Vec<_> = before.difference(after).collect();
        let new: Vec<_> = after.difference(before).collect();
        return Err(format!("object numbers changed: gone {gone:?}, new {new:?}"));
    }
    Ok(())
}

/// Definicje obiektów z `pg_catalog`.
fn definitions(s: &Session) -> Result<String, String> {
    let mut out = String::new();
    for definitions in [
        "SELECT oid::regclass::text, relkind FROM pg_class WHERE oid > 16383",
        "SELECT relowner AS x_privileges, relname, relacl::text FROM pg_class WHERE oid > 16383",
        "SELECT indexrelid::regclass::text, pg_get_indexdef(indexrelid) FROM pg_index",
        "SELECT conrelid::regclass::text, conname, pg_get_constraintdef(oid) FROM pg_constraint",
        "SELECT pg_get_triggerdef(oid) FROM pg_trigger WHERE NOT tgisinternal",
        "SELECT oid::regprocedure::text, CASE prokind WHEN 'a' THEN NULL ELSE pg_get_functiondef(oid) END FROM pg_proc WHERE oid > 16383",
        "SELECT attrelid::regclass::text, attname, format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid > 16383",
        "SELECT attacl::text AS x_privileges, attrelid::regclass::text, attname FROM pg_attribute WHERE attrelid > 16383",
        "SELECT oprname, oprnamespace::regnamespace::text, oprleft, oprright, oprcode::text, oprcom, oprrest::text, obj_description(oid, 'pg_operator') FROM pg_operator WHERE oid > 16383",
        "SELECT oprowner AS x_privileges, oid FROM pg_operator WHERE oid > 16383",
        "SELECT cfgname, cfgnamespace::regnamespace::text, obj_description(oid, 'pg_ts_config') FROM pg_ts_config WHERE oid > 16383",
        "SELECT mapcfg, maptokentype, mapseqno, mapdict FROM pg_ts_config_map WHERE mapcfg > 16383",
        "SELECT dictname, dictnamespace::regnamespace::text, dicttemplate, dictinitoption, obj_description(oid, 'pg_ts_dict') FROM pg_ts_dict WHERE oid > 16383",
        "SELECT cfgowner AS x_privileges, oid FROM pg_ts_config WHERE oid > 16383 UNION ALL SELECT dictowner, oid FROM pg_ts_dict WHERE oid > 16383",
        "SELECT extname, extnamespace::regnamespace::text, extversion, obj_description(oid, 'pg_extension') FROM pg_extension",
        "SELECT extowner AS x_privileges, oid FROM pg_extension",
        "SELECT classid, objid, refobjid FROM pg_depend WHERE refclassid = 3079",
        "SELECT * FROM pg_policies",
        "SELECT schemaname, viewname, definition FROM pg_views WHERE schemaname NOT IN ('pg_catalog', 'information_schema')",
    ] {
        let mut lines = read(s, definitions)?;
        lines.sort();
        writeln!(out, "{definitions}: {lines:?}").unwrap();
    }
    Ok(out)
}

/// Czy to polityki wierszy (`FORCE`) nie pozwoliły właścicielowi?
fn limited(e: &Error) -> bool {
    e.to_string().contains("row-level security policy")
}

/// Tabele z wyzwalaczem `tsvector_update_trigger`.
const WORDS: &str = "SELECT n.nspname || '.\"' || c.relname || '\"' FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
    JOIN pg_namespace n ON n.oid = c.relnamespace WHERE t.tgfoid = 'pg_catalog.tsvector_update_trigger'::regproc";

/// Zapis do każdej tabeli musi znaleźć wszystko, czego używają jej wyrażenia: wartości domyślne liczy dopiero on. Wycofywany.
fn check_writes(s: &Session) -> Result<(), String> {
    let n = names(s);
    for (name, is_table) in n.tables.iter().map(|t| (t, true)).chain(n.views.iter().map(|v| (v, false))) {
        let name = quoted(name);
        let mut tx = s.begin().map_err(|e| e.to_string())?;
        let all = [format!("INSERT INTO {name} DEFAULT VALUES"), format!("INSERT INTO {name} SELECT * FROM {name}"), format!("DELETE FROM {name}")];
        // przez widok tylko wartości domyślne jego kolumn
        for sql in &all[..if is_table { 3 } else { 1 }] {
            tx.execute("SAVEPOINT x", &[]).unwrap();
            if let Err(e) = tx.execute(sql, &[]) {
                // treści funkcji nikt nie poprawia, więc błąd z jej wnętrza jest w porządku
                let inside = matches!(&e, Error::Sql(e) if e.context.is_some());
                let moved = e.to_string().contains("moving row to another partition"); // wyzwalacz zmienił klucz podziału
                // tsvector_update_trigger zna kolumny z tekstu argumentów, którego po zmianie kolumn też nikt nie poprawia
                let words = ["42703", "42804"].contains(&e.sqlstate())
                    && ["column ", "tsvector column "].iter().any(|p| e.to_string().contains(p))
                    && column(s, WORDS).iter().any(|t| !is_table || *t == name); // przez widok pisze się do tabeli pod nim
                // widok, przez który nie da się pisać, albo wartość domyślna kolumny liczonej
                let view = !is_table && (["55000", "42809"].contains(&e.sqlstate()) || e.to_string().contains("cannot insert into column"));
                if !view && !inside && !moved && !words && !["22", "23", "428C9", "42P17"].iter().any(|c| e.sqlstate().starts_with(c)) && !limited(&e) {
                    return Err(format!("{sql}: {} {e}", e.sqlstate()));
                }
                tx.execute("ROLLBACK TO x", &[]).unwrap();
            }
        }
        tx.rollback();
    }
    Ok(())
}

fn env(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.parse().ok()
}

fn options() -> Options {
    Options::new().sync(SyncMode::Normal)
}

fn act(s: &Session, owner: bool) {
    if owner {
        s.execute("SET ROLE dev", &[]).unwrap();
    }
}

fn round(seed: u64) -> Result<usize, String> {
    let path: PathBuf = std::env::temp_dir().join(format!("jadeite-ddl-{}-{seed}.jdt", std::process::id()));
    let wal = path.with_extension("jdt-wal");
    let clean = || {
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&wal);
    };
    clean();
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut db = Db::open_with(&path, options()).unwrap();
    // co druga runda: wszystko należy do zwykłej roli i to ona pracuje, więc odmowa dostępu jest błędem silnika
    let owner = seed.is_multiple_of(2);
    let roles = ["CREATE ROLE other", "CREATE ROLE dev", "GRANT CREATE ON DATABASE jadeite TO dev", "ALTER SCHEMA public OWNER TO dev"];
    {
        let s = db.session();
        for sql in roles {
            s.execute(sql, &[]).unwrap();
        }
        act(&s, owner);
        for sql in SETUP {
            s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
    }
    let mut history: Vec<String> = Vec::new();
    let mut done = 0;
    for _ in 0..3 {
        {
            let s = db.session();
            act(&s, owner);
            let mut before = dump(&db, &s)?;
            let mut known = numbers(&s)?;
            for _ in 0..25 {
                let template = rng.pick(CHANGES);
                let now = names(&s);
                let sql = fill(&mut rng, template, &now);
                let natives = &now.natives;
                let fail = |what: String| Err(format!("{what}\n  after: {sql}\n  history:\n    {}", history.join(";\n    ")));
                let undo = rng.next(4) == 0 && !sql.contains("search_path");
                if std::env::var_os("JADEITE_DDL_LOG").is_some() {
                    eprintln!("{sql}{}", if undo { " -- rolled back" } else { "" });
                }
                let steady = !undo && ["ADD COLUMN", "RENAME COLUMN", "RENAME TO", "SET SCHEMA", "USING INDEX", "ALTER VIEW"].iter().any(|w| sql.contains(w));
                let shown = if steady { views(&s) } else { None };
                let result = if undo {
                    let mut tx = s.begin().unwrap();
                    let r = tx.execute(&sql, &[]);
                    tx.rollback();
                    r
                } else {
                    s.execute(&sql, &[])
                };
                if let Err(e) = &result
                    && ["XX", "58"].iter().any(|c| e.sqlstate().starts_with(c))
                {
                    return fail(format!("{} {e}", e.sqlstate()));
                }
                if let Err(e) = &result
                    && owner && e.sqlstate() == "42501" && !limited(e)
                    && !["OWNER TO", "OWNED BY other"].iter().any(|w| sql.contains(w))
                    && !(sql.starts_with("ALTER FUNCTION") && natives.iter().any(|f| sql.contains(f.as_str()))) // to, co należy do rozszerzenia, należy do administratora
                    && !["%", "<%", "%>", "<<%", "%>>", "<->", "<<->", "<->>", "<<<->", "<->>>", "->", "||", "?", "?|", "?&", "@>", "<@", "-", "%%", "%#", "#=", "~", "@", "?@>", "?<@", "?~", "?@"].iter().any(|o| e.to_string().contains(&format!("must be owner of operator {o} ")))
                    && !["tablefunc_crosstab", "unaccent"].iter().any(|m| e.to_string().contains(m))
                {
                    return fail(format!("the owner is refused: {e}"));
                }
                let after = match dump(&db, &s) {
                    Ok(d) => d,
                    Err(e) => return fail(e),
                };
                if (undo || result.is_err()) && before != after {
                    return fail(format!("statement had an effect although it {}:\n{}", if undo { "was rolled back" } else { "failed" }, difference(&before, &after)));
                }
                if let Err(e) = db.check_integrity() {
                    return fail(format!("integrity: {e}"));
                }
                let now = numbers(&s)?;
                let same = if undo || result.is_err() { if known == now { Ok(()) } else { Err("object numbers changed although nothing was done".into()) } } else { check_numbers(&sql, &known, &now) };
                if let Err(e) = same {
                    return fail(e);
                }
                known = now;
                if result.is_ok()
                    && let (Some(old), Some(new)) = (&shown, if steady { views(&s) } else { None })
                    && *old != new
                {
                    return fail(format!("views changed:\n{}", difference(&old.join("\n"), &new.join("\n"))));
                }
                if !undo && result.is_ok() {
                    if let Err(e) = check_writes(&s) {
                        return fail(format!("cannot write: {e}"));
                    }
                    done += 1;
                    history.push(sql);
                }
                before = after;
            }
        }
        let own = |db: &Db| {
            let s = db.session();
            act(&s, owner);
            check_catalog(&s)?;
            Ok::<_, String>(format!("{}{}{:?}", dump(db, &s)?, definitions(&s)?, numbers(&s)?))
        };
        let before = own(&db)?;
        db.close().unwrap();
        db = Db::open_with(&path, options()).map_err(|e| format!("reopen: {e}\n  history:\n    {}", history.join(";\n    ")))?;
        let after = own(&db).map_err(|e| format!("after reopening: {e}\n  history:\n    {}", history.join(";\n    ")))?;
        if before != after {
            return Err(format!("reopening changed the database:\n{}\n  history:\n    {}", difference(&before, &after), history.join(";\n    ")));
        }
    }
    farewell(&db, &mut rng).map_err(|e| format!("{e}\n  history:\n    {}", history.join(";\n    ")))?;
    db.close().unwrap();
    clean();
    Ok(done)
}

/// Na koniec wszystko zmienia właściciela, a potem znika razem z rolami: nie może po nich zostać żaden ślad.
fn farewell(db: &Db, rng: &mut Rng) -> Result<(), String> {
    let s = db.session();
    let step = |sql: &str| s.execute(sql, &[]).map(drop).map_err(|e| format!("{sql}: {} {e}", e.sqlstate()));
    let contents = || dump(db, &s).and_then(|d| Ok(d + &definitions(&s)?)).map(|d| d.lines().filter(|l| !l.contains("_privileges")).map(String::from).collect::<Vec<_>>());
    step("RESET search_path")?;
    let before = contents()?;
    step("REASSIGN OWNED BY dev, other TO other")?;
    if before != contents()? {
        return Err("REASSIGN OWNED changed the data".into());
    }
    let whole = dump(db, &s)?;
    let first = if rng.next(2) == 0 { "other" } else { "dev, other" };
    if let Err(e) = s.execute(&format!("DROP OWNED BY {first}"), &[]) {
        // 22: widok ze stałą, która po zmianie nazwy etykiety przestała być poprawna, zgłasza to już przy wiązaniu
        if e.sqlstate() != "2BP01" && !e.sqlstate().starts_with("22") {
            return Err(format!("DROP OWNED: {} {e}", e.sqlstate()));
        }
        if whole != dump(db, &s)? {
            return Err("a failed DROP OWNED had an effect".into());
        }
    }
    db.check_integrity().map_err(|e| format!("integrity: {e}"))?;
    check_catalog(&s)?;
    let whole = dump(db, &s)?;
    if let Err(e) = s.execute("DROP OWNED BY dev, other CASCADE", &[]) {
        // typ złożony administratora nie zawsze może stracić atrybut, tak samo jak przy DROP TYPE ... CASCADE
        // (a konfiguracji, której indeks używa dla wierszy z jej numerem w kolumnie, nie da się usunąć nigdy)
        let kept = ["cannot alter type", "because an index uses it for rows"];
        let refused = e.sqlstate() == "2BP01" && kept.iter().any(|k| e.to_string().contains(k)) || e.sqlstate().starts_with("22");
        return if refused && whole == dump(db, &s)? { Ok(()) } else { Err(format!("DROP OWNED CASCADE: {} {e}", e.sqlstate())) };
    }
    step("DROP ROLE dev, other")?;
    check_catalog(&s)?;
    dump(db, &s)?;
    db.check_integrity().map_err(|e| format!("integrity: {e}"))?;
    Ok(())
}

fn difference(a: &str, b: &str) -> String {
    let (a, b): (Vec<_>, Vec<_>) = (a.lines().collect(), b.lines().collect());
    let only = |x: &[&str], y: &[&str], sign: char| x.iter().filter(|l| !y.contains(l)).fold(String::new(), |all, l| format!("{all}  {sign} {l}\n"));
    only(&a, &b, '-') + &only(&b, &a, '+')
}

#[test]
fn random_schema_changes_keep_everything_readable() {
    // mało, żeby CI nie trwało godziny; długi przebieg z nowymi ziarnami robi się u siebie (zasady pracy w CLAUDE.md)
    let rounds = env("JADEITE_DDL_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 8 } else { 50 });
    let first = env("JADEITE_DDL_SEED").unwrap_or(1);
    let next = std::sync::atomic::AtomicU64::new(first);
    let failures = std::sync::Mutex::new(Vec::new());
    let done = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed >= first + rounds {
                        break;
                    }
                    let result = std::panic::catch_unwind(|| round(seed)).unwrap_or_else(|_| Err("panic".into()));
                    match result {
                        Ok(n) => { done.fetch_add(n, std::sync::atomic::Ordering::Relaxed); }
                        Err(e) => failures.lock().unwrap().push(format!("seed {seed}: {e}")),
                    }
                }
            });
        }
    });
    let done = done.into_inner();
    let failures = failures.into_inner().unwrap();
    assert!(failures.is_empty(), "{} failures\n{}", failures.len(), failures.join("\n\n"));
    // inaczej wzorce przestały pasować do schematu i test niczego nie sprawdza
    assert!(done as u64 > rounds * 10, "only {done} statements succeeded in {rounds} rounds");
}
