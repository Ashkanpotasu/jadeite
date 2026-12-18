-- Agregaty string_agg, json_agg, json_object_agg, FILTER (WHERE ...) i ORDER BY w agregacie (0.8.0, krok 20a).
-- Wyniki z PostgreSQL liczy zadanie CI `postgres` (opis w README.md).

-- 1. string_agg(text, text): kolejność, NULL-e, puste napisy, typy napisowe i GROUP BY
string_agg(s, ',' ORDER BY id) FROM (VALUES (2, 'b'), (1, 'a'), (3, 'c')) t(id, s)
string_agg(s, ',' ORDER BY id DESC) FROM (VALUES (2, 'b'), (1, 'a'), (3, 'c')) t(id, s)
string_agg(s, ',' ORDER BY s) FROM (VALUES (NULL::text), ('b'), ('a'), (NULL)) t(s)
string_agg(s, ',' ORDER BY s NULLS FIRST) FROM (VALUES (NULL::text), ('b'), ('a')) t(s)
string_agg(s, ',' ORDER BY s DESC) FROM (VALUES (NULL::text), ('b'), ('a')) t(s)
string_agg(s, ',' ORDER BY s DESC NULLS LAST) FROM (VALUES (NULL::text), ('b'), ('a')) t(s)
string_agg(s, '-' ORDER BY g, id DESC) FROM (VALUES (1, 1, 'a'), (1, 2, 'b'), (2, 1, 'c')) t(g, id, s)
string_agg(s, ',' ORDER BY 1) FROM (VALUES ('a'), ('b')) t(s)
string_agg(s, ',') FROM (VALUES ('a'), ('b')) t(s) WHERE false
string_agg(s, ',') FROM (VALUES (NULL::text), (NULL::text)) t(s)
string_agg(s, ',' ORDER BY id) FROM (VALUES (1, NULL::text), (2, 'b'), (3, NULL::text), (4, 'a'), (5, NULL::text)) t(id, s)
string_agg(s, NULL ORDER BY id) FROM (VALUES (1, 'a')) t(id, s)
string_agg(s, NULL ORDER BY id) FROM (VALUES (1, 'a'), (2, 'b'), (3, 'c')) t(id, s)
string_agg(s, sep ORDER BY id) FROM (VALUES (1, 'a', ','), (2, 'b', NULL), (3, 'c', ';')) t(id, s, sep)
string_agg(s, '' ORDER BY id) FROM (VALUES (1, 'a'), (2, ''), (3, 'b')) t(id, s)
string_agg(s, ',' ORDER BY id) FROM (VALUES (1, ''), (2, ''), (3, 'x')) t(id, s)
string_agg('a', ',')
string_agg(NULL, ',')
string_agg('a', NULL)
string_agg(NULL, NULL)
string_agg(c, sep ORDER BY id) FROM (VALUES (1, 'a'::char(3), ','::char(2)), (2, 'b'::char(3), ';'::char(2)), (3, 'a '::char(3), ', '::char(2))) t(id, c, sep)
string_agg(v, ',' ORDER BY id) FROM (VALUES (1, 'ab'::varchar(5)), (2, 'cd'::varchar(5))) t(id, v)
string_agg(DISTINCT s, ',' ORDER BY s DESC) FROM (VALUES ('a'), ('b'), ('a'), ('c'), ('b')) t(s)
string_agg(DISTINCT s, sep ORDER BY sep, s DESC) FROM (VALUES ('a', ','), ('a', ';'), ('a', ','), ('b', ',')) t(s, sep)
string_agg(DISTINCT c, ',' ORDER BY c DESC) FROM (VALUES ('a'::char(3)), ('a '::char(3)), ('b'::char(3))) t(c)
string_agg(s, ' | ' ORDER BY id) FROM (VALUES (1, 'ą'), (2, 'ę'), (3, E'a\nb')) t(id, s)
string_agg(g::text || '=' || coalesce(r, '<null>'), '; ' ORDER BY g) FROM (SELECT g, string_agg(s, ',' ORDER BY id) AS r FROM (VALUES (1, 1, 'a'), (1, 2, 'b'), (2, 1, NULL::text)) t(g, id, s) GROUP BY g) z

