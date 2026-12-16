-- Metody dat i czasu w jsonpath (0.6.0, 18m).

-- tekst kanoniczny
'$.a.datetime()'::jsonpath::text
'$.a.datetime("yyyy-mm-dd")'::jsonpath::text
'$.a.datetime("yyyy \"T\" x")'::jsonpath::text
'$.date().time().time(3).time_tz(0).timestamp( 6 ).timestamp_tz()'::jsonpath::text
'$.date.time.datetime.time_tz.timestamp.timestamp_tz'::jsonpath::text
'$.datetime(1)'::jsonpath::text
'$.datetime($x)'::jsonpath::text
'$.date(1)'::jsonpath::text
'$.time(-1)'::jsonpath::text
'$.time(1.5)'::jsonpath::text
'$.time("3")'::jsonpath::text
'$.time(03)'::jsonpath::text

-- rozpoznane wzorce ISO
jsonb_path_query_array('["2026-12-16", "12:34:56", "12:34:56.789", "12:34:56+02", "12:34:56.5-03:30"]', '$[*].datetime()')
jsonb_path_query_array('["2026-12-16", "12:34:56", "12:34:56.789", "12:34:56+02", "12:34:56.5-03:30"]', '$[*].datetime().type()')
jsonb_path_query_array('["2026-12-16 12:34:56", "2026-12-16T12:34:56.789", "2026-12-16 12:34:56+02", "2026-12-16T12:34:56.5-03:30"]', '$.datetime()')
jsonb_path_query_array('["2026-12-16 12:34:56", "2026-12-16T12:34:56.789", "2026-12-16 12:34:56+02", "2026-12-16T12:34:56.5-03:30"]', '$.datetime().type()')
jsonb_path_query_first('"2026-12-16 12:34:56Z"', '$.datetime()')
jsonb_path_query_first('"2026-12-16 12:34:56 EST"', '$.datetime()')
jsonb_path_query_first('"2026-12-16 12:34:56EST"', '$.datetime()')
jsonb_path_query_first('"2026-12-16 12:34"', '$.datetime()')
jsonb_path_query_first('"2026-2-3"', '$.datetime()')
jsonb_path_query_first('"2026-02-30"', '$.datetime()')
jsonb_path_query_first('"abc"', '$.datetime()')
jsonb_path_query_first('"abc"', '$.datetime()', '{}', true)
jsonb_path_query_first('""', '$.datetime()')
jsonb_path_query_first('"2026-12-16  "', '$.datetime()')
jsonb_path_query_first('" 2026-12-16"', '$.datetime()')
jsonb_path_query_first('12', '$.datetime()')
jsonb_path_query_first('null', '$.date()')
jsonb_path_query_first('{}', '$.time()')
jsonb_path_query_first('["2026-12-16"]', 'strict $.datetime()')
jsonb_path_query_first('[]', '$.datetime()')

-- wzorzec
jsonb_path_query_first('"16.12.2026"', '$.datetime("dd.mm.yyyy")')
jsonb_path_query_first('"16.12.2026"', '$.datetime("dd-mm-yyyy")')
jsonb_path_query_first('"16.12.2026"', '$.datetime("dd.mm")')
jsonb_path_query_first('"16.12"', '$.datetime("dd.mm.yyyy")')
jsonb_path_query_first('"16 12 2026"', '$.datetime("dd mm yyyy")')
jsonb_path_query_first('"16  12 2026"', '$.datetime("dd mm yyyy")')
jsonb_path_query_first('"16x12"', '$.datetime("ddxmm")')
jsonb_path_exists('"16x12"', '$.datetime("ddxmm")', '{}', true)
jsonb_path_query_first('"2026x12"', '$.datetime("yyyy\"x\"mm")')
jsonb_path_query_first('"2026y12"', '$.datetime("yyyy\"x\"mm")')
jsonb_path_query_first('"12:34"', '$.datetime("HH24:MI")')
jsonb_path_query_first('"12:34"', '$.datetime("HH24:MI").type()')
jsonb_path_query_first('"02:34 PM"', '$.datetime("HH12:MI PM")')
jsonb_path_query_first('"14:34 PM"', '$.datetime("HH12:MI PM")')
jsonb_path_query_first('"25:00"', '$.datetime("HH24:MI")')
jsonb_path_query_first('"12:34 +5"', '$.datetime("HH24:MI TZH")')
jsonb_path_query_first('"12:34 +05:20"', '$.datetime("HH24:MI TZH:TZM")')
jsonb_path_query_first('"12:34 -05:20"', '$.datetime("HH24:MI TZH:TZM").type()')
jsonb_path_query_first('"2026-12-16 12:34 +05:20"', '$.datetime("yyyy-mm-dd HH24:MI TZH:TZM")')
jsonb_path_query_first('"2026-12-16 +05"', '$.datetime("yyyy-mm-dd TZH")')
jsonb_path_query_first('"+05"', '$.datetime("TZH")')
jsonb_path_query_first('""', '$.datetime("")')
jsonb_path_query_first('"12:34:56.789"', '$.datetime("HH24:MI:SS.FF1")')
jsonb_path_query_first('"12:34:56.789"', '$.datetime("HH24:MI:SS.FF3")')
jsonb_path_query_first('"12:34:56.789"', '$.datetime("HH24:MI:SS.MS")')
jsonb_path_query_first('"45296"', '$.datetime("SSSS")')
jsonb_path_query_first('"16 Dec 2026"', '$.datetime("dd Mon yyyy")')
jsonb_path_query_first('"2026-350"', '$.datetime("yyyy-ddd")')

