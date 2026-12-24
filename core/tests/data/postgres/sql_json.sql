-- mode: statements
-- SQL/JSON ze standardu (0.11.0, 23f): `JSON_VALUE`, `JSON_QUERY`, `JSON_EXISTS`, `JSON_TABLE`, `IS JSON`, budowanie dokumentów, dokument jako wiersz, rzutowanie na typ wiersza.

CREATE TYPE mood AS ENUM ('sad', 'ok')
CREATE DOMAIN pos AS int CHECK (VALUE > 0)
CREATE TABLE t (a int, b varchar(3), c numeric(5, 2), d int[], e pos)
CREATE TABLE n (k text, v int)
CREATE TABLE doc (id int PRIMARY KEY, j jsonb)
INSERT INTO t VALUES (1, 'x', 1.5, '{1}', 2)
INSERT INTO n VALUES ('a', 1), ('b', NULL), ('c', 3)
INSERT INTO doc VALUES (1, '[{"id": 1, "n": "ab", "p": [{"x": 1, "y": [7, 8]}, {"x": 2, "y": []}], "q": ["u"]}, {"id": "z", "p": [], "q": ["v", "w"]}]'), (2, NULL), (3, '[]'), (4, '[{"id": 9}]')

-- JSON_VALUE
SELECT JSON_VALUE('{"a": "x y"}', '$.a'), JSON_VALUE(jsonb 'true', '$'), JSON_VALUE(jsonb '1.50', '$'), JSON_VALUE(jsonb 'null', '$')
SELECT JSON_VALUE(NULL::jsonb, '$'), JSON_VALUE(jsonb '1', NULL), JSON_VALUE(json '{"a": 5}', '$.a' RETURNING int) + 1
SELECT JSON_VALUE(jsonb '"2026-01-02"', '$' RETURNING date) + 1, JSON_VALUE(jsonb '1.7', '$' RETURNING int)
SELECT JSON_VALUE(jsonb '"1.7"', '$' RETURNING numeric(3, 0)), JSON_VALUE(jsonb '"abcdef"', '$' RETURNING varchar(3)), JSON_VALUE(jsonb '"ab"', '$' RETURNING char(4)) || '|'
SELECT JSON_VALUE(jsonb '1.7', '$' RETURNING int ERROR ON ERROR)
SELECT JSON_VALUE(jsonb '"abcdef"', '$' RETURNING varchar(3) ERROR ON ERROR)
SELECT JSON_VALUE(jsonb '"ok"', '$' RETURNING mood), JSON_VALUE(jsonb '"no"', '$' RETURNING mood DEFAULT 'sad' ON ERROR)
SELECT JSON_VALUE(jsonb '-1', '$' RETURNING pos), JSON_VALUE(jsonb '-1', '$' RETURNING pos DEFAULT 4 ON ERROR)
SELECT JSON_VALUE(jsonb '-1', '$' RETURNING pos ERROR ON ERROR)
SELECT JSON_VALUE(jsonb 'true', '$' RETURNING boolean), JSON_VALUE(jsonb '1', '$' RETURNING boolean), JSON_VALUE(jsonb 'true', '$' RETURNING int)
SELECT JSON_VALUE(jsonb '{}', '$.a'), JSON_VALUE(jsonb '{}', '$.a' DEFAULT 'z' ON EMPTY), JSON_VALUE(jsonb '{}', 'strict $.a' DEFAULT 'z' ON EMPTY DEFAULT 'e' ON ERROR)
SELECT JSON_VALUE(jsonb '[1, 2]', '$[*]'), JSON_VALUE(jsonb '[1, 2]', '$'), JSON_VALUE(jsonb '"q"', '$' RETURNING int DEFAULT 2 + 3 ON ERROR)
SELECT JSON_VALUE(jsonb '1', '$ + $x' PASSING 41 AS x), JSON_VALUE(jsonb '1', '$"X"' PASSING 'a' AS x, 'b' AS "X")
SELECT JSON_VALUE(jsonb '1', '$d.type()' PASSING date '2026-01-02' AS d), JSON_VALUE(jsonb '1', '$d' PASSING timestamp '2026-01-02 03:04' AS d)
SELECT JSON_VALUE(jsonb '{"a": 1}', '$.a' RETURNING jsonb), JSON_VALUE(jsonb '"a"', '$' RETURNING json), JSON_VALUE(jsonb '"a"', '$' RETURNING bytea)
SELECT JSON_VALUE(jsonb '"2026-01-02T03:04:05"', '$.datetime()'), JSON_VALUE(jsonb '"2026-01-02"', '$.datetime()' RETURNING date)
SELECT JSON_VALUE(jsonb '[1, 2]', '$[*]' ERROR ON ERROR)
SELECT JSON_VALUE(jsonb '[1, 2]', '$' ERROR ON ERROR)
SELECT JSON_VALUE(jsonb '{}', '$.a' ERROR ON EMPTY)
SELECT JSON_VALUE(jsonb '{}', '$.a' ERROR ON ERROR)
SELECT JSON_VALUE(jsonb '"q"', '$' RETURNING int ERROR ON ERROR)
SELECT JSON_VALUE(jsonb '1', '$x')
SELECT JSON_VALUE(jsonb '1', '$x' ERROR ON ERROR)
SELECT JSON_VALUE(1, '$')
SELECT JSON_VALUE(jsonb '1', 1)
SELECT JSON_VALUE(jsonb '1', '$'::text)
SELECT JSON_VALUE(jsonb '1', '$' EMPTY ARRAY ON ERROR)
SELECT JSON_VALUE(jsonb '1', '$' DEFAULT x ON ERROR) FROM generate_series(1, 2) x
SELECT JSON_VALUE(jsonb '1', '$' DEFAULT x + 1 ON ERROR) FROM generate_series(1, 2) x
SELECT JSON_VALUE(jsonb '1', '$' DEFAULT (SELECT 1) ON ERROR)
SELECT JSON_VALUE('{', '$')
SELECT JSON_VALUE(jsonb '"a"', '$' RETURNING int DEFAULT 1 / (length('') + 0) ON ERROR)
SELECT JSON_VALUE(jsonb '1', '$' RETURNING record)
SELECT JSON_VALUE(jsonb '1', '$' RETURNING nothing)

