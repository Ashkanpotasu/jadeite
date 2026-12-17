-- Poziomy `.**{n}`, metody liczbowe i tekstowe, zapis liczb i napisów, kolejność wykonania w jsonpath (0.7.0, 19c).

-- tekst kanoniczny
'$.**{2}.a'::jsonpath::text
'$.** {1 to 3}.a'::jsonpath::text
'$.**{2 to 2}'::jsonpath::text
'$.**{0 to last}'::jsonpath::text
'$.**{1 TO LAST}'::jsonpath::text
'$.**{last}.b'::jsonpath::text
'$.**{last to 2}'::jsonpath::text
'$.**{0x10}'::jsonpath::text
'$.**{3000000000}'::jsonpath::text
'$.**{-1}'::jsonpath::text
'$.**{1,2}'::jsonpath::text
'$.**{}'::jsonpath::text
'$.bigint().integer().number().decimal()'::jsonpath::text
'$.BigInt().LOWER()'::jsonpath::text
'$.decimal(5)'::jsonpath::text
'$.decimal( +5 , -2 )'::jsonpath::text
'$.decimal(1,2,3)'::jsonpath::text
'$.decimal(1.5)'::jsonpath::text
'$.decimal("1")'::jsonpath::text
'$.lower().upper().initcap().ltrim().rtrim().btrim()'::jsonpath::text
'$.ltrim("ab").rtrim("\"").btrim("")'::jsonpath::text
'$.replace( "a" , "b" ).split_part(",",-1)'::jsonpath::text
'$.replace("a")'::jsonpath::text
'$.split_part(",","1")'::jsonpath::text
'$.lower("a")'::jsonpath::text
'$.trim()'::jsonpath::text
'$.lower.replace.split_part.bigint'::jsonpath::text
'$[1, 2 to 3,last]'::jsonpath::text
'$[1,]'::jsonpath::text
'$."a"./* komentarz */b'::jsonpath::text
'$.żółć.ключ1'::jsonpath::text
'$.a\x62c\u{64}'::jsonpath::text
'"\v\x41\z"'::jsonpath::text
'"😀"'::jsonpath::text
'"\ud83d"'::jsonpath::text
'"\ude00"'::jsonpath::text
'"\xg1"'::jsonpath::text
'0x1F + 0b101 - 0o17'::jsonpath::text
'1_000.5_0 * .5'::jsonpath::text
'1_'::jsonpath::text
'1__0'::jsonpath::text
'0123'::jsonpath::text
'12abc'::jsonpath::text
'1.type()'::jsonpath::text
'1..type()'::jsonpath::text
'(1).type()'::jsonpath::text
'(-1).abs()'::jsonpath::text
'-(+1)'::jsonpath::text
'- $.a - -2'::jsonpath::text
'last'::jsonpath::text
'@'::jsonpath::text
'$[@]'::jsonpath::text
'$ ? (last > 1)'::jsonpath::text
'$[last ? (@ > last)]'::jsonpath::text
'$ ? (@ like_regex "a" flag "smi")'::jsonpath::text
'$ ? (@ like_regex "a" flag "xq")'::jsonpath::text
'$ ? (@ like_regex "a" flag "x")'::jsonpath::text
'$ ? (@ like_regex "a" flag "g")'::jsonpath::text
'$ ? (@ like_regex "(a")'::jsonpath::text
'$ ? (@ starts with @.a)'::jsonpath::text
'$ ? (@ STARTS WITH $x)'::jsonpath::text
'$ ? (@.a)'::jsonpath::text
'($.a > 1) + 1'::jsonpath::text
'(!($.a > 1)) == true'::jsonpath::text
'($.a > 1).type()'::jsonpath::text
'1 < 2 < 3'::jsonpath::text
'$.and.or.not'::jsonpath::text
'TRUE'::jsonpath::text
'STRICT $.a'::jsonpath::text
''::jsonpath::text
'strict'::jsonpath::text

