-- mode: statements
-- Agregaty użytkownika, `CREATE AGGREGATE` (0.12.0, 24g).

CREATE TABLE t (id int PRIMARY KEY, g int, n int, s text)
INSERT INTO t VALUES (1, 1, 10, 'a'), (2, 1, NULL, 'b'), (3, 1, 5, NULL), (4, 2, 7, 'd'), (5, 2, 7, 'c'), (6, 3, NULL, NULL)
CREATE FUNCTION add(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE STRICT AS 'SELECT a + b'
CREATE FUNCTION add_loose(a int, b int) RETURNS int LANGUAGE sql AS 'SELECT coalesce(a, 100) + coalesce(b, 1)'
CREATE FUNCTION weigh(state numeric[], value int, weight int) RETURNS numeric[] LANGUAGE plpgsql AS 'BEGIN IF value IS NULL THEN RETURN state; END IF; RETURN ARRAY[state[1] + value * weight, state[2] + weight]; END'
CREATE FUNCTION divide(state numeric[]) RETURNS numeric LANGUAGE sql AS 'SELECT round(state[1] / nullif(state[2], 0), 2)'
CREATE AGGREGATE total(int) (SFUNC = add, STYPE = int)
CREATE AGGREGATE total0(int) (SFUNC = add, STYPE = int, INITCOND = '0')
CREATE AGGREGATE loose(int) (SFUNC = add_loose, STYPE = int)
CREATE AGGREGATE weighted(value int, weight int) (SFUNC = weigh, STYPE = numeric[], FINALFUNC = divide, INITCOND = '{0,0}')
CREATE AGGREGATE listed(text) (SFUNC = array_append, STYPE = text[], INITCOND = '{}')
CREATE AGGREGATE rows_seen(*) (SFUNC = int8inc, STYPE = bigint, INITCOND = 0)
CREATE AGGREGATE a_max(int) (SFUNC = int4larger, STYPE = int, SORTOP = >, PARALLEL = SAFE, COMBINEFUNC = int4larger)
CREATE AGGREGATE a_cat(text) (SFUNC = textcat, STYPE = text, INITCOND = '')
CREATE AGGREGATE a_all(boolean) (SFUNC = booland_statefunc, STYPE = boolean)
CREATE AGGREGATE old_style (BASETYPE = int, SFUNC = int4pl, STYPE = int)
CREATE AGGREGATE old_count (basetype = 'ANY', sfunc = int8inc, stype = int8, initcond = '0')
CREATE AGGREGATE sizes(int) (SFUNC = array_append, STYPE = int[], FINALFUNC = cardinality)
SELECT total(n), total0(n), loose(n ORDER BY id), weighted(n, g), listed(s ORDER BY id), rows_seen(*) FROM t
SELECT total(n), total0(n), loose(n), weighted(n, g), listed(s), rows_seen(*) FROM t WHERE false
SELECT a_max(n), a_cat(s ORDER BY id), a_all(n > 5), old_style(n), old_count(*), sizes(n) FROM t
SELECT g, total(n), total0(n), loose(n ORDER BY id), rows_seen(*) FROM t GROUP BY g ORDER BY g
SELECT total(DISTINCT n), listed(DISTINCT s), weighted(DISTINCT n, g), listed(DISTINCT s ORDER BY s DESC) FROM t
SELECT total(n) FILTER (WHERE g = 2), listed(s ORDER BY s DESC NULLS LAST) FROM t
SELECT g, total(n) FROM t GROUP BY ROLLUP (g) ORDER BY g
SELECT g FROM t GROUP BY g HAVING total(n) > 14
SELECT id, total(n) OVER (ORDER BY id) FROM t ORDER BY id
SELECT id, total(n) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t ORDER BY id
SELECT id, total(n) OVER w, rows_seen(*) OVER w FROM t WINDOW w AS (PARTITION BY g) ORDER BY id
SELECT id, total(n) FILTER (WHERE id > 1) OVER (ORDER BY id ROWS UNBOUNDED PRECEDING EXCLUDE CURRENT ROW) FROM t ORDER BY id
SELECT g, total(total(n)) OVER (ORDER BY g) FROM t GROUP BY g ORDER BY g
SELECT string_agg(DISTINCT s, '-'), array_agg(DISTINCT s), string_agg(DISTINCT g::text, '-') FROM t
SELECT json_agg(DISTINCT s), jsonb_agg(DISTINCT g) FROM t
CREATE AGGREGATE x(int) (SFUNC = add)
CREATE AGGREGATE x(int) (STYPE = int)
CREATE AGGREGATE x (SFUNC = add, STYPE = int)
CREATE AGGREGATE x(text) (SFUNC = add, STYPE = int)
CREATE AGGREGATE x(smallint) (SFUNC = add, STYPE = int)
CREATE AGGREGATE x(int) (SFUNC = numeric_add, STYPE = int)
CREATE AGGREGATE x(int) (SFUNC = divide, STYPE = int)
CREATE AGGREGATE y(int) (SFUNC = add, STYPE = int, INITCOND = 'abc')
CREATE AGGREGATE y(int) (SFUNC = add, STYPE = int, FINALFUNC = missing)
CREATE AGGREGATE y(int DEFAULT 1) (SFUNC = add, STYPE = int)
CREATE AGGREGATE y(OUT int) (SFUNC = add, STYPE = int)
CREATE AGGREGATE y(int) (SFUNC = add, STYPE = int, UNKNOWN_OPTION = 1)
CREATE AGGREGATE total(int) (SFUNC = add, STYPE = int)
CREATE OR REPLACE AGGREGATE add(int, int) (SFUNC = weigh, STYPE = int)
CREATE OR REPLACE FUNCTION total(int) RETURNS int LANGUAGE sql AS 'SELECT 1'
CREATE OR REPLACE AGGREGATE loose(int) (SFUNC = add_loose, STYPE = int, INITCOND = 5)
SELECT loose(n) FROM t WHERE false
DROP FUNCTION total(int)
DROP AGGREGATE add(int, int)
DROP AGGREGATE nope(int)
DROP AGGREGATE IF EXISTS nope(int), nope(*)
SELECT id FROM t WHERE total(n) > 1
SELECT total(total(n)) FROM t
SELECT * FROM total(1)
SELECT s, total(n) FROM t
SELECT rows_seen() FROM t
SELECT total(*) FROM t
SELECT add(DISTINCT n, n) FROM t
SELECT add(n, n) OVER () FROM t
SELECT total(DISTINCT n) OVER () FROM t
SELECT total(DISTINCT n ORDER BY id) FROM t
CALL total(1)
COMMENT ON AGGREGATE total(int) IS 'sum'
COMMENT ON AGGREGATE rows_seen(*) IS 'rows'
CREATE VIEW v AS SELECT g, total(n) AS x FROM t GROUP BY g
DROP AGGREGATE total(int)
DROP FUNCTION divide
CREATE SCHEMA lib
ALTER FUNCTION add(int, int) SET SCHEMA lib
ALTER AGGREGATE total(int) SET SCHEMA lib
SELECT x FROM v ORDER BY g
SELECT lib.total(n), total0(n) FROM t
SELECT routine_schema, routine_name, routine_type, data_type FROM information_schema.routines WHERE routine_schema IN ('public', 'lib') AND routine_name IN ('total', 'total0', 'rows_seen') ORDER BY 1, 2
DROP FUNCTION lib.add(int, int) CASCADE
SELECT * FROM v
SELECT total0(1)
DROP AGGREGATE rows_seen(*), listed(text)
SELECT rows_seen(*) FROM t
CREATE FUNCTION rn_f(a int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT a + 1'
CREATE FUNCTION rn_add(a int, b int) RETURNS int LANGUAGE sql AS 'SELECT a + b'
CREATE AGGREGATE rn_sum(int) (SFUNC = rn_add, STYPE = int, INITCOND = 0)
CREATE TABLE rn (id int PRIMARY KEY, a int DEFAULT rn_f(1) CHECK (rn_f(a) > 0))
INSERT INTO rn VALUES (1), (2)
CREATE VIEW rn_v AS SELECT rn_f(id), rn_sum(a) FROM rn GROUP BY id
CREATE VIEW rn_w AS SELECT * FROM rn_f(5)
ALTER FUNCTION rn_f(int) RENAME TO rn_g
ALTER FUNCTION rn_add RENAME TO rn_plus
ALTER AGGREGATE rn_sum(int) RENAME TO rn_total
SELECT rn_f, rn_sum FROM rn_v ORDER BY 1
SELECT rn_f FROM rn_w
SELECT rn_total(a) FROM rn
SELECT rn_f(1)
SELECT rn_sum(a) FROM rn
INSERT INTO rn VALUES (3) RETURNING a
ALTER FUNCTION rn_g(int) RENAME TO rn_g
ALTER AGGREGATE rn_plus(int, int) RENAME TO x
ALTER PROCEDURE rn_g(int) RENAME TO x
ALTER FUNCTION rn_none(int) RENAME TO x
ALTER ROUTINE rn_g(int) RENAME TO "Rn g"
SELECT "Rn g"(1)