-- JSON_QUERY i JSON_EXISTS
SELECT JSON_QUERY(jsonb '{"a": [1, 2]}', '$.a'), JSON_QUERY(jsonb '[1, 2]', '$[*]'), JSON_QUERY(jsonb '[1, 2]', '$[*]' WITH WRAPPER)
SELECT JSON_QUERY(jsonb '[1]', '$[*]' WITH CONDITIONAL WRAPPER), JSON_QUERY(jsonb '[1]', '$[*]' WITH UNCONDITIONAL ARRAY WRAPPER), JSON_QUERY(jsonb '[1]', '$[*]' WITHOUT WRAPPER)
SELECT JSON_QUERY(jsonb '[[1]]', '$[*]' WITH CONDITIONAL WRAPPER), JSON_QUERY(jsonb '[]', '$[*]' WITH WRAPPER)
SELECT JSON_QUERY(jsonb '"aaa"', '$' RETURNING text), JSON_QUERY(jsonb '"aaa"', '$' RETURNING text KEEP QUOTES), JSON_QUERY(jsonb '"aaa"', '$' RETURNING text OMIT QUOTES)
SELECT JSON_QUERY(jsonb '"[1, 2]"', '$' RETURNING int[] OMIT QUOTES), JSON_QUERY(jsonb '"5"', '$' RETURNING int OMIT QUOTES), JSON_QUERY(jsonb '"5"', '$' RETURNING int)
SELECT JSON_QUERY(jsonb '[[1, 2], [3, null]]', '$' RETURNING int[]), JSON_QUERY(jsonb '{}', '$.a' EMPTY ARRAY ON EMPTY), JSON_QUERY(jsonb '{}', 'strict $.a' EMPTY OBJECT ON ERROR)
SELECT JSON_QUERY(jsonb '{"a": 7, "b": "xyz"}', '$' RETURNING t)
SELECT JSON_QUERY(jsonb '[1, 2]', '$' RETURNING varchar(3)), JSON_QUERY(jsonb '[1, 2]', '$' RETURNING bytea)
SELECT JSON_QUERY(jsonb '{"a": null}', '$.a'), JSON_QUERY(jsonb 'null', '$' RETURNING text), JSON_QUERY(jsonb 'null', '$' RETURNING int)
SELECT JSON_QUERY(jsonb '[1, 2]', '$[*]' ERROR ON ERROR)
SELECT JSON_QUERY(jsonb '"a"', '$' RETURNING int[] ERROR ON ERROR)
SELECT JSON_QUERY(jsonb '[[1, 2], [3]]', '$' RETURNING int[] ERROR ON ERROR)
SELECT JSON_QUERY(jsonb '[]', '$[*]' RETURNING int EMPTY ARRAY ON EMPTY)
SELECT JSON_QUERY(jsonb '[1]', '$' WITH WRAPPER OMIT QUOTES)
SELECT JSON_EXISTS(jsonb '{"a": 1}', '$.a'), JSON_EXISTS(jsonb '{"a": 1}', '$.b'), JSON_EXISTS(jsonb '{}', 'strict $.b'), JSON_EXISTS(jsonb '{}', 'strict $.b' TRUE ON ERROR), JSON_EXISTS(jsonb '{}', 'strict $.b' UNKNOWN ON ERROR)
SELECT JSON_EXISTS(jsonb '[1, 5]', '$[*] ? (@ > $min)' PASSING 3 AS min), JSON_EXISTS(NULL::jsonb, '$')
SELECT JSON_EXISTS(jsonb '{}', 'strict $.b' ERROR ON ERROR)
SELECT JSON_EXISTS(jsonb '{}', '$' NULL ON ERROR)