-- 2. string_agg(bytea, bytea)
string_agg(b, ',' ORDER BY id) FROM (VALUES (2, '\x62'::bytea), (1, '\x61'::bytea), (3, '\x63'::bytea)) t(id, b)
string_agg(b, '\x2d' ORDER BY id) FROM (VALUES (1, '\x00'::bytea), (2, '\xff'::bytea)) t(id, b)
string_agg(b, NULL ORDER BY id) FROM (VALUES (1, '\x01'::bytea), (2, '\x02'::bytea)) t(id, b)
string_agg(b, sep ORDER BY id) FROM (VALUES (1, '\x01'::bytea, '\xaa'::bytea), (2, NULL::bytea, '\xbb'::bytea), (3, '\x02'::bytea, NULL::bytea), (4, '\x03'::bytea, '\xcc'::bytea)) t(id, b, sep)
string_agg(b, ''::bytea ORDER BY id) FROM (VALUES (1, ''::bytea), (2, '\x0a'::bytea)) t(id, b)
string_agg(DISTINCT b, '\x2c'::bytea ORDER BY b DESC) FROM (VALUES ('\x01'::bytea), ('\x02'::bytea), ('\x01'::bytea)) t(b)
string_agg(b, ','::bytea) FROM (VALUES ('\x01'::bytea)) t(b) WHERE false

-- 3. json_agg
json_agg(x ORDER BY id) FROM (VALUES (2, 20), (1, 10), (3, NULL)) t(id, x)
json_agg(x ORDER BY id) FROM (VALUES (1, 1.50::numeric), (2, 2.25::numeric)) t(id, x)
json_agg(x ORDER BY id) FROM (VALUES (1, 1.5::float8), (2, 0.25::float8)) t(id, x)
json_agg(x ORDER BY id) FROM (VALUES (1, 'a"b\c'), (2, E'x\ny')) t(id, x)
json_agg(x ORDER BY id) FROM (VALUES (1, true), (2, false), (3, NULL)) t(id, x)
json_agg(x ORDER BY id) FROM (VALUES (1, NULL::int), (2, NULL::int)) t(id, x)
json_agg(x ORDER BY id) FROM (VALUES (1, '{ "a" :  1 , "a" : 2 }'::json), (2, '[ 1,  2 ]'::json)) t(id, x)
json_agg(x ORDER BY id) FROM (VALUES (1, '{"b":1,"a":2}'::jsonb), (2, NULL::jsonb)) t(id, x)
json_agg(x ORDER BY id) FROM (VALUES (1, ARRAY[1, NULL, 2]), (2, ARRAY[]::int[])) t(id, x)
json_agg(x ORDER BY id) FROM (VALUES (1, DATE '2026-01-15'), (2, DATE '2026-12-31')) t(id, x)
json_agg(x ORDER BY id) FROM (VALUES (1, TIMESTAMP '2026-01-15 12:34:56')) t(id, x)
json_agg(x ORDER BY id) FROM (VALUES (1, 'a'::char(3)), (2, 'xyz'::char(3))) t(id, x)
json_agg(x) FROM (VALUES (42)) t(x)
json_agg(x) FROM (VALUES (1)) t(x) WHERE false
json_agg(x ORDER BY k DESC NULLS LAST, id) FROM (VALUES (1, 2, 'a'), (2, NULL, 'n'), (3, 2, 'b'), (4, 1, 'c')) t(id, k, x)
json_agg(DISTINCT x ORDER BY x DESC) FROM (VALUES (1), (3), (1), (2), (NULL)) t(x)
string_agg(g::text || '=' || coalesce(r::text, '<null>'), '; ' ORDER BY g) FROM (SELECT g, json_agg(x ORDER BY id) AS r FROM (VALUES (1, 1, 'a'), (1, 2, NULL), (2, 1, 'b')) t(g, id, x) GROUP BY g) z

