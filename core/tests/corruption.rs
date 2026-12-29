//! Uszkodzone strony z poprawną sumą kontrolną (psucie dociera do kodu drzew, katalogu, przepełnień i indeksów)
//! dają błąd albo jakiś wynik – nigdy panikę, przepełnienie stosu ani pętlę bez końca.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use jadeite::{Db, Options, SyncMode, Value};

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D) % n
    }
}

fn temp(name: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("jadeite-corrupt-{}-{name}-{n}.jdt", std::process::id()))
}

fn remove(p: &std::path::Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(format!("{}-wal", p.display()));
}

const SETUP: &[&str] = &[
    "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
    "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')",
    "CREATE DOMAIN posint AS INT DEFAULT 1 CHECK (VALUE > 0)",
    "CREATE DOMAIN non_empty AS TEXT NOT NULL CHECK (VALUE <> '')",
    "CREATE TYPE place AS (street text, no posint, m mood, codes int[])",
    "CREATE TYPE trip AS (a place, b place)",
    "CREATE TABLE trips (id INT PRIMARY KEY, t trip, all_places place[], UNIQUE (t))",
    "CREATE INDEX trips_street ON trips (((t).a.street))",
    "INSERT INTO trips SELECT g, ROW(ROW('s' || g, g, 'ok', ARRAY[g, 1]), NULL)::trip, ARRAY[ROW('x', 1, 'sad', NULL)::place] FROM generate_series(1, 30) g",
    "CREATE FUNCTION add_no(s int, t trip) RETURNS int LANGUAGE sql AS 'SELECT s + ((t).a).no'",
    "CREATE AGGREGATE all_no(trip) (SFUNC = add_no, STYPE = int, INITCOND = '0')",
    "CREATE AGGREGATE listed(text, int) (SFUNC = concat, STYPE = text)",
    "COMMENT ON AGGREGATE all_no(trip) IS 'numbers'",
    "CREATE VIEW trip_v AS SELECT id, (t).a.no FROM trips",
    "COMMENT ON COLUMN place.no IS 'number'",
    "CREATE TABLE bills (a money PRIMARY KEY, m money UNIQUE, x xml, l money[], y xml[])",
    "INSERT INTO bills SELECT g::money, (g * -1.5)::money, xmlelement(name a, g, repeat('x', g * 40)), ARRAY[g::money, NULL], ARRAY['<b/>'::xml] FROM generate_series(1, 30) g",
    "CREATE INDEX ON bills USING gin (m, l)",
    "CREATE TABLE hosts (i inet PRIMARY KEY, c cidr, z timetz UNIQUE, l inet[], u timetz[])",
    "CREATE INDEX hosts_c ON hosts (c, z DESC)",
    "CREATE TABLE macs (m macaddr PRIMARY KEY, l macaddr8 UNIQUE, a macaddr[])",
    "INSERT INTO macs SELECT ('08:00:2b:01:02:' || to_hex(g + 16))::macaddr, ('08:00:2b:01:02:' || to_hex(g + 16))::macaddr8, ARRAY[macaddr '1:2:3:4:5:6'] FROM generate_series(1, 30) g",
    "CREATE TABLE shapes (id int PRIMARY KEY, p point, s lseg, h path, b box, g polygon, l line, c circle, a box[])",
    "INSERT INTO shapes SELECT g, point(g, -g), lseg(point(g, 0), point(0, g)), '[(1,2),(3,4),(5,6)]', box(point(g, g), point(0, 1)), polygon(g + 2, circle '<(1,2),3>'), line(point(0, 0), point(g, 1)), circle(point(g, g), g), ARRAY[box '(1,1),(0,0)', NULL] FROM generate_series(1, 30) g",
    "CREATE INDEX shapes_p ON shapes USING gist (p)",
    "CREATE INDEX shapes_b ON shapes USING gist (b, c) WHERE id > 0",
    "ALTER TABLE shapes ADD CONSTRAINT shapes_x EXCLUDE USING gist (p WITH ~=, g WITH &&)",
    "INSERT INTO hosts SELECT inet '10.0.0.0/8' + g, network(set_masklen(inet '::ffff:0:0' + g, g)), timetz '10:00+02' + g * interval '1 min', ARRAY[inet '1.1.1.1' + g], ARRAY[timetz '10:00-03:30'] FROM generate_series(1, 30) g",
    "CREATE TABLE booked (r int4range PRIMARY KEY, d daterange, n numrange UNIQUE, m tstzmultirange, list int8range[])",
    "CREATE INDEX booked_m ON booked (m, d DESC)",
    "CREATE INDEX booked_g ON booked USING gist (d)",
    "ALTER TABLE booked ADD CONSTRAINT booked_x EXCLUDE USING gist (n WITH =, int4range(lower(r), lower(r) + 1) WITH &&)",
    "INSERT INTO booked SELECT int4range(g, g + 5), daterange('2026-01-01', date '2026-01-02' + g), numrange(g, NULL, '()'), tstzmultirange(tstzrange('2026-01-01', NULL)), ARRAY[int8range(1, g + 1)] FROM generate_series(1, 30) g",
    "CREATE TYPE words AS RANGE (subtype = text, collation = ci)",
    "CREATE TYPE places AS RANGE (subtype = place)",
    "CREATE TABLE said (w words PRIMARY KEY, m words_multirange UNIQUE, p places[], q places, EXCLUDE USING gist (w WITH &&))",
    "CREATE INDEX said_q ON said USING gist (q)",
    "INSERT INTO said SELECT words('w' || g, 'w' || g, '[]'), words_multirange(words('a', 'b' || g)), ARRAY[places(NULL, ROW('s', g, 'ok', NULL)::place)], places(ROW('s', g, 'ok', NULL)::place, NULL) FROM generate_series(1, 30) g",
    "CREATE FUNCTION near(a int, b int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT abs(a - b) <= 1'",
    "CREATE OPERATOR === (LEFTARG = int, RIGHTARG = int, FUNCTION = near, COMMUTATOR = ===, RESTRICT = eqsel, HASHES)",
    "CREATE OPERATOR !=== (LEFTARG = int, RIGHTARG = int, FUNCTION = int4ne, NEGATOR = ===)",
    "COMMENT ON OPERATOR === (int, int) IS 'near'",
    "CREATE TABLE nears (a int PRIMARY KEY, b int CHECK (b === 1 OR b !=== 7))",
    "CREATE INDEX nears_b ON nears ((b === 5))",
    "INSERT INTO nears SELECT g, g + 10 FROM generate_series(1, 30) g",
    "CREATE EXTENSION fuzzystrmatch",
    "CREATE EXTENSION \"uuid-ossp\"",
    "COMMENT ON EXTENSION fuzzystrmatch IS 'words'",
    "CREATE TABLE heard (id uuid DEFAULT uuid_generate_v4() PRIMARY KEY, w text CHECK (levenshtein(w, 'never') > 0), s text GENERATED ALWAYS AS (soundex(w)) STORED)",
    "CREATE INDEX heard_m ON heard (metaphone(w, 4))",
    "CREATE VIEW heard_v AS SELECT dmetaphone(w) AS d FROM heard",
    "INSERT INTO heard (w) SELECT 'word' || g FROM generate_series(1, 30) g",
    "CREATE EXTENSION citext",
    "CREATE DOMAIN mail AS citext CHECK (VALUE <> '')",
    "CREATE TABLE people (nick citext PRIMARY KEY, mail mail UNIQUE, tags citext[], r text GENERATED ALWAYS AS (replace(nick, 'P', 'x')) STORED)",
    "CREATE INDEX people_t ON people USING gin (tags)",
    "INSERT INTO people SELECT 'Person' || g, 'P' || g, ARRAY['T' || g, 'x']::citext[] FROM generate_series(1, 30) g",
    "CREATE EXTENSION tablefunc",
    "CREATE EXTENSION unaccent",
    "CREATE EXTENSION pgcrypto",
    "CREATE TABLE secret (id int PRIMARY KEY, w text, h bytea GENERATED ALWAYS AS (digest(w, 'sha256')) STORED)",
    "CREATE INDEX secret_h ON secret (hmac(w, 'key', 'sha1'))",
    "CREATE VIEW secret_v AS SELECT key, value FROM pgp_armor_headers(armor('x', '{a}', '{b}'))",
    "INSERT INTO secret SELECT g, 'word' || g FROM generate_series(1, 30) g",
    "CREATE EXTENSION pg_trgm",
    "CREATE TABLE near (id int PRIMARY KEY, w text CHECK (w OPERATOR(public.<->) 'x' > 0), n int)",
    "CREATE INDEX near_w ON near USING gin (w gin_trgm_ops, n)",
    "CREATE INDEX near_l ON near USING gist (lower(w) gist_trgm_ops)",
    "INSERT INTO near SELECT g, 'word ' || g, g FROM generate_series(1, 30) g",
    "CREATE EXTENSION hstore",
    "CREATE DOMAIN hs_req AS hstore CHECK (VALUE OPERATOR(public.?) 'k')",
    "CREATE TABLE kv (k hstore PRIMARY KEY, v hs_req, arr hstore[])",
    "CREATE INDEX kv_gin ON kv USING gin (v gin_hstore_ops)",
    "INSERT INTO kv SELECT hstore('k', 'a' || g), hstore('k', 'v' || g), ARRAY[hstore('x', g::text)] FROM generate_series(1, 30) g",
    "CREATE EXTENSION ltree",
    "CREATE TABLE tree (p ltree PRIMARY KEY, arr ltree[], q lquery, tq ltxtquery)",
    "CREATE INDEX tree_p_gist ON tree USING gist (p gist_ltree_ops(siglen = 32))",
    "CREATE INDEX tree_arr_gist ON tree USING gist (arr gist__ltree_ops(siglen = 32))",
    "INSERT INTO tree SELECT ('top.n' || (g % 5) || '.l' || g)::ltree, ARRAY[('a.b' || g)::ltree, ('c.d' || g)::ltree], 'top.*'::lquery, 'top & !miss'::ltxtquery FROM generate_series(1, 30) g",
    "CREATE TEXT SEARCH DICTIONARY bare (TEMPLATE = unaccent, RuleList = 'ż z')",
    "CREATE TABLE held (id int PRIMARY KEY, v tablefunc_crosstab_2)",
    "INSERT INTO held SELECT g, ROW('a', 'b' || g, NULL) FROM generate_series(1, 30) g",
    "CREATE TEXT SEARCH DICTIONARY few (TEMPLATE = simple, StopWordList = 'raz, dwa')",
    "CREATE TEXT SEARCH DICTIONARY same (TEMPLATE = synonym, SynonymList = 'pg pgsql, indices index*')",
    "CREATE TEXT SEARCH DICTIONARY phrases (TEMPLATE = thesaurus, ThesaurusList = 'one two : *12', Dictionary = simple)",
    "CREATE TEXT SEARCH DICTIONARY forms (TEMPLATE = ispell, DictList = 'wolf/Z\ncat/SZ', AffList = 'COMPOUNDFLAG Z\nSFX S Y 1\nSFX S 0 s [^s]')",
    "CREATE TEXT SEARCH CONFIGURATION mine (COPY = english)",
    "ALTER TEXT SEARCH CONFIGURATION mine ALTER MAPPING FOR asciiword, word WITH same, phrases, forms, few",
    "COMMENT ON TEXT SEARCH CONFIGURATION mine IS 'own words'",
    "CREATE TABLE notes (id int PRIMARY KEY, lang regconfig DEFAULT 'mine', d regdictionary, l regconfig[], body text CHECK (to_tsvector('mine', body) IS NOT NULL))",
    "CREATE INDEX notes_b ON notes USING gin (to_tsvector(lang, body))",
    "INSERT INTO notes SELECT g, 'mine', 'few', '{mine,english}', 'raz one two indices w' || g FROM generate_series(1, 30) g",
    "CREATE TABLE price (item int, valid int4range, PRIMARY KEY (item, valid WITHOUT OVERLAPS))",
    "CREATE TABLE sale (id int PRIMARY KEY, item int, during int4range, UNIQUE (item, during WITHOUT OVERLAPS), FOREIGN KEY (item, PERIOD during) REFERENCES price)",
    "INSERT INTO price SELECT g % 3, int4range(g, g + 3) FROM generate_series(1, 30) g",
    "INSERT INTO sale SELECT g, g % 3, int4range(g, g + 2) FROM generate_series(1, 30) g",
    "CREATE TABLE town (id int PRIMARY KEY, name text DEFAULT 'n', size int NOT NULL, CONSTRAINT big CHECK (size > 0), CHECK (id > 0) NO INHERIT)",
    "CREATE TABLE harbour (ships int, name text) INHERITS (town)",
    "CREATE TABLE capital (land text, size int NOT NULL, id int NOT NULL, name text, CONSTRAINT big CHECK (size > 0))",
    "ALTER TABLE capital INHERIT town",
    "CREATE TABLE port_capital () INHERITS (harbour, capital)",
    "CREATE INDEX harbour_ships ON harbour (ships, size)",
    "INSERT INTO town SELECT g, 't' || g, g FROM generate_series(1, 30) g",
    "INSERT INTO harbour SELECT g, 'h' || g, g, g % 5 FROM generate_series(1, 30) g",
    "INSERT INTO port_capital (id, size, land) SELECT g, g, 'l' FROM generate_series(1, 30) g",
    "CREATE TABLE mood_log (id INT PRIMARY KEY, m mood NOT NULL, tags mood[], score posint, note non_empty DEFAULT 'ok')",
    "CREATE INDEX mood_log_m ON mood_log (m)",
    "CREATE INDEX mood_log_tags ON mood_log USING gin (tags, m, note)",
    "INSERT INTO mood_log VALUES (1, 'sad', ARRAY['sad']::mood[]), (2, 'happy', ARRAY['ok','happy']::mood[])",
    "CREATE TABLE made (a INT PRIMARY KEY, b INT GENERATED ALWAYS AS (a * 2) STORED, c TEXT GENERATED ALWAYS AS ('n' || a) STORED)",
    "CREATE INDEX made_b ON made (b)",
    "INSERT INTO made SELECT g FROM generate_series(1, 40) g",
    "CREATE TABLE person (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name TEXT NOT NULL, email VARCHAR(100) COLLATE ci UNIQUE, \
     born DATE, score NUMERIC(10,2) CHECK (score >= 0), ratio REAL, code CHAR(4), wake INTERVAL, uid UUID, photo BYTEA)",
    "CREATE INDEX person_lower ON person (lower(name))",
    "CREATE INDEX person_young ON person (born) WHERE born > '2000-01-01'",
    "CREATE TABLE address (id INT PRIMARY KEY, person_id BIGINT REFERENCES person (id) ON DELETE CASCADE, city TEXT COLLATE \"pl-x-icu\", tags JSONB, codes INT[])",
    "CREATE INDEX address_person ON address (person_id)",
    "CREATE INDEX address_city ON address (city DESC, id) INCLUDE (person_id)",
    "CREATE UNIQUE INDEX address_id ON address (person_id DESC NULLS LAST, id DESC)",
    "CREATE INDEX address_city_ci ON address (city COLLATE ci)",
    "CREATE INDEX address_tags ON address USING gin (tags)",
    "CREATE INDEX address_codes ON address (codes)",
    "CREATE INDEX address_codes_gin ON address USING gin (codes)",
    "CREATE TABLE doc (body TEXT, v TSVECTOR, j JSON, e VECTOR(3), h HALFVEC(2), s SPARSEVEC(10), b BIT(4))",
    "CREATE INDEX doc_v ON doc USING gin (v)",
    "CREATE INDEX doc_e ON doc USING hnsw (e vector_l2_ops) WITH (m = 4, ef_construction = 8)",
    "CREATE TABLE text_gin (id TEXT PRIMARY KEY, tags TEXT[])",
    "CREATE INDEX text_gin_tags ON text_gin USING gin (tags)",
    "CREATE SEQUENCE ticket START 100",
    "CREATE VIEW grown AS SELECT id, name FROM person WHERE born < '2000-01-01'",
    "CREATE MATERIALIZED VIEW per_city AS SELECT city, count(*) AS n FROM address GROUP BY city",
    "CREATE UNIQUE INDEX per_city_city ON per_city (city)",
    "CREATE FUNCTION score_of(p bigint) RETURNS numeric STABLE LANGUAGE sql AS $$ SELECT sum(score) FROM person WHERE id = p $$",
    "CREATE FUNCTION score_of(city text) RETURNS numeric LANGUAGE sql AS 'SELECT sum(score_of(person_id)) FROM address a WHERE a.city = $1'",
    "CREATE FUNCTION loudest(p text) RETURNS text STRICT LANGUAGE plpgsql AS $$ DECLARE r person%ROWTYPE; s text := ''; BEGIN \
     FOR r IN SELECT * FROM person WHERE name LIKE p || '%' ORDER BY id LOOP IF r.score > 3 THEN s := s || r.name; END IF; EXIT WHEN length(s) > 50; END LOOP; RETURN s; END $$",
    "CREATE FUNCTION check_score(p numeric) RETURNS void LANGUAGE plpgsql AS 'BEGIN IF p < 0 THEN RAISE check_violation; END IF; END'",
    "CREATE FUNCTION cap_score() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN IF NEW.score > 100 THEN NEW.score := 100; END IF; RETURN NEW; END'",
    "CREATE TRIGGER person_cap_score BEFORE INSERT OR UPDATE OF score ON person FOR EACH ROW WHEN (NEW.score IS NOT NULL) EXECUTE FUNCTION cap_score()",
    "CREATE FUNCTION noop_after() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END'",
    "CREATE TRIGGER person_after_row AFTER INSERT OR UPDATE OR DELETE ON person FOR EACH ROW EXECUTE FUNCTION noop_after()",
    "CREATE TRIGGER person_after_stmt AFTER INSERT OR UPDATE OR DELETE ON person FOR EACH STATEMENT EXECUTE FUNCTION noop_after()",
    "CREATE PROCEDURE touch_person(p_id bigint) LANGUAGE plpgsql AS 'BEGIN PERFORM id FROM person WHERE id = p_id; END'",
    "CREATE SCHEMA aux",
    "CREATE TABLE aux.note (id INT PRIMARY KEY, body TEXT)",
    "CREATE INDEX aux_note_body ON aux.note (body)",
    "CREATE SEQUENCE aux.seq START 5",
    "CREATE VIEW aux.note_v AS SELECT id, body FROM aux.note",
    "CREATE FUNCTION aux.double_id(x INT) RETURNS INT IMMUTABLE LANGUAGE sql AS 'SELECT x * 2'",
    "COMMENT ON SCHEMA aux IS 'notes'",
    "CREATE ROLE staff CREATEROLE",
    "CREATE USER anna PASSWORD 'x' VALID UNTIL '2030-01-01' IN ROLE staff",
    "ALTER ROLE anna SET search_path = aux, public",
    "COMMENT ON ROLE anna IS 'the first one'",
    "GRANT SELECT (id, name), UPDATE (score) ON person TO staff WITH GRANT OPTION",
    "GRANT ALL ON ALL TABLES IN SCHEMA aux TO anna",
    "GRANT USAGE, CREATE ON SCHEMA aux TO PUBLIC",
    "GRANT CREATE ON DATABASE jadeite TO staff",
    "GRANT USAGE ON SEQUENCE ticket TO anna",
    "GRANT SELECT ON grown, trip_v, booked TO anna",
    "REVOKE EXECUTE ON FUNCTION score_of(bigint) FROM PUBLIC",
    "ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO staff",
    "ALTER DEFAULT PRIVILEGES FOR ROLE anna IN SCHEMA aux GRANT USAGE ON SEQUENCES TO staff WITH GRANT OPTION",
    "ALTER DEFAULT PRIVILEGES FOR ROLE staff REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC",
    "ALTER VIEW aux.note_v SET (security_invoker = true)",
    "ALTER FUNCTION aux.double_id(int) SECURITY DEFINER",
    "ALTER TABLE person ENABLE ROW LEVEL SECURITY",
    "ALTER TABLE aux.note ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY",
    "CREATE POLICY adults ON person TO anna, staff USING (score > 1) WITH CHECK (name <> 'x')",
    "CREATE POLICY known ON person AS RESTRICTIVE FOR SELECT USING (id IN (SELECT id FROM aux.note))",
    "CREATE POLICY own ON aux.note FOR INSERT WITH CHECK (aux.double_id(id) > 0)",
    "COMMENT ON POLICY adults ON person IS 'who may see it'",
    "CREATE TABLE sales (id INT GENERATED BY DEFAULT AS IDENTITY, day DATE NOT NULL, kind TEXT, person BIGINT REFERENCES person, CHECK (id > 0), PRIMARY KEY (id, day, kind)) PARTITION BY RANGE (day)",
    "CREATE TABLE sales_old PARTITION OF sales FOR VALUES FROM (MINVALUE) TO ('2026-01-01')",
    "CREATE TABLE sales_new PARTITION OF sales FOR VALUES FROM ('2026-01-01') TO (MAXVALUE) PARTITION BY LIST (kind)",
    "CREATE TABLE sales_a PARTITION OF sales_new FOR VALUES IN ('a', NULL)",
    "CREATE TABLE sales_rest PARTITION OF sales_new DEFAULT PARTITION BY HASH (id, kind)",
    "CREATE TABLE sales_h0 PARTITION OF sales_rest FOR VALUES WITH (MODULUS 2, REMAINDER 0)",
    "CREATE TABLE sales_h1 PARTITION OF sales_rest FOR VALUES WITH (MODULUS 2, REMAINDER 1)",
    "CREATE INDEX sales_kind ON sales (kind, id)",
    "CREATE TRIGGER sales_t AFTER INSERT ON sales FOR EACH ROW EXECUTE FUNCTION noop_after()",
    "INSERT INTO sales (day, kind) SELECT date '2025-12-01' + g, chr(97 + g % 4) FROM generate_series(1, 80) g",
    "ALTER TABLE booked OWNER TO staff",
    "ALTER VIEW trip_v OWNER TO anna",
    "ALTER TYPE mood OWNER TO staff",
    "COMMENT ON TABLE aux.note IS 'a note'",
    "COMMENT ON COLUMN aux.note.id IS 'number'",
    "COMMENT ON COLUMN person.email IS 'unique address'",
    "COMMENT ON SEQUENCE aux.seq IS 'numbers'",
    "COMMENT ON DOMAIN posint IS 'positive'",
    "COMMENT ON TYPE mood IS 'how'",
    "COMMENT ON FUNCTION score_of(text) IS 'by name'",
    "COMMENT ON VIEW aux.note_v IS 'notes view'",
    "COMMENT ON TRIGGER person_cap_score ON person IS 'cap'",
    "CREATE TABLE numbered (o oid PRIMARY KEY, many oid[])",
    "INSERT INTO numbered SELECT g::text::oid, ARRAY[g::text::oid, NULL, 7] FROM generate_series(1, 40) g",
    "CREATE INDEX ON numbered (many)",
    "CREATE INDEX ON numbered USING gin (many)",
    "CREATE VIEW seen_as AS SELECT 'pg_class'::regclass AS r, pg_typeof(o) AS t, tableoid AS n FROM numbered",
];

