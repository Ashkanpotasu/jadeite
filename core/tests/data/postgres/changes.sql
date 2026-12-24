-- mode: statements
-- Zmiany danych i tabel (0.11.0, 23d): liczby `0x1F` i `1_000`, `BETWEEN SYMMETRIC`, `TABLE nazwa`, `SET (a, b) = ...`, `RETURNING old/new`,
-- `CREATE TABLE (LIKE ...)`, `NULLS NOT DISTINCT`.

-- liczby
SELECT 0x1F, 0o17, 0b101, 1_000, 1_000.5_5, 0x_FF, 1e1_0, 0XfF
SELECT 0x7FFFFFFFFFFFFFFF, 0x8000000000000000, 0xFFFFFFFFFFFFFFFFFFFFFFFF, -0x10
SELECT pg_typeof(0x7FFFFFFF), pg_typeof(0x80000000), pg_typeof(0x8000000000000000)
SELECT 0x
SELECT 0x1G
SELECT 0b12
SELECT 0o8
SELECT 1_
SELECT 1__0
SELECT 1_.5
SELECT 1._5
SELECT 100_a
SELECT 100a
SELECT '0x1F'::int, ' -0b11 '::int, '1_000'::bigint, '0x1F'::numeric, '1_000.25'::numeric, '-0o17'::numeric
SELECT '1__0'::int
SELECT '0xFFFFFFFF'::int
SELECT '-0x80000000'::int
SELECT '_1'::int
SELECT '0x'::int
SELECT '1_'::numeric
SELECT '1_.5'::numeric
SELECT '1_0e1_0'::numeric
SELECT '1_0'::float8

-- BETWEEN SYMMETRIC
SELECT 5 BETWEEN SYMMETRIC 9 AND 1, 5 NOT BETWEEN SYMMETRIC 9 AND 1, 5 BETWEEN ASYMMETRIC 9 AND 1
SELECT 5 BETWEEN SYMMETRIC NULL AND 3, 5 BETWEEN SYMMETRIC NULL AND 7, 5 NOT BETWEEN SYMMETRIC 3 AND NULL, NULL BETWEEN SYMMETRIC 1 AND 2
SELECT (1, 2) BETWEEN SYMMETRIC (3, 1) AND (0, 0), (1, 2) NOT BETWEEN SYMMETRIC (3, 1) AND (0, 0)
SELECT 'b' BETWEEN SYMMETRIC 'c' AND 'a' AND true

CREATE TABLE t (id int PRIMARY KEY, a int, b text, c int[])
CREATE TABLE s (id int, x int, y text)
INSERT INTO t VALUES (1, 1, 'a', '{1,2}'), (2, 2, 'b', NULL), (3, 3, 'c', '{9}')
INSERT INTO s VALUES (1, 10, 'ten'), (2, 20, 'twenty')

-- TABLE
TABLE s
TABLE ONLY s ORDER BY id DESC LIMIT 1
(TABLE s) UNION ALL TABLE s ORDER BY 1, 2 LIMIT 3
SELECT * FROM (TABLE s) z WHERE id IN (SELECT id FROM (TABLE s) y) ORDER BY id
WITH q AS (TABLE s) TABLE q
SELECT EXISTS (TABLE s)
TABLE s WHERE id = 1
TABLE nope

-- SET (a, b) = ...
UPDATE t SET (a, b) = (5, 'five') WHERE id = 1 RETURNING *
UPDATE t SET (a, b) = ROW(6, DEFAULT) WHERE id = 1 RETURNING *
WITH u AS (UPDATE t SET (a, b) = (SELECT x, y FROM s WHERE s.id = t.id) RETURNING *) SELECT * FROM u ORDER BY id
UPDATE t SET (b, a) = (SELECT y, x FROM s WHERE s.id = 2), (c[1]) = ROW(7) WHERE id = 3 RETURNING *
UPDATE t SET (c[1], b) = (SELECT t.id * 10, 'w' || t.id), c[2] = 0 WHERE id = 2 RETURNING *
UPDATE t SET (a, b) = (SELECT 1)
UPDATE t SET (a, b) = (1, 2, 3)
UPDATE t SET (a) = (1)
UPDATE t SET (a) = 1
UPDATE t SET (a) = (SELECT 1) WHERE id = 1 RETURNING a
UPDATE t SET (a) = ROW(1), a = 2
UPDATE t SET (a, a) = (1, 2)
UPDATE t SET (a, b) = (SELECT x, y FROM s)
UPDATE t SET (a, b) = (SELECT y, x FROM s LIMIT 1)
UPDATE t SET (a, nope) = (1, 2)
UPDATE t SET (a, b) = (SELECT * FROM s)
INSERT INTO t VALUES (1, 100, 'hundred') ON CONFLICT (id) DO UPDATE SET (a, b) = (EXCLUDED.a, EXCLUDED.b || '!') RETURNING *
INSERT INTO t VALUES (1, 100, 'hundred') ON CONFLICT (id) DO UPDATE SET (a, b) = (SELECT x + EXCLUDED.a, y FROM s WHERE s.id = t.id) RETURNING *
MERGE INTO t USING s ON t.id = s.id AND s.id = 1 WHEN MATCHED THEN UPDATE SET (a, b) = (SELECT s.x + 1, s.y || t.id) RETURNING t.*
UPDATE t SET (a, b) = (SELECT s.x * 2, u.y FROM s WHERE s.id = t.id) FROM s u WHERE u.id = t.id AND t.id = 2 RETURNING t.*
SELECT * FROM t ORDER BY id