-- 4. json_object_agg i jsonb_object_agg
json_object_agg(k, v ORDER BY id) FROM (VALUES (1, 'b', 10), (2, 'a', NULL), (3, 'b', 20)) t(id, k, v)
jsonb_object_agg(k, v ORDER BY id) FROM (VALUES (1, 'b', 10), (2, 'a', NULL), (3, 'b', 20)) t(id, k, v)
json_object_agg(k, v ORDER BY id) FROM (VALUES (1, 'j1', '{ "x" :  1 }'::json), (2, 'j2', '[1, 2]'::json)) t(id, k, v)
json_object_agg(k, v ORDER BY id) FROM (VALUES (1, 'jb1', '{"z":2,"a":1}'::jsonb), (2, 'jb2', NULL::jsonb)) t(id, k, v)
json_object_agg(k, v ORDER BY id) FROM (VALUES (1, 'a1', ARRAY[1, 2]), (2, 'a2', ARRAY[]::int[])) t(id, k, v)
json_object_agg(k, v ORDER BY id) FROM (VALUES (1, 10, 'x'), (2, 2, 'y')) t(id, k, v)
json_object_agg(k, v ORDER BY id) FROM (VALUES (1, 100::bigint, true), (2, 200::bigint, false)) t(id, k, v)
json_object_agg(k, v ORDER BY id) FROM (VALUES (1, 1.50::numeric, 1), (2, 2.00::numeric, 2)) t(id, k, v)
json_object_agg(k, v ORDER BY id) FROM (VALUES (1, DATE '2026-01-15', 'jan'), (2, DATE '2026-02-01', 'feb')) t(id, k, v)
json_object_agg(k, v ORDER BY id) FROM (VALUES (1, 'a'::char(3), 1), (2, 'bc'::char(3), 2)) t(id, k, v)
json_object_agg(k, v ORDER BY id) FROM (VALUES (1, true, 1), (2, false, 0)) t(id, k, v)
json_object_agg(k, v ORDER BY id) FROM (VALUES (1, 'a"b\c', 'v"1')) t(id, k, v)
json_object_agg(k, v) FROM (VALUES ('a', 1)) t(k, v) WHERE false
jsonb_object_agg(k, v) FROM (VALUES ('a', 1)) t(k, v) WHERE false
json_object_agg(k, v ORDER BY id) FILTER (WHERE k IS NOT NULL) FROM (VALUES (1, NULL::text, 99), (2, 'ok', 1)) t(id, k, v)
json_object_agg(DISTINCT k, v ORDER BY k DESC, v ASC) FROM (VALUES ('a', 2), ('a', 1), ('a', 2), ('b', 3)) t(k, v)
jsonb_object_agg(DISTINCT k, v ORDER BY k ASC, v DESC) FROM (VALUES ('a', 2), ('a', 1), ('a', 2), ('b', 3)) t(k, v)