-- IS JSON
SELECT s, s IS JSON, s IS JSON OBJECT, s IS JSON ARRAY, s IS JSON SCALAR, s IS JSON WITH UNIQUE KEYS, s IS NOT JSON VALUE FROM (VALUES ('{"a": {"b": 1, "b": 2}}'), ('[1]'), ('"x"'), ('x'), (NULL), (''), ('{"a": 1, "a": 1}'), (' 1 ')) v(s)
SELECT jsonb '[]' IS JSON ARRAY, json '{}' IS JSON SCALAR, '{}'::bytea IS JSON, '1' IS JSON WITHOUT UNIQUE
SELECT 1 IS JSON

-- budowanie dokumentów
SELECT JSON_OBJECT(), JSON_OBJECT('a': 1, 'b' VALUE NULL), JSON_OBJECT('a': 1, 'b': NULL ABSENT ON NULL), JSON_OBJECT('b': 1, 'a': 'x' RETURNING jsonb)
SELECT JSON_OBJECT(1: 2, true: date '2026-01-02'), JSON_OBJECT('a': '[1]' FORMAT JSON, 'b': '[1]'), JSON_OBJECT('a': 1 RETURNING text)
SELECT JSON_ARRAY(), JSON_ARRAY(1, 'a', NULL), JSON_ARRAY(1, NULL NULL ON NULL), JSON_ARRAY('[1]', '[1]' FORMAT JSON RETURNING jsonb)
SELECT JSON_ARRAY(SELECT v FROM n ORDER BY k DESC)
SELECT JSON_ARRAY(SELECT v FROM n WHERE false)
SELECT JSON('{"a" : 1, "a" : 2}'), JSON_SCALAR(1.50), JSON_SCALAR('a"b'), JSON_SCALAR(NULL), JSON_SCALAR(true), JSON_SCALAR(date '2026-01-02')
SELECT JSON_SERIALIZE('{ "a" : 1 }'), JSON_SERIALIZE(jsonb '{ "a" : 1 }' RETURNING varchar), JSON_SERIALIZE('1' RETURNING bytea)
SELECT JSON_ARRAYAGG(v ORDER BY k DESC), JSON_ARRAYAGG(v ORDER BY k NULL ON NULL), JSON_OBJECTAGG(k: v), JSON_OBJECTAGG(k VALUE v ABSENT ON NULL RETURNING jsonb) FROM n
SELECT json_agg_strict(v), jsonb_agg_strict(v) FILTER (WHERE k = 'b'), json_object_agg_strict(k, v) FILTER (WHERE k = 'b'), jsonb_object_agg_unique_strict(k, v) FROM n
SELECT JSON_ARRAYAGG(v), JSON_OBJECTAGG(k: v), json_agg_strict(v) FROM n WHERE false
SELECT k, JSON_ARRAYAGG(v) OVER (ORDER BY k) FROM n ORDER BY k
SELECT JSON_OBJECT('a': 1, 'a': 2), JSON_OBJECT('a': 1, 'a': 2 RETURNING jsonb)
SELECT JSON_OBJECT('a': 1, 'a': NULL ABSENT ON NULL WITH UNIQUE KEYS)
SELECT JSON_OBJECT('a': 1, 'a': 2 WITH UNIQUE RETURNING jsonb)
SELECT JSON_OBJECT(NULL: 1)
SELECT JSON('{"a": 1, "a": 2}' WITH UNIQUE KEYS)
SELECT JSON_OBJECTAGG('a': v WITH UNIQUE KEYS) FROM n
SELECT jsonb_object_agg_unique('a', v) FROM n
SELECT JSON_SERIALIZE('{}' RETURNING int)
SELECT JSON_ARRAY(1 RETURNING int)
SELECT json_object('{a, 1, b, NULL}'), jsonb_object('{{a, 1}, {b, 2}}'), json_object('{a, b}', '{x, y}'), json_object('{}')
SELECT json_object('{a}')
SELECT json_object('{a, b}', '{a}')
SELECT json_object('{{a, b, c}}')
SELECT json_strip_nulls('{"b": null, "a": [1.0, null, {"x": null}]}'), jsonb_strip_nulls('{"a": [1, null]}', true)

