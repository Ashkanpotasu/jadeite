-- mode: statements
-- `COPY` (0.11.0, 23g1): formaty, opcje i błędy. Pliki leżą w /tmp serwera; dane powstają linia po linii (jedna kolumna zapisana bez cudzysłowów).

CREATE TABLE t (a int, b text, c numeric(5, 2))
CREATE TABLE g (id int GENERATED ALWAYS AS IDENTITY, a int DEFAULT 7, b int GENERATED ALWAYS AS (a * 2) STORED, d date)
CREATE TABLE u (id int PRIMARY KEY, v int CHECK (v > 0))
CREATE VIEW v AS SELECT a, b FROM t
INSERT INTO t VALUES (1, 'x', 1.5), (2, NULL, NULL), (3, '', 3), (4, E'a\tb\nc\\d,"e"', 4), (NULL, '\N', 0)

-- COPY TO STDOUT
COPY t TO STDOUT
COPY t (b, a) TO STDOUT
COPY t TO STDOUT (FORMAT csv)
COPY t TO STDOUT CSV HEADER
COPY t TO STDOUT (FORMAT csv, FORCE_QUOTE *)
COPY t TO STDOUT (FORMAT csv, FORCE_QUOTE (a), DELIMITER ';', NULL 'nic')
COPY t TO STDOUT WITH DELIMITER '|' NULL AS '-'
COPY t TO STDOUT (HEADER)
COPY t TO STDOUT (FORMAT csv, QUOTE '''', ESCAPE '\')
COPY (SELECT a, b FROM t ORDER BY a DESC NULLS LAST LIMIT 2) TO STDOUT
COPY (SELECT true AS b, ARRAY[1, NULL] AS l, '{"a": "x"}'::jsonb AS j, '\x01ff'::bytea AS y, date '2026-01-02' AS d) TO STDOUT
COPY (SELECT true AS b, ARRAY[1, NULL] AS l, '{"a": "x"}'::jsonb AS j, '\x01ff'::bytea AS y, date '2026-01-02' AS d) TO STDOUT CSV HEADER
COPY (SELECT 'ab  '::char(4), 1.5::real, 1e20::float8, interval '1 day', 'a b') TO STDOUT
COPY (SELECT '\.') TO STDOUT CSV
COPY (SELECT '\.', 1) TO STDOUT CSV
COPY (SELECT '\.') TO STDOUT
COPY (SELECT '') TO STDOUT CSV
COPY (SELECT ' x ') TO STDOUT CSV
COPY (VALUES (1, 'a'), (2, 'b')) TO STDOUT
COPY (SELECT 1 WHERE false) TO STDOUT (HEADER)
COPY t TO STDOUT (FORMAT json)
COPY t TO STDOUT (FORMAT json, FORCE_ARRAY)
COPY (SELECT 1 AS a WHERE false) TO STDOUT (FORMAT json, FORCE_ARRAY)
COPY (SELECT ROW(1, 'x') AS r, ARRAY[1, 2] AS l, '{"k": [1]}'::jsonb AS j) TO STDOUT (FORMAT json)
COPY g TO STDOUT
COPY v TO STDOUT
COPY (SELECT * FROM v) TO STDOUT
COPY (INSERT INTO u VALUES (100, 1) RETURNING id, v) TO STDOUT
COPY (DELETE FROM u) TO STDOUT
COPY (WITH x AS (DELETE FROM u RETURNING id) SELECT * FROM x) TO STDOUT

-- COPY TO i FROM: plik w obie strony
COPY t TO '/tmp/jd_copy.txt'
CREATE TABLE t2 (LIKE t)
COPY t2 FROM '/tmp/jd_copy.txt'
SELECT * FROM t2
SELECT count(*) FROM (TABLE t EXCEPT ALL TABLE t2) x
COPY t TO '/tmp/jd_copy.csv' (FORMAT csv, HEADER)
TRUNCATE t2
COPY t2 FROM '/tmp/jd_copy.csv' (FORMAT csv, HEADER match)
SELECT count(*) FROM (TABLE t EXCEPT ALL TABLE t2) x
COPY t2 (b, a, c) FROM '/tmp/jd_copy.csv' (FORMAT csv, HEADER match)
COPY t2 FROM '/tmp/jd_nothing.txt'

-- COPY FROM: znaki po `\`, NULL, brakujące i zbędne pola
TRUNCATE t2
COPY (SELECT * FROM (VALUES (E'1\ta\\tb\\x41\\101\\q\t1'), (E'2\t\\N\t\\N'), (E'3\t\t3'), (E'4\tx\\\\N\t4')) v(l)) TO '/tmp/jd_copy.txt' (FORMAT csv, DELIMITER E'\x01', QUOTE E'\x02')
COPY t2 FROM '/tmp/jd_copy.txt'
SELECT * FROM t2 ORDER BY a
COPY (VALUES (E'1\ta')) TO '/tmp/jd_copy.txt' (FORMAT csv, DELIMITER E'\x01', QUOTE E'\x02')
COPY t2 FROM '/tmp/jd_copy.txt'
COPY t2 (a, b) FROM '/tmp/jd_copy.txt' WHERE a > 1
COPY t2 (a) FROM '/tmp/jd_copy.txt'
COPY t2 (b, a) FROM '/tmp/jd_copy.txt'
COPY (VALUES (E'\\xff')) TO '/tmp/jd_copy.txt' (FORMAT csv, DELIMITER E'\x01', QUOTE E'\x02')
COPY t2 (b) FROM '/tmp/jd_copy.txt'
COPY (VALUES (E'a\\0')) TO '/tmp/jd_copy.txt' (FORMAT csv, DELIMITER E'\x01', QUOTE E'\x02')
COPY t2 (b) FROM '/tmp/jd_copy.txt'
COPY (VALUES ('\', ''), ('5', '6')) TO '/tmp/jd_copy.txt' (FORMAT csv, DELIMITER '.', QUOTE E'\x02')
TRUNCATE t2
COPY t2 (b) FROM '/tmp/jd_copy.txt'
COPY t2 (b) FROM '/tmp/jd_copy.txt' CSV
SELECT b FROM t2

-- CSV: cudzysłowy, puste pola, FORCE
COPY (VALUES ('1,"a, ""b""",1'), ('2,"",'), ('3,,3'), ('4,x" y "z,4')) TO '/tmp/jd_copy.txt' (FORMAT csv, DELIMITER E'\x01', QUOTE E'\x02')
TRUNCATE t2
COPY t2 FROM '/tmp/jd_copy.txt' CSV
SELECT a, b, b IS NULL, c FROM t2 ORDER BY a
TRUNCATE t2
COPY t2 FROM '/tmp/jd_copy.txt' (FORMAT csv, FORCE_NOT_NULL (b), FORCE_NULL *)
SELECT a, b, b IS NULL, c FROM t2 ORDER BY a
COPY (VALUES ('1,"a')) TO '/tmp/jd_copy.txt' (FORMAT csv, DELIMITER E'\x01', QUOTE E'\x02')
COPY t2 (a, b) FROM '/tmp/jd_copy.txt' CSV
COPY (VALUES (''), ('""'), ('x')) TO '/tmp/jd_copy.txt' (FORMAT csv, DELIMITER E'\x01', QUOTE E'\x02')
TRUNCATE t2
COPY t2 (b) FROM '/tmp/jd_copy.txt' CSV
SELECT b, b IS NULL FROM t2

-- Wartości domyślne, IDENTITY i kolumny generowane
COPY (VALUES (E'\\D\t2026-01-02'), (E'5\t\\N')) TO '/tmp/jd_copy.txt' (FORMAT csv, DELIMITER E'\x01', QUOTE E'\x02')
COPY g (a, d) FROM '/tmp/jd_copy.txt' (DEFAULT '\D')
COPY g (id, d) FROM '/tmp/jd_copy.txt'
COPY g (d, a) FROM '/tmp/jd_copy.txt' (DEFAULT '\D')
COPY g (a, b) FROM '/tmp/jd_copy.txt'
COPY g (d) FROM '/tmp/jd_copy.txt'
SELECT * FROM g ORDER BY id
COPY g FROM '/tmp/jd_copy.txt' WHERE b > 1

-- ON_ERROR i REJECT_LIMIT
COPY (VALUES (E'1\t1'), (E'x\t2'), (E'3\t-3'), (E'4\t4z')) TO '/tmp/jd_copy.txt' (FORMAT csv, DELIMITER E'\x01', QUOTE E'\x02')
COPY u FROM '/tmp/jd_copy.txt'
COPY u FROM '/tmp/jd_copy.txt' (ON_ERROR ignore)
COPY u FROM '/tmp/jd_copy.txt' (ON_ERROR ignore, REJECT_LIMIT 1) WHERE v > 0
COPY u FROM '/tmp/jd_copy.txt' (ON_ERROR ignore, REJECT_LIMIT 2) WHERE v > 0
SELECT * FROM u ORDER BY id
COPY u FROM '/tmp/jd_copy.txt' (ON_ERROR ignore) WHERE v > 0
TRUNCATE t2
COPY t2 (a, c) FROM '/tmp/jd_copy.txt' (ON_ERROR set_null)
SELECT a, c FROM t2 ORDER BY a

-- Opcje i cele, których nie wolno
COPY nope TO STDOUT
COPY v FROM '/tmp/jd_copy.txt'
COPY t (x) TO STDOUT
COPY t (a, a) TO STDOUT
COPY g (b) TO STDOUT
COPY t TO STDOUT WHERE a > 1
COPY t FROM '/tmp/jd_copy.txt' WHERE a IN (SELECT 1)
COPY t FROM '/tmp/jd_copy.txt' WHERE count(*) > 1
COPY (SELECT 1) FROM '/tmp/jd_copy.txt'
COPY t TO STDOUT (FORMAT xml)
COPY t TO STDOUT (FORMAT csv, FORMAT csv)
COPY t TO STDOUT (nothing)
COPY t TO STDOUT (DELIMITER 'ab')
COPY t TO STDOUT (DELIMITER 'a')
COPY t TO STDOUT (DELIMITER E'\n')
COPY t TO STDOUT (NULL E'a\n')
COPY t TO STDOUT (DELIMITER ',', NULL 'a,b')
COPY t TO STDOUT (FORMAT csv, QUOTE ',')
COPY t TO STDOUT (FORMAT csv, NULL '"')
COPY t TO STDOUT (FORMAT csv, QUOTE 'ab')
COPY t TO STDOUT (QUOTE 'x')
COPY t TO STDOUT (ESCAPE 'x')
COPY t TO STDOUT (FORCE_QUOTE *)
COPY t TO STDOUT (FORMAT csv, FORCE_QUOTE (z))
COPY t FROM '/tmp/jd_copy.txt' (FORMAT csv, FORCE_QUOTE *)
COPY t TO STDOUT (FORMAT csv, FORCE_NOT_NULL *)
COPY t TO STDOUT (FORMAT csv, FORCE_NULL (a))
COPY t TO STDOUT (HEADER match)
COPY t TO STDOUT (HEADER 2)
COPY t TO STDOUT (HEADER maybe)
COPY t FROM '/tmp/jd_copy.txt' (HEADER -1)
COPY t TO STDOUT (DEFAULT 'x')
COPY t FROM '/tmp/jd_copy.txt' (NULL 'a', DEFAULT 'a')
COPY t TO STDOUT (ON_ERROR ignore)
COPY t FROM '/tmp/jd_copy.txt' (ON_ERROR nothing)
COPY t FROM '/tmp/jd_copy.txt' (REJECT_LIMIT 5)
COPY t FROM '/tmp/jd_copy.txt' (ON_ERROR ignore, REJECT_LIMIT 0)
COPY t FROM '/tmp/jd_copy.txt' (FORMAT json)
COPY t TO STDOUT (FORMAT json, HEADER)
COPY t TO STDOUT (FORMAT json, DELIMITER ',')
COPY t TO STDOUT (FORMAT csv, FORCE_ARRAY)
COPY t TO STDOUT (ENCODING 'nothing')
COPY t TO STDOUT (LOG_VERBOSITY loud)