-- 5. FILTER (WHERE ...) na wszystkich agregatach
count(*) FILTER (WHERE x > 0) FROM (VALUES (-1), (0), (1), (2), (NULL)) t(x)
count(x) FILTER (WHERE x >= 0) FROM (VALUES (-1), (0), (1), (NULL)) t(x)
sum(x) FILTER (WHERE x > 0) FROM (VALUES (-5), (2), (3), (NULL)) t(x)
avg(x) FILTER (WHERE x > 0) FROM (VALUES (-5), (2), (4), (NULL)) t(x)
min(x) FILTER (WHERE x > 0) FROM (VALUES (-5), (2), (4), (NULL)) t(x)
max(x) FILTER (WHERE x < 4) FROM (VALUES (-5), (2), (4), (NULL)) t(x)
bool_and(b) FILTER (WHERE k > 0) FROM (VALUES (0, false), (1, true), (2, true), (3, NULL)) t(k, b)
bool_or(b) FILTER (WHERE k > 0) FROM (VALUES (0, true), (1, false), (2, false)) t(k, b)
array_agg(x ORDER BY x DESC) FILTER (WHERE x > 0) FROM (VALUES (-1), (1), (3), (NULL)) t(x)
string_agg(s, ',' ORDER BY id) FILTER (WHERE x > 0) FROM (VALUES (1, 'skip', -1), (2, 'a', 1), (3, 'b', 2), (4, NULL, 3)) t(id, s, x)
json_agg(x ORDER BY id) FILTER (WHERE x IS NOT NULL) FROM (VALUES (1, NULL::int), (2, 10), (3, 20)) t(id, x)
json_object_agg(k, x ORDER BY id) FILTER (WHERE x > 0) FROM (VALUES (1, 'no', 0), (2, 'yes', 5)) t(id, k, x)
jsonb_agg(x ORDER BY id) FILTER (WHERE x > 0) FROM (VALUES (1, 0), (2, 5)) t(id, x)
jsonb_object_agg(k, x ORDER BY id) FILTER (WHERE x > 0) FROM (VALUES (1, 'no', 0), (2, 'yes', 5)) t(id, k, x)
count(*) FILTER (WHERE x > 100) FROM (VALUES (1), (2)) t(x)
sum(x) FILTER (WHERE x > 100) FROM (VALUES (1), (2)) t(x)
string_agg(s, ',') FILTER (WHERE false) FROM (VALUES ('a'), ('b')) t(s)
json_agg(x) FILTER (WHERE NULL) FROM (VALUES (1), (2)) t(x)
count(*) FILTER (WHERE true) FROM (VALUES (1)) t(x) WHERE false
sum(x) FILTER (WHERE true) FROM (VALUES (1)) t(x) WHERE false
count(*) FILTER (WHERE b) FROM (VALUES (true), (false), (NULL::boolean)) t(b)
sum(100 / x) FILTER (WHERE x <> 0) FROM (VALUES (0), (2), (4), (NULL)) t(x)
array_agg(a) FILTER (WHERE a IS NOT NULL) FROM (VALUES (ARRAY[1, 2]), (NULL::int[]), (ARRAY[3, 4])) t(a)
string_agg(DISTINCT s, ',' ORDER BY s DESC) FILTER (WHERE k > 0) FROM (VALUES ('a', 1), ('b', 1), ('a', 1), ('c', 0)) t(s, k)
count(*) FILTER (WHERE x > 0)::text || ':' || count(*) FILTER (WHERE x < 0)::text FROM (VALUES (-2), (-1), (0), (5)) t(x)
string_agg(g::text || ':' || c::text, '; ' ORDER BY g) FROM (SELECT g, count(*) FILTER (WHERE x > 0) AS c FROM (VALUES (1, 1), (1, 2), (2, 1), (2, -1)) t(g, x) GROUP BY g HAVING count(*) FILTER (WHERE x > 0) >= 2) z

-- 6. Agregaty oknowe z FILTER (WHERE ...)
string_agg(coalesce(s::text, 'NULL'), '|' ORDER BY id) FROM (SELECT id, sum(x) FILTER (WHERE x > 0) OVER (ORDER BY id) AS s FROM (VALUES (1, -5), (2, 3), (3, -1), (4, 7)) t(id, x)) z
string_agg(c::text, '|' ORDER BY id) FROM (SELECT id, count(*) FILTER (WHERE x > 0) OVER (PARTITION BY g ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) AS c FROM (VALUES (1, 1, 5), (2, 1, -1), (3, 1, 2), (4, 2, -3), (5, 2, 4)) t(id, g, x)) z
string_agg(coalesce(r, 'NULL'), '|' ORDER BY id) FROM (SELECT id, string_agg(s, ',') FILTER (WHERE keep) OVER (ORDER BY id) AS r FROM (VALUES (1, 'a', true), (2, 'b', false), (3, 'c', true)) t(id, s, keep)) z
string_agg(coalesce(r::text, 'NULL'), '|' ORDER BY id) FROM (SELECT id, json_agg(s) FILTER (WHERE keep) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS r FROM (VALUES (1, 'a', true), (2, 'b', false), (3, 'c', true)) t(id, s, keep)) z
string_agg(coalesce(s::text, 'NULL'), '|' ORDER BY id) FROM (SELECT id, sum(100 / x) FILTER (WHERE x <> 0) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS s FROM (VALUES (1, 2), (2, 0), (3, 4), (4, 0)) t(id, x)) z
sum(s) FROM (SELECT sum(x) FILTER (WHERE x > 1) OVER (ORDER BY x RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) AS s FROM (VALUES (1), (2), (2), (3), (5)) t(x)) z
sum(s) FROM (SELECT sum(x) FILTER (WHERE x <> 2) OVER (ORDER BY x GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING) AS s FROM (VALUES (1), (2), (2), (3), (5)) t(x)) z