-- JSON_TABLE
SELECT t.* FROM doc, JSON_TABLE(j, '$[*]' COLUMNS (n FOR ORDINALITY, id int, s text PATH '$.n' DEFAULT '-' ON EMPTY, e boolean EXISTS PATH '$.p[0]', q jsonb)) t WHERE doc.id = 1
SELECT t.* FROM doc, JSON_TABLE(j, '$[*]' COLUMNS (id text, NESTED '$.p[*]' COLUMNS (o FOR ORDINALITY, x int, NESTED PATH '$.y[*]' COLUMNS (y int PATH '$')), NESTED '$.q[*]' COLUMNS (q text PATH '$'))) t WHERE doc.id = 1
SELECT doc.id, t.id FROM doc LEFT JOIN JSON_TABLE(j, '$[*]' COLUMNS (id int)) t ON true ORDER BY 1, 2
SELECT * FROM JSON_TABLE(jsonb '[1, 2, 3]', '$[*] ? (@ > $m)' PASSING 1 AS m COLUMNS (v int PATH '$', w int PATH '$ + $m')) x WHERE v < 3
SELECT a, b, c, d FROM JSON_TABLE(jsonb '{"a": "x", "b": [1, 2], "c": true}', '$' COLUMNS (a text FORMAT JSON, b int[], c int EXISTS, d text PATH '$.b' WITH WRAPPER)) t
SELECT * FROM JSON_TABLE(jsonb '{"a": "ok", "b": -1}', '$' AS top COLUMNS (a mood, b pos, z mood PATH '$.a' DEFAULT 'sad' ON EMPTY)) t
SELECT * FROM JSON_TABLE(jsonb '{}', 'strict $.a' COLUMNS (a int)) t
SELECT t FROM JSON_TABLE(jsonb '{"a": 1}', '$' COLUMNS (a int)) t
SELECT x, y FROM JSON_TABLE(jsonb '[1, 2]', '$[*]' COLUMNS (a int PATH '$', b int PATH '$')) AS t(x, y)
SELECT * FROM JSON_TABLE(jsonb '{}', 'strict $.a' COLUMNS (a int) ERROR ON ERROR) t
SELECT * FROM JSON_TABLE(jsonb '{"a": "x"}', '$' COLUMNS (a int ERROR ON ERROR)) t
SELECT * FROM JSON_TABLE(jsonb '{"a": "x"}', '$' COLUMNS (a int) ERROR ON ERROR) t
SELECT * FROM JSON_TABLE(jsonb '{"a": [1]}', '$' COLUMNS (a int ERROR ON ERROR)) t
SELECT * FROM JSON_TABLE(jsonb '{}', '$' COLUMNS (a int ERROR ON EMPTY)) t
SELECT * FROM JSON_TABLE(jsonb '{}', '$' COLUMNS (a int, a text)) t
SELECT * FROM JSON_TABLE(jsonb '{}', '$' COLUMNS (a FOR ORDINALITY, b FOR ORDINALITY)) t
SELECT * FROM JSON_TABLE(jsonb '{}', '$' COLUMNS (a int) NULL ON ERROR) t

