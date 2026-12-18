-- COLLATE (0.8.0, krok 20c): sortowania ICU i porównania bez wielkości liter.
-- Wyniki z PostgreSQL liczy zadanie CI `postgres` (opis w README.md); sortowania jd_* tworzy ono wcześniej.

-- 1. Porównania
'a' = 'A' COLLATE jd_ci
'a' = 'Á' COLLATE jd_ci
'a' = 'Á' COLLATE jd_ai
'a' COLLATE jd_ci <> 'A'
'a' COLLATE "C" < 'B'
'a' COLLATE "en-x-icu" < 'B'
'a' COLLATE "en-x-icu" < 'A'
'a' COLLATE "unicode" = 'A'
'a' COLLATE "default" < 'B'
'a' COLLATE "POSIX" < 'B'
'a' COLLATE pg_catalog."C" < 'B'
'f9' < 'f10' COLLATE jd_num
'f9' < 'f10' COLLATE "und-x-icu"
'ż' < 'z' COLLATE "pl-x-icu"
'ć' < 'd' COLLATE "pl-x-icu"
'ł' < 'm' COLLATE "pl-x-icu"
'ä' < 'z' COLLATE "sv-x-icu"
'ä' < 'z' COLLATE "de-x-icu"
'a b' < 'ab' COLLATE "en-x-icu"
'' = ' ' COLLATE jd_ci
'straße' = 'STRASSE' COLLATE jd_ai
'straße' = 'STRASSE' COLLATE jd_ci
'a'::char(3) = 'A' COLLATE jd_ci
'ab'::varchar(5) COLLATE jd_ci = 'AB'
NULL::text COLLATE jd_ci = 'a'
'a' COLLATE jd_ci IS DISTINCT FROM 'A'
'a' COLLATE jd_ci IS NOT DISTINCT FROM NULL
'Ab' IN ('x', 'AB' COLLATE jd_ci)
'Ab' COLLATE jd_ci NOT IN ('x', 'AB')
'b' COLLATE jd_ci BETWEEN 'A' AND 'C'
'b' COLLATE "C" BETWEEN 'A' AND 'C'
nullif('a', 'A' COLLATE jd_ci)
CASE 'A' COLLATE jd_ci WHEN 'a' THEN 1 ELSE 2 END
greatest('a', 'B' COLLATE "C")
greatest('a', 'B' COLLATE "en-x-icu")
least('a' COLLATE "en-x-icu", 'B')
('a' COLLATE jd_ci, 1) = ('A', 1)
('a' COLLATE jd_ci, 2) < ('A', 3)
('a' || 'b' COLLATE jd_ci) = 'AB'
lower('A') COLLATE jd_ci = 'A'
coalesce(NULL, 'a' COLLATE jd_ci) = 'A'

-- 2. Tablice
'a' COLLATE jd_ci = ANY (ARRAY['B', 'A'])
'a' COLLATE jd_ci <> ALL (ARRAY['B', 'A'])
'a' = ANY (ARRAY['B', 'A'] COLLATE jd_ci)
ARRAY['a'] COLLATE jd_ci = ARRAY['A']
ARRAY['a', 'b'] COLLATE jd_ci < ARRAY['A', 'C']
ARRAY['a', 'b'] COLLATE jd_ci @> ARRAY['B']
ARRAY['a', 'b'] COLLATE jd_ci && ARRAY['B', 'x']
array_position(ARRAY['a', 'b'], 'B' COLLATE jd_ci)
array_remove(ARRAY['a', 'b', 'B'], 'b' COLLATE jd_ci)
array_replace(ARRAY['a', 'b', 'B'], 'b' COLLATE jd_ci, 'x')

-- 3. LIKE i funkcje tekstowe
'aBc' COLLATE jd_ci LIKE 'A%c'
'aBc' COLLATE jd_ci LIKE '_b_'
'abc' COLLATE jd_ci LIKE 'ab'
'abc' COLLATE jd_ci LIKE '%B%'
'a%c' COLLATE jd_ci LIKE 'A\%C'
'' COLLATE jd_ci LIKE ''
'abc' COLLATE jd_ci NOT LIKE 'X%'
'abc' COLLATE jd_ci ILIKE 'ABC'
'abc' COLLATE "en-x-icu" LIKE 'A%'
'abc' COLLATE "en-x-icu" ILIKE 'A%'
'abc' COLLATE jd_ci ~ 'A'
'abc' COLLATE "en-x-icu" ~ 'a'
'abc' COLLATE jd_ci SIMILAR TO 'A%'
regexp_replace('abc' COLLATE jd_ci, 'B', 'x')
replace('aBcb' COLLATE jd_ci, 'b', 'x')
position('B' IN 'abc' COLLATE jd_ci)
strpos('abc' COLLATE jd_ci, 'C')
split_part('aXbxc' COLLATE jd_ci, 'x', 2)
string_to_array('aXbxc' COLLATE jd_ci, 'x')
starts_with('Abc' COLLATE jd_ci, 'aB')
upper('ąż' COLLATE "pl-x-icu")
lower('ĄŻ' COLLATE "pl-x-icu")