-- RETURNING old, new
INSERT INTO t VALUES (4, 4, 'd') RETURNING old.id, new.id, id, old.a IS NULL, new.*
UPDATE t SET a = a + 10 WHERE id = 1 RETURNING old.a, new.a, a, new.a - old.a AS diff
UPDATE t SET a = a + 10 WHERE id = 1 RETURNING WITH (OLD AS o, NEW AS n) o.a, n.a, n.*
UPDATE t SET a = a + 10 WHERE id = 1 RETURNING WITH (OLD AS o) o.a, new.a
UPDATE t SET a = a + 10 WHERE id = 1 RETURNING WITH (OLD AS o) old.a
UPDATE t SET a = a + 10 WHERE id = 1 RETURNING WITH (OLD AS o, OLD AS p) o.a
UPDATE t SET a = a + 10 WHERE id = 1 RETURNING WITH (OLD AS t) t.a
UPDATE t SET a = a + 10 WHERE id = 1 RETURNING WITH (OLD AS z, NEW AS z) z.a
UPDATE t AS old SET a = a + 10 WHERE id = 1 RETURNING old.a, new.a
UPDATE t SET id = id + 100, a = 0 WHERE id = 4 RETURNING old.id, new.id, *
UPDATE t SET a = s.x FROM s WHERE s.id = t.id AND t.id = 2 RETURNING old.a, new.a, s.x, t.id
DELETE FROM t WHERE id = 104 RETURNING old.id, new.id, id, new.b
DELETE FROM t USING s WHERE s.id = t.id AND t.id = 2 RETURNING old.a, new.a, s.x, t.a
WITH i AS (INSERT INTO t VALUES (1, 77, 'conf'), (9, 9, 'nine') ON CONFLICT (id) DO UPDATE SET a = EXCLUDED.a RETURNING old.a AS o, new.a AS n, old.id IS NULL AS inserted) SELECT * FROM i ORDER BY n
WITH m AS (MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN UPDATE SET a = s.x WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.x, 'm') WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING merge_action() AS act, old.id AS o, new.id AS n, new.a, t.id, s.x) SELECT * FROM m ORDER BY id
UPDATE t SET a = 1 RETURNING old.zz
UPDATE t SET a = 1 WHERE old.a = 1
UPDATE t SET a = old.a
CREATE VIEW v AS SELECT id AS k, a * 2 AS dbl, a FROM t
UPDATE v SET a = a + 1 WHERE k = 1 RETURNING old.dbl, new.dbl, dbl, old.*, new.*
INSERT INTO v (k, a) VALUES (30, 3) RETURNING old.dbl, new.dbl
DELETE FROM v WHERE k = 30 RETURNING old.dbl, new.dbl

