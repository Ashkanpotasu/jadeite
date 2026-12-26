-- mode: statements
-- `PREPARE`, `LOCK TABLE`, `DISCARD`, `TABLESAMPLE`, `ON CONFLICT DO SELECT` i drobne funkcje (0.14.0, 26b). `;;` rozdziela instrukcje jednej transakcji.

CREATE TABLE t (id int PRIMARY KEY, name varchar(10), at date)
INSERT INTO t VALUES (1, 'a', '2026-01-01'), (2, 'b', '2026-01-02'), (3, 'c', NULL)
CREATE TABLE u (id int, t_id int REFERENCES t)

-- PREPARE i EXECUTE
PREPARE p AS SELECT * FROM t WHERE id = $1;; EXECUTE p(2);; EXECUTE p('3');; EXECUTE p(1 + 1);; EXECUTE p(NULL)
PREPARE p AS SELECT * FROM t WHERE id = $1;; EXECUTE p('x')
PREPARE p AS SELECT * FROM t WHERE id = $1;; EXECUTE p(true)
PREPARE p AS SELECT * FROM t WHERE id = $1;; EXECUTE p
PREPARE p AS SELECT * FROM t WHERE id = $1;; EXECUTE p(1, 2)
PREPARE p AS SELECT * FROM t WHERE id = $1;; EXECUTE p((SELECT 1))
PREPARE p AS SELECT * FROM t WHERE id = $1;; EXECUTE p(count(*))
PREPARE p AS SELECT * FROM t WHERE id = $1;; EXECUTE p(1.4)
PREPARE p AS SELECT 1;; PREPARE p AS SELECT 2
EXECUTE nope(1)
EXPLAIN EXECUTE nope(1)
DEALLOCATE nope
DEALLOCATE ALL
DEALLOCATE PREPARE ALL
PREPARE bad AS SELECT * FROM missing
PREPARE bad AS SELECT foo FROM t
PREPARE bad AS SELEC 1
PREPARE bad (nonsense) AS SELECT 1
PREPARE bad AS CREATE TABLE x (a int)
PREPARE bad AS SELECT $1 + $2
PREPARE i (int, text, date) AS INSERT INTO t VALUES ($1, $2, $3) RETURNING *;; EXECUTE i(4, 'd', '2026-02-03')
PREPARE i (int, text, date) AS INSERT INTO t VALUES ($1, $2, $3) RETURNING *;; EXECUTE i(4, 'd', '2026-02-03')
PREPARE i (int, text) AS INSERT INTO t VALUES ($1, $2);; EXECUTE i(5, 'much too long for it')
PREPARE c AS UPDATE t SET name = $2 WHERE id = $1;; EXECUTE c(4, 'dd');; SELECT name FROM t WHERE id = 4
PREPARE c AS DELETE FROM t WHERE id = $1 RETURNING name;; EXECUTE c(4);; EXECUTE c(4)
PREPARE p AS SELECT id, name FROM t WHERE id < $1;; CREATE TABLE made AS EXECUTE p(3);; SELECT * FROM made ORDER BY id
PREPARE p AS SELECT id FROM t;; CREATE TABLE empty AS EXECUTE p WITH NO DATA;; SELECT count(*) FROM empty
PREPARE p AS UPDATE t SET at = NULL;; CREATE TABLE no AS EXECUTE p
PREPARE x (int, int) AS SELECT $1 + 1;; EXECUTE x(1, 2)
PREPARE v AS VALUES ($1::int), ($1 + 1);; EXECUTE v(7)
PREPARE w AS WITH x AS (SELECT $1::int a) SELECT a * 2 FROM x;; EXECUTE w(8)
PREPARE m AS MERGE INTO u USING (VALUES ($1::int)) s(id) ON u.id = s.id WHEN NOT MATCHED THEN INSERT VALUES (s.id, 1) RETURNING merge_action(), u.id;; EXECUTE m(1)
PREPARE a AS SELECT 1;; PREPARE b (text) AS SELECT $1;; SELECT name, parameter_types, result_types, from_sql FROM pg_prepared_statements ORDER BY name
PREPARE a AS SELECT 1;; DEALLOCATE a;; SELECT count(*) FROM pg_prepared_statements
PREPARE a AS SELECT 1;; DISCARD PLANS;; EXECUTE a
PREPARE a AS SELECT * FROM t WHERE id = 1;; ALTER TABLE t RENAME COLUMN at TO day;; EXECUTE a;; ALTER TABLE t RENAME COLUMN day TO at
PREPARE a AS SELECT * FROM made;; DROP TABLE made;; EXECUTE a
DO $$ BEGIN EXECUTE 'SELECT 1'; END $$

