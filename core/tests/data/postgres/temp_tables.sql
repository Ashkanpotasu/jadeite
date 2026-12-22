-- mode: statements
-- Tabele tymczasowe (0.10.0, 22c). Każda linia to osobna sesja, więc kilka kroków w jednej sesji wykonuje `run`: zwraca wynik ostatniego kroku albo kod błędu.
CREATE FUNCTION run(VARIADIC steps text[]) RETURNS text LANGUAGE plpgsql AS $$ DECLARE r text; i int; BEGIN FOR i IN 1..cardinality(steps) - 1 LOOP EXECUTE steps[i]; END LOOP; EXECUTE steps[cardinality(steps)] INTO r; RETURN r; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE || ' ' || SQLERRM; END $$
CREATE TABLE t (id int PRIMARY KEY, v text)
INSERT INTO t VALUES (1, 'public')
CREATE TABLE log (n bigint)
CREATE SEQUENCE s START 100

-- widoczność i zasłanianie
SELECT run('CREATE TEMP TABLE t (id int, v text)', 'INSERT INTO t VALUES (1, ''temp'')', 'SELECT v FROM t')
SELECT run('CREATE TEMP TABLE t (id int, v text)', 'SELECT v FROM public.t')
SELECT run('CREATE TEMPORARY TABLE t (id int, v text)', 'INSERT INTO pg_temp.t VALUES (1, ''temp'')', 'SELECT v FROM pg_temp.t')
SELECT run('CREATE LOCAL TEMP TABLE t (id int)', 'DROP TABLE t', 'SELECT v FROM t')
SELECT run('CREATE GLOBAL TEMPORARY TABLE x (id int)', 'SELECT count(*) FROM x')
SELECT run('CREATE TABLE pg_temp.x (id int)', 'SELECT table_type FROM information_schema.tables WHERE table_name = ''x''')
SELECT run('CREATE TEMP TABLE pg_temp.x (id int)', 'SELECT count(*) FROM x')
SELECT run('CREATE TEMP TABLE x (id int)', 'SELECT count(*) FROM public.x')
SELECT run('SELECT * FROM pg_temp.t')
SELECT v FROM t
SELECT run('CREATE TEMP TABLE x (id int)', 'CREATE TEMP TABLE x (id int)', 'SELECT 1')
SELECT run('CREATE TEMP TABLE x (id int)', 'CREATE TEMP TABLE IF NOT EXISTS x (z int)', 'SELECT count(id) FROM x')
SELECT run('CREATE TEMP TABLE x (id int)', 'SELECT current_schema()')
SELECT run('CREATE TEMP TABLE x (id int)', 'SELECT current_schemas(false)')
SELECT run('CREATE TEMP TABLE x (id int)', 'SELECT cardinality(current_schemas(true))')

-- pełne możliwości zwykłej tabeli
SELECT run('CREATE TEMP TABLE x (id serial PRIMARY KEY, v text UNIQUE)', 'INSERT INTO x (v) VALUES (''a''), (''b'')', 'INSERT INTO x (v) VALUES (''a'')', 'SELECT 1')
SELECT run('CREATE TEMP TABLE x (id int GENERATED ALWAYS AS IDENTITY, v text)', 'CREATE INDEX ON x (v)', 'INSERT INTO x (v) VALUES (''a''), (''b'')', 'ALTER TABLE x ADD COLUMN w int DEFAULT 7', 'SELECT sum(id * w) FROM x')
SELECT run('CREATE TEMP TABLE x (id int CHECK (id > 0))', 'INSERT INTO x VALUES (0)', 'SELECT 1')
SELECT run('CREATE TEMP TABLE x (id int)', 'INSERT INTO x VALUES (1), (2)', 'TRUNCATE x', 'SELECT count(*) FROM x')

