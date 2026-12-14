-- Ścieżki SQL/JSON: typ jsonpath, operatory @?/@@, funkcje jsonb_path_* (0.5.0, krok 16f).
-- Wyniki liczy zadanie CI `postgres`. SRF jsonb_path_query pominięty (w Jadeite tylko w FROM).
-- postać kanoniczna typu jsonpath
'$.a'::jsonpath
'lax $.a'::jsonpath
'strict $.a'::jsonpath
'$.a[*]'::jsonpath
'$."a b"'::jsonpath
'$."a"'::jsonpath
'$.a ? (@ > 1 && @ < 3)'::jsonpath
'$.a ? (@ > 1 || @ < 3)'::jsonpath
'$ ? (!(@ > 1 && @ < 3))'::jsonpath
'$.a[1 to last]'::jsonpath
'$.a[1 to 2]'::jsonpath
'$.*'::jsonpath
'$[*]'::jsonpath
'$.a.**'::jsonpath
'$.a ? (exists (@.b))'::jsonpath
'$.a ? (@ like_regex "^x" flag "i")'::jsonpath
'$.a ? (@ starts with "x")'::jsonpath
'$.a ? (@ is unknown)'::jsonpath
'$.a.size()'::jsonpath
'$.a.type()'::jsonpath
'$.a.double()'::jsonpath
'$.a.floor()'::jsonpath
'$.a.ceiling()'::jsonpath
'$.a.abs()'::jsonpath
'$.a.boolean()'::jsonpath
'$.a.string()'::jsonpath
'$.a.number()'::jsonpath
'$.a.keyvalue()'::jsonpath
'$ + 1'::jsonpath
'-$[0]'::jsonpath
'$.a ? (@ == 1)'::jsonpath
'$.a ? (@ != 1)'::jsonpath
'$.a ? (@ >= 1)'::jsonpath
'$.a ? (@ <= 1)'::jsonpath
'$."true"'::jsonpath
'$."last"'::jsonpath
'$.a ? (@ > 1.50)'::jsonpath
'$.a ? (@ > 1e2)'::jsonpath
-- operatory @? / @@
'{"a": [1, 2, 3]}'::jsonb @? '$.a[*] ? (@ > 2)'
'{"a": [1, 2, 3]}'::jsonb @? '$.a[*] ? (@ > 5)'
'{"a": [1, 2, 3, 4, 5]}'::jsonb @@ '$.a[*] > 2'
'{"a": [1, 2, 3, 4, 5]}'::jsonb @@ '$.a[*] > 5'
'{"a": [1, 2, 3]}'::jsonb @@ '$.a[*] == 2'
'{"a": 1}'::jsonb @? '$.a'
'{"a": 1}'::jsonb @? '$.b'
'{}'::jsonb @? '$.a.b'
'{}'::jsonb @? 'strict $.a'
'{"a": 1}'::jsonb @? '$.a / 0'
'{"a": "x"}'::jsonb @@ '$.a > 1'
'{"a": null}'::jsonb @@ '$.a == null'
'{"a": null}'::jsonb @@ '$.a != 1'
'{"a": null}'::jsonb @@ '$.a > 1'
'[1, 2, 3]'::jsonb @? '$[*] ? (@ > 2)'
'{"a": [1, 2, 3]}'::jsonb @@ '$.a[0] == 1'
-- jsonb_path_exists
jsonb_path_exists('{"a": [1, 2, 3]}', '$.a[*] ? (@ > 2)')
jsonb_path_exists('{"a": [1, 2, 3]}', '$.a[*] ? (@ > 5)')
jsonb_path_exists('{"a": 1}', '$.a / 0')
jsonb_path_exists('{"a": 1}', '$.a / 0', '{}', true)
jsonb_path_exists('{"a": 1}', '$.a / 0', '{}', false)
jsonb_path_exists('{}', '$.a', '[]')
jsonb_path_exists('{"a": [1, 2, 3]}', '$.a[*] ? (@ > $x)', '{"x": 2}')
jsonb_path_exists('{"a": [1, 2, 3]}', '$.a[*] ? (@ > $x)', '{"x": 5}')
jsonb_path_exists('{"a": 1}', '$.x', '{}')
-- jsonb_path_match
jsonb_path_match('{"a": [1, 2, 3]}', '$.a[0] == 1')
jsonb_path_match('{"a": [1, 2, 3]}', '$.a[0] == 2')
jsonb_path_match('{"a": [1, 2, 3, 4, 5]}', '$.a[*] > 2')
jsonb_path_match('{}', '$.a[*]')
jsonb_path_match('{}', '$.a[*]', '{}', true)
jsonb_path_match('{"a": "x"}', '$.a > 1')
jsonb_path_match('{"a": 1}', '$.a / 0', '{}', true)
jsonb_path_match('{"a": 1}', '$.a')
jsonb_path_match('{"a": true}', '$.a')
jsonb_path_match('{"a": null}', '$.a')
-- jsonb_path_query_first / _array
jsonb_path_query_first('{"a": [1, 2, 3]}', '$.a[*]')
jsonb_path_query_first('{"a": [1, 2, 3]}', '$.a[*] ? (@ > 5)')
jsonb_path_query_array('{"a": [1, 2, 3]}', '$.a[*]')
jsonb_path_query_array('{"a": [1, 2, 3]}', '$.a[*] ? (@ > 1)')
jsonb_path_query_array('{"a": [1, 2, 3]}', '$.a[*] ? (@ > 5)')
jsonb_path_query_array('[{"a": 1}, {"a": 2}]', '$.a')
jsonb_path_query_array('[1, 2, 3]', '$ ? (@ > 1)')
jsonb_path_query_array('{"a": [1, 2, 3]}', '$.a[1 to last]')
jsonb_path_query_array('{"a": [1, 2, 3]}', '$.a[last]')
jsonb_path_query_array('[1, 2, 3]', '$[1 to 5]')
jsonb_path_query_array('[1, 2, 3]', '$[5]')
jsonb_path_query_array('[1, 2, 3]', '$[-1]')
jsonb_path_query_array('1', '$[*]')
jsonb_path_query_array('1', '$[0]')
jsonb_path_query_array('{"a": 1}', '$.a / 0', '{}', true)
jsonb_path_query_array('{"a": [1, 2, 3]}', '$.a[*] ? (@ >= $lo && @ <= $hi)', '{"lo": 2, "hi": 3}')
-- metody
jsonb_path_query_first('{"a": [1, 2, 3]}', '$.a.size()')
jsonb_path_query_first('{"a": 1}', '$.a.size()')
jsonb_path_query_first('{"a": 1.5}', '$.a.floor()')
jsonb_path_query_first('{"a": 1.5}', '$.a.ceiling()')
jsonb_path_query_first('{"a": -1.5}', '$.a.floor()')
jsonb_path_query_first('{"a": -1.5}', '$.a.ceiling()')
jsonb_path_query_first('{"a": -1.5}', '$.a.abs()')
jsonb_path_query_first('{"a": "1.5"}', '$.a.double()')
jsonb_path_query_first('{"a": 1}', '$.a.type()')
jsonb_path_query_first('{"a": "x"}', '$.a.type()')
jsonb_path_query_first('{"a": true}', '$.a.boolean()')
jsonb_path_query_first('{"a": "true"}', '$.a.boolean()')
jsonb_path_query_first('{"a": 1}', '$.a.string()')
jsonb_path_query_first('{"a": "1"}', '$.a.number()')
jsonb_path_query_array('{"a": 1, "b": 2}', '$.keyvalue()')
-- arytmetyka i porównania
jsonb_path_query_first('{"a": 2}', '$.a + 3')
jsonb_path_query_first('{"a": 2}', '$.a * 3')
jsonb_path_query_first('{"a": 2}', '$.a - 3')
jsonb_path_query_first('{"a": 7}', '$.a / 2')
jsonb_path_query_first('{"a": 7}', '$.a % 2')
jsonb_path_query_first('{"a": 2}', '-$.a')
jsonb_path_query_first('{"a": 2}', '+$.a')
jsonb_path_query_first('{"a": [1, 2]}', '$.a + 1')
jsonb_path_query_first('{"a": "x"}', '$.a + 1')
jsonb_path_query_first('{"a": 1}', '($.a > 1) is unknown')
jsonb_path_query_first('{"a": "x"}', '($.a > 1) is unknown')
jsonb_path_query_first('{"a": 1}', '$.a == 1 && $.a < 2')
jsonb_path_query_first('{"a": 1}', '$.a == 1 || $.a == 2')
jsonb_path_query_first('{"a": 1}', '!($.a == 1)')
jsonb_path_query_first('{"a": "abc"}', '$.a starts with "ab"')
jsonb_path_query_first('{"a": "abc"}', '$.a like_regex "^a"')
jsonb_path_query_first('{"a": "abc"}', '$.a like_regex "^A" flag "i"')
-- strict
jsonb_path_query_array('{}', 'strict $.a')
jsonb_path_query_array('{}', 'strict $.a', '{}', true)
jsonb_path_query_array('{"a": [1, 2, 3]}', 'strict $.a[5]')
jsonb_path_query_array('{"a": [1, 2, 3]}', 'strict $.a[1 to 5]')
jsonb_path_query_array('[1, 2, 3]', 'strict $[5]')
jsonb_path_query_array('{"a": 1}', 'strict $.a.b')
jsonb_path_query_array('{"a": [1, 2]}', 'strict $.a.b')
-- błędy składni
'{}'::jsonb @? '$.'
'{}'::jsonb @? '$.a['
'{}'::jsonb @? '$.true'
'{}'::jsonb @? '$.last'
'{}'::jsonb @? '$1'
'{}'::jsonb @? ''