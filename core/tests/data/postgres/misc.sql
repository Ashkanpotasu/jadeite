-- Drobne funkcje (0.10.0, 22g): wariancja i odchylenie standardowe, md5, date + time, jsonb_set_lax.
-- 1. wariancja i odchylenie standardowe: typy, skale wyników, za mało wartości, NULL-e
variance(x) FROM (VALUES (1), (2), (4)) t(x)
var_samp(x) FROM (VALUES (1), (2), (4)) t(x)
var_pop(x) FROM (VALUES (1), (2), (4)) t(x)
stddev(x) FROM (VALUES (1), (2), (4)) t(x)
stddev_samp(x) FROM (VALUES (1), (2), (4)) t(x)
stddev_pop(x) FROM (VALUES (1), (2), (4)) t(x)
stddev(x) FROM (VALUES (1::smallint), (20::smallint), (NULL)) t(x)
stddev(x) FROM (VALUES (1::bigint), (9223372036854775807), (-9223372036854775808)) t(x)
var_pop(x) FROM (VALUES (9223372036854775807), (-9223372036854775808), (9223372036854775807), (-9223372036854775808)) t(x)
variance(x) FROM (VALUES (1.5), (2.25), (3.125)) t(x)
stddev(x) FROM (VALUES (1.5), (2.25), (3.125)) t(x)
stddev_pop(x) FROM (VALUES (0.0001), (0.00025), (100000.5)) t(x)
stddev(x) FROM (VALUES (1e30::numeric), (3e30), (7e30)) t(x)
variance(x) FROM (VALUES (1e-20::numeric), (3e-20), (7e-20)) t(x)
variance(x) FROM (VALUES (5), (5), (5)) t(x)
stddev(x) FROM (VALUES (5.50), (5.50)) t(x)
stddev(x) FROM (VALUES (5)) t(x)
stddev_pop(x) FROM (VALUES (5)) t(x)
var_pop(x) FROM (VALUES (5.25)) t(x)
stddev_pop(x) FROM (VALUES (NULL::int)) t(x)
variance(x) FROM (VALUES (1.5::float8), (2.25), (3.1)) t(x)
stddev(x) FROM (VALUES (1.5::float8), (2.25), (3.1)) t(x)
stddev_pop(x) FROM (VALUES (0.1::float8), (0.2), (0.3), (0.7)) t(x)
stddev(x) FROM (VALUES (0.1::real), (0.2::real), (0.3::real)) t(x)
var_pop(x) FROM (VALUES (5::float8)) t(x)
var_samp(x) FROM (VALUES (5::float8)) t(x)
var_pop(x) FROM (VALUES ('NaN'::float8)) t(x)
var_pop(x) FROM (VALUES (1::float8), ('Infinity')) t(x)
var_pop(x) FROM (VALUES (1e308::float8), (-1e308)) t(x)
stddev(DISTINCT x) FROM (VALUES (1), (1), (4)) t(x)
stddev(x) FILTER (WHERE x < 10) FROM (VALUES (1), (100), (4)) t(x)
stddev(x) FROM (VALUES ('a'), ('b')) t(x)
variance(x) FROM (VALUES (interval '1 day')) t(x)
array_agg(v) FROM (SELECT stddev(x) OVER (ORDER BY x ROWS 2 PRECEDING) v FROM generate_series(1, 6) x) s
array_agg(v) FROM (SELECT var_pop(x) OVER (ORDER BY x ROWS 1 PRECEDING) v FROM (VALUES (1.5), (2.5), (9.25)) t(x)) s
array_agg(v) FROM (SELECT stddev(x) OVER (ORDER BY x ROWS 1 PRECEDING) v FROM (VALUES (1.5::float8), (2.5), (9.25)) t(x)) s
-- 2. md5
md5('')
md5('abc')
md5('zażółć gęślą jaźń')
md5('\x00ff'::bytea)
md5(repeat('x', 1000))
md5(NULL)
md5('a '::char(5))
md5(1)
-- 3. date + time
date '2026-12-22' + time '10:30:15.5'
time '10:30' + date '2026-12-22'
date '2026-12-22' + time '24:00'
date '2026-12-22' + NULL::time
date '2026-12-22' - time '10:30'
time '10:30' + time '1:00'
time '10:30' - date '2026-12-22'
date '1960-02-29' + time '23:59:59.999999'
-- 4. jsonb_set_lax
jsonb_set_lax('{"a": 1}', '{a}', '2')
jsonb_set_lax('{"a": 1}', '{b}', '2')
jsonb_set_lax('{"a": 1}', '{b}', '2', false)
jsonb_set_lax('{"a": 1}', '{a}', NULL)
jsonb_set_lax('{"a": 1}', '{b}', NULL, false)
jsonb_set_lax('{"a": 1}', '{a}', NULL, true, 'delete_key')
jsonb_set_lax('{"a": 1, "b": {"c": 1}}', '{b,c}', NULL, true, 'delete_key')
jsonb_set_lax('{"a": 1}', '{a}', NULL, true, 'return_target')
jsonb_set_lax('{"a": 1}', '{a}', NULL, true, 'use_json_null')
jsonb_set_lax('{"a": 1}', '{a}', NULL, true, 'raise_exception')
jsonb_set_lax('{"a": 1}', '{a}', NULL, true, 'nothing')
jsonb_set_lax('{"a": 1}', '{a}', '5', true, 'nothing')
jsonb_set_lax('{"a": 1}', '{a}', '5', true, NULL)
jsonb_set_lax('{"a": 1}', '{a}', '5', NULL)
jsonb_set_lax(NULL, '{a}', '5')
jsonb_set_lax('{"a": 1}', NULL, '5')
jsonb_set_lax('5', '{a}', '5')
jsonb_set_lax('[1, 2, 3]', '{1}', NULL, null_value_treatment => 'delete_key')