-- poziomy
jsonb_path_query_array('{"a": {"b": [1, {"c": 2}]}, "d": 3}', '$.**')
jsonb_path_query_array('{"a": {"b": [1, {"c": 2}]}, "d": 3}', '$.**{0}')
jsonb_path_query_array('{"a": {"b": [1, {"c": 2}]}, "d": 3}', '$.**{1}')
jsonb_path_query_array('{"a": {"b": [1, {"c": 2}]}, "d": 3}', '$.**{2 to 3}')
jsonb_path_query_array('{"a": {"b": [1, {"c": 2}]}, "d": 3}', '$.**{2 to last}')
jsonb_path_query_array('{"a": {"b": [1, {"c": 2}]}, "d": 3}', '$.**{last}')
jsonb_path_query_array('{"a": {"b": [1, {"c": 2}]}, "d": 3}', '$.**{3 to 2}')
jsonb_path_query_array('{"a": {"b": [1, {"c": 2}]}, "d": 3}', '$.**{last to 2}')
jsonb_path_query_array('{"a": [], "b": {}, "c": null}', '$.**{last}')
jsonb_path_query_array('5', '$.**{last}')
jsonb_path_query_array('5', '$.**{0 to 1}')
jsonb_path_query_array('{"a": {"b": 1}}', 'strict $.**.b')
jsonb_path_query_array('{"a": {"b": 1}}', 'strict $.**{1}.x')
jsonb_path_query_array('{"a": {"b": 1}}', 'strict $.**.b.c[5]')
jsonb_path_query_array('{"a": {"b": 1}}', 'strict $.**.size()')
jsonb_path_query_array('{"a": {"b": 1}}', 'strict $.**.keyvalue().key')
jsonb_path_query_array('[[1], [2]]', '$.**{1} ? (@[0] > 1)')

-- rozwijanie tablic tylko o jeden poziom
jsonb_path_query_array('[[{"a": 1}], {"a": 2}]', '$.a')
jsonb_path_query_array('[[{"a": 1}], {"a": 2}]', '$.*')
jsonb_path_query_array('[[{"a": 1}], {"a": 2}]', '$[*].a')
jsonb_path_query_array('[[1], 2]', '$.abs()')
jsonb_path_query_array('[[1], 2]', '$ ? (@ > 0)')

-- lista indeksów
jsonb_path_query_array('[10, 11, 12, 13]', '$[0, 2 to last, 1]')
jsonb_path_query_array('[10, 11, 12, 13]', '$[7, 0]')
jsonb_path_query_array('[10, 11, 12, 13]', 'strict $[0, 7]')
jsonb_path_query_array('[10, 11, 12, 13]', 'strict $[0, 7]', '{}', true)
jsonb_path_query_array('[10, 11]', '$[10000000000]')
jsonb_path_query_array('[10, 11]', '$["a"]')
jsonb_path_query_array('[10, 11]', '$[1.9, -0.5]')
jsonb_path_query_array('[[1, 2, 3], 5]', '$[0][last, last - 1]')