-- 7. ORDER BY w innych agregatach i wielokrotne ORDER BY w jednym zapytaniu
array_agg(x ORDER BY y DESC NULLS FIRST, x ASC) FROM (VALUES (1, 10), (2, NULL), (3, 20), (0, 10)) t(x, y)
array_agg(DISTINCT x ORDER BY x DESC) FROM (VALUES (1), (3), (1), (2), (NULL)) t(x)
count(x ORDER BY y) FROM (VALUES (1, 2), (NULL, 1), (3, 0)) t(x, y)
sum(x ORDER BY y) FROM (VALUES (1, 2), (2, 1)) t(x, y)
min(x ORDER BY y) FROM (VALUES (3, 1), (1, 2)) t(x, y)
max(x ORDER BY y) FROM (VALUES (1, 2), (3, 1)) t(x, y)
string_agg(s, ',' ORDER BY id ASC) || '|' || string_agg(s, ',' ORDER BY id DESC) FROM (VALUES (1, 'a'), (2, 'b'), (3, 'c')) t(id, s)

-- 8. Błędy SQLSTATE
string_agg(1, ',')
string_agg('\x01'::bytea, ','::text)
string_agg('a'::text, '\x01'::bytea)
string_agg('a')
json_object_agg('a')
json_object_agg(NULL::text, 1)
jsonb_object_agg(NULL::text, 1)
string_agg(DISTINCT x, ',' ORDER BY y) FROM (VALUES ('a', 1)) t(x, y)
array_agg(DISTINCT x ORDER BY y) FROM (VALUES (1, 2)) t(x, y)
string_agg(DISTINCT x, ',' ORDER BY x || '') FROM (VALUES ('a')) t(x)
json_agg(DISTINCT j) FROM (VALUES ('1'::json)) t(j)
string_agg(x, ',' ORDER BY j) FROM (VALUES ('a', '1'::json)) t(x, j)
upper('a') FILTER (WHERE true)
lower('a' ORDER BY 1)
row_number() FILTER (WHERE true) OVER ()
lag(1) FILTER (WHERE true) OVER ()
lag(1 ORDER BY 1) OVER ()
sum(1 ORDER BY 1) OVER ()
sum(1) FILTER (WHERE 1)
count(*) FILTER (WHERE sum(1) > 0)
count(*) FILTER (WHERE row_number() OVER () = 1)
count(* ORDER BY 1)
sum(1) OVER () FILTER (WHERE true)

-- 9. Strefa czasowa sesji dla timestamptz w agregatach JSON
-- timezone: Europe/Warsaw
json_agg(t ORDER BY id) FROM (VALUES (1, '2026-01-15 12:00:00+00'::timestamptz), (2, '2026-07-15 12:00:00+00'::timestamptz)) v(id, t)
json_object_agg(t, t ORDER BY id) FROM (VALUES (1, '2026-01-15 12:00:00+00'::timestamptz), (2, '2026-07-15 12:00:00+00'::timestamptz)) v(id, t)
