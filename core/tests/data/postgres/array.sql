-- Tablice jak w PostgreSQL (0.3.0, krok 1): tekst wejścia i wyjścia, ARRAY[...], indeksy, wycinki, porównania, ANY/ALL.
-- tekst wejścia i wyjścia
'{1,2,3}'::int[]
'{}'::int[]
' { 1 , 2 } '::int[]
'{1,NULL,3}'::int[]
'{1,null,3}'::int[]
'{"NULL",NULL}'::text[]
'{{1,2},{3,4}}'::int[]
'{{{1},{2}},{{3},{4}}}'::int[]
'[0:2]={a,b,c}'::text[]
'[-2:-1]={1,2}'::int[]
'[1:2][3:4]={{1,2},{3,4}}'::int[]
'[1:2]={1,2}'::int[]
'{"a b","c,d","e\"f","g\\h","{}",""}'::text[]
'{a b,c}'::text[]
'{ a b , c }'::text[]
'{true,f,yes,0}'::boolean[]
'{1.50,2}'::numeric[]
'{1.5,2}'::numeric(3,0)[]
'{abcd,ef}'::varchar(2)[]
'{abcd,ef}'::char(3)[]
'{2026-01-02,2026-12-31}'::date[]
'{"{\"a\": 1}",null}'::jsonb[]
'{1 day,2 hours}'::interval[]
'{a&b,c}'::tsquery[]
'{"[1,2]","[3,4]"}'::vector[]
'{1,a}'::int[]
'{1,2'::int[]
'1,2}'::int[]
'{{1},{2,3}}'::int[]
'{{1},2}'::int[]
'{1,{2}}'::int[]
'{1,2}x'::int[]
'[1:3]={1,2}'::int[]
'[2:1]={}'::int[]
'[1:2]={1,2'::int[]
'[a:2]={1,2}'::int[]
'{{{{{{{1}}}}}}}'::int[]
'{"a}'::text[]
'{a"b}'::text[]
'{a,,b}'::text[]
'{,}'::text[]
'{99999999999}'::int[]
'{1,2}'::int[]::text
'{1,2}'::int[]::text[]
'{1.7,2.2}'::numeric[]::int[]
'{1,2}'::int[]::bigint[]::text
'{a,b}'::text[]::int[]
-- ARRAY[...]
ARRAY[1,2,3]
ARRAY[1,NULL,3]
ARRAY[1,2.5]
ARRAY[1,2::bigint]
ARRAY['a','b']
ARRAY['a',NULL]
ARRAY[NULL,NULL]
ARRAY[NULL]::int[]
ARRAY[]::text[]
ARRAY[]
ARRAY[[1,2],[3,4]]
ARRAY[ARRAY[1,2],ARRAY[3,4]]
ARRAY[[1,2],[3]]
ARRAY[[1,2],NULL]
ARRAY[NULL::int[],NULL::int[]]
ARRAY['{1,2}'::int[], '{3,4}'::int[]]
ARRAY['[0:1]={1,2}'::int[], '[0:1]={3,4}'::int[]]
ARRAY['[0:1]={1,2}'::int[], '{3,4}'::int[]]
ARRAY['{}'::int[], '{}'::int[]]
ARRAY[[[1]],[[2]]]
ARRAY['1','2']::int[]
ARRAY['abc']::varchar(2)[]
ARRAY[1,2]::text[]
ARRAY[1,'a']
ARRAY[1,true]
ARRAY[1,2]::vector
ARRAY[[1,2]]::vector
ARRAY[1,NULL]::vector
ARRAY['a']::vector
ARRAY(SELECT 1 WHERE false)
ARRAY(SELECT ARRAY[i, i + 1] FROM generate_series(1, 2) i)
ARRAY(SELECT x FROM (VALUES ('{1}'::int[]), ('{1,2}'::int[])) v(x))
ARRAY(SELECT x FROM (VALUES ('{1}'::int[]), (NULL)) v(x))
ARRAY(SELECT x FROM (VALUES ('{1}'::int[]), ('{}')) v(x))
ARRAY(SELECT 1, 2)
-- indeksy i wycinki
('{1,2,3}'::int[])[1]
('{1,2,3}'::int[])[3]
('{1,2,3}'::int[])[0]
('{1,2,3}'::int[])[4]
('{1,2,3}'::int[])[NULL]
('{1,2,3}'::int[])['2']
('{1,2,3}'::int[])[1.6]
('{1,2,3}'::int[])[2::bigint]
('{1,2,3}'::int[])[true]
('{1,2,3}'::int[])[1][1]
('[0:2]={a,b,c}'::text[])[0]
('{{1,2},{3,4}}'::int[])[2][1]
('{{1,2},{3,4}}'::int[])[2]
('{1,2,3}'::int[])[2:3]
('{1,2,3}'::int[])[:2]
('{1,2,3}'::int[])[2:]
('{1,2,3}'::int[])[:]
('{1,2,3}'::int[])[0:9]
('{1,2,3}'::int[])[3:2]
('{1,2,3}'::int[])[5:9]
('{1,2,3}'::int[])[NULL:2]
('[0:2]={a,b,c}'::text[])[0:1]
('{{1,2},{3,4}}'::int[])[1:2][2]
('{{1,2},{3,4}}'::int[])[2][1:]
('{{1,2},{3,4}}'::int[])[2:2]
('{{1,2},{3,4}}'::int[])[1:1][1:1][1:1]
(NULL::int[])[1]
(NULL::int[])[1:2]
('{}'::int[])[1]
('{}'::int[])[1:2]
-- porównania (array_cmp)
'{1,2}'::int[] = '{1,2}'::int[]
'{1,2}'::int[] = '{1,2}'::bigint[]
'{1,2}'::int[] < '{1,3}'::int[]
'{1,2}'::int[] < '{1,2,0}'::int[]
'{2}'::int[] > '{1,9}'::int[]
'{1,NULL}'::int[] = '{1,NULL}'::int[]
'{1,NULL}'::int[] > '{1,5}'::int[]
'{1}'::int[] = '[0:0]={1}'::int[]
'[0:0]={1}'::int[] < '{1}'::int[]
'{{1,2}}'::int[] = '{1,2}'::int[]
'{{1,2}}'::int[] > '{1,2}'::int[]
'{{1},{2}}'::int[] > '{{1,2}}'::int[]
'{}'::int[] < '{1}'::int[]
'{}'::int[] = '{}'::text[]
'{a,b}'::text[] = ARRAY['a','b']
'{1,2}'::int[] <> '{1,2}'::int[]
'{1.0}'::numeric[] = '{1}'::int[]
'{a}'::text[] = '{1}'::int[]
'{"{}"}'::json[] = '{"{}"}'::json[]
NULL::int[] = '{1}'::int[]
-- ANY / ALL
2 = ANY('{1,2,3}'::int[])
4 = ANY('{1,2,3}'::int[])
4 = ANY('{1,NULL,3}'::int[])
1 = ANY('{1,NULL,3}'::int[])
4 <> ALL('{1,2,3}'::int[])
4 <> ALL('{1,NULL,3}'::int[])
1 <> ALL('{1,NULL,3}'::int[])
0 < ALL('{1,2,3}'::int[])
2 > SOME('{1,2,3}'::int[])
NULL::int = ANY('{1,2}'::int[])
NULL::int = ANY('{}'::int[])
NULL::int = ALL('{}'::int[])
1 = ANY(NULL::int[])
1 = ANY('{1,2}')
'a' = ANY('{a,b}')
1 = ANY(ARRAY[1.0, 2])
1 = ANY('{{1,2},{3,4}}'::int[])
5 = ANY('{{1,2},{3,4}}'::int[])
1 = ANY(1)
1 = ANY('{a}'::text[])
'x'::text = ANY(ARRAY['x','y'])
'{1}'::int[] = ANY(ARRAY['{1}'::int[]])