-- liczby
jsonb_path_query_array('["12", 1.5, -2.5, " 7 "]', '$.bigint()')
jsonb_path_query_array('["12", 1.5, -2.5, " 7 "]', '$.integer()')
jsonb_path_query_array('3000000000', '$.bigint()')
jsonb_path_query_array('3000000000', '$.integer()')
jsonb_path_query_array('"3000000000"', '$.integer()')
jsonb_path_query_array('"1.5"', '$.integer()')
jsonb_path_query_array('9223372036854775808', '$.bigint()')
jsonb_path_query_array('true', '$.bigint()')
jsonb_path_query_array('{}', '$.integer()')
jsonb_path_query_array('"x"', '$.bigint()', '{}', true)
jsonb_path_query_array('1234.5678', '$.decimal()')
jsonb_path_query_array('1234.5678', '$.decimal(6)')
jsonb_path_query_array('1234.5678', '$.decimal(6, 2)')
jsonb_path_query_array('1234.5678', '$.decimal(6, 3)')
jsonb_path_query_array('1234.5678', '$.decimal(2, -2)')
jsonb_path_query_array('1234.5678', '$.decimal(1, -2)')
jsonb_path_query_array('0.00123', '$.decimal(2, 4)')
jsonb_path_query_array('"12.50"', '$.decimal(4, 1)')
jsonb_path_query_array('"abc"', '$.decimal(4, 1)')
jsonb_path_query_array('"NaN"', '$.decimal()')
jsonb_path_query_array('1', '$.decimal(0)')
jsonb_path_query_array('1', '$.decimal(1001)')
jsonb_path_query_array('1', '$.decimal(5, 1001)')
jsonb_path_query_array('1', '$.decimal(5, -1001)')
jsonb_path_query_array('1', '$.decimal(10000000000)')
jsonb_path_query_array('1', '$.decimal(0)', '{}', true)
jsonb_path_query_array('["1e3", " 2.50 "]', '$.number()')
jsonb_path_query_array('"inf"', '$.number()')
jsonb_path_query_array('null', '$.number()')
jsonb_path_query_array('[1.234567890123456789012345, "1.234567890123456789012345"]', '$.double()')
jsonb_path_query_array('"1e400"', '$.double()')
jsonb_path_query_array('1e400', '$.double()')
jsonb_path_query_array('1e-400', '$.double()')
jsonb_path_query_array('"-Infinity"', '$.double()')
jsonb_path_query_array('"a"', '$.double()')
jsonb_path_query_array('false', '$.double()')
jsonb_path_query_array('"1"', '$.abs()')
jsonb_path_query_array('[-1.5, 1.5, -2, -0.0]', '$.ceiling()')
jsonb_path_query_array('[-1.5, 1.5, -2, -0.0]', '$.floor()')
jsonb_path_query_array('["a", 1]', '-$[*]')
jsonb_path_query_array('{"a": [1, 2]}', '-$.a')

-- boolean i string
jsonb_path_query_array('[1, 0, -5, "t", "OFF", "yes", true]', '$.boolean()')
jsonb_path_query_array('1.0', '$.boolean()')
jsonb_path_query_array('3000000000', '$.boolean()')
jsonb_path_query_array('" true"', '$.boolean()')
jsonb_path_query_array('"o"', '$.boolean()')
jsonb_path_query_array('null', '$.boolean()')
jsonb_path_query_array('[1.50, true, "a"]', '$.string()')
jsonb_path_query_array('null', '$.string()')
jsonb_path_query_array('[{}]', '$.string()')
jsonb_path_query_array('"2026-12-17"', '$.date().string()')
jsonb_path_query_array('[1, 2]', 'strict $[*].size()')
jsonb_path_query_array('1', '$.keyvalue()')

-- tekst
jsonb_path_query_array('["AbC dE", "ŻÓŁĆ"]', '$.lower()')
jsonb_path_query_array('["AbC dE", "żółć"]', '$.upper()')
jsonb_path_query_array('["heLLo wORLD", "a1b c-d_e"]', '$.initcap()')
jsonb_path_query_array('"  ab  "', '$.ltrim()')
jsonb_path_query_array('"  ab  "', '$.rtrim()')
jsonb_path_query_array('"  ab  "', '$.btrim()')
jsonb_path_query_array('"\t ab\n"', '$.btrim()')
jsonb_path_query_array('"xyabyx"', '$.ltrim("xy")')
jsonb_path_query_array('"xyabyx"', '$.rtrim("xy")')
jsonb_path_query_array('"xyabyx"', '$.btrim("")')
jsonb_path_query_array('"aXbXc"', '$.replace("X", "--")')
jsonb_path_query_array('"aXbXc"', '$.replace("", "-")')
jsonb_path_query_array('"a,b,c"', '$.split_part(",", 2)')
jsonb_path_query_array('"a,b,c"', '$.split_part(",", -1)')
jsonb_path_query_array('"a,b,c"', '$.split_part(",", 9)')
jsonb_path_query_array('"a,b,c"', '$.split_part(",", 0)')
jsonb_path_query_array('"a,b,c"', '$.split_part(",", 3000000000)')
jsonb_path_query_array('"a,b,c"', '$.split_part("", 1)')
jsonb_path_query_array('1', '$.lower()')
jsonb_path_query_array('null', '$.btrim()')
jsonb_path_query_array('1', '$.replace("a", "b")', '{}', true)
jsonb_path_query_array('["a", "B"]', '$[*] ? (@.upper() == "B")')
jsonb_path_query_array('"2026-12-17"', '$.date().lower()')

