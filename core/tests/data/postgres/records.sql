-- mode: statements
-- Wiersz jako wartość (0.11.0, 23e): `ROW(...)`, `SELECT t FROM t`, `(wiersz).pole`, `.*`, JSON, funkcje z kilkoma kolumnami, `ROWS FROM`, PL/pgSQL.

CREATE TABLE t (id int PRIMARY KEY, name text, j jsonb)
CREATE TABLE u (id int PRIMARY KEY, tid int)
INSERT INTO t VALUES (1, 'a b', '{"x": 1}'), (2, NULL, NULL), (3, '', '[]')
INSERT INTO u VALUES (10, 1), (20, 2)

-- tekst wiersza
SELECT ROW(1, 'a'), (1, 'a'), ROW(1), ROW()
SELECT ROW(1, NULL, '', 'x,y', 'q"b', 'b\s', '(p)', ' s ', E'n\nl', true, 1.50, '{1,2}'::int[], DATE '2026-01-02')
SELECT ROW(1, ROW(2, 'a b')), ROW(ROW(ROW(NULL)))
SELECT ARRAY[ROW(1, 'a'), ROW(2, 'b c')]
SELECT ROW(1, 2)::text, length(ROW(1, 2)::text), ROW(1, 2) || 'x'
SELECT ROW(1)::int
SELECT '(1,2)'::record
SELECT NULL::record
SELECT pg_typeof(ROW(1, 2)), pg_typeof(ARRAY[ROW(1)])

-- cały wiersz tabeli
SELECT t FROM t ORDER BY id
SELECT x FROM t x ORDER BY x.id
SELECT t.* FROM t ORDER BY id
SELECT ROW(t.*, 5), ROW(5, t.*) FROM t ORDER BY id
SELECT ROW(t, 5) FROM t ORDER BY id
SELECT t::text, t.*::text FROM t ORDER BY id
SELECT id, (SELECT x) FROM t x ORDER BY id
SELECT id, (SELECT x.name FROM (SELECT x.*) y) FROM t x ORDER BY id
SELECT s FROM (SELECT 1 AS a, 'b' AS b) s
WITH c AS (SELECT 1 AS a, 2 AS b) SELECT c, (c).b FROM c
SELECT nope FROM t
SELECT public.t FROM t
SELECT t FROM t x
SELECT id FROM (SELECT 7 AS t, 1 AS id) t
SELECT t FROM (SELECT 7 AS t, 1 AS id) t
SELECT u, t FROM u RIGHT JOIN t ON t.id = u.tid ORDER BY t.id
SELECT u IS NULL, u IS NOT NULL, u.id FROM u RIGHT JOIN t ON t.id = u.tid ORDER BY t.id
SELECT count(u), count(u.*), count(*) FROM u RIGHT JOIN t ON t.id = u.tid
SELECT coalesce(u::text, 'none') FROM t LEFT JOIN u ON t.id = u.tid ORDER BY t.id

-- pola
SELECT (ROW(1, 2)).f2
SELECT (ROW(1, 2)).f3
SELECT (ROW(1, 'x')).*
SELECT (t).name, (t).id FROM t ORDER BY id
SELECT (t).* FROM t ORDER BY id
SELECT (t).nope FROM t
SELECT (id).x FROM t
SELECT (id).* FROM t
SELECT (q.v).name FROM (SELECT t AS v FROM t) q ORDER BY 1
SELECT (q.v).* FROM (SELECT t AS v FROM t) q ORDER BY 1
SELECT (array_agg(t ORDER BY id))[1] FROM t
SELECT ((array_agg(t ORDER BY id))[1]).name FROM t
SELECT (array_agg(t ORDER BY id))[1].name FROM t
SELECT (CASE WHEN id = 1 THEN t END).name FROM t ORDER BY id
SELECT (SELECT t FROM t WHERE id = 1).name
SELECT ((SELECT t FROM t WHERE id = 1)).name
VALUES (1, (ROW(2, 3)).*), (4, 5, 6)
VALUES (0, (ROW(2, 3)).*)
SELECT (ROW(1, 2)).* AS x

-- NULL
SELECT ROW(NULL, NULL) IS NULL, ROW(NULL, 1) IS NULL, ROW(NULL, 1) IS NOT NULL, ROW(1, 1) IS NOT NULL
SELECT ROW(ROW(NULL)) IS NULL, ROW() IS NULL, ROW() IS NOT NULL
SELECT t IS NULL, t IS NOT NULL, t.* IS NOT NULL FROM t ORDER BY id
SELECT ROW(NULL) IS DISTINCT FROM NULL, ROW(1, 2) IS DISTINCT FROM ROW(1, 2), ROW(1, NULL) IS NOT DISTINCT FROM ROW(1, NULL)
SELECT coalesce(NULL, ROW(1)), nullif(ROW(1), ROW(1)), nullif(ROW(1), ROW(2))

