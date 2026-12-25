-- Zakresy i wielozakresy (0.12.0, 24c): zapis, funkcje i operatory.
-- timezone: Europe/Warsaw
'[1,10)'::int4range
'[1,10]'::int4range
'(1,10]'::int4range
'(1,2)'::int4range
'[1,1]'::int4range
'[1,1)'::int4range
'[2,1)'::int4range
'(5,4)'::int4range
'empty'::int4range
'  EMPTY  '::int4range
'empty x'::int4range
'[,]'::int4range
'(,5)'::int4range
'[,5]'::int4range
'[5,)'::int4range
'[5,]'::int4range
' [ 1 , 2 ] '::int4range
'[1,2'::int4range
'1,2)'::int4range
'[1)'::int4range
'[1,2,3)'::int4range
'[1,2) x'::int4range
'[a,2)'::int4range
'["1","5")'::int4range
'["",5)'::int4range
'[\1,5)'::int4range
''::int4range
'[1,2147483647]'::int4range
'[1,2147483648)'::int4range
'[1,9223372036854775807]'::int8range
'[1.50,2.0]'::numrange
'(1.5,1.5]'::numrange
'[1.5,1.50]'::numrange
'[2026-12-01,2026-12-24]'::daterange
'(2026-02-28,2026-03-01)'::daterange
'[2026-12-01 10:00, 2026-12-01 12:30)'::tsrange
'[2026-07-01 10:00+00, 2026-12-01 12:30)'::tstzrange
'["2026-12-01 10:00",)'::tsrange::text
int4range(1, 10)
int4range(1, 10, '[]')
int4range(1, 10, '()')
int4range(1, 10, '(]')
int4range(1, NULL)
int4range(NULL, 5, '[]')
int4range(NULL, NULL)
int4range(1, 10, NULL)
int4range(1, 10, '][')
int4range(1, 10, '')
int4range(10, 1)
int4range(1)
int4range()
int4range(1, 2, '[)', 4)
int4range(1::bigint, 5)
int8range(1, 5)
numrange(1, 5)
numrange(1.0, 5::smallint, '[]')
numrange(1::double precision, 5)
daterange('2026-01-01', '2026-02-01', '[]')
daterange('2026-01-01'::date, NULL)
tsrange('2026-01-01', '2026-01-02 12:00')
tsrange('2026-01-01'::date, '2026-01-02'::date)
tstzrange('2026-01-01', '2026-07-02 12:00', '[]')
lower('[1,10]'::int4range)
upper('[1,10]'::int4range)
lower('(,10]'::int4range)
upper('[10,)'::int4range)
lower('empty'::int4range)
lower(NULL::int4range)
upper('[1.5,2.50]'::numrange)
lower_inc('(1,5]'::int4range)
upper_inc('(1,5]'::int4range)
lower_inc('(1,5]'::numrange)
upper_inc('(1,5]'::numrange)
lower_inc('(,5]'::numrange)
lower_inf('(,5]'::numrange)
upper_inf('(,5]'::numrange)
lower_inf('empty'::numrange)
isempty('[1,1)'::int4range)
isempty('[1,2)'::int4range)
isempty(NULL::int4range)
isempty('empty')
lower('ABC')
range_merge('[1,2)'::int4range, '[5,6)'::int4range)
range_merge('[1,2)'::int4range, 'empty')
range_merge('[1,2)'::int4range, '[5,6)'::int8range)
range_merge('{[1,2),[5,6)}'::int4multirange)
range_merge('{}'::int4multirange)
'[1,10)'::int4range @> 5
'[1,10)'::int4range @> 10
'[1,10)'::int4range @> 5::bigint
'[1,10)'::int8range @> 5
'[1,10)'::numrange @> 5
'[1,10)'::numrange @> 5.5
'[1,10)'::int4range @> '[2,3)'
'[1,10)'::int4range @> 'empty'
'[1,10)'::int4range @> NULL
'empty'::int4range @> 'empty'::int4range
'empty'::int4range @> '[1,2)'::int4range
5 <@ '[1,10)'::int4range
'[2,3)'::int4range <@ '[1,10)'::int4range
'[2,3)' <@ '[1,10)'::int4range
'[2026-01-01,2026-02-01)'::daterange @> '2026-01-15'::date
'[2026-01-01,2026-02-01)'::tsrange @> '2026-01-15 10:00'::timestamp
'[2026-01-01,2026-02-01)'::tsrange @> '2026-01-15'::date
'[1,5)'::int4range && '[4,8)'
'[1,5)'::int4range && '[5,8)'
'[1,5]'::numrange && '[5,8)'
'[1,5)'::numrange && '[5,8)'
'(,5)'::int4range && '(,)'
'empty'::int4range && '(,)'
'[1,5)'::int4range && '[1,5)'::int8range
'[1,5)'::int4range << '[5,8)'
'[1,5]'::numrange << '[5,8)'
'[5,8)'::int4range >> '[1,5)'
'empty'::int4range << '[5,8)'
'[1,5)'::int4range &< '[3,5)'
'[1,6)'::int4range &< '[3,5)'
'[1,6)'::int4range &> '[1,5)'
'[1,6)'::int4range &> '[2,5)'
'[1,6)'::int4range &> 'empty'
'[1,5)'::int4range -|- '[5,8)'
'[5,8)'::int4range -|- '[1,5)'
'[1,5]'::numrange -|- '(5,8)'
'[1,5]'::numrange -|- '[5,8)'
'[1,5)'::numrange -|- '(5,8)'
'[1,5)'::int4range -|- 'empty'
'[1,5)'::int4range + '[5,8)'
'[1,5)'::int4range + '[3,8)'
'[1,5)'::int4range + '[6,8)'
'[1,5)'::int4range + 'empty'
'[1,5)'::int4range * '[3,8)'
'[1,5)'::int4range * '[6,8)'
'[1.5,5]'::numrange * '(1.5,5)'
'[1,10)'::int4range - '[3,20)'
'[1,10)'::int4range - '[0,3)'
'[1,10)'::int4range - '[3,5)'
'[1,10)'::int4range - '[1,10)'
'[1,10)'::int4range - '[20,30)'
'[1,10]'::numrange - '[3,20)'
'[1,10]'::numrange - '(,3]'
'[1,10)'::int4range + 1
'[1,10)'::int4range / '[1,2)'
'[1,10)'::int4range = '[1,9]'
'[1,10)'::int4range = '[1,10)'::int8range
'[1,10)'::int4range < '[1,11)'
'[1,10)'::int4range < '[2,3)'
'empty'::int4range < '(,3)'
'(,3)'::int4range < '[1,3)'
'[1,)'::int4range > '[1,300)'
'(1,3)'::numrange > '[1,3)'
'(1,3)'::numrange < '(1,3]'
'[1.0,3)'::numrange = '[1,3.00)'
'{[1,5),[7,9)}'::int4multirange
'{[7,9),[1,5)}'::int4multirange
'{[1,5),[5,9)}'::int4multirange
'{[1,5),[3,9),[20,21)}'::int4multirange
'{}'::int4multirange
' { } '::int4multirange
'{empty}'::int4multirange
'{empty,[1,2)}'::int4multirange
'{ [1,2) , (5,8] }'::int4multirange
'{[1,5)'::int4multirange
'[1,5)'::int4multirange
'{[1,5),}'::int4multirange
'{[1,5) [6,7)}'::int4multirange
'{[1,5)} x'::int4multirange
'{,}'::int4multirange
'{1}'::int4multirange
'{[1,5'::int4multirange
'{[a,5)}'::int4multirange
'{["1","5")}'::int4multirange
''::int4multirange
'{[2026-01-01,2026-02-01],[2026-03-01,)}'::datemultirange
'{[2026-01-01 10:00,2026-01-02),[2026-03-01,)}'::tsmultirange
'{[1.5,2],(3,4)}'::nummultirange
'{[1,2],(3,4)}'::int8multirange
'{[2026-01-01 10:00+00,2026-07-02)}'::tstzmultirange
int4multirange()
int4multirange('[1,5)')
int4multirange('[1,5)'::int4range, '[4,9)'::int4range, 'empty')
int4multirange('[1,5)'::int4range, NULL)
int4multirange(NULL::int4range)
int4multirange('[1,5)'::int8range)
int4multirange(VARIADIC ARRAY['[1,5)', '[8,9)']::int4range[])
int4multirange(VARIADIC NULL::int4range[])
int4multirange(VARIADIC ARRAY[ARRAY['[1,5)', '[8,9)']]::int4range[])
nummultirange(numrange(1, 2), numrange(2, 3, '()'))
'[1,5)'::int4range::int4multirange
'empty'::int4range::int4multirange
'[1,5)'::int4range::int8range
'[1,5)'::int4range::text
'[1,5)'::text::int4range
lower('{[1,5),[7,9)}'::int4multirange)
upper('{[1,5),[7,9)}'::int4multirange)
lower('{}'::int4multirange)
isempty('{}'::int4multirange)
isempty('{[1,2)}'::int4multirange)
lower_inc('{[1,5),[7,9)}'::int4multirange)
upper_inc('{[1,5),[7,9]}'::nummultirange)
lower_inf('{(,5),[7,9)}'::int4multirange)
upper_inf('{(,5),[7,)}'::int4multirange)
'{[1,5),[7,9)}'::int4multirange @> 4
'{[1,5),[7,9)}'::int4multirange @> 5
'{[1,5),[7,9)}'::int4multirange @> '[2,3)'::int4range
'{[1,5),[7,9)}'::int4multirange @> '[2,8)'::int4range
'{[1,5),[7,9)}'::int4multirange @> '{[2,3),[8,9)}'
'{[1,5),[7,9)}'::int4multirange @> '{}'
'{[1,5),[7,9)}'::int4multirange @> 'empty'::int4range
'{}'::int4multirange @> '{[1,2)}'
'[1,20)'::int4range @> '{[2,3),[8,9)}'::int4multirange
'[2,20)'::int4range @> '{[1,3),[8,9)}'::int4multirange
'empty'::int4range @> '{}'::int4multirange
4 <@ '{[1,5),[7,9)}'::int4multirange
'[2,3)'::int4range <@ '{[1,5),[7,9)}'::int4multirange
'{[1,5),[7,9)}'::int4multirange && '[5,7)'::int4range
'{[1,5),[7,9)}'::int4multirange && '[5,8)'::int4range
'[5,8)'::int4range && '{[1,5),[7,9)}'::int4multirange
'{[1,5),[7,9)}'::int4multirange && '{[5,7),[20,30)}'
'{[1,5),[7,9)}'::int4multirange << '[9,10)'::int4range
'{[1,5),[7,9)}'::int4multirange << '{[8,10)}'
'[10,11)'::int4range >> '{[1,5),[7,9)}'::int4multirange
'{[1,5),[7,9)}'::int4multirange &< '[2,9)'::int4range
'{[1,5),[7,9)}'::int4multirange &> '[2,9)'::int4range
'[1,2)'::int4range &> '{[1,5),[7,9)}'::int4multirange
'{[1,5),[7,9)}'::int4multirange -|- '[9,10)'::int4range
'{[1,5),[7,9)}'::int4multirange -|- '[5,7)'::int4range
'[0,1)'::int4range -|- '{[1,5),[7,9)}'::int4multirange
'{[1,5)}'::int4multirange -|- '{[5,6)}'
'{[1,5),[7,9)}'::int4multirange + '{[5,7)}'
'{[1,5),[7,9)}'::int4multirange + '{[15,17)}'
'{[1,5),[7,9)}'::int4multirange * '{[3,8)}'
'{[1,5),[7,9)}'::int4multirange * '{}'
'{[1,20)}'::int4multirange - '{[3,8),[10,11),[15,30)}'
'{[1,5),[7,9)}'::int4multirange - '{[0,100)}'
'{[1,5]}'::nummultirange - '{[2,3)}'
'{[1,5)}'::int4multirange + '[5,7)'::int4range
'{[1,5)}'::int4multirange = '{[1,3),[3,5)}'
'{[1,5)}'::int4multirange = '[1,5)'::int4range
'{}'::int4multirange < '{[1,5)}'
'{[1,5)}'::int4multirange < '{[1,5),[7,8)}'
'{[1,6)}'::int4multirange < '{[1,5),[7,8)}'
ARRAY['[1,5)', '[8,9]']::int4range[]
'{"[1,5)",NULL,empty}'::int4range[]
('{"[1,5)",NULL,empty}'::int4range[])[1]
int4range(1, 3) = ANY (ARRAY['[1,3)']::int4range[])
ARRAY['{[1,5)}']::int4multirange[]
to_jsonb('[1,5)'::int4range)
to_json('["2026-01-01 10:00",)'::tsrange)
row_to_json(ROW(int4range(1, 2)))
int4range(1, 2) || ''
'[1,2)'::int4range || 'x'
int4range(1, 2) IS NULL
coalesce(NULL, int4range(1, 2))
greatest(int4range(1, 2), int4range(1, 5))
nullif(int4range(1, 2), '[1,1]')
int4range(1, 5) BETWEEN '[1,2)' AND '[1,9)'
int4range '[1,3]'
CAST('[1,3]' AS int4range)
pg_typeof(int4range(1, 2))
pg_typeof('{}'::datemultirange)
(SELECT string_agg(r::text, ' ' ORDER BY r) FROM (VALUES ('[3,4)'::int4range), ('empty'), ('(,9)'), ('[3,)'), ('[1,2)')) t(r))
(SELECT string_agg(r::text, ' ' ORDER BY r DESC) FROM (VALUES ('{[3,4)}'::int4multirange), ('{}'), ('{(,9)}'), ('{[3,4),[6,7)}')) t(r))
(SELECT range_agg(r) FROM (VALUES ('[3,4)'::int4range), ('empty'), (NULL), ('[4,9)'), ('[1,2)')) t(r))
(SELECT range_agg(r) FROM (VALUES ('empty'::int4range)) t(r))
(SELECT range_agg(r) FROM (VALUES (NULL::int4range)) t(r))
(SELECT range_agg(r) FROM (VALUES ('{[3,4)}'::int4multirange), ('{[4,9),[20,21)}')) t(r))
(SELECT range_intersect_agg(r) FROM (VALUES ('[1,8)'::int4range), (NULL), ('[4,9)')) t(r))
(SELECT range_intersect_agg(r) FROM (VALUES ('[1,2)'::int4range), ('[4,9)')) t(r))
(SELECT range_intersect_agg(r) FROM (VALUES ('{[1,2),[5,9)}'::int4multirange), ('{[4,8)}')) t(r))
(SELECT range_intersect_agg(r) FROM (VALUES (NULL::int4range)) t(r))
(SELECT max(r) FROM (VALUES ('[1,2)'::int4range), ('[4,9)')) t(r))
(SELECT min(r) FROM (VALUES ('{[1,2)}'::int4multirange), ('{[4,9)}')) t(r))
(SELECT string_agg(u::text, ' ') FROM unnest('{[1,2),[5,9)}'::int4multirange) u)
(SELECT count(*) FROM unnest('{}'::int4multirange) u)
(SELECT count(DISTINCT r) FROM (VALUES ('[1,3)'::int4range), ('[1,2]'), ('(0,2]'), ('empty')) t(r))
(SELECT array_agg(r) FROM (VALUES ('[1,3)'::int4range), ('[1,20]')) t(r))
(SELECT count(*) FROM (VALUES ('[1,3)'::int4range)) a(r) JOIN (VALUES ('[1,2]'::int4range)) b(r) ON a.r = b.r)
int4multirange(int4range(1, 2), int4range(5, 6)) - int4multirange(int4range(1, 2))
upper(tstzrange('2026-07-01 00:00', '2026-07-02 00:00'))
multirange(int4range(1, 5))
multirange('empty'::daterange)
multirange(int4range(1, 5), int4range(7, 9))
multirange(NULL::numrange)