-- 4. Sortowanie, grupy i agregaty
string_agg(s, ',' ORDER BY s COLLATE "pl-x-icu") FROM (VALUES ('żaba'), ('Zebra'), ('ćma'), ('cma'), ('ala'), ('Ala'), ('łoś'), ('los')) t(s)
string_agg(s, ',' ORDER BY s COLLATE "C") FROM (VALUES ('zebra'), ('Ala'), ('ala'), ('Zebra')) t(s)
string_agg(s, ',' ORDER BY s COLLATE "en-x-icu" DESC) FROM (VALUES ('zebra'), ('Ala'), ('ala'), ('Zebra')) t(s)
string_agg(s, ',' ORDER BY s COLLATE jd_num) FROM (VALUES ('f10'), ('f9'), ('f1')) t(s)
count(DISTINCT s COLLATE jd_ci) FROM (VALUES ('a'), ('A'), ('b'), ('á')) t(s)
count(DISTINCT s COLLATE jd_ai) FROM (VALUES ('a'), ('A'), ('b'), ('á')) t(s)
min(s COLLATE "en-x-icu") FROM (VALUES ('b'), ('A'), ('a')) t(s)
max(s COLLATE "C") FROM (VALUES ('b'), ('Z')) t(s)
max(s COLLATE "en-x-icu") FROM (VALUES ('b'), ('Z')) t(s)
max(n) FROM (SELECT count(*) AS n FROM (VALUES ('a'), ('A'), ('b')) t(s) GROUP BY s COLLATE jd_ci) q
count(*) FROM (SELECT DISTINCT s COLLATE jd_ci FROM (VALUES ('a'), ('A'), ('b')) t(s)) q
count(*) FROM (SELECT 'a' COLLATE jd_ci UNION SELECT 'A') q
count(*) FROM (SELECT 'a' COLLATE jd_ci UNION ALL SELECT 'A') q
count(*) FROM (SELECT 'a' COLLATE jd_ci INTERSECT SELECT 'A') q
count(*) FROM (SELECT 'a' COLLATE jd_ci EXCEPT SELECT 'A') q
count(*) FROM (VALUES ('a'), ('B')) x(s) JOIN (VALUES ('A'), ('b')) y(s) ON x.s = y.s COLLATE jd_ci
count(*) FROM (VALUES ('a'), ('B')) x(s) WHERE s COLLATE jd_ci IN (SELECT 'A')
s || rank() OVER (ORDER BY s COLLATE "en-x-icu") FROM (VALUES ('b'), ('A'), ('c')) t(s) ORDER BY 1 LIMIT 1
'a' = (SELECT 'A' COLLATE jd_ci)
(SELECT s = 'A' FROM (SELECT 'a' COLLATE jd_ci AS s) q)
(WITH q AS (SELECT 'a' COLLATE jd_ci AS s) SELECT s = 'A' FROM q)

-- 5. Pierwszeństwo i błędy
'a' COLLATE jd_ci = 'b' COLLATE "C"
'a' COLLATE jd_ci COLLATE "C" = 'A'
x.s = y.s FROM (SELECT 'a' COLLATE jd_ci AS s) x, (SELECT 'A' COLLATE "en-x-icu" AS s) y
x.s || y.s FROM (SELECT 'a' COLLATE jd_ci AS s) x, (SELECT 'A' COLLATE "en-x-icu" AS s) y
x.s = y.s COLLATE "C" FROM (SELECT 'a' COLLATE jd_ci AS s) x, (SELECT 'A' COLLATE "en-x-icu" AS s) y
x.s = y.s FROM (SELECT 'a' COLLATE jd_ci AS s) x, (SELECT 'A'::text AS s) y
count(*) FROM (SELECT s FROM (SELECT 'a' COLLATE jd_ci AS s) x UNION SELECT s FROM (SELECT 'A' COLLATE "en-x-icu" AS s) y) q
count(*) FROM (SELECT s FROM (SELECT 'a' COLLATE jd_ci AS s) x UNION ALL SELECT s FROM (SELECT 'A' COLLATE "en-x-icu" AS s) y) q
1 COLLATE "C"
'a' COLLATE nope
'a' COLLATE public.nope
'a' COLLATE nope."C"
now() COLLATE "C"
ARRAY[1] COLLATE "C"
'{"a": 1}'::jsonb COLLATE "C"