-- porównania
SELECT ROW(1, 2) = ROW(1, 2), ROW(1, NULL) = ROW(1, 2), ROW(1, NULL) = ROW(2, NULL)
SELECT t.id FROM t WHERE t = ROW(2, NULL::text, NULL::jsonb)
SELECT t.id FROM t WHERE t = ROW(1, 'a b'::text, '{"x": 1}'::jsonb)
SELECT t.id FROM t WHERE t = ROW(1, 'a b'::text)
SELECT t.id FROM t WHERE t = u
SELECT a.id, b.id FROM t a JOIN t b ON a = b ORDER BY 1
SELECT a.id, b.id FROM t a JOIN t b ON a.* = b.* ORDER BY 1
SELECT a.id, b.id FROM t a, t b WHERE a < b ORDER BY 1, 2
SELECT t FROM t ORDER BY t DESC
SELECT id FROM t ORDER BY (name, id)
SELECT id FROM t ORDER BY ROW(id % 2, id) DESC
SELECT ROW(1, 'b') < ROW(1, 'a'), ROW(1, 2) < ROW(1, 3), ROW(1, 2) >= ROW(1, 2)
SELECT ROW(1, 2) = ROW(1, 2, 3)
SELECT (SELECT ROW(1, 2)) = ROW(1, 2)
SELECT (SELECT ROW(1, 2)) = (SELECT ROW(1, 2, 3))
SELECT (SELECT ROW(1, 2)) < (SELECT ROW(1, NULL))
SELECT ROW(1, 2) = 5
SELECT ROW('1'::json) = ROW('1'::json)
SELECT DISTINCT ROW('1'::json)
SELECT ROW('1'::json) ORDER BY 1
SELECT t IN (SELECT x FROM t x) FROM t ORDER BY id
SELECT ROW(1, 2) IN (ROW(1, 2), ROW(3, 4)), ROW(1, 2) IN (SELECT 1, 2)
SELECT greatest(ROW(1, 2), ROW(1, 3)), least(ROW(1, 2), ROW(1, 3))

-- grupowanie i agregaty
SELECT t, count(*) FROM t JOIN generate_series(1, 2) g ON true GROUP BY t ORDER BY t
SELECT name, t FROM t GROUP BY t.id ORDER BY t.id
SELECT DISTINCT (id % 2, 'x') FROM t ORDER BY 1
SELECT count(DISTINCT t), count(DISTINCT (id % 2, 1)) FROM t
SELECT array_agg(t ORDER BY id) FROM t
SELECT ROW(1, 2) UNION SELECT ROW(1, 2) UNION SELECT ROW(1, 3) ORDER BY 1
SELECT ROW(1, 2) UNION ALL SELECT 1
SELECT CASE WHEN true THEN ROW(1) ELSE ROW(1, 2) END
SELECT id, lag(t) OVER (ORDER BY id), first_value(t) OVER (ORDER BY id) FROM t ORDER BY id
SELECT sum(t) FROM t

-- JSON
SELECT row_to_json(t) FROM t ORDER BY id
SELECT row_to_json(t, true) FROM t ORDER BY id
SELECT row_to_json(ROW(1, 'a', NULL, ROW(2, 3), ARRAY[1, 2], DATE '2026-01-02', 1.50))
SELECT row_to_json(s) FROM (SELECT 1 AS a, 2 AS a, 'x' AS "b c") s
SELECT to_jsonb(s) FROM (SELECT 1 AS a, 2 AS a, 'x' AS "b c") s
SELECT to_json(t), to_jsonb(t) FROM t ORDER BY id
SELECT row_to_json(NULL)
SELECT row_to_json(1)
SELECT row_to_json(NULL::record)
SELECT json_agg(t ORDER BY id), jsonb_agg(t ORDER BY id) FROM t
SELECT json_agg(ROW(id, name) ORDER BY id) FROM t
SELECT json_agg(s) FROM (SELECT id, name FROM t ORDER BY id) s
SELECT json_build_object('t', t), jsonb_build_object('t', t), json_build_array(t, 1), jsonb_build_array(t) FROM t WHERE id = 1
SELECT json_build_object(t, 1) FROM t
SELECT jsonb_build_object(t, 1) FROM t
SELECT json_object_agg(id, t), jsonb_object_agg(id, t) FROM t
SELECT to_jsonb(ARRAY[ROW(1, 2), ROW(3, 4)]), to_json(ARRAY[ROW(1, 2), ROW(3, 4)])
SELECT array_to_json('{1,2}'::int[]), array_to_json('{{1,2},{3,4}}'::int[]), array_to_json('{}'::int[])
SELECT array_to_json('{1,2}'::int[], true), array_to_json('{{1,2},{3,4}}'::int[], true), array_to_json(ARRAY[ROW(1, 2), ROW(3, 4)], true)
SELECT array_to_json(1)
SELECT row_to_json(ROW())