-- LIKE
CREATE TABLE src (id int GENERATED BY DEFAULT AS IDENTITY (START 5 INCREMENT 5) PRIMARY KEY, code text NOT NULL UNIQUE DEFAULT 'x', n int DEFAULT 2 + 2 CONSTRAINT n_ok CHECK (src.n > 0), g int GENERATED ALWAYS AS (n * 2) STORED)
CREATE UNIQUE INDEX named_ix ON src (n DESC, lower(code)) WHERE n > 100
CREATE TABLE plain (LIKE src)
INSERT INTO plain (id, code) VALUES (1, 'a'), (1, 'a') RETURNING *
INSERT INTO plain (code) VALUES ('a')
INSERT INTO plain (id) VALUES (1)
CREATE TABLE full_copy (extra int, LIKE src INCLUDING ALL, tail text)
INSERT INTO full_copy (extra) VALUES (1) RETURNING *
INSERT INTO full_copy (code) VALUES ('x')
INSERT INTO full_copy (code, n) VALUES ('b', 0)
INSERT INTO full_copy (code, n) VALUES ('B', 101), ('b', 101)
SELECT constraint_name, constraint_type FROM information_schema.table_constraints WHERE table_name = 'full_copy' AND constraint_name NOT LIKE '%not_null' ORDER BY 1
SELECT column_name, is_nullable, is_identity, is_generated FROM information_schema.columns WHERE table_name = 'full_copy' ORDER BY ordinal_position
CREATE TABLE some_parts (LIKE src INCLUDING ALL EXCLUDING INDEXES EXCLUDING DEFAULTS)
INSERT INTO some_parts (id, code, n) VALUES (1, 'q', 2), (1, 'q', 3) RETURNING *
SELECT constraint_name FROM information_schema.table_constraints WHERE table_name = 'some_parts' AND constraint_name NOT LIKE '%not_null' ORDER BY 1
CREATE TABLE bad (id int, LIKE src)
CREATE TABLE bad (k int PRIMARY KEY, LIKE src INCLUDING INDEXES)
CREATE TABLE bad (LIKE nope)
CREATE TABLE bad (LIKE src INCLUDING foo)
CREATE TABLE bad (LIKE src INCLUDING CONSTRAINTS, CONSTRAINT n_ok CHECK (n > 1))
CREATE TABLE fromv (LIKE v INCLUDING ALL)
SELECT column_name, data_type, is_nullable FROM information_schema.columns WHERE table_name = 'fromv' ORDER BY ordinal_position
CREATE TABLE late (a int, b int, PRIMARY KEY (b, a) DEFERRABLE, UNIQUE (a) DEFERRABLE INITIALLY DEFERRED)
CREATE TABLE late2 (LIKE late INCLUDING INDEXES)
SELECT constraint_name, is_deferrable, initially_deferred FROM information_schema.table_constraints WHERE table_name = 'late2' AND constraint_name NOT LIKE '%not_null' ORDER BY 1

-- NULLS NOT DISTINCT
CREATE TABLE nd (id int PRIMARY KEY, a int, b text, UNIQUE NULLS NOT DISTINCT (a, b))
INSERT INTO nd VALUES (1, 1, NULL), (2, NULL, 'x'), (3, NULL, NULL), (4, 1, 'x')
INSERT INTO nd VALUES (5, 1, NULL)
INSERT INTO nd VALUES (5, NULL, NULL)
INSERT INTO nd VALUES (5, NULL, NULL) ON CONFLICT (a, b) DO UPDATE SET id = 30 RETURNING *, old.id
WITH i AS (INSERT INTO nd VALUES (5, NULL, 'x') ON CONFLICT DO NOTHING RETURNING id) SELECT count(*) FROM i
UPDATE nd SET b = NULL WHERE id = 4
UPDATE nd SET b = NULL, a = 2 WHERE id = 4 RETURNING *
SELECT constraint_name, nulls_distinct FROM information_schema.table_constraints WHERE table_name = 'nd' AND constraint_type <> 'CHECK' AND constraint_name NOT LIKE '%not_null' ORDER BY 1
CREATE TABLE u (a int UNIQUE NULLS NOT DISTINCT, b int UNIQUE NULLS DISTINCT, c int)
INSERT INTO u VALUES (NULL, NULL, 1), (1, NULL, NULL)
INSERT INTO u VALUES (NULL, 1, 1)
CREATE UNIQUE INDEX uc ON u (c) INCLUDE (b) NULLS NOT DISTINCT WHERE a > 0
INSERT INTO u VALUES (2, 5, NULL)
CREATE UNIQUE INDEX bad ON u (b) NULLS NOT DISTINCT
CREATE INDEX plain_ix ON u (b) NULLS NOT DISTINCT
ALTER TABLE u ADD CONSTRAINT ub UNIQUE NULLS NOT DISTINCT (b)
CREATE TABLE dn (a int, UNIQUE NULLS NOT DISTINCT (a) DEFERRABLE)
INSERT INTO dn VALUES (NULL), (NULL)
CREATE TABLE dn2 (LIKE dn INCLUDING ALL)
INSERT INTO dn2 VALUES (NULL), (NULL)
CREATE TABLE bad (a int UNIQUE NULLS FIRST)
