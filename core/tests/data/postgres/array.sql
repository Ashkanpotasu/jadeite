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
-- krok 2a: operatory ||, @>, <@, &&
ARRAY[1,2] || ARRAY[3,4]
ARRAY[1,2] || 3
0 || ARRAY[1,2]
ARRAY[1,2] || ARRAY[3::bigint,4]
ARRAY[1,2] || 3::bigint
3::bigint || ARRAY[1,2]
ARRAY['a','b'] || 'c'
'x' || ARRAY['a','b']
ARRAY[1,2] || NULL::int
ARRAY[1,2] || NULL::int[]
NULL::int[] || ARRAY[1,2]
NULL::int[] || 1
1 || NULL::int[]
'[0:1]={1,2}'::int[] || 3
0 || '[2:3]={1,2}'::int[]
'[0:1]={1,2}'::int[] || '{3,4}'::int[]
'{}'::int[] || ARRAY[1,2]
ARRAY[1,2] || '{}'::int[]
ARRAY[[1,2],[3,4]] || ARRAY[[5,6]]
ARRAY[[1,2],[3,4]] || ARRAY[5,6]
ARRAY[5,6] || ARRAY[[1,2],[3,4]]
ARRAY[[1,2],[3,4]] || ARRAY[5,6,7]
ARRAY[[1,2]] || 3
ARRAY[1,2] || 'abc'::text
ARRAY[1,2,3] @> ARRAY[1,3]
ARRAY[1,2,3] @> ARRAY[1,1,2]
ARRAY[1,2,3] @> ARRAY[1,4]
ARRAY[1,3] <@ ARRAY[1,2,3]
ARRAY[1,4] <@ ARRAY[1,2,3]
ARRAY[1,2] && ARRAY[2,3]
ARRAY[1,2] && ARRAY[3,4]
ARRAY[[1,2],[3,4]] @> ARRAY[2,4]
ARRAY[1,NULL] @> ARRAY[NULL]::int[]
ARRAY[1,NULL] @> ARRAY[1]
ARRAY[1,2] @> ARRAY[1,NULL]
ARRAY[NULL]::int[] && ARRAY[NULL]::int[]
ARRAY[1,NULL] && ARRAY[1]
ARRAY[1] @> '{}'::int[]
'{}'::int[] @> '{}'::int[]
'{}'::int[] && '{}'::int[]
ARRAY[1,2] @> '{2}'
NULL::int[] @> ARRAY[1]
ARRAY[1] && NULL::int[]
ARRAY[1] @> ARRAY[1::bigint]
'{"{}"}'::json[] @> '{"{}"}'::json[]
-- array_append, array_prepend, array_cat
array_append(ARRAY[1,2], 3)
array_append(NULL::int[], 1)
array_append(NULL::int[], NULL::int)
array_append('[2:3]={1,2}'::int[], 3)
array_append(ARRAY[[1,2]], 3)
array_prepend(0, ARRAY[1,2])
array_prepend(1, NULL::int[])
array_prepend(NULL::int, NULL::int[])
array_prepend(0, '[2:3]={1,2}'::int[])
array_cat(ARRAY[1,2], ARRAY[3,4])
array_cat(NULL::int[], ARRAY[1,2])
array_cat(ARRAY[1,2], NULL::int[])
array_cat(NULL::int[], NULL::int[])
array_cat(ARRAY[[1,2]], ARRAY[3,4])
-- wymiary i cardinality
array_ndims(ARRAY[1,2,3])
array_ndims(ARRAY[[1,2],[3,4]])
array_ndims('{}'::int[])
array_ndims(NULL::int[])
array_dims(ARRAY[1,2,3])
array_dims(ARRAY[[1,2],[3,4]])
array_dims('[0:2]={a,b,c}'::text[])
array_dims('{}'::int[])
array_dims(NULL::int[])
array_lower('[0:2]={a,b,c}'::text[], 1)
array_lower('[0:2]={a,b,c}'::text[], 2)
array_lower('{}'::int[], 1)
array_upper('[0:2]={a,b,c}'::text[], 1)
array_upper('{{1,2,3},{4,5,6}}'::int[], 2)
array_upper('{}'::int[], 1)
array_length(ARRAY[1,2,3], 1)
array_length(ARRAY[[1,2,3],[4,5,6]], 1)
array_length(ARRAY[[1,2,3],[4,5,6]], 2)
array_length(ARRAY[[1,2,3],[4,5,6]], 3)
array_length('{}'::int[], 1)
array_length(NULL::int[], 1)
cardinality(ARRAY[1,2,3])
cardinality(ARRAY[[1,2,3],[4,5,6]])
cardinality('{}'::int[])
cardinality(NULL::int[])
-- array_position, array_positions
array_position(ARRAY['a','b','c','b'], 'b')
array_position(ARRAY['a','b','c','b'], 'b', 3)
array_position(ARRAY['a','b','c','b'], 'z')
array_position(ARRAY[1,NULL,3,NULL], NULL)
array_position(ARRAY[1,NULL,3,NULL], NULL, 3)
array_position('[0:2]={10,20,30}'::int[], 20)
array_position('[0:2]={10,20,30}'::int[], 10, 1)
array_position('{}'::int[], 1)
array_position(ARRAY[[1,2],[3,4]], 2)
array_positions(ARRAY['a','b','c','b'], 'b')
array_positions(ARRAY[1,NULL,3,NULL], NULL)
array_positions('[0:2]={10,20,10}'::int[], 10)
array_positions(ARRAY[1,2], 9)
array_positions('{}'::int[], 1)
array_positions(ARRAY[[1,2]], 1)
-- array_remove, array_replace
array_remove(ARRAY[1,2,3,2], 2)
array_remove(ARRAY[1,NULL,2,NULL], NULL)
array_remove('[0:2]={1,2,3}'::int[], 2)
array_remove(ARRAY[1,1], 1)
array_remove(ARRAY[[1,2]], 1)
array_replace(ARRAY[1,2,3,2], 2, 9)
array_replace(ARRAY[1,NULL,3], NULL, 0)
array_replace(ARRAY[1,2,3], 2, NULL)
array_replace('[0:1][1:2]={{1,2},{2,3}}'::int[], 2, 9)
-- array_to_string, string_to_array
array_to_string(ARRAY[1,2,3], ',')
array_to_string(ARRAY[1,NULL,3], ',')
array_to_string(ARRAY[1,NULL,3], ',', '*')
array_to_string(ARRAY[[1,2],[3,4]], '-')
array_to_string(ARRAY[true,false], ',')
array_to_string('{}'::int[], ',')
array_to_string(ARRAY[1,2], NULL)
string_to_array('a,b,c', ',')
string_to_array('a,,c', ',', '')
string_to_array('a,NULL,c', ',', 'NULL')
string_to_array('abc', NULL)
string_to_array('abc', '')
string_to_array('', ',')
string_to_array('', NULL)
string_to_array(NULL, ',')
-- array_fill, trim_array
array_fill(7, ARRAY[3])
array_fill(7, ARRAY[2,3])
array_fill(7, ARRAY[2,2], ARRAY[0,5])
array_fill(NULL::int, ARRAY[2])
array_fill(7, ARRAY[0])
array_fill(7, ARRAY[]::int[])
array_fill(7, ARRAY[-1])
array_fill(7, ARRAY[2,NULL])
array_fill(7, ARRAY[2], ARRAY[1,2])
trim_array(ARRAY[1,2,3,4], 2)
trim_array('[0:3]={1,2,3,4}'::int[], 2)
trim_array(ARRAY[[1,2],[3,4],[5,6]], 1)
trim_array(ARRAY[1,2], 2)
trim_array(ARRAY[1,2], 0)
trim_array(ARRAY[1,2], 3)
trim_array(ARRAY[1,2], -1)
-- array_reverse, array_sort, array_shuffle, array_sample
array_reverse(ARRAY[1,2,3])
array_reverse('[0:2]={1,2,3}'::int[])
array_reverse(ARRAY[[1,2],[3,4],[5,6]])
array_reverse('{}'::int[])
array_sort(ARRAY[3,1,2])
array_sort(ARRAY[3,1,NULL,2])
array_sort(ARRAY[3,1,NULL,2], true)
array_sort(ARRAY[3,1,NULL,2], false, true)
array_sort(ARRAY[3,1,NULL,2], true, false)
array_sort('[0:2]={3,1,2}'::int[])
array_sort(ARRAY[[3,4],[1,2],[1,1]])
array_sort('{}'::int[])
array_sort(ARRAY[3,1,2]::int[] || 0)
array_sort(array_shuffle(ARRAY[3,1,2]))
cardinality(array_sample(ARRAY[1,2,3,4], 2))
array_sample(ARRAY[1,2,3], 0)
array_sample(ARRAY[1,2,3], -1)
-- VARIADIC
concat(VARIADIC ARRAY['a',NULL,'b'])
concat(VARIADIC ARRAY[1,2,3])
concat(VARIADIC NULL::text[])
concat_ws(',', VARIADIC ARRAY['a',NULL,'b'])
concat_ws(NULL, VARIADIC ARRAY['a','b'])
concat_ws(',', VARIADIC NULL::text[])
jsonb_build_array(VARIADIC ARRAY[1,2,3])
jsonb_build_object(VARIADIC ARRAY['a','1','b','2'])
jsonb_extract_path('{"a":{"b":42}}'::jsonb, VARIADIC ARRAY['a','b'])
jsonb_extract_path_text('{"a":{"b":"hi"}}'::jsonb, VARIADIC ARRAY['a','b'])
-- array_agg i generate_subscripts
(SELECT array_agg(x) FROM (VALUES (1), (NULL), (3)) v(x))
(SELECT array_agg(x) FROM (VALUES (1)) v(x) WHERE false)
(SELECT array_agg(DISTINCT x) FROM (VALUES (2), (1), (2), (NULL)) v(x))
(SELECT array_agg(x) FROM (VALUES (ARRAY[1,2]), (ARRAY[3,4])) v(x))
(SELECT array_agg(x) FROM (VALUES (ARRAY[1,2]), (NULL), (ARRAY[3,4])) v(x))
(SELECT array_agg(x) FROM (VALUES (NULL::int[]), (NULL::int[])) v(x))
(SELECT array_agg(x) FROM (VALUES (ARRAY[1]), (ARRAY[1,2])) v(x))
ARRAY(SELECT s FROM generate_subscripts('[0:2]={a,b,c}'::text[], 1) s)
ARRAY(SELECT s FROM generate_subscripts('[0:2]={a,b,c}'::text[], 1, true) s)
ARRAY(SELECT s FROM generate_subscripts('{{1,2},{3,4}}'::int[], 2) s)
ARRAY(SELECT s FROM generate_subscripts('{}'::int[], 1) s)
ARRAY(SELECT a || ':' || coalesce(b, '-') FROM unnest(ARRAY[1,2,3], ARRAY['x','y']) u(a, b))
-- krok 2b: JSON, pełny tekst i wektory z tablicami
to_jsonb(ARRAY[1,2,3])
to_jsonb(ARRAY[[1,2],[3,4]])
to_jsonb(ARRAY[1,NULL,2])
to_jsonb('{}'::int[])
to_json(ARRAY[1,2,3])
to_json(ARRAY[[1,2],[3,4]])
to_json('{}'::int[])
'{"a":{"b":1}}'::jsonb #> ARRAY['a','b']
'{"a":{"b":"hi"}}'::jsonb #>> ARRAY['a','b']
'{"a":{"b":1}}'::json #> ARRAY['a','b']
'{"a":{"b":"hi"}}'::json #>> ARRAY['a','b']
'{"a":1,"b":2}'::jsonb ?| ARRAY['b','c']
'{"a":1,"b":2}'::jsonb ?& ARRAY['a','b']
'{"a":1,"b":2}'::jsonb ?& ARRAY['a','c']
'{"a":1,"b":2,"c":3}'::jsonb - ARRAY['a','c']
'["a","b","c"]'::jsonb - ARRAY['a','c']
'{"a":1,"b":2}'::jsonb - ARRAY['a',NULL]
'{"a":{"b":1,"c":2}}'::jsonb #- ARRAY['a','b']
jsonb_set('{"a":{"b":1}}'::jsonb, ARRAY['a','b'], '99'::jsonb)
jsonb_insert('{"a":[1,2]}'::jsonb, ARRAY['a','1'], '99'::jsonb)
jsonb_build_object(ARRAY[1], 2)
tsvector_to_array('b:1 a:2 c'::tsvector)
tsvector_to_array(''::tsvector)
tsvector_to_array(NULL::tsvector)
array_to_tsvector(ARRAY['b','a','b'])
array_to_tsvector('{}'::text[])
array_to_tsvector(ARRAY['a',NULL])
array_to_tsvector(ARRAY['a',''])
ts_delete('a:1 b:2 c:3'::tsvector, ARRAY['a','c'])
ts_delete('a:1 b:2'::tsvector, ARRAY['a',NULL])
setweight('a:1 b:2 c:3'::tsvector, 'A', ARRAY['a','c'])
ts_filter('a:1A b:2B c:3C'::tsvector, ARRAY['a','c']::char[])
ts_rank(ARRAY[0.1,0.2,0.4,1.0]::real[], 'a:1A b:2D'::tsvector, 'a'::tsquery)
ts_rank(ARRAY[0.1,0.2,0.4,1.0], 'a:1A b:2D'::tsvector, 'a'::tsquery)
'[1,2,3]'::vector::real[]
'[1.5,2.5]'::halfvec::real[]
ARRAY[1,2,3]::real[]::vector
ARRAY[1,2,3]::int[]::halfvec
'[1,2]'::vector::int[]
'{1:1}/2'::sparsevec::real[]