const QUERIES: &[&str] = &[
    "SELECT tableoid::regclass, * FROM town WHERE size < 9 ORDER BY id",
    "SELECT t.name, h.ships FROM town t JOIN harbour h ON h.size = t.size WHERE h.ships = 2",
    "SELECT inhrelid::regclass, inhparent::regclass FROM pg_inherits",
    "SELECT *, to_tsvector(lang, body), ts_lexize(d, 'raz') FROM notes",
    "SELECT id FROM notes WHERE to_tsvector(lang, body) @@ 'pgsql | w7'",
    "SELECT * FROM ts_debug('mine', 'one two raz')",
    "SELECT * FROM pg_ts_config_map, pg_ts_dict WHERE mapdict = oid",
    "SELECT * FROM person",
    "SELECT * FROM person WHERE id = 7",
    "SELECT * FROM person WHERE id BETWEEN 10 AND 40 ORDER BY id DESC",
    "SELECT id FROM person WHERE email = 'p12@x.pl'",
    "SELECT id FROM person WHERE lower(name) = 'name 33'",
    "SELECT id FROM person WHERE email > 'P5' ORDER BY email LIMIT 20",
    "SELECT id FROM address WHERE city = 'C3' COLLATE ci ORDER BY city",
    "SELECT * FROM information_schema.collations",
    "SELECT * FROM information_schema.applicable_roles",
    "SELECT current_user, pg_has_role('anna', 'staff', 'USAGE')",
    "SELECT id FROM person WHERE born > '2010-01-01'",
    "SELECT * FROM information_schema.table_privileges",
    "SELECT aux.double_id(4), (SELECT count(*) FROM aux.note_v)",
    "SELECT * FROM information_schema.column_privileges",
    "SELECT * FROM information_schema.usage_privileges",
    "SELECT * FROM information_schema.role_routine_grants",
    "SELECT id FROM shapes WHERE p <@ box '(4,0),(0,-4)'",
    "SELECT id FROM shapes ORDER BY p <-> '(3,3)' LIMIT 40",
    "SELECT id, g FROM shapes WHERE id > 0 AND b @> box '(2,2),(1,1)' ORDER BY b <-> '(50,50)' LIMIT 3",
    "SELECT has_table_privilege('anna', 'booked', 'DELETE'), has_function_privilege('anna', 'score_of(bigint)', 'EXECUTE'), has_schema_privilege('anna', 'aux', 'CREATE')",
    "SELECT count(*), sum(score), avg(ratio), max(wake) FROM person GROUP BY code",
    "SELECT * FROM address a JOIN person p ON p.id = a.person_id WHERE a.city = 'c3'",
    "SELECT id FROM address WHERE tags @> '{\"k\": 3}'",
    "SELECT id FROM address WHERE tags ? 'k'",
    "SELECT codes[1][1], codes[2:2], codes FROM address WHERE 3 = ANY(codes) ORDER BY codes",
    "SELECT id FROM address WHERE codes = '{{5,NULL},{6,2}}'",
    "SELECT id FROM address WHERE codes @> '{5}'",
    "SELECT id FROM address WHERE codes && '{2,6}'",
    "SELECT body FROM doc WHERE v @@ to_tsquery('word5 & word7')",
    "SELECT count(*) FROM doc WHERE v @@ to_tsquery('common')",
    "SELECT count(*) FROM text_gin WHERE tags @> ARRAY['shared']",
    "SELECT id FROM near WHERE w LIKE '%word%'",
    "SELECT id FROM near WHERE w % 'word 1'",
    "SELECT k FROM kv WHERE v @> 'k=>v1'::hstore",
    "SELECT k FROM kv WHERE v ? 'k'",
    "SELECT p FROM tree WHERE p <@ 'top.n1'::ltree",
    "SELECT body FROM doc ORDER BY e <-> '[1,2,3]' LIMIT 5",
    "SELECT * FROM doc",
    "SELECT * FROM grown",
    "SELECT * FROM made WHERE b > 10",
    "SELECT * FROM information_schema.column_column_usage",
    "SELECT * FROM per_city WHERE city = 'c1'",
    "SELECT * FROM information_schema.tables",
    "SELECT * FROM information_schema.columns",
    "SELECT * FROM information_schema.table_constraints",
    "SELECT * FROM information_schema.views",
    "SELECT nextval('ticket')",
    "SELECT id, score_of(id) FROM person WHERE id < 20",
    "SELECT score_of('c3'::text)",
    "SELECT loudest('name'), check_score(5)",
    "SELECT * FROM information_schema.routines JOIN information_schema.parameters USING (specific_name)",
    "SELECT * FROM information_schema.triggers",
    "SELECT * FROM information_schema.triggered_update_columns",
    "SELECT length(photo) FROM person ORDER BY id LIMIT 3",
    "SELECT id, aux.double_id(id), body FROM aux.note_v ORDER BY id",
    "SELECT nextval('aux.seq')",
    "SELECT id, m FROM mood_log WHERE m >= 'ok' ORDER BY m",
    "SELECT id FROM mood_log WHERE tags @> ARRAY['ok']::mood[]",
    "SELECT * FROM trips ORDER BY t",
    "SELECT id, (t).a.*, (all_places[1]).street FROM trips WHERE (t).a.street = 's7'",
    "SELECT * FROM trip_v",
    "SELECT all_no(t), listed((t).a.street, id) FROM trips",
    "SELECT * FROM information_schema.attributes",
    "SELECT enum_range(NULL::mood)",
    "SELECT domain_name, data_type, domain_default FROM information_schema.domains ORDER BY domain_name",
    "SELECT constraint_name, domain_name FROM information_schema.domain_constraints ORDER BY domain_name, constraint_name",
    "SELECT domain_name, table_name, column_name FROM information_schema.column_domain_usage ORDER BY domain_name",
    "SELECT id, score, note FROM mood_log ORDER BY id",
    "SELECT * FROM sales ORDER BY day LIMIT 9",
    "SELECT * FROM sales WHERE day > '2026-01-10' AND kind = 'b'",
    "SELECT count(*) FROM sales_new",
    "SELECT * FROM numbered WHERE o > 5 OR many @> '{7}'",
    "SELECT * FROM seen_as",
    "SELECT oid::regclass, pg_get_viewdef(oid), relacl FROM pg_class WHERE oid > 16383",
    "SELECT attrelid::regclass, attname, format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid > 16383",
    "SELECT pg_get_indexdef(indexrelid), indclass, indkey FROM pg_index",
    "SELECT pg_get_constraintdef(oid) FROM pg_constraint",
    "SELECT oid::regprocedure, pg_get_functiondef(oid) FROM pg_proc WHERE oid > 16383 AND prokind <> 'a'",
    "SELECT t.*, p.* FROM pg_depend t, pg_policies p, pg_trigger g LIMIT 200",
];