-- DISCARD
DISCARD ALL
DISCARD PLANS
DISCARD TEMP
DISCARD TEMPORARY
DISCARD SEQUENCES
DISCARD something
SELECT 1;; DISCARD ALL
CREATE TEMP TABLE tt (a int);; DISCARD TEMP;; SELECT * FROM tt

-- LOCK TABLE
CREATE VIEW v AS SELECT id FROM t
CREATE SEQUENCE q START 5 INCREMENT -2 MAXVALUE 10 CYCLE
CREATE MATERIALIZED VIEW mat AS SELECT 1 AS a
LOCK TABLE t
SELECT 1;; LOCK TABLE t
SELECT 1;; LOCK t, u IN SHARE ROW EXCLUSIVE MODE
SELECT 1;; LOCK TABLE ONLY t IN ACCESS SHARE MODE NOWAIT
SELECT 1;; LOCK TABLE v IN SHARE UPDATE EXCLUSIVE MODE
SELECT 1;; LOCK TABLE missing
SELECT 1;; LOCK TABLE q
SELECT 1;; LOCK TABLE mat
SELECT 1;; LOCK TABLE t IN FANCY MODE
DO $$ BEGIN LOCK TABLE t IN EXCLUSIVE MODE; END $$

-- ANALYZE
ANALYZE t
ANALYZE VERBOSE t (id)
ANALYZE (SKIP_LOCKED false) t, u
ANALYZE missing

-- TABLESAMPLE
SELECT count(*) FROM t TABLESAMPLE BERNOULLI (100)
SELECT count(*) FROM t TABLESAMPLE SYSTEM (0) REPEATABLE (3)
SELECT count(*) FROM t AS x TABLESAMPLE system ('100') WHERE x.id > 1
SELECT count(*) FROM t TABLESAMPLE SYSTEM (101)
SELECT count(*) FROM t TABLESAMPLE SYSTEM (-1)
SELECT count(*) FROM t TABLESAMPLE SYSTEM (NULL)
SELECT count(*) FROM t TABLESAMPLE SYSTEM (10) REPEATABLE (NULL)
SELECT count(*) FROM t TABLESAMPLE nosuch (10)
SELECT count(*) FROM t TABLESAMPLE bernoulli (10, 20)
SELECT count(*) FROM t TABLESAMPLE bernoulli ('x')
SELECT count(*) FROM v TABLESAMPLE bernoulli (100)
SELECT count(*) FROM (SELECT 1) s TABLESAMPLE bernoulli (100)
WITH q AS (SELECT 1) SELECT count(*) FROM q TABLESAMPLE bernoulli (100)

