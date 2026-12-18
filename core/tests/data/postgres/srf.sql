-- Funkcje zwracające wiersze w liście SELECT (0.8.0, krok 20e). Wynik z wieloma wierszami ma je w osobnych liniach (`\n`).
-- Wyniki z PostgreSQL liczy zadanie CI `postgres` (opis w README.md).

-- 1. Podstawy
generate_series(1, 3)
generate_series(1, 0)
generate_series(3, 1, -1)
generate_series(1, NULL)
unnest(ARRAY['a', NULL, 'c'])
unnest(ARRAY[[1, 2], [3, 4]])
unnest(ARRAY[1, 2], ARRAY[3, 4])
generate_series(1, 2), 'x'
generate_series(1, 3), generate_series(1, 2)
generate_series(1, 2), unnest(ARRAY['a', 'b', 'c']), 7
generate_series(1, 0), generate_series(1, 2)
generate_series(1, 0), 5
generate_series(1, 3) * 10 + 1
generate_series(1, 2) + generate_series(1, 3)
generate_series(1, 4) % 2 = 0
nullif(generate_series(1, 3), 2)
greatest(generate_series(1, 3), 2)
'n' || generate_series(1, 2)
generate_series(1, 3)::text || '.'
jsonb_array_elements('[1, "a", null]')
jsonb_array_elements_text('[1, "a", null]')
json_array_elements('[1, {"a": 2}]')
jsonb_object_keys('{"b": 1, "a": 2}')
jsonb_array_elements('{}')
regexp_matches('a1b2', '[a-z](\d)', 'g')
regexp_split_to_table('a,b,c', ',')
regexp_matches('abc', 'x')
jsonb_path_query('[1, 2, 3]', '$[*] ? (@ > 1)')
generate_subscripts(ARRAY['x', 'y'], 1)
generate_series('2026-01-01'::timestamp, '2026-01-02', '12 hours')
generate_series(1, 3, 0)

-- 2. Zagnieżdżenie
generate_series(1, generate_series(1, 3))
generate_series(1, 3), generate_series(1, generate_series(1, 2))
generate_series(1, generate_series(1, 2)), generate_series(5, 6)
unnest(ARRAY[generate_series(1, 2), 9])
generate_series(generate_series(1, 2), generate_series(2, 3))

-- 3. FROM, WHERE, ORDER BY, LIMIT, DISTINCT
x, generate_series(1, x) FROM (VALUES (1), (2), (3)) v(x)
x, generate_series(2, x) FROM (VALUES (1), (2), (3)) v(x)
x, unnest(a) FROM (VALUES (1, ARRAY['p', 'q']), (2, '{}'), (3, NULL), (4, ARRAY['r'])) v(x, a)
x, unnest(a) FROM (VALUES (1, ARRAY['p', 'q']), (2, '{}'), (3, NULL), (4, ARRAY['r'])) v(x, a) WHERE x > 1
x, unnest(a) AS e FROM (VALUES (1, ARRAY[5, 3]), (2, ARRAY[4])) v(x, a) ORDER BY e
x, unnest(a) AS e FROM (VALUES (1, ARRAY[5, 3]), (2, ARRAY[4])) v(x, a) ORDER BY x DESC
x, unnest(a) FROM (VALUES (1, ARRAY[5, 3]), (2, ARRAY[4])) v(x, a) ORDER BY unnest(a) DESC
x, unnest(a) FROM (VALUES (1, ARRAY[5, 3]), (2, ARRAY[4])) v(x, a) ORDER BY 2 LIMIT 2
x, generate_series(2, x) FROM (VALUES (1), (2), (3)) v(x) ORDER BY x LIMIT 2
x, generate_series(2, x) FROM (VALUES (1), (2), (3)) v(x) ORDER BY x LIMIT 1 OFFSET 1
x FROM (VALUES (2), (1)) v(x) ORDER BY generate_series(1, x), x
x FROM (VALUES (2), (1)) v(x) ORDER BY generate_series(1, x) DESC, x
generate_series(1, 1000000000) LIMIT 2
DISTINCT unnest(ARRAY[3, 1, 3, 2]) ORDER BY 1
DISTINCT unnest(ARRAY[3, 1, 3, 2]) ORDER BY 1 LIMIT 2
DISTINCT x % 2, generate_series(1, 2) FROM generate_series(1, 4) x ORDER BY 1, 2
(SELECT unnest(ARRAY[1, 2]))
(SELECT unnest(ARRAY[1]))
ARRAY(SELECT unnest(ARRAY[3, 1, 2]) ORDER BY 1)
2 IN (SELECT unnest(ARRAY[1, 2]))
EXISTS (SELECT unnest('{}'::int[]))
* FROM (SELECT x, unnest(ARRAY[x, 9]) AS u FROM generate_series(1, 3) x) s WHERE u = 9 AND x < 3
* FROM (SELECT x, unnest(ARRAY[x, 9]) AS u FROM generate_series(1, 3) x) s WHERE x = 2
generate_series(1, 2) UNION ALL SELECT unnest(ARRAY[7, 8])

