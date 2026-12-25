-- Operatory inne niż porównania z ANY i ALL oraz LIKE zapisane jako operator (0.12.0). Wyniki liczy zadanie CI `postgres`.
'abc' LIKE ANY (ARRAY['x%', 'a%'])
'abc' LIKE ALL (ARRAY['x%', 'a%'])
'abc' NOT LIKE ALL ('{x%,y%}')
'abc' NOT LIKE ANY ('{a%,b%}')
'ABC' ILIKE ANY ('{a%,NULL}')
'ABC' ILIKE SOME ('{b%,NULL}')
'ABC' NOT ILIKE ALL ('{b%,NULL}')
'a' LIKE ANY ('{}')
'a' LIKE ALL ('{}')
'a' LIKE ANY (NULL::text[])
NULL LIKE ANY ('{a}')
'abc' LIKE ANY (SELECT 'a%')
'abc' LIKE ALL (SELECT x FROM (VALUES ('a%'), (NULL)) v(x))
'abc' NOT LIKE ALL (SELECT 'b%' WHERE false)
'abc' ~ ANY (ARRAY['^x', 'c$'])
'abc' !~ ALL (ARRAY['^x'])
'abc' ~* ANY ('{B}')
'abc' ^@ ANY ('{b,ab}')
'abc' ~ ANY (SELECT '^' || chr(96 + i) FROM generate_series(1, 3) i)
inet '10.0.0.1' << ANY (ARRAY[cidr '10.0.0.0/8', '11.0.0.0/8'])
inet '10.0.0.1' << ANY ('{11.0.0.0/8}')
'{"a":1}'::jsonb ? ANY ('{b,a}')
'{"a":1}'::jsonb @> ANY ('{"{\"a\":1}"}')
'{"a":1}'::jsonb @> ALL (ARRAY['{}', '{"b":1}']::jsonb[])
int4range(1,5) @> ANY (ARRAY[7,3])
int4range(1,5) && ANY (ARRAY['[8,9)', '[3,4)']::int4range[])
to_tsvector('simple', 'cats') @@ ANY (ARRAY['dog'::tsquery, 'cats'])
ARRAY[1,2] @> ANY (ARRAY[ARRAY[1], ARRAY[2]])
5 + ANY (ARRAY[1, 5])
5 + ANY (SELECT 1)
5 ~ ANY (ARRAY[1, 5])
'a' ~ ANY (ARRAY[1, 5])
'a' LIKE ANY ('x'::text)
'a' LIKE ANY (ARRAY['a']) ESCAPE 'x'
'a' SIMILAR TO ANY (ARRAY['a'])
'abc' ~ ANY (ARRAY['('])
(1, 2) LIKE ANY (ARRAY['a'])
'abc' ~~ 'a%'
'abc' !~~ 'a%'
'ABC' ~~* 'a%'
'ABC' !~~* 'a%'
'x' OPERATOR(pg_catalog.~~) 'x'
'x' ~~ ANY ('{x}')
1 ~~ 2
1 ^@ 'a'