const WRITES: &[&str] = &[
    "UPDATE town SET size = size + 1 WHERE id % 3 = 0",
    "DELETE FROM town WHERE name = 'h7'",
    "ALTER TABLE town ADD COLUMN more int DEFAULT 5",
    "ALTER TABLE town DROP COLUMN name",
    "ALTER TABLE harbour NO INHERIT town",
    "ALTER TABLE harbour RENAME TO docks",
    "DROP TABLE harbour CASCADE",
    "TRUNCATE town",
    "INSERT INTO notes (id, body) VALUES (99, 'indices pg')",
    "ALTER TEXT SEARCH DICTIONARY few (Accept = false)",
    "DROP TEXT SEARCH CONFIGURATION mine CASCADE",
    "ALTER TEXT SEARCH CONFIGURATION mine RENAME TO own",
    "DELETE FROM notes WHERE id < 9",
    "INSERT INTO person (name, email, born, score) VALUES ('new', 'new@x.pl', '2015-05-05', 1)",
    "UPDATE person SET score = score + 1, photo = NULL WHERE id % 3 = 0",
    "UPDATE person SET email = 'moved' || id WHERE id < 10",
    "DELETE FROM person WHERE id % 5 = 0",
    "INSERT INTO address VALUES (1000, 1, 'c9', '{\"k\": 1}', '[0:1]={1,2}')",
    "UPDATE address SET tags = '{\"z\": [1,2]}' WHERE id < 20",
    "UPDATE address SET codes[1][2] = 7 WHERE id < 30",
    "INSERT INTO made VALUES (100)",
    "UPDATE made SET a = a + 1000 WHERE b < 20",
    "ALTER TABLE made DROP COLUMN b",
    "DELETE FROM doc WHERE body LIKE '%3%'",
    "INSERT INTO doc VALUES ('fresh word1', 'word1', '{}', '[3,2,1]', '[1,1]', '{1:1}/10', B'1100')",
    "DELETE FROM text_gin WHERE id < 'k050'",
    "INSERT INTO text_gin VALUES ('k999', ARRAY['shared', 'new'])",
    "VACUUM",
    "REFRESH MATERIALIZED VIEW CONCURRENTLY per_city",
    "ALTER TABLE person ADD COLUMN extra INT DEFAULT 5",
    "ALTER TABLE address ALTER COLUMN city TYPE VARCHAR(50)",
    "CREATE INDEX later ON doc (body)",
    "UPDATE sales SET day = day + 20, kind = 'a' WHERE id % 3 = 0",
    "INSERT INTO sales (day, kind) VALUES ('2025-01-01', 'q'), ('2027-01-01', 'q')",
    "DELETE FROM sales WHERE kind = 'c'",
    "ALTER TABLE sales ADD COLUMN extra INT DEFAULT 5",
    "ALTER TABLE sales DETACH PARTITION sales_new",
    "DROP TABLE sales_a",
    "DROP INDEX sales_kind",
    "DROP TABLE sales",
    "TRUNCATE doc",
    "DROP MATERIALIZED VIEW per_city",
    "CREATE OR REPLACE FUNCTION score_of(p bigint) RETURNS numeric LANGUAGE sql AS 'SELECT 1'",
    "DROP FUNCTION score_of(text)",
    "DROP TRIGGER person_cap_score ON person",
    "DROP TABLE address",
    "DROP COLLATION ci CASCADE",
    "GRANT SELECT (score) ON person TO anna",
    "REVOKE ALL ON person FROM staff CASCADE",
    "REVOKE ALL ON ALL TABLES IN SCHEMA aux FROM anna",
    "ALTER POLICY adults ON person TO staff USING (score > 2)",
    "ALTER POLICY known ON person RENAME TO noted",
    "DROP POLICY own ON aux.note",
    "ALTER TABLE person RENAME COLUMN score TO points",
    "ALTER TABLE aux.note RENAME TO notes",
    "ALTER SCHEMA aux OWNER TO staff",
    "ALTER TABLE booked OWNER TO anna",
    "DROP ROLE anna",
    "CREATE TABLE aux.later (id INT GENERATED ALWAYS AS IDENTITY)",
    "ALTER DEFAULT PRIVILEGES REVOKE SELECT ON TABLES FROM staff",
    "ALTER SCHEMA aux RENAME TO aux2",
    "DROP SCHEMA aux CASCADE",
    "REASSIGN OWNED BY staff TO anna",
    "DROP OWNED BY staff CASCADE",
    "DROP OWNED BY anna",
    "CREATE TABLE fresh (x INT PRIMARY KEY)",
    "INSERT INTO aux.note VALUES (99, 'extra')",
    "REINDEX SCHEMA aux",
    "UPDATE trips SET t.b.no = id, all_places[2].m = 'ok' WHERE id < 20",
    "ALTER TYPE place RENAME ATTRIBUTE street TO road",
    "ALTER TYPE place ADD ATTRIBUTE zip text",
    "ALTER TYPE place DROP ATTRIBUTE m",
    "ALTER DOMAIN posint SET DEFAULT 5",
    "ALTER DOMAIN posint ADD CONSTRAINT posint_hi CHECK (VALUE < 1000)",
    "ALTER DOMAIN posint DROP CONSTRAINT posint_hi",
    "COMMENT ON TABLE aux.note IS 'changed'",
    "COMMENT ON COLUMN aux.note.id IS NULL",
];