-- zamiany bez strefy
jsonb_path_query_array('["2026-12-16", "2026-12-16 12:34:56"]', '$.date()')
jsonb_path_query_first('"12:34:56"', '$.date()')
jsonb_path_query_first('"abc"', '$.date()')
jsonb_path_query_first('"2026-12-16 12:34:56+02"', '$.date()')
jsonb_path_exists('"2026-12-16 12:34:56+02"', '$.date()', '{}', true)
jsonb_path_query_array('["12:34:56.789", "2026-12-16 12:34:56"]', '$.time()')
jsonb_path_query_first('"2026-12-16"', '$.time()')
jsonb_path_query_first('"12:34:56+02"', '$.time()')
jsonb_path_query_first('"2026-12-16 12:34:56+02"', '$.time()')
jsonb_path_query_first('"12:34:56+02"', '$.time_tz()')
jsonb_path_query_first('"12:34:56"', '$.time_tz()')
jsonb_path_query_first('"2026-12-16"', '$.time_tz()')
jsonb_path_query_first('"2026-12-16 12:34:56"', '$.time_tz()')
jsonb_path_query_first('"2026-12-16 12:34:56+02"', '$.time_tz()')
jsonb_path_query_array('["2026-12-16", "2026-12-16 12:34:56.789"]', '$.timestamp()')
jsonb_path_query_first('"12:34:56"', '$.timestamp()')
jsonb_path_query_first('"2026-12-16 12:34:56+02"', '$.timestamp()')
jsonb_path_query_first('"2026-12-16 12:34:56+02"', '$.timestamp_tz()')
jsonb_path_query_first('"2026-12-16"', '$.timestamp_tz()')
jsonb_path_query_first('"2026-12-16 12:34:56"', '$.timestamp_tz()')
jsonb_path_query_first('"12:34:56+02"', '$.timestamp_tz()')

-- precyzja
jsonb_path_query_first('"12:34:56.789"', '$.time(0)')
jsonb_path_query_first('"12:34:56.789"', '$.time(2)')
jsonb_path_query_first('"12:34:56.789"', '$.time(10)')
jsonb_path_query_first('"12:34:56.789"', '$.time(12345678901)')
jsonb_path_query_first('"23:59:59.9"', '$.time(0)')
jsonb_path_query_first('"12:34:56.789+01"', '$.time_tz(1)')
jsonb_path_query_first('"2026-12-31 23:59:59.96"', '$.timestamp(1)')
jsonb_path_query_first('"2026-12-31 23:59:59.96+01"', '$.timestamp_tz(1)')
jsonb_path_query_first('"abc"', '$.time(2)')

-- inne metody i działania na datach
jsonb_path_query_first('"2026-12-16 12:34:56+02"', '$.datetime().string()')
jsonb_path_query_first('"2026-12-16"', '$.datetime().size()')
jsonb_path_query_first('"2026-12-16"', '$.datetime() + 1')
jsonb_path_match('"2026-12-16"', '$.datetime() starts with "2026"')
jsonb_path_match('"2026-12-16"', '$.datetime() like_regex "2026"')
jsonb_path_query_first('"2026-12-16"', '$.datetime().date()')