-- funkcje z kilkoma kolumnami
SELECT jsonb_each('{"a": 1, "b": 2}')
SELECT (jsonb_each('{"a": 1, "b": 2}')).*
SELECT (jsonb_each_text('{"a": 1, "b": null}')).value
SELECT id, jsonb_each(j) FROM t WHERE id = 1
SELECT v FROM jsonb_array_elements('[1, 2]') v
SELECT e FROM jsonb_each('{"a": 1}') e
SELECT g FROM generate_series(1, 2) g
SELECT g.* FROM generate_series(1, 2) g
SELECT o FROM generate_series(5, 6) WITH ORDINALITY o
SELECT o FROM generate_series(5, 6) WITH ORDINALITY o(a, b)
CREATE FUNCTION two(a int, OUT b int, OUT c text) LANGUAGE sql AS 'SELECT $1 + 1, ''x'' || $1'
SELECT two(1), (two(1)).*, (two(1)).c
SELECT * FROM two(1)
SELECT id, two(id) FROM t ORDER BY id
SELECT id, (two(id)).b FROM t ORDER BY id
SELECT row_to_json(two(5))
CREATE FUNCTION many(n int) RETURNS TABLE (b int, c text) LANGUAGE sql AS 'SELECT g, ''x'' || g FROM generate_series(1, $1) g'
SELECT many(2)
SELECT (many(2)).*
SELECT id, many(id) FROM t WHERE id < 3 ORDER BY id
SELECT many(2), generate_series(1, 3)
CREATE FUNCTION by_id(int) RETURNS t LANGUAGE sql AS 'SELECT t FROM t WHERE id = $1'
CREATE FUNCTION by_id2(int) RETURNS SETOF t LANGUAGE sql AS 'SELECT * FROM t WHERE id >= $1 ORDER BY id'
SELECT by_id(1), (by_id(1)).name, by_id(9), by_id(9) IS NULL
SELECT * FROM by_id(1)
SELECT * FROM by_id(9)
SELECT by_id2(2)
SELECT x FROM by_id2(2) x

-- ROWS FROM
SELECT * FROM ROWS FROM (generate_series(1, 2), generate_series(1, 3)) AS x(a, b)
SELECT * FROM ROWS FROM (generate_series(1, 2), jsonb_each('{"a": 1}')) WITH ORDINALITY
SELECT x FROM ROWS FROM (generate_series(1, 2), generate_series(1, 3)) x
SELECT id, a, b, o FROM t, ROWS FROM (generate_series(1, t.id), unnest(ARRAY[t.name])) WITH ORDINALITY AS z(a, b, o) ORDER BY id, o
SELECT * FROM ROWS FROM (generate_series(1, 2))
SELECT * FROM ROWS FROM (generate_series(1, 0), unnest('{}'::int[])) AS x(a, b)
SELECT * FROM ROWS FROM (upper('a'), many(2)) AS x(a, b, c)
SELECT a FROM ROWS FROM (generate_series(1, 2), generate_series(1, 2)) AS x(a, a)

-- RETURNING
INSERT INTO u VALUES (30, 3) RETURNING u, old, new, old IS NULL
UPDATE u SET tid = tid + 1 WHERE id = 30 RETURNING old, new, row_to_json(new), old = new
DELETE FROM u WHERE u = ROW(30, 4) RETURNING u.*, old, new
INSERT INTO u VALUES ((ROW(30, 3)).*)
INSERT INTO u SELECT (ROW(40, 4)).*
SELECT * FROM u ORDER BY id