-- dokument jako wiersz
SELECT * FROM json_to_record('{"a": 1, "b": "q", "d": [[1], [2]]}') AS x(b text, a bigint, d int[], z int)
SELECT * FROM jsonb_to_record(NULL) AS x(a int, b int)
SELECT * FROM jsonb_to_recordset('[{"a": 1}, {"b": "q"}]') AS x(a int, b text)
SELECT * FROM json_to_recordset(NULL) AS x(a int)
SELECT * FROM json_to_record('{"a": {"b":  1.0}, "c": [1,  2]}') AS x(a json, c text)
SELECT jsonb_populate_record(NULL::t, '{"a": 5, "c": 1.239, "e": 3}')
SELECT json_populate_record(t, '{"a": 5, "b": null}') FROM t
SELECT (jsonb_populate_record(t, '{"a": 5}')).a, (jsonb_populate_record(t, NULL)).b FROM t
SELECT a, d FROM jsonb_populate_recordset(NULL::t, '[{"a": 1, "e": 1}, {"d": [3], "e": 1}]')
SELECT * FROM ROWS FROM (json_to_recordset('[{"a": 1}, {"a": 2}]') AS (a int), generate_series(5, 7)) AS q(x, y)
SELECT jsonb_populate_record_valid(NULL::t, '{"a": 1}'), jsonb_populate_record_valid(NULL::t, '{"a": "x"}'), jsonb_populate_record_valid(NULL::t, '{"e": 0}')
SELECT * FROM json_to_record('{}')
SELECT * FROM jsonb_populate_record(NULL::t, '{}') AS x(a int)
SELECT * FROM json_to_record('{}') WITH ORDINALITY AS x(a int)
SELECT * FROM json_to_record('{}') AS x(a int, a int)
SELECT * FROM jsonb_populate_record(1, '{}')
SELECT * FROM jsonb_to_record('[]') AS x(a int)
SELECT * FROM jsonb_to_recordset('[1]') AS x(a int)
SELECT * FROM jsonb_to_recordset('{}') AS x(a int)
SELECT * FROM jsonb_populate_record(NULL::t, '{"b": "abcd"}')
SELECT * FROM jsonb_populate_record(NULL::t, '{"e": -1}')
SELECT * FROM jsonb_to_record('{"a": [[1, 2], [3]]}') AS x(a int[])
SELECT * FROM jsonb_to_record('{"a": 5}') AS x(a int[])
SELECT * FROM generate_series(1, 2) AS x(a int)

-- rzutowanie na typ wiersza tabeli
SELECT ROW(1, 'abcdef', 2, NULL, 3)::t, (ROW(1, 'x', 2, '{4}', 3)::t).b, NULL::t IS NULL, '(5,"a,""",,,7)'::t
SELECT (x::t).a FROM (SELECT ' (1,,2,,3) '::text AS x) s
SELECT row_to_json(ROW(1, 'a', 2, NULL, 3)::t)
SELECT ROW(1, 2)::t
SELECT 5::t
SELECT '(1,2)'::t
SELECT '(1,2,3,,5,6)'::t
SELECT '(1,2,3,,5) x'::t
SELECT '1,2'::t
SELECT '(1,abcd,3,,5)'::t
SELECT ROW(1, 'a', 2, NULL, -3)::t
SELECT ROW(1)::nothing

-- w tabeli, indeksie i widoku
CREATE TABLE j (id int PRIMARY KEY, doc jsonb CHECK (JSON_EXISTS(doc, '$.a')), a int GENERATED ALWAYS AS (JSON_VALUE(doc, '$.a' RETURNING int)) STORED)
INSERT INTO j VALUES (1, '{"a": 5}'), (2, '{"a": "x"}'), (3, NULL)
INSERT INTO j VALUES (4, '{}')
SELECT id, a FROM j ORDER BY id
CREATE INDEX ji ON j (JSON_VALUE(doc, '$.a' RETURNING text))
CREATE INDEX jz ON j (JSON_VALUE(doc, '$.a' RETURNING timestamptz))
SELECT id FROM j WHERE JSON_VALUE(doc, '$.a' RETURNING text) = 'x'
CREATE VIEW jv AS SELECT j.id, x.* FROM j, JSON_TABLE(doc, '$' COLUMNS (v text PATH '$.a', n FOR ORDINALITY)) x
SELECT * FROM jv ORDER BY id
CREATE VIEW jr AS SELECT r.* FROM jsonb_populate_record(NULL::t, '{"a": 7, "e": 1}') r
SELECT * FROM jr
DROP TABLE t