-- porównania
jsonb_path_match('["2026-12-16", "2026-12-17"]', '$[0].datetime() < $[1].datetime()')
jsonb_path_match('["2026-12-16", "2026-12-16 00:00:00"]', '$[0].datetime() == $[1].datetime()')
jsonb_path_match('["2026-12-16 12:00:00+00", "2026-12-16 14:00:00+02"]', '$[0].datetime() == $[1].datetime()')
jsonb_path_match('["2026-12-16", "2026-12-16 12:00:00+00"]', '$[0].datetime() < $[1].datetime()')
jsonb_path_exists('{"a": "2026-12-16", "b": "2026-12-16 12:00:00+00"}', '$ ? (@.a.datetime() < @.b.datetime())', '{}', true)
jsonb_path_match('["12:00:00", "12:00:00+00"]', '$[0].datetime() < $[1].datetime()')
jsonb_path_match('["12:00:00+00", "14:00:00+02"]', '$[0].datetime() == $[1].datetime()')
jsonb_path_match('["12:00:00+00", "14:00:00+02"]', '$[0].datetime() > $[1].datetime()')
jsonb_path_match('["2026-12-16", "12:00:00"]', '$[0].datetime() < $[1].datetime()')
jsonb_path_match('"2026-12-16"', '$.datetime() == null')
jsonb_path_match('"2026-12-16"', '$.datetime() != null')
jsonb_path_match('"2026-12-16"', '$.datetime() == "2026-12-16"')
jsonb_path_query_array('["2026-12-15", "2026-12-16", "x", 5, "2026-12-17"]', '$[*] ? (@.datetime() >= "16.12.2026".datetime("dd.mm.yyyy"))')
'["2026-12-15", "2026-12-17"]'::jsonb @? '$[*] ? (@.date() > "2026-12-16".date())'
'["2026-12-15", "2026-12-17"]'::jsonb @@ '$[*].date() > "2026-12-17".date()'
'"2026-12-16"'::jsonb @@ '$.datetime() < "2026-12-16 12:00:00+00".datetime()'

-- timezone: UTC
jsonb_path_query_first_tz('"2026-12-16 23:34:56-02"', '$.date()')
jsonb_path_query_first_tz('"2026-12-16 23:34:56"', '$.timestamp_tz()')

-- timezone: Europe/Warsaw
jsonb_path_query_first_tz('"2026-12-16 23:34:56-02"', '$.date()')
jsonb_path_query_first_tz('"2026-12-16 23:34:56-02"', '$.time()')
jsonb_path_query_first_tz('"23:34:56-02"', '$.time()')
jsonb_path_query_first_tz('"2026-12-16 23:34:56-02"', '$.time_tz()')
jsonb_path_query_first('"2026-12-16 23:34:56-02"', '$.time_tz()')
jsonb_path_query_first_tz('"2026-12-16 23:34:56-02"', '$.timestamp()')
jsonb_path_query_first_tz('"2026-12-16 23:34:56-02"', '$.timestamp_tz()')
jsonb_path_query_first_tz('"2026-12-16"', '$.timestamp_tz()')
jsonb_path_query_first_tz('"2026-07-16"', '$.timestamp_tz()')
jsonb_path_query_first_tz('"2026-03-29 02:30:00"', '$.timestamp_tz()')
jsonb_path_query_first_tz('"2026-10-25 02:30:00"', '$.timestamp_tz()')
jsonb_path_query_first_tz('"12:34:56"', '$.date()')
jsonb_path_query_first_tz('"2026-12-16 12:34:56"', '$.time_tz()')
jsonb_path_query_array_tz('["2026-12-16", "2026-12-15 23:30:00+00", "2026-12-15 22:30:00+00"]', '$[*] ? (@.datetime() >= "2026-12-16".datetime())')
jsonb_path_match_tz('["2026-12-16 00:00:00", "2026-12-15 23:00:00+00"]', '$[0].datetime() == $[1].datetime()')
jsonb_path_exists_tz('{"a": "2026-12-16", "b": "2026-12-16 12:00:00+00"}', '$ ? (@.a.datetime() < @.b.datetime())')
jsonb_path_match_tz('["2026-12-16", "12:00:00"]', '$[0].datetime() < $[1].datetime()')
jsonb_path_query_first('"2026-12-16 12:34:56+05"', '$.datetime()')

-- timezone: Asia/Kolkata
jsonb_path_query_first_tz('"12:34:56"', '$.time_tz()')
jsonb_path_match_tz('["12:00:00", "06:30:00+00"]', '$[0].datetime() == $[1].datetime()')
jsonb_path_match_tz('["12:00:00", "06:30:00+00"]', '$[0].datetime() < $[1].datetime()')
jsonb_path_query_first_tz('"2026-12-16"', '$.timestamp_tz()')