/// Baza ze wszystkimi rodzajami stron: drzewa tabel i indeksów (też z dużymi kluczami), przepełnienia,
/// skompresowane wartości, GIN, HNSW, katalog z widokami, lista wolnych stron i drzewo klucz–wartość.
fn build(path: &std::path::Path) {
    remove(path);
    let db = Db::open(path).unwrap();
    for sql in SETUP {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    let mut tx = db.begin().unwrap();
    for i in 1..=120i64 {
        let photo = if i % 10 == 0 { vec![(i % 251) as u8; 9000] } else { vec![1, 2, 3] };
        let sql = "INSERT INTO person (name, email, born, score, ratio, code, wake, uid, photo) VALUES ($1, $2, $3::date, $4::numeric, $5::real, $6, $7::interval, gen_random_uuid(), $8)";
        let born = format!("{}-0{}-1{}", 1960 + i % 60, 1 + i % 9, i % 9);
        tx.execute(
            sql,
            &[
                Value::Text(format!("Name {i}")),
                Value::Text(format!("p{i}@x.pl")),
                Value::Text(born),
                Value::Text(format!("{}.5", i)),
                Value::Text(format!("{}.25", i)),
                Value::Text(format!("c{}", i % 7)),
                Value::Text(format!("{} days {} hours", i % 30, i % 24)),
                Value::Bytea(photo),
            ],
        )
        .unwrap();
        let tags = format!("{{\"k\": {}, \"list\": [{}, \"s{}\"]}}", i % 5, i, i % 3);
        tx.execute("INSERT INTO address VALUES ($1, $2, $3, $4::jsonb, ARRAY[[$1, NULL], [$1 + 1, 2]])", &[Value::Integer(i as i32), Value::BigInt(i), Value::Text(format!("c{}", i % 6)), Value::Text(tags)])
            .unwrap();
        if i <= 10 {
            tx.execute("INSERT INTO aux.note VALUES ($1, $2)", &[Value::Integer(i as i32), Value::Text(format!("aux {i}"))]).unwrap();
        }
        let words: Vec<String> = (0..12).map(|k| format!("word{}", (i * 7 + k * 3) % 40)).collect();
        let body = format!("common {} {}", words.join(" "), " padding text that compresses well".repeat(if i % 15 == 0 { 200 } else { 1 }));
        tx.execute(
            "INSERT INTO doc VALUES ($1, to_tsvector('english', $1), $2::json, $3::vector, $4::halfvec, $5::sparsevec, $6::bit(4))",
            &[
                Value::Text(body),
                Value::Text(format!("{{\"i\": {i}}}")),
                Value::Text(format!("[{},{},{}]", i % 10, i % 7, i % 3)),
                Value::Text(format!("[{},{}]", i % 4, i % 5)),
                Value::Text(format!("{{{}:{}}}/10", 1 + i % 10, i)),
                Value::Text(format!("{:04b}", i % 16)),
            ],
        )
        .unwrap();
    }
    // Wieloporcjowe skompresowane listy postowań GIN: MODE_DELTA (doc) oraz MODE_PREFIX (text_gin).
    tx.execute("INSERT INTO doc SELECT 'common bulk' || g, to_tsvector('english', 'common rare' || (g % 5)), '{}', '[0,0,0]', '[0,0]', '{1:1}/10', B'0000' FROM generate_series(1, 320) g", &[]).unwrap();
    tx.execute("INSERT INTO text_gin SELECT 'k' || lpad(g::text, 4, '0'), ARRAY['shared', 'grp' || (g % 3)] FROM generate_series(1, 350) g", &[]).unwrap();
    for i in 0..400u32 {
        let value = if i % 50 == 0 { vec![b'x'; 20_000] } else { format!("value {i}").into_bytes() };
        tx.put(format!("key-{i:05}").repeat(1 + (i % 3) as usize).as_bytes(), &value).unwrap();
    }
    tx.commit().unwrap();
    db.execute("REFRESH MATERIALIZED VIEW per_city", &[]).unwrap();
    // wolne strony na liście
    db.execute("CREATE TABLE gone (x INT PRIMARY KEY, pad TEXT)", &[]).unwrap();
    db.execute("INSERT INTO gone SELECT g, repeat('z', 300) FROM generate_series(1, 200) g", &[]).unwrap();
    db.execute("DROP TABLE gone", &[]).unwrap();
    for i in 0..400u32 {
        if i % 7 == 0 {
            db.delete(format!("key-{i:05}").repeat(1 + (i % 3) as usize).as_bytes()).unwrap();
        }
    }
    db.check_integrity().unwrap();
    db.close().unwrap();
}

/// Jedno uszkodzenie: kilka bajtów albo pól strony, albo treść innej strony; suma kontrolna poprawiona.
fn corrupt(bytes: &mut [u8], rng: &mut Rng) -> String {
    let pages = bytes.len() / 4096;
    let page = rng.below(pages as u64) as usize;
    let mut what = format!("page {page} (type {})", bytes[page * 4096 + 4]);
    if rng.below(8) == 0 && pages > 1 {
        let from = 1 + rng.below(pages as u64 - 1) as usize;
        let copy = bytes[from * 4096..(from + 1) * 4096].to_vec();
        bytes[page * 4096..(page + 1) * 4096].copy_from_slice(&copy);
        what += &format!(" <- copy of page {from}");
    } else {
        let buf = &mut bytes[page * 4096..(page + 1) * 4096];
        let area = u16::from_le_bytes([buf[16], buf[17]]) as usize;
        for _ in 0..1 + rng.below(3) {
            let pos = match rng.below(4) {
                0 => 5 + rng.below(40) as usize,
                1 if (24..4090).contains(&area) => area + rng.below(48) as usize,
                2 => 24 + rng.below(128) as usize,
                _ => 5 + rng.below(4091) as usize,
            }
            .min(4095);
            match rng.below(4) {
                0 => buf[pos] = rng.below(256) as u8,
                1 => buf[pos] = [0, 1, 0x7f, 0x80, 0xff][rng.below(5) as usize],
                2 if pos + 2 <= 4096 => {
                    let v: u16 = [0, 1, 2, 0x7fff, 0x8000, 0xffff, 4095, 4096, 0x4000, 0xc000][rng.below(10) as usize];
                    buf[pos..pos + 2].copy_from_slice(&v.to_le_bytes());
                }
                _ if pos + 8 <= 4096 => {
                    let v: u64 = [0, 1, page as u64, pages as u64 - 1, pages as u64, rng.below(pages as u64), u64::MAX][rng.below(7) as usize];
                    buf[pos..pos + 8].copy_from_slice(&v.to_le_bytes());
                }
                _ => buf[pos] ^= 0x10,
            }
            what += &format!(" @{pos}");
        }
    }
    seal(bytes, page);
    what
}

/// Poprawia sumę kontrolną strony.
fn seal(bytes: &mut [u8], page: usize) {
    let buf = &mut bytes[page * 4096..(page + 1) * 4096];
    let seed = crc32c::crc32c(&(page as u64).to_le_bytes());
    let crc = crc32c::crc32c_append(seed, &buf[4..]);
    buf[..4].copy_from_slice(&crc.to_le_bytes());
}

fn exercise(path: &std::path::Path, rng: &mut Rng) {
    let o = Options::new().cache_pages(32).sync(SyncMode::Normal);
    let Ok(db) = Db::open_with(path, o) else { return };
    let _ = db.check_integrity();
    for (k, v) in db.iter().map_while(Result::ok).take(500) {
        let _ = db.get(&k);
        let _ = v;
    }
    let _ = db.get(b"key-00050");
    for sql in QUERIES {
        if let Ok(rows) = db.query(sql, &[]) {
            for row in rows {
                if row.is_err() {
                    break;
                }
            }
        }
    }
    // to samo jako zwykła rola: większość to odmowy
    let anna = db.session();
    if anna.execute("SET ROLE anna", &[]).is_ok() {
        for sql in QUERIES {
            if let Ok(rows) = anna.query(sql, &[]) {
                rows.take(1000).for_each(drop);
            }
        }
        let _ = anna.execute(WRITES[rng.below(WRITES.len() as u64) as usize], &[]);
    }
    drop(anna);
    // kilka zapisów w losowej kolejności, potem odczyty jeszcze raz
    for _ in 0..4 {
        let sql = WRITES[rng.below(WRITES.len() as u64) as usize];
        let _ = db.execute(sql, &[]);
    }
    let _ = db.put(b"key-00051", &[7; 5000]);
    let _ = db.delete(b"key-00052");
    for sql in QUERIES.iter().step_by(3) {
        if let Ok(rows) = db.query(sql, &[]) {
            rows.take(1000).for_each(drop);
        }
    }
    let _ = db.check_integrity();
    let backup = PathBuf::from(format!("{}-backup", path.display()));
    remove(&backup);
    let _ = db.backup_to(&backup);
    remove(&backup);
    let _ = db.close();
}

#[test]
fn corrupted_pages_never_panic() {
    let original_path = temp("original");
    build(&original_path);
    let original = std::fs::read(&original_path).unwrap();
    remove(&original_path);
    let rounds: u64 = std::env::var("JADEITE_CORRUPT_ROUNDS").ok().and_then(|s| s.parse().ok()).unwrap_or(if cfg!(debug_assertions) { 60 } else { 300 });
    let seed: u64 = std::env::var("JADEITE_CORRUPT_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(0xC0FF_EE15);
    let failures: &'static Mutex<Vec<String>> = Box::leak(Box::new(Mutex::new(Vec::new())));
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|info| {
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let msg = info.payload().downcast_ref::<String>().cloned().or_else(|| info.payload().downcast_ref::<&str>().map(|s| s.to_string()));
        eprintln!("PANIC at {at}: {}", msg.unwrap_or_default());
    }));
    for round in 0..rounds {
        let mut rng = Rng(seed ^ round.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut bytes = original.clone();
        let mut what = Vec::new();
        for _ in 0..1 + rng.below(3) {
            what.push(corrupt(&mut bytes, &mut rng));
        }
        let path = temp("round");
        remove(&path);
        std::fs::write(&path, &bytes).unwrap();
        let p = path.clone();
        let handle = std::thread::Builder::new()
            .stack_size(8 << 20)
            .spawn(move || catch_unwind(AssertUnwindSafe(|| exercise(&p, &mut rng))).is_ok())
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !handle.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if !handle.is_finished() {
            failures.lock().unwrap().push(format!("round {round}: HANG after {}", what.join(", ")));
            break;
        }
        if !handle.join().unwrap() {
            failures.lock().unwrap().push(format!("round {round}: panic after {}", what.join(", ")));
        }
        remove(&path);
    }
    std::panic::set_hook(hook);
    let failures = failures.lock().unwrap();
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// Tabela z 5000 wierszy, w której dziecko `to` korzenia wskazuje na tę samą stronę co dziecko `from` (0 = pierwsze).
fn with_repeated_leaf(name: &str, rows: u32, pick: impl Fn(usize) -> (usize, usize)) -> PathBuf {
    let path = temp(name);
    remove(&path);
    let db = Db::open(&path).unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY, a INT)", &[]).unwrap();
    db.execute("INSERT INTO t SELECT g, g FROM generate_series(1, $1) g", &[Value::Integer(rows as i32)]).unwrap();
    db.close().unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]) as usize;
    // korzeń tabeli = strona wewnętrzna z największą liczbą kluczy
    let root = (1..bytes.len() / 4096).filter(|p| bytes[p * 4096 + 4] == 3).max_by_key(|p| u16_at(&bytes, p * 4096 + 6)).unwrap();
    let at = root * 4096;
    let keys = u16_at(&bytes, at + 6);
    let child = |b: &[u8], i: usize| if i == 0 { at + 24 } else { at + u16_at(b, at + 32 + 2 * (i - 1)) + 2 };
    let (from, to) = pick(keys);
    let (from, to) = (child(&bytes, from), child(&bytes, to));
    bytes.copy_within(from..from + 8, to);
    seal(&mut bytes, root);
    std::fs::write(&path, &bytes).unwrap();
    path
}

fn assert_corrupted(path: &std::path::Path, statements: &[&str]) {
    let db = Db::open(path).unwrap();
    for sql in statements {
        let e = db.execute(sql, &[]).unwrap_err();
        assert!(matches!(e, jadeite::Error::Corruption(_)), "{sql}: {e}");
    }
    assert!(db.check_integrity().is_err());
    drop(db);
    remove(path);
}

/// Ostatni liść podmieniony na pierwszy: klucze się cofają, a tabela czytana porcjami zaczynałaby od nowa bez końca.
#[test]
fn keys_going_backwards_end_a_table_scan() {
    let path = with_repeated_leaf("backwards", 5000, |keys| (0, keys));
    assert_corrupted(&path, &["CREATE INDEX t_a ON t (a)", "ALTER TABLE t ADD CHECK (a > 0)"]);
}

/// Ten sam wiersz przeczytany dwa razy w jednej porcji: to uszkodzenie, a nie powtórzona wartość indeksu.
#[test]
fn row_read_twice_while_building_an_index() {
    let path = with_repeated_leaf("twice", 400, |_| (0, 1));
    assert_corrupted(&path, &["CREATE INDEX t_a ON t (a)", "CREATE INDEX t_b ON t (a, id DESC)"]);
}