-- typu record nie ma w kolumnach
CREATE TABLE bad AS SELECT t FROM t
CREATE VIEW bad AS SELECT ROW(1, 2) AS r
CREATE TABLE bad (r record)
CREATE VIEW good AS SELECT id, row_to_json(t) AS r, (t).name AS n FROM t
SELECT * FROM good ORDER BY id
ALTER TABLE t RENAME COLUMN name TO title
SELECT * FROM good ORDER BY id
ALTER TABLE t RENAME TO t2
SELECT * FROM good ORDER BY id
ALTER TABLE t2 RENAME COLUMN title TO name
ALTER TABLE t2 RENAME TO t
ALTER TABLE t DROP COLUMN name

-- PL/pgSQL
CREATE FUNCTION p1() RETURNS t LANGUAGE plpgsql AS 'BEGIN RETURN (1, ''q''::text, NULL::jsonb); END'
SELECT p1(), (p1()).id
SELECT * FROM p1()
CREATE FUNCTION p2() RETURNS t LANGUAGE plpgsql AS 'BEGIN RETURN (1, 2); END'
SELECT p2()
CREATE FUNCTION p3() RETURNS t LANGUAGE plpgsql AS 'BEGIN RETURN 5; END'
SELECT p3()
CREATE FUNCTION p4() RETURNS t LANGUAGE plpgsql AS 'DECLARE n int = 5; BEGIN RETURN (n + 1); END'
SELECT p4()
CREATE FUNCTION p5() RETURNS t LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END'
SELECT p5(), p5() IS NULL
SELECT * FROM p5()
CREATE FUNCTION p6() RETURNS SETOF t LANGUAGE plpgsql AS 'DECLARE r t; q record; BEGIN RETURN NEXT (1, ''q''::text, NULL::jsonb); r := (5, ''z'', NULL); RETURN NEXT r; SELECT * INTO q FROM t WHERE id = 1; RETURN NEXT q; r := q; r.id := 77; RETURN NEXT r; RETURN NEXT (SELECT t FROM t WHERE id = 2); END'
SELECT * FROM p6()
CREATE FUNCTION p7() RETURNS text LANGUAGE plpgsql AS 'DECLARE r record; s record := ROW(1, 2); BEGIN IF r IS NULL THEN r := ROW(1, ''x''); END IF; RETURN r::text || s::text || row_to_json(r)::text || r.f2; END'
SELECT p7()
CREATE FUNCTION p8() RETURNS text LANGUAGE plpgsql AS 'DECLARE r t; BEGIN r.id := 3; RETURN r::text; END'
SELECT p8()
CREATE FUNCTION p9() RETURNS text LANGUAGE plpgsql AS 'DECLARE r t; s t; BEGIN r := s; RETURN coalesce(r::text, ''null'') || (r IS NULL); END'
SELECT p9()
CREATE FUNCTION p10() RETURNS text LANGUAGE plpgsql AS 'DECLARE r record; BEGIN r := 5; RETURN r::text; END'
SELECT p10()
CREATE FUNCTION p11() RETURNS text LANGUAGE plpgsql AS 'DECLARE r record; BEGIN r := ROW(1, 2); RETURN r.f3; END'
SELECT p11()
CREATE FUNCTION p12(OUT a int, OUT r text) LANGUAGE plpgsql AS 'DECLARE x record; BEGIN SELECT t INTO x FROM t WHERE id = 1; a := 1; r := x::text; END'
SELECT p12()

-- wyzwalacze
CREATE TABLE log (n int GENERATED ALWAYS AS IDENTITY, what jsonb, r text)
CREATE FUNCTION tg() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN IF TG_OP = ''UPDATE'' AND NEW.* IS NOT DISTINCT FROM OLD.* THEN RETURN NULL; END IF; INSERT INTO log (what, r) VALUES (to_jsonb(NEW), OLD::text); RETURN COALESCE(NEW, OLD); END'
CREATE TRIGGER tr BEFORE INSERT OR UPDATE OR DELETE ON u FOR EACH ROW EXECUTE FUNCTION tg()
INSERT INTO u VALUES (50, 5)
UPDATE u SET tid = 6 WHERE id >= 40
UPDATE u SET tid = 6 WHERE id >= 40
DELETE FROM u WHERE id = 50
SELECT * FROM log ORDER BY n
CREATE TABLE copy (id int, tid int)
CREATE FUNCTION tg2() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO copy VALUES (NEW.*); INSERT INTO copy SELECT OLD.*; RETURN ROW(NEW.id, 99); END'
CREATE TRIGGER tr2 BEFORE UPDATE ON u FOR EACH ROW WHEN (OLD.* IS DISTINCT FROM NEW.*) EXECUTE FUNCTION tg2()
UPDATE u SET tid = 7 WHERE id = 40
SELECT * FROM copy
SELECT * FROM u ORDER BY id