-- ON COMMIT
CREATE TABLE bad (id int) ON COMMIT DROP
CREATE TABLE bad (id int) ON COMMIT DELETE ROWS
CREATE TABLE bad (id int) ON COMMIT PRESERVE ROWS
CREATE TEMP TABLE public.bad (id int)
CREATE TEMP TABLE one (id int) ON COMMIT DROP
DO $$ BEGIN CREATE TEMP TABLE d (id int) ON COMMIT DELETE ROWS; INSERT INTO d VALUES (1), (2); INSERT INTO log SELECT count(*) FROM d; COMMIT; INSERT INTO log SELECT 10 + count(*) FROM d; END $$
DO $$ BEGIN CREATE TEMP TABLE d (id int) ON COMMIT PRESERVE ROWS; INSERT INTO d VALUES (1), (2); COMMIT; INSERT INTO log SELECT 20 + count(*) FROM d; END $$
DO $$ BEGIN CREATE TEMP TABLE d (id int) ON COMMIT DROP; INSERT INTO d VALUES (1), (2); INSERT INTO log SELECT 30 + count(*) FROM d; COMMIT; INSERT INTO log SELECT 40 + count(*) FROM d; END $$
DO $$ BEGIN CREATE TEMP TABLE d (id int) ON COMMIT DROP; ROLLBACK; INSERT INTO log SELECT 50 + count(*) FROM d; END $$
SELECT n FROM log ORDER BY n

-- klucze obce
CREATE TEMP TABLE x (id int REFERENCES t)
SELECT run('CREATE TEMP TABLE x (id int PRIMARY KEY)', 'CREATE TABLE y (id int REFERENCES x)', 'SELECT 1')
SELECT run('CREATE TEMP TABLE x (id int PRIMARY KEY)', 'CREATE TEMP TABLE y (id int REFERENCES x)', 'INSERT INTO y VALUES (1)', 'SELECT 1')
DO $$ BEGIN CREATE TEMP TABLE x (id int PRIMARY KEY) ON COMMIT DELETE ROWS; CREATE TEMP TABLE y (id int REFERENCES x); END $$
DO $$ BEGIN CREATE TEMP TABLE x (id int PRIMARY KEY) ON COMMIT DELETE ROWS; CREATE TEMP TABLE y (id int REFERENCES x) ON COMMIT DELETE ROWS; INSERT INTO x VALUES (1); INSERT INTO y VALUES (1); END $$

-- widoki i sekwencje
SELECT run('CREATE TEMP TABLE x (id int)', 'CREATE VIEW v AS SELECT id FROM x', 'SELECT table_type FROM information_schema.tables WHERE table_name = ''v''')
SELECT run('CREATE TEMP TABLE x (id int)', 'CREATE VIEW public.v AS SELECT id FROM x', 'SELECT 1')
SELECT run('CREATE TEMP TABLE x (id int)', 'CREATE MATERIALIZED VIEW v AS SELECT id FROM x', 'SELECT 1')
SELECT run('CREATE TEMP VIEW v AS SELECT v FROM t', 'SELECT * FROM v')
SELECT run('CREATE TEMPORARY VIEW v AS SELECT 1 AS a', 'CREATE OR REPLACE TEMP VIEW v AS SELECT 2 AS a', 'SELECT * FROM v')
SELECT run('CREATE TEMP TABLE x (id int)', 'CREATE TEMP VIEW v AS SELECT id FROM x', 'DROP TABLE x', 'SELECT 1')
SELECT run('CREATE TEMP VIEW t AS SELECT 5 AS v', 'SELECT v FROM t')
SELECT * FROM v
SELECT run('CREATE TEMP SEQUENCE s', 'SELECT nextval(''s'')')
SELECT run('CREATE TEMP SEQUENCE s', 'SELECT nextval(''public.s'')')

-- przenoszenie między schematami
SELECT run('CREATE TEMP TABLE x (id int)', 'ALTER TABLE x SET SCHEMA public', 'SELECT 1')
SELECT run('CREATE TEMP TABLE x (id int)', 'ALTER TABLE t SET SCHEMA pg_temp', 'SELECT 1')
SELECT count(*) FROM information_schema.tables WHERE table_type = 'LOCAL TEMPORARY'