-- kolejność wykonania: co zostaje przed błędem i kiedy wystarcza pierwszy element
jsonb_path_query_array('[1, "x", 2]', '$[*].double().abs()', '{}', true)
jsonb_path_query_array('[{"a": 1}, {"b": 2}]', 'strict $[*].a.abs()', '{}', true)
jsonb_path_exists('[1, "x"]', '$[*].double().abs()')
jsonb_path_exists('["x", 1]', '$[*].double().abs()')
jsonb_path_exists('[1, "x"]', 'strict $[*].double().abs()')
jsonb_path_exists('[1, "x"]', 'strict $[*].double().abs()', '{}', true)
'["1", 2]'::jsonb @? '-$[*]'
'["1"]'::jsonb @? '-$[*]'
'[1]'::jsonb @? '$[10000000000]'
jsonb_path_query_array('[[1, "x"], ["x"]]', '$[*] ? (exists (@[*].double()))')

-- warunki w trybie strict i like_regex
jsonb_path_query_array('["abc", "abd", null, 1]', 'strict $ ? (@[*] starts with "ab")')
jsonb_path_query_array('["abc", "abd", null, 1]', 'strict $ ? ((@[*] starts with "ab") is unknown)')
jsonb_path_query_array('["abc", "abd", null, 1]', 'lax $ ? (@[*] starts with "ab")')
jsonb_path_query_array('["ab\ncd", "abcd", "x\nab"]', '$[*] ? (@ like_regex "^ab.*d")')
jsonb_path_query_array('["ab\ncd", "abcd", "x\nab"]', '$[*] ? (@ like_regex "^ab.*d" flag "s")')
jsonb_path_query_array('["ab\ncd", "abcd", "x\nab"]', '$[*] ? (@ like_regex "^AB" flag "im")')
jsonb_path_query_array('["a.b", "axb", "A.B", "***=a"]', '$[*] ? (@ like_regex "a.b" flag "iq")')
jsonb_path_query_array('["a.b", "axb", "A.B", "***=a"]', '$[*] ? (@ like_regex "***=a" flag "q")')
jsonb_path_query_array('["ab\ncd"]', '$[*] ? (@ like_regex "b[^x]c")')
jsonb_path_query_array('1', '$ ? (@ < $x)', '[1]')

-- te same litery trybu końca linii w funkcjach regexp_*
regexp_replace(E'ab\ncd', '.+', 'x', 'p')
regexp_replace(E'ab\ncd', '^c', 'x', 'p')
regexp_replace(E'ab\ncd', '^c', 'x', 'm')
regexp_replace(E'ab\ncd', '.+', 'x', 'ns')
regexp_replace(E'ab\ncd', '^c', 'x', 'pw')
regexp_replace(E'ab\ncd', '(?p).+', 'x')
regexp_replace(E'ab\ncd', '(?m)^c', 'x')
regexp_replace('ab', 'a b', 'x', 'xt')

-- null w porównaniach
jsonb_path_query_array('[null, 1, {}]', '$[*] <= null')
jsonb_path_query_first('null', '$ <= null')
jsonb_path_query_first('null', '$ < null')
jsonb_path_query_first('{}', '$ != null')
'{"a": null}'::jsonb @@ '$.a >= null'