-- ON CONFLICT DO SELECT
INSERT INTO t VALUES (1, 'z') ON CONFLICT (id) DO SELECT RETURNING *
INSERT INTO t VALUES (1, 'z'), (7, 'new') ON CONFLICT (id) DO SELECT RETURNING id, name, old.id, new.id
INSERT INTO t VALUES (1, 'z'), (1, 'y') ON CONFLICT (id) DO SELECT RETURNING id
INSERT INTO t VALUES (1, 'z'), (1, 'y') ON CONFLICT (id) DO SELECT FOR UPDATE RETURNING id
INSERT INTO t VALUES (9, 'z'), (9, 'y') ON CONFLICT (id) DO SELECT FOR UPDATE RETURNING id
INSERT INTO t VALUES (10, 'z'), (10, 'y') ON CONFLICT (id) DO SELECT RETURNING id, name
INSERT INTO t VALUES (1, 'z'), (2, 'y') ON CONFLICT (id) DO SELECT WHERE excluded.name = 'y' RETURNING id
INSERT INTO t VALUES (1, 'z') ON CONFLICT DO SELECT RETURNING id
INSERT INTO t VALUES (1, 'z') ON CONFLICT (id) DO SELECT
INSERT INTO t VALUES (1, 'z') ON CONFLICT ON CONSTRAINT t_pkey DO SELECT FOR KEY SHARE RETURNING name
INSERT INTO t VALUES (1, 'z') ON CONFLICT (name) DO SELECT RETURNING name
WITH i AS (INSERT INTO t VALUES (1, 'z'), (12, 'n') ON CONFLICT (id) DO SELECT RETURNING id, name) SELECT * FROM i ORDER BY id
SELECT count(*) FROM t

-- liczby
SELECT round(erf(0.5)::numeric, 13), round(erfc(0.5)::numeric, 13), round(gamma(0.5)::numeric, 13), round(lgamma(100)::numeric, 11)
SELECT erf(0), erf('inf'), erfc('-inf'), erf('nan'), gamma(1), gamma(5), gamma('inf'), gamma('nan'), lgamma(1), lgamma('inf'), lgamma('-inf')
SELECT gamma(0)
SELECT gamma(-1)
SELECT gamma('-inf')
SELECT gamma(172)
SELECT gamma(-200.5)
SELECT lgamma(0)
SELECT lgamma(-1)
SELECT lgamma(1e308)

