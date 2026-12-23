-- mode: statements
-- Sonda zapytań i zmian danych: działania, NULL-e, złączenia, grupowanie, okna, UNION, WITH, ON CONFLICT, MERGE, indeksy (audyt 0.10.0, grudzień 2026).
-- Jedna instrukcja na linię; CI `postgres` liczy `.expected` na świeżej bazie `jd_probe`.

SELECT 7 / 2, -7 / 2, 7 % -3, -7 % 3
SELECT 1.0 / 3, 10 / 4.0, 1::numeric / 7
SELECT round(2.5), round(-2.5), round(2.5::float8), round(3.5::float8), round(1234.567, -2)
SELECT 2147483647 + 1
SELECT (-2147483648)::int / -1
SELECT (-9223372036854775808)::bigint / -1
SELECT (-9223372036854775808)::bigint % -1
SELECT abs((-2147483648)::int)
SELECT -(-2147483648)::int
SELECT 32767::smallint + 1::smallint
SELECT 1/0
SELECT 1.0/0
SELECT 1::float8/0
SELECT 'NaN'::float8 = 'NaN'::float8, 'NaN'::float8 > 'Infinity'
SELECT power(2, 10), power(2.0, 0.5), 2 ^ 3 ^ 2
SELECT trunc(2.7), trunc(-2.7), trunc(12.3456, 2), ceil(-0.5), floor(-0.5)
SELECT ceil(-0.5::float8), sign(-3.2)
SELECT 0.1 + 0.2, 0.1::float8 + 0.2::float8, 1e100::float8
SELECT 123456789012345678901234567890 * 2
SELECT '12' + 3, '3' * '4'
SELECT '12' + 3
SELECT 'a' || 1, 1 || 'a'
SELECT 'a' || NULL
SELECT NULL = NULL, NULL IS NULL, NULL IS DISTINCT FROM NULL, 1 IS DISTINCT FROM NULL
SELECT 1 IN (1, NULL), 2 IN (1, NULL), 2 NOT IN (1, NULL)
SELECT true AND NULL, false AND NULL, true OR NULL, false OR NULL, NOT NULL::bool
SELECT CASE WHEN NULL THEN 1 ELSE 2 END, CASE 1 WHEN 1 THEN 'a' END, CASE NULL WHEN NULL THEN 1 ELSE 0 END
SELECT coalesce(NULL, 1, 2.5), nullif(1, 1), nullif(1, 2)
SELECT greatest(1, NULL, 3), least(NULL, NULL)
SELECT length('zażółć'), octet_length('zażółć'), char_length('ab  '::char(5)), upper('zażółć'), initcap('hello wORLD foo-bar')
SELECT substring('abcdef', 2, 3), substring('abcdef', -1, 4), substring('abc', 5), substr('abcdef', 0, 2)
SELECT substring('abc', 1, -1)
SELECT left('abcde', -2), right('abcde', -2), left('abc', 10), right('abc', 0)
SELECT lpad('abc', 6, 'xy'), rpad('abc', 6, 'xy'), lpad('abcdef', 3), lpad('abc', 5, '')
SELECT split_part('a,b,c', ',', 2), split_part('a,b,c', ',', -1), split_part('a,b,c', ',', 9)
SELECT split_part('a,b', ',', 0)
SELECT strpos('hello', 'l'), position('' IN 'abc'), position('z' IN 'abc')
SELECT repeat('ab', 3), repeat('x', -1), reverse('abc')
SELECT trim('  a '), trim(BOTH 'xy' FROM 'xyaxy'), ltrim('zzab', 'z'), btrim('xxaxx', 'x')
SELECT 'abc' LIKE 'a%', 'abc' LIKE '_b_', 'a%c' LIKE 'a\%c', 'abc' LIKE 'a\%c', 'ABC' ILIKE 'abc'
SELECT 'a_c' LIKE 'a#_c' ESCAPE '#', 'abc' LIKE 'ab', '' LIKE '%', 'a' LIKE ''
SELECT 'abc' LIKE 'abc\'
SELECT ascii('ż'), chr(380), chr(65), md5('abc')
SELECT chr(0)
SELECT concat('a', NULL, 1, true), concat_ws(',', 'a', NULL, 'b'), concat_ws(NULL, 'a')
SELECT overlay('abcdef' PLACING 'XX' FROM 2 FOR 3), overlay('abc' PLACING 'Z' FROM 1)
SELECT 'abc' < 'abd', 'a' < 'B', 'Z' < 'a'
SELECT B'101' | B'010', B'1010' & B'1100', ~B'10', B'101' || B'1'
SELECT 1::boolean, 0::boolean, 'yes'::boolean, 'of'::boolean
SELECT 1::boolean, 'yes'::boolean, 't'::boolean, 'off'::boolean, true::int, true::text
SELECT '12.5'::int
SELECT 12.5::int, 13.5::int, 12.5::float8::int, 13.5::float8::int, -0.5::int
SELECT ''::int
SELECT '1e3'::numeric, '.5'::numeric, '5.'::numeric, 1e3, 1.50::numeric(5,1), 0.05::numeric(3,1)
SELECT 1000::numeric(5,2), 999.999::numeric(5,2)
SELECT 'abc'::varchar(2), 'abc'::char(5) || 'x', 'a '::char(2) = 'a', length('abc   '::varchar(4))
SELECT '{"a":1}'::jsonb = '{"a": 1.0}'::jsonb
SELECT 1 = 1.0, 1 = 1.0::float8, 16777217::float4 = 16777217
SELECT 'Infinity'::float8 - 'Infinity'::float8, -0.0::float8, 0.0 = -0.0
SELECT exp(1000::float8)
SELECT sqrt(-1)
SELECT ln(0)
SELECT acos(2)
SELECT log(100), log(2.0, 64.0), ln(1), exp(0::numeric), cbrt(27)
SELECT degrees(pi()), radians(180), sin(0), atan2(1, 1)
SELECT 5 & 3, 5 | 3, 5 # 3, ~5, 1 << 33, -8 >> 1
SELECT string_to_array('a,b,,c', ','), string_to_array('a,b', NULL), array_to_string(ARRAY[1,NULL,3], ',', '*'), string_to_array('', ',')
SELECT format('%s %I %L %%', 'a', 'B c', 'd''e'), format('%2$s %1$s', 'a', 'b'), format('%-5s|%5s|', 'a', 'b')
SELECT regexp_replace('foobar', 'o+', 'X'), regexp_replace('foofoo', 'o', '[\0]', 'g'), regexp_replace('abc', '(b)', '<\1\1>')
SELECT regexp_match('abc123', '([a-z]+)(\d+)'), regexp_split_to_array('a1b22c', '\d+'), regexp_count('aXbX', 'x', 1, 'i'), regexp_substr('foo bar', '\w+', 1, 2)
SELECT 'foo' ~ '^f', 'foo' !~ 'z', 'FOO' ~* 'foo', 'a.b' SIMILAR TO 'a.b', 'xay' SIMILAR TO '(x|y)%y'
SELECT 'x' COLLATE "C" < 'X'
SELECT 3 = ANY (ARRAY[1,2,3]), 3 > ALL (ARRAY[1,2]), 3 = ANY ('{}'::int[]), 3 = ALL ('{}'::int[]), 1 = ANY (ARRAY[2,NULL])
SELECT 1 + 2 * 3 - 4 / 2, 2 + 3 || 'a', NOT true = false, -2 ^ 2, 10 - 3 - 2
SELECT '2024-01-31'::date + interval '1 month', '2024-03-31'::date - interval '1 month', '2023-01-31'::timestamp + '1 mon'
SELECT '2024-02-29'::date + 1, '2024-03-01'::date - '2024-02-01'::date, '2024-01-01'::date + time '10:00'
SELECT '2023-02-29'::date
SELECT '2024-13-01'::date
SELECT 'x'::date
SELECT date '2024-01-15' - interval '1 day 2 hours', timestamp '2024-01-01 10:00' - timestamp '2023-12-30 08:30'
SELECT extract(epoch FROM timestamp '2024-01-01'), extract(dow FROM date '2024-01-07'), extract(isodow FROM date '2024-01-07'), extract(week FROM date '2023-01-01'), extract(isoyear FROM date '2023-01-01')
SELECT extract(doy FROM date '2024-12-31'), extract(quarter FROM date '2024-05-01'), extract(century FROM date '2000-12-31'), extract(millennium FROM date '2001-01-01'), extract(decade FROM date '1999-01-01')
SELECT extract(second FROM time '10:20:30.5'), extract(milliseconds FROM time '10:20:30.5'), extract(julian FROM date '2000-01-01')
SELECT extract(hour FROM date '2024-01-01')
SELECT date_trunc('week', timestamp '2024-01-03 10:11:12'), date_trunc('quarter', timestamp '2024-05-05'), date_trunc('decade', timestamp '2024-05-05'), date_trunc('century', timestamp '2000-01-01')
SELECT age(timestamp '2024-03-01', timestamp '2023-12-31'), age(timestamp '2023-12-31', timestamp '2024-03-01')
SELECT interval '1 year 2 months 3 days 04:05:06.789', interval '-1 day 2 hours', interval '1.5 months', interval '1.5 days', interval 'P1Y2M3DT4H5M6S'
SELECT interval '1 day' * 1.5, interval '1 month' / 2, interval '1 hour' * -1, -interval '1 day', interval '30 days' = interval '1 month'
SELECT justify_days(interval '35 days'), justify_hours(interval '27 hours'), justify_interval(interval '1 mon -1 hour')
SELECT time '23:00' + interval '2 hours', time '10:00' - time '09:30', time '24:00', '25:00'::time
SELECT time '23:00' + interval '2 hours', time '10:00' - time '09:30', time '24:00'
SELECT timestamptz '2024-07-01 12:00+02', timestamptz '2024-07-01 12:00 Europe/Warsaw', timestamp '2024-07-01 12:00' AT TIME ZONE 'Europe/Warsaw'
SELECT timestamptz '2024-01-01 12:00Z' AT TIME ZONE 'America/New_York', timestamptz '2024-01-01 12:00Z' AT TIME ZONE '+02', timestamptz '2024-01-01 12:00Z' AT TIME ZONE interval '2 hours'
SELECT to_char(timestamp '2024-01-05 15:06:07.089', 'YYYY-MM-DD HH24:MI:SS.MS HH12 AM Day DD Mon FMMonth D ID WW IW Q J')
SELECT to_char(1234567.891, '9,999,999.99'), to_char(-5, 'S999'), to_char(5, '000'), to_char(0.5, 'FM0.00'), to_char(1234, 'FM9G999D00')
SELECT to_timestamp(1704067200), to_timestamp(1704067200.5)
SELECT 'epoch'::timestamp, 'today'::date = current_date, 'tomorrow'::date - 'yesterday'::date, now() = current_timestamp
SELECT '20240105'::date, 'Jan 5, 2024'::date, '5 January 2024'::date, '2024/01/05'::date, '1/5/2024'::date
SELECT timestamp '2024-01-01' < date '2024-01-02', timestamptz '2024-01-01 00:00+00' = timestamp '2024-01-01', date '2024-01-01' = '2024-01-01 00:00'::timestamp
SELECT interval '1 day' < interval '25 hours', interval '1 day 24 hours' = interval '2 days', sum(x), avg(x) FROM (VALUES (interval '1 day'), (interval '2 hours')) v(x)
SELECT date_part('day', interval '40 days 5 hours'), extract(epoch FROM interval '1 month 1 day'), extract(hour FROM interval '100 hours')
SELECT interval '1 2:03:04', interval '1-2', interval '2:03', interval '100' second, interval '3' day
SELECT count(*) FROM generate_series(timestamp '2024-01-01', '2024-01-02', '6 hours')
SELECT generate_series(date '2024-01-30', date '2024-02-02', '1 day')
SELECT date '0044-03-15 BC' < date '0001-01-01'
SELECT timestamp '2024-01-31' + interval '1 month' * 2, timestamp '2024-01-31' + interval '1 month' + interval '1 month'
SET TIME ZONE 'Europe/Warsaw'
SELECT timestamptz '2024-03-31 01:30+01' + interval '1 hour', timestamptz '2024-03-30 02:30+01' + interval '1 day', timestamptz '2024-03-31 02:30'
SELECT timestamptz '2024-10-27 02:30', date_trunc('day', timestamptz '2024-10-27 12:00'), timestamptz '2024-10-27 12:00' - timestamptz '2024-10-26 12:00'
SELECT to_char(timestamptz '2024-07-01 12:00Z', 'HH24:MI TZ OF TZH:TZM'), extract(timezone FROM timestamptz '2024-07-01 12:00Z')
SELECT date_trunc('hour', timestamptz '2024-10-27 02:30+02'), date_trunc('day', timestamptz '2024-07-01 12:00Z', 'UTC')
SELECT count(*) FROM generate_series(timestamptz '2024-03-30', timestamptz '2024-04-01', '1 day')
SELECT '{"a":{"b":[1,2,{"c":3}]}}'::jsonb #> '{a,b,2,c}', '{"a":[1,2]}'::jsonb -> 'a' -> -1, '{"a":"x"}'::jsonb ->> 'a', '[1,2]'::jsonb ->> 5
SELECT '{"b":1,"a":2,"b":3}'::jsonb, '{"b":1,"a":2,"b":3}'::json, '[1, 2.50, true, null, "x\u0041"]'::jsonb
SELECT '{"a":1}'::jsonb @> '{}', '[1,2,3]'::jsonb @> '[3,1]', '[1,[2]]'::jsonb @> '[2]', '[1,2]'::jsonb @> '1', '{"a":1}'::jsonb <@ '{"a":1,"b":2}'
SELECT '{"a":1,"b":2}'::jsonb ? 'a', '["a","b"]'::jsonb ? 'b', '{"a":1}'::jsonb ?| ARRAY['z','a'], '{"a":1}'::jsonb ?& ARRAY['z','a']
SELECT '{"a":1,"b":2}'::jsonb - 'a', '["a","b","a"]'::jsonb - 'a', '[1,2,3]'::jsonb - 1, '[1,2,3]'::jsonb - (-1), '{"a":{"b":1,"c":2}}'::jsonb #- '{a,b}'
SELECT '{"a":1}'::jsonb || '{"b":2}', '[1]'::jsonb || '2', '1'::jsonb || '2'::jsonb, '{"a":1}'::jsonb || '[1]'
SELECT jsonb_set('{"a":[1,2]}', '{a,5}', '9'), jsonb_set('{"a":1}', '{b}', '2', false), jsonb_set('{"a":1}', '{b,c}', '2'), jsonb_insert('[1,2]', '{0}', '0'), jsonb_insert('[1,2]', '{0}', '0', true)
SELECT jsonb_build_object('a', 1, 'b', ARRAY[1,2], 'c', NULL), jsonb_build_array(1, 'x', true, now() IS NULL), to_jsonb('x'::text), to_jsonb(1.50)
SELECT jsonb_build_object('a')
SELECT jsonb_build_object(NULL, 1)
SELECT jsonb_typeof('null'), jsonb_typeof('1.5'), jsonb_array_length('[1,2]'), jsonb_strip_nulls('{"a":null,"b":[null,{"c":null}]}')
SELECT jsonb_array_length('{}')
SELECT key, value FROM jsonb_each('{"b":1,"a":"x"}')
SELECT key, value FROM jsonb_each_text('{"b":null,"a":"x"}')
SELECT value, ordinality FROM jsonb_array_elements_text('["a",null]') WITH ORDINALITY
SELECT jsonb_pretty('{"a":[1,{}]}')
SELECT '1'::jsonb < '2'::jsonb, '"a"'::jsonb < '1'::jsonb, '[]'::jsonb < 'null'::jsonb, '{"a":1}'::jsonb > '[1,2,3]'::jsonb
SELECT ('5'::jsonb)::int, ('5.6'::jsonb)::int, ('true'::jsonb)::boolean, ('"x"'::jsonb)::text
SELECT ('"5"'::jsonb)::int
SELECT '{"a":}'::jsonb
SELECT '"\ud83d\ude00"'::jsonb, '"\ud83d"'::jsonb
SELECT '"\u0000"'::jsonb
SELECT '{"a":[1,2,3,4]}'::jsonb @? '$.a[*] ? (@ > 3)', '{"a":[1,2,3,4]}'::jsonb @@ '$.a[*] > 5', jsonb_path_query_array('[1,"2",3]', '$[*] ? (@.type() == "number")')
SELECT jsonb_path_query('{"a":[1,2,3]}', '$.a[last]'), jsonb_path_query_first('{"a":[1,2,3]}', 'strict $.a[0 to 1]')
SELECT jsonb_path_query('{"a":1}', 'strict $.b')
SELECT jsonb_path_query('{"a":1}', 'strict $.b', silent => true)
SELECT jsonb_path_query_array('{"a":{"b":{"b":1}}}', '$.**.b'), jsonb_path_exists('{"a":1}', '$.a ? (@ == $x)', '{"x":1}')
SELECT json_agg(x), jsonb_agg(x ORDER BY x DESC), string_agg(x::text, '-' ORDER BY x), array_agg(x), jsonb_object_agg(x, x*2) FROM (VALUES (1),(2)) v(x)
SELECT json_agg(x), count(x), sum(x), array_agg(x), string_agg(x::text, '') FROM (VALUES (1)) v(x) WHERE false
SELECT array_append(ARRAY[1], 2), array_prepend(0, ARRAY[1]), array_cat(ARRAY[1], ARRAY[2,3]), ARRAY[1] || 2, 0 || ARRAY[1], ARRAY[1] || NULL::int
SELECT array_length(ARRAY[[1,2],[3,4]], 2), cardinality(ARRAY[[1,2],[3,4]]), array_ndims(ARRAY[1]), array_length('{}'::int[], 1), array_dims(ARRAY[1,2]), array_upper(ARRAY[1,2],1)
SELECT array_position(ARRAY['a','b','c'], 'b'), array_positions(ARRAY[1,2,1], 1), array_remove(ARRAY[1,2,1], 1), array_replace(ARRAY[1,2], 2, 9), array_fill(7, ARRAY[2])
SELECT ARRAY[1,2] @> ARRAY[2], ARRAY[1,2] && ARRAY[3], ARRAY[1,2] <@ ARRAY[1,2,3], ARRAY[1,NULL] @> ARRAY[NULL]::int[]
SELECT ARRAY[1,2] < ARRAY[1,3], ARRAY[1] < ARRAY[1,1], ARRAY[1,NULL] = ARRAY[1,NULL], '{1,2}'::int[] = ARRAY[1,2]
SELECT '{a,"b c",NULL,"NULL",""}'::text[], '{{1,2},{3,4}}'::int[], '[0:1]={1,2}'::int[]
SELECT '{1,2'::int[]
SELECT '{{1},{2,3}}'::int[]
SELECT ARRAY[[1,2],[3]]
SELECT unnest(ARRAY[1,2]), unnest(ARRAY['a','b','c'])
SELECT * FROM unnest(ARRAY[1,2], ARRAY['a','b','c']) AS t(x,y)
SELECT array_agg(x ORDER BY x DESC) FILTER (WHERE x > 1), array_agg(DISTINCT x) FROM (VALUES (1),(3),(2),(3)) v(x)
SELECT ARRAY(SELECT x FROM generate_series(1,3) x), ARRAY(SELECT 1 WHERE false)
SELECT array_sort(ARRAY[3,1,2]), array_reverse(ARRAY[1,2,3]), trim_array(ARRAY[1,2,3], 2), array_shuffle(ARRAY[1])
SELECT generate_subscripts(ARRAY[5,6], 1)
SELECT ARRAY[1, 2.5, 3], ARRAY['a', NULL], ARRAY[]::int[], ARRAY[1::bigint, 2]
SELECT ARRAY[]
SELECT ARRAY[1, 'a']
SELECT '[1,2,3]'::vector <-> '[1,2,4]', '[1,0]'::vector <=> '[0,1]', '[1,2]'::vector <#> '[3,4]', '[1,2]'::vector + '[1,1]'
SELECT '[1,2]'::vector <-> '[1,2,3]'
SELECT to_tsvector('english', 'The quick brown foxes jumped'), to_tsquery('english', 'fox & jump'), to_tsvector('english', 'The quick foxes') @@ plainto_tsquery('english', 'fox')
SELECT ts_headline('english', 'The quick brown fox', to_tsquery('fox')), websearch_to_tsquery('english', '"quick fox" -lazy or dog')
CREATE TABLE e (id int PRIMARY KEY, dept text, sal int, boss int)
INSERT INTO e VALUES (1,'a',100,NULL),(2,'a',200,1),(3,'b',300,1),(4,'b',300,2),(5,'c',NULL,3)
SELECT id, row_number() OVER (ORDER BY sal DESC, id), rank() OVER (ORDER BY sal), dense_rank() OVER (ORDER BY sal) FROM e ORDER BY id
SELECT id, sum(sal) OVER (PARTITION BY dept ORDER BY id), sum(sal) OVER (), lag(sal, 1, 0) OVER (ORDER BY id), lead(id) OVER (PARTITION BY dept ORDER BY id) FROM e ORDER BY id
SELECT id, first_value(id) OVER w, last_value(id) OVER w, nth_value(id, 2) OVER w, ntile(2) OVER w, cume_dist() OVER w, percent_rank() OVER w FROM e WINDOW w AS (ORDER BY id) ORDER BY id
SELECT id, count(*) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING), max(sal) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) FROM e ORDER BY id
SELECT dept, count(*), count(sal), sum(sal), avg(sal), min(sal), max(sal) FROM e GROUP BY dept ORDER BY dept
SELECT dept, sum(sal) FROM e GROUP BY 1 HAVING sum(sal) > 300
SELECT sal FROM e ORDER BY sal NULLS FIRST LIMIT 2
SELECT sal FROM e ORDER BY sal DESC LIMIT 2
SELECT DISTINCT sal FROM e ORDER BY sal DESC OFFSET 1
SELECT DISTINCT dept FROM e ORDER BY sal
SELECT dept, sal FROM e GROUP BY dept
SELECT id, dept, sal FROM e GROUP BY id ORDER BY id LIMIT 1
SELECT sum(sal) FROM e WHERE sum(sal) > 1
SELECT count(DISTINCT dept), count(DISTINCT sal), sum(DISTINCT sal) FROM e
WITH RECURSIVE t(id, lvl, path) AS (SELECT id, 0, id::text FROM e WHERE boss IS NULL UNION ALL SELECT e.id, lvl + 1, path || '>' || e.id FROM e JOIN t ON e.boss = t.id) SELECT * FROM t ORDER BY id
WITH RECURSIVE f(a, b) AS (VALUES (0, 1) UNION ALL SELECT b, a + b FROM f WHERE b < 50) SELECT array_agg(a) FROM f
WITH RECURSIVE t(n) AS (SELECT 1 UNION SELECT (n + 1) % 3 FROM t) SELECT * FROM t ORDER BY n
SELECT * FROM (VALUES (1,2),(1,NULL)) a(x,y) EXCEPT SELECT 1, NULL
SELECT 1 UNION SELECT 1.5 UNION ALL SELECT 1 ORDER BY 1
SELECT 1 INTERSECT SELECT 1 UNION SELECT 2 ORDER BY 1
(SELECT 3 ORDER BY 1 LIMIT 1) UNION ALL (SELECT 2) ORDER BY 1 LIMIT 1
SELECT 1, 2 UNION SELECT 1
SELECT 'a' UNION SELECT 1
SELECT a.id, b.id FROM e a LEFT JOIN e b ON a.boss = b.id AND b.sal > 100 ORDER BY a.id
SELECT count(*) FROM e a FULL JOIN e b ON a.id = b.boss
SELECT count(*) FROM e a FULL JOIN e b ON a.id = b.boss AND a.id < 3
SELECT a.x, b.x FROM (VALUES (1),(2)) a(x) FULL JOIN (VALUES (2),(3)) b(x) ON a.x = b.x ORDER BY 1, 2
SELECT x, a.y, b.y FROM (VALUES (1,'a'),(2,'b')) a(x,y) FULL JOIN (VALUES (2,'c'),(3,'d')) b(x,y) USING (x) ORDER BY x
SELECT * FROM (VALUES (1),(2)) a(x) CROSS JOIN LATERAL (SELECT a.x * 10 AS y) l ORDER BY 1
SELECT * FROM (VALUES (1),(2)) a(x) LEFT JOIN LATERAL (SELECT 5 AS y WHERE a.x = 2) l ON true ORDER BY 1
SELECT * FROM (VALUES (1),(2)) a(x), generate_series(1, a.x) g ORDER BY 1, 2
SELECT id FROM e WHERE sal = (SELECT max(sal) FROM e) ORDER BY id
SELECT id FROM e a WHERE EXISTS (SELECT 1 FROM e b WHERE b.boss = a.id) ORDER BY 1
SELECT id FROM e WHERE id NOT IN (SELECT boss FROM e)
SELECT id FROM e WHERE id NOT IN (SELECT boss FROM e WHERE boss IS NOT NULL) ORDER BY 1
SELECT (SELECT id FROM e)
SELECT id FROM e WHERE sal > ALL (SELECT sal FROM e WHERE dept = 'a') ORDER BY 1
SELECT id, (SELECT count(*) FROM e b WHERE b.boss = a.id) FROM e a ORDER BY 2 DESC, 1 LIMIT 2
SELECT id FROM e WHERE (dept, sal) = ('b', 300) ORDER BY 1
SELECT id FROM e WHERE (dept, sal) > ('a', 200) ORDER BY 1
UPDATE e SET sal = sal + x.b FROM (VALUES (1, 10), (2, 20)) x(i, b) WHERE e.id = x.i RETURNING e.id, sal, b
DELETE FROM e USING e b WHERE e.boss = b.id AND b.dept = 'b' RETURNING e.id, b.id
INSERT INTO e (id) VALUES (1) ON CONFLICT DO NOTHING RETURNING id
INSERT INTO e (id, sal) VALUES (1, 5), (7, 7) ON CONFLICT (id) DO UPDATE SET sal = e.sal + excluded.sal WHERE e.sal < 1000 RETURNING id, sal
INSERT INTO e (id, sal) VALUES (8, 1), (8, 2) ON CONFLICT (id) DO UPDATE SET sal = 0
WITH d AS (DELETE FROM e WHERE id = 7 RETURNING *), i AS (INSERT INTO e SELECT 70, dept, sal, boss FROM d RETURNING id) SELECT (SELECT count(*) FROM e), (SELECT id FROM i), (SELECT id FROM d)
MERGE INTO e USING (VALUES (99)) v(i) ON e.id = v.i WHEN NOT MATCHED BY SOURCE AND e.id > 50 THEN DELETE WHEN MATCHED THEN DO NOTHING RETURNING e.id
SELECT id FROM e ORDER BY id FETCH FIRST 2 ROWS ONLY
SELECT id FROM e ORDER BY id LIMIT 0
SELECT id FROM e LIMIT -1
SELECT id FROM e OFFSET -1
SELECT sum(x) FILTER (WHERE x > 1), count(*) FILTER (WHERE x = 1), bool_and(x > 0), bool_or(x > 2), every(x > 1) FROM (VALUES (1),(2),(3)) v(x)
SELECT stddev(x), variance(x), stddev_pop(x), var_pop(x) FROM (VALUES (1),(2),(3),(4)) v(x)
SELECT stddev(x), var_pop(x) FROM (VALUES (1)) v(x)
SELECT avg(x), sum(x) FROM (VALUES (1::bigint),(2)) v(x)
SELECT avg(x), sum(x) FROM (VALUES (1.5::float8),(2)) v(x)
SELECT sum(x) FROM (VALUES (9223372036854775807),(1)) v(x)
SELECT sum(x::int) FROM (VALUES (2147483647),(1)) v(x)
SELECT max(x), min(x) FROM (VALUES ('b'),('a')) v(x)
SELECT x, count(*) FROM (VALUES (1.0),(1.00),(2)) v(x) GROUP BY x ORDER BY x
SELECT count(*) FROM (SELECT DISTINCT x FROM (VALUES (0.0::float8),(-0.0::float8),('NaN'),('NaN')) v(x))
SELECT -x FROM (VALUES (1),(2)) v(x) ORDER BY x DESC
SELECT x AS y FROM (VALUES (1),(2)) v(x) ORDER BY y + 1
SELECT x, y FROM (VALUES (1,2),(1,1)) v(x,y) ORDER BY 1, 2
SELECT 1 ORDER BY 2
SELECT * FROM e, e
SELECT id FROM e a JOIN e b ON a.id = b.id
SELECT e.* FROM e a
SELECT nope FROM e
SELECT * FROM nope
SELECT id, FROM e
SELECT CAST(NULL AS int) + 1, sum(NULL::int)
SELECT generate_series(1,3), 'x'
SELECT * FROM generate_series(5, 1, -2)
SELECT * FROM generate_series(1, 3, 0)
SELECT * FROM generate_series(1.5, 3, 0.5)
SELECT * FROM generate_series(9223372036854775806, 9223372036854775807)
CREATE FUNCTION o1() RETURNS int LANGUAGE plpgsql AS $$ DECLARE i int := 0; BEGIN <<outer>> LOOP <<inner>> LOOP i := i + 1; CONTINUE outer WHEN i < 5; EXIT outer; END LOOP inner; END LOOP outer; RETURN i; END $$
SELECT o1()
CREATE TABLE big (id int PRIMARY KEY, g int, t text, j jsonb, a int[], ts timestamptz, n numeric(10,2))
INSERT INTO big SELECT i, i % 10, 'row ' || i, jsonb_build_object('k', i % 7, 'arr', jsonb_build_array(i, i + 1)), ARRAY[i % 5, i % 3], timestamptz '2024-01-01' + i * interval '1 hour', i * 1.25 FROM generate_series(1, 5000) i
CREATE INDEX b1 ON big (g, id DESC)
CREATE INDEX b2 ON big USING gin (j)
CREATE INDEX b3 ON big USING gin (a)
CREATE INDEX b4 ON big (lower(t))
CREATE INDEX b5 ON big (ts) INCLUDE (n)
CREATE INDEX b6 ON big (n) WHERE g = 3
SELECT count(*) FROM big WHERE j @> '{"k": 3}'
SELECT count(*) FROM big WHERE j @> '{"arr": [100]}'
SELECT count(*) FROM big WHERE a @> ARRAY[4, 2]
SELECT count(*) FROM big WHERE a && ARRAY[4]
SELECT id FROM big WHERE lower(t) = 'row 77'
SELECT id FROM big WHERE g = 3 ORDER BY id DESC LIMIT 3
SELECT id FROM big WHERE g IN (3, 4) ORDER BY g DESC, id LIMIT 2
SELECT count(*), sum(n) FROM big WHERE ts >= '2024-01-02' AND ts < '2024-01-03'
SELECT max(n) FROM big WHERE g = 3 AND n < 100
SELECT max(id), min(id) FROM big WHERE g = 7
SELECT g, count(*), max(ts) FROM big WHERE id <= 25 GROUP BY g HAVING count(*) > 2 ORDER BY g
UPDATE big SET a = array_append(a, id), j = j || jsonb_build_object('new', g) WHERE id BETWEEN 10 AND 20
SELECT id FROM big WHERE a @> ARRAY[15]
SELECT count(*) FROM big WHERE j ? 'new'
UPDATE big SET id = id + 10000 WHERE id > 4990
SELECT count(*) FROM big WHERE id > 10000 AND g = 3
DELETE FROM big WHERE j @> '{"k": 0}'
SELECT count(*) FROM big
SELECT a.id, b.id FROM big a JOIN big b ON b.id = a.id + 1 WHERE a.g = 1 AND b.g = 2 ORDER BY a.id LIMIT 2
SELECT count(*) FROM big a JOIN big b USING (g) WHERE a.id < 10 AND b.id < 50
SELECT count(*) FROM big WHERE id = ANY (ARRAY[1, 2, 3, 3, NULL])
SELECT count(*) FROM big WHERE id IN (SELECT id + 1 FROM big WHERE id < 10)
SELECT count(*) FROM big WHERE (g, id) < (1, 100)
SELECT count(*) FROM big WHERE (g, id) IN ((1, 1), (2, 2), (3, 4))
SELECT count(*) FROM big WHERE t LIKE 'row 10%'
SELECT count(*) FROM big WHERE ts::date = '2024-01-05'
SELECT date_trunc('month', ts) AS m, count(*) FROM big GROUP BY m ORDER BY m LIMIT 2
TRUNCATE big
SELECT count(*) FROM big WHERE g = 3
CREATE TABLE acc (id int PRIMARY KEY, bal numeric NOT NULL CHECK (bal >= 0))
INSERT INTO acc VALUES (1, 100), (2, 50)
SELECT * FROM acc ORDER BY id
CREATE FUNCTION transfer(a int, b int, amt numeric) RETURNS void LANGUAGE plpgsql AS $$ BEGIN UPDATE acc SET bal = bal - amt WHERE id = a; UPDATE acc SET bal = bal + amt WHERE id = b; IF NOT FOUND THEN RAISE EXCEPTION 'no account %', b; END IF; EXCEPTION WHEN check_violation THEN RAISE NOTICE 'too little'; END $$
SELECT transfer(2, 1, 30)
SELECT transfer(1, 2, 1000)
SELECT transfer(1, 9, 1)
SELECT string_agg(id || ':' || bal, ',' ORDER BY id) FROM acc
CREATE TABLE q1 (k int, v text)
INSERT INTO q1 VALUES (1, 'a'), (1, 'b'), (2, 'c'), (NULL, 'd'), (NULL, 'e')
SELECT k, string_agg(v, '' ORDER BY v DESC) FROM q1 GROUP BY k ORDER BY k
SELECT DISTINCT ON (k) k, v FROM q1 ORDER BY k, v DESC
SELECT k, v, row_number() OVER (PARTITION BY k ORDER BY v DESC) rn FROM q1 ORDER BY k NULLS FIRST, rn
SELECT * FROM (SELECT k, v, row_number() OVER (PARTITION BY k ORDER BY v) rn FROM q1) x WHERE rn = 1 AND k IS NOT NULL ORDER BY k
SELECT a.v FROM q1 a WHERE NOT EXISTS (SELECT 1 FROM q1 b WHERE b.k = a.k AND b.v > a.v) ORDER BY 1
SELECT a.v, x.c FROM q1 a, LATERAL (SELECT count(*) c FROM q1 b WHERE b.k = a.k) x ORDER BY 1
SELECT count(*) FROM q1 a LEFT JOIN q1 b ON a.k = b.k AND b.v = 'a' WHERE b.v IS NULL
SELECT sum(k) OVER (ORDER BY v ROWS 1 PRECEDING) FROM q1 ORDER BY v
SELECT coalesce(k, 0) + 1 AS z FROM q1 GROUP BY z ORDER BY z
SELECT upper(v) FROM q1 GROUP BY upper(v) ORDER BY upper(v) DESC LIMIT 1
SELECT k FROM q1 GROUP BY k HAVING max(v) = 'e'
SELECT max(count(*)) OVER () FROM q1 GROUP BY k
SELECT (SELECT max(v) FROM q1 b WHERE b.k = a.k) FROM q1 a GROUP BY k ORDER BY k
SELECT CASE WHEN k > 1 THEN 1 / (k - 2) ELSE 0 END FROM q1 WHERE k = 1 LIMIT 1