-- 4. Grupowanie i okna
unnest(ARRAY['a', 'b', 'a']) AS t, count(*) GROUP BY t ORDER BY t
unnest(a) AS t, count(*) FROM (VALUES (1, ARRAY['p', 'q']), (2, ARRAY['p'])) v(x, a) GROUP BY t ORDER BY 2 DESC, 1
upper(unnest(a)), count(*), min(x) FROM (VALUES (1, ARRAY['p', 'q']), (2, ARRAY['p'])) v(x, a) GROUP BY 1 ORDER BY 1
unnest(a), count(*) FROM (VALUES (1, ARRAY['p', 'q']), (2, ARRAY['p'])) v(x, a) GROUP BY a ORDER BY a, 1
unnest(a), x FROM (VALUES (1, ARRAY['p', 'q']), (2, ARRAY['p'])) v(x, a) GROUP BY x
unnest(a) FROM (VALUES (1, ARRAY['p', 'q']), (2, ARRAY['p'])) v(x, a) GROUP BY upper(unnest(a))
count(*), generate_series(1, count(*)) FROM generate_series(1, 3) g
sum(x), generate_series(1, 2) FROM generate_series(1, 3) x
count(*) GROUP BY generate_series(1, 2)
generate_series(1, 2), count(*) GROUP BY generate_series(1, 2) ORDER BY 1
generate_series(1, count(*)) FROM generate_series(1, 3) g GROUP BY 1
unnest(ARRAY['a', 'b']) AS t, count(*) GROUP BY t HAVING count(*) > 1
generate_series(1, 3), row_number() OVER ()
x, generate_series(1, x), sum(x) OVER (ORDER BY x) FROM (VALUES (1), (2)) v(x)
generate_series(1, row_number() OVER (ORDER BY x)), x FROM (VALUES (1), (2)) v(x)
unnest(ARRAY[2, 1]) AS u, row_number() OVER (ORDER BY unnest(ARRAY[2, 1])) ORDER BY 1
x, row_number() OVER (PARTITION BY unnest(ARRAY[1, 2]) ORDER BY x) FROM (VALUES (1), (2)) v(x) ORDER BY 1, 2

-- 5. Miejsca niedozwolone
1 WHERE generate_series(1, 2) = 1
1 WHERE unnest(ARRAY[true])
count(*) HAVING generate_series(1, 2) > 0
1 LIMIT generate_series(1, 2)
1 OFFSET generate_series(1, 2)
sum(generate_series(1, 3))
count(*) FILTER (WHERE generate_series(1, 3) > 1)
sum(generate_series(1, 3)) OVER ()
sum(1) OVER (ROWS generate_series(1, 3) PRECEDING)
CASE WHEN true THEN generate_series(1, 3) END
CASE generate_series(1, 3) WHEN 1 THEN 2 END
coalesce(generate_series(1, 3), 1)
1 FROM (VALUES (1)) v(x) JOIN (VALUES (1)) w(y) ON generate_series(1, 2) = 1
* FROM (VALUES (generate_series(1, 2))) v(x)
generate_series(1, 2) OVER ()
generate_series(DISTINCT 1, 2)
* FROM unnest(ARRAY[generate_series(1, 2)])
* FROM abs(generate_series(1, 2))
x, generate_series(1, 2) FROM (VALUES (1)) v(x) FOR UPDATE
nope(generate_series(1, 2))
unnest(5)
unnest('{1,2}')