-- informacje o systemie
SELECT txid_current() = txid_current(), txid_current() = txid_current_if_assigned(), pg_typeof(txid_current())
SELECT txid_current_if_assigned() IS NULL, pg_current_xact_id_if_assigned() IS NULL
SELECT pg_input_is_valid('42', 'integer'), pg_input_is_valid('42000000000', 'integer'), pg_input_is_valid('abcd', 'varchar(3)'), pg_input_is_valid('abc ', 'char(3)'), pg_input_is_valid('2025-02-30', 'date'), pg_input_is_valid(NULL, 'date')
SELECT * FROM pg_input_error_info('42000000000', 'integer')
SELECT * FROM pg_input_error_info('abcd', 'varchar(3)')
SELECT * FROM pg_input_error_info('{1,x}', 'int[]')
SELECT * FROM pg_input_error_info('{"a":', 'jsonb')
SELECT * FROM pg_input_error_info('1', 'int')
SELECT pg_input_is_valid('1', 'nosuch')
CREATE DOMAIN pos AS int CHECK (VALUE > 0)
SELECT pg_input_is_valid('5', 'pos'), pg_input_is_valid('-5', 'pos'), pg_input_is_valid('t', 'regclass'), pg_input_is_valid('nope', 'regclass')
SELECT * FROM pg_input_error_info('-5', 'pos')
SELECT (pg_input_error_info('x', 'date')).message
SELECT v, pg_input_is_valid(v, 'numeric') FROM (VALUES ('1.5'), ('x')) x(v)
SELECT start_value, minimum_value, maximum_value, increment, cycle_option, cache_size, data_type::regtype FROM pg_sequence_parameters('q'::regclass)
SELECT pg_sequence_parameters('t'::regclass)
SELECT * FROM pg_identify_object('pg_class'::regclass, 't'::regclass, 0)
SELECT * FROM pg_identify_object('pg_class'::regclass, 't'::regclass, 2)
SELECT * FROM pg_identify_object('pg_class'::regclass, 'v'::regclass, 0)
SELECT * FROM pg_identify_object('pg_class'::regclass, 'mat'::regclass, 0)
SELECT * FROM pg_identify_object('pg_class'::regclass, 'q'::regclass, 0)
SELECT * FROM pg_identify_object('pg_type'::regclass, 'pos'::regtype, 0)
SELECT * FROM pg_identify_object('pg_type'::regclass, 'int4[]'::regtype, 0)
SELECT * FROM pg_identify_object('pg_proc'::regclass, 'abs(int)'::regprocedure, 0)
SELECT * FROM pg_identify_object('pg_proc'::regclass, 'left(text,int)'::regprocedure, 0)
SELECT * FROM pg_identify_object('pg_namespace'::regclass, 'public'::regnamespace, 0)
SELECT (pg_identify_object('pg_constraint'::regclass, oid, 0)).* FROM pg_constraint WHERE conname IN ('pos_check', 't_pkey', 'u_t_id_fkey') ORDER BY conname
CREATE TABLE ty (a varchar(12), b numeric(8,2), c pos, d interval day to second(3), e timestamp(3), f text, g bit(5), h interval, i interval(2), j float8, k char(3)[])
SELECT a.attname, information_schema._pg_truetypid(a, t), information_schema._pg_truetypmod(a, t) FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid WHERE a.attrelid = 'ty'::regclass AND a.attnum > 0 ORDER BY a.attnum
SELECT attname, information_schema._pg_char_max_length(atttypid, atttypmod), information_schema._pg_char_octet_length(atttypid, atttypmod), information_schema._pg_numeric_precision(atttypid, atttypmod), information_schema._pg_numeric_precision_radix(atttypid, atttypmod), information_schema._pg_numeric_scale(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'ty'::regclass AND attnum > 0 ORDER BY attnum
SELECT attname, information_schema._pg_datetime_precision(atttypid, atttypmod), information_schema._pg_interval_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'ty'::regclass AND attnum > 0 ORDER BY attnum
SELECT _pg_truetypid(1, 2)

-- pg_policies
CREATE POLICY own ON t FOR SELECT USING (id > 0)
CREATE POLICY more ON t AS RESTRICTIVE FOR INSERT WITH CHECK (id < 100)
SELECT schemaname, tablename, policyname, permissive, roles, cmd, qual, with_check FROM pg_policies ORDER BY policyname
SELECT table_name, table_type, is_insertable_into FROM information_schema.tables WHERE table_schema = 'pg_catalog' AND table_name IN ('pg_enum', 'pg_type', 'pg_policies') ORDER BY 1
SELECT column_name, ordinal_position, data_type, udt_schema, udt_name, is_nullable FROM information_schema.columns WHERE table_schema = 'pg_catalog' AND table_name = 'pg_enum' ORDER BY ordinal_position
SELECT column_name, data_type, udt_name, character_maximum_length FROM information_schema.columns WHERE table_schema = 'pg_catalog' AND table_name = 'pg_class' AND column_name IN ('relname', 'relkind', 'relacl', 'relpartbound', 'relispartition') ORDER BY ordinal_position
SELECT 'json'::regtype, format_type('json'::regtype, NULL), 'json[]'::regtype
CREATE FUNCTION shown(a int, b text DEFAULT 'x') RETURNS varchar(5) LANGUAGE sql AS $$ SELECT 'a'::text $$;; SELECT routine_name, r.specific_name = nameconcatoid(p.proname, p.oid), data_type, character_maximum_length, numeric_precision FROM information_schema.routines r JOIN pg_proc p ON p.proname = 'shown' WHERE routine_name = 'shown';; SELECT ordinal_position, parameter_name, udt_name, numeric_precision FROM information_schema.parameters WHERE specific_name LIKE 'shown_%' ORDER BY 1
SELECT nameconcatoid(repeat('x', 70)::name, 12), nameconcatoid('ab', 4294967295)
