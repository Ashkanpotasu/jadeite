-- Godzina ze strefą, timetz (0.12.0, 24f).
-- timezone: Asia/Kolkata
'10:00'::timetz
'10:00+02'::timetz
'10:00 +02'::timetz
'10:00:01.123456+02'::timetz
'10:00+02:30'::timetz
'10:00+02:30:15'::timetz
'10:00-0330'::timetz
'10:00Z'::timetz
'10:00 UTC'::timetz
'10:00 EST'::timetz
'10:00 Europe/Warsaw'::timetz
'2026-07-01 10:00 Europe/Warsaw'::timetz
'2026-01-01 10:00 Europe/Warsaw'::timetz
'2026-07-01 10:00'::timetz
'2026-07-01'::timetz
'24:00+00'::timetz
'24:00:01+00'::timetz
'25:00+00'::timetz
'10:60+00'::timetz
'10:00+15:59'::timetz
'10:00+16'::timetz
'10'::timetz
''::timetz
'x'::timetz
'10:00+'::timetz
'T10:00+02'::timetz
'10:00+02 x'::timetz
'2026-07-01 10:00'::time
'2026-07-01 10:00+02'::time
'2026-07-01'::time
'10:00+02'::time
timetz '10:00+02'::text
timetz '10:00+02'::time
timetz '10:00+02'::timetz(0)
timetz '10:00+02'::timetz(2)
timetz '10:00+02' + interval '15:30'
timetz '10:00+02' - interval '1 day 01:00'
interval '1 month 2 hours' + timetz '10:00+02'
date '2026-07-01' + timetz '10:00+02'
timetz '10:00+02' + date '2026-01-01'
timetz '10:00+02' AT TIME ZONE 'UTC'
timetz '10:00+02' AT TIME ZONE '+03'
timetz '10:00+02' AT TIME ZONE interval '-04:30'
timetz '10:00+02' AT LOCAL
timezone('EST', timetz '10:00+02')
to_json(timetz '10:00+02')
timetz '10:00+02' = time '10:00'
timetz '10:00+02' < time '10:00'
extract(hour from timetz '10:00+02')
extract(minute from timetz '10:00+02')
extract(second from timetz '10:00+02')
extract(milliseconds from timetz '10:00+02')
extract(microseconds from timetz '10:00+02')
extract(epoch from timetz '10:00+02')
extract(timezone from timetz '10:00+02')
extract(timezone_hour from timetz '10:00+02')
extract(timezone_minute from timetz '10:00+02')
extract(day from timetz '10:00+02')
extract(dow from timetz '10:00+02')
extract(foo from timetz '10:00+02')
date_part('epoch', timetz '10:00+02')
timetz '10:30:15.678-03:30'::text
timetz '10:30:15.678-03:30'::time
timetz '10:30:15.678-03:30'::timetz(0)
timetz '10:30:15.678-03:30'::timetz(2)
timetz '10:30:15.678-03:30' + interval '15:30'
timetz '10:30:15.678-03:30' - interval '1 day 01:00'
interval '1 month 2 hours' + timetz '10:30:15.678-03:30'
date '2026-07-01' + timetz '10:30:15.678-03:30'
timetz '10:30:15.678-03:30' + date '2026-01-01'
timetz '10:30:15.678-03:30' AT TIME ZONE 'UTC'
timetz '10:30:15.678-03:30' AT TIME ZONE '+03'
timetz '10:30:15.678-03:30' AT TIME ZONE interval '-04:30'
timetz '10:30:15.678-03:30' AT LOCAL
timezone('EST', timetz '10:30:15.678-03:30')
to_json(timetz '10:30:15.678-03:30')
timetz '10:30:15.678-03:30' = time '10:00'
timetz '10:30:15.678-03:30' < time '10:00'
extract(hour from timetz '10:30:15.678-03:30')
extract(minute from timetz '10:30:15.678-03:30')
extract(second from timetz '10:30:15.678-03:30')
extract(milliseconds from timetz '10:30:15.678-03:30')
extract(microseconds from timetz '10:30:15.678-03:30')
extract(epoch from timetz '10:30:15.678-03:30')
extract(timezone from timetz '10:30:15.678-03:30')
extract(timezone_hour from timetz '10:30:15.678-03:30')
extract(timezone_minute from timetz '10:30:15.678-03:30')
extract(day from timetz '10:30:15.678-03:30')
extract(dow from timetz '10:30:15.678-03:30')
extract(foo from timetz '10:30:15.678-03:30')
date_part('epoch', timetz '10:30:15.678-03:30')
timetz '24:00+00'::text
timetz '24:00+00'::time
timetz '24:00+00'::timetz(0)
timetz '24:00+00'::timetz(2)
timetz '24:00+00' + interval '15:30'
timetz '24:00+00' - interval '1 day 01:00'
interval '1 month 2 hours' + timetz '24:00+00'
date '2026-07-01' + timetz '24:00+00'
timetz '24:00+00' + date '2026-01-01'
timetz '24:00+00' AT TIME ZONE 'UTC'
timetz '24:00+00' AT TIME ZONE '+03'
timetz '24:00+00' AT TIME ZONE interval '-04:30'
timetz '24:00+00' AT LOCAL
timezone('EST', timetz '24:00+00')
to_json(timetz '24:00+00')
timetz '24:00+00' = time '10:00'
timetz '24:00+00' < time '10:00'
extract(hour from timetz '24:00+00')
extract(minute from timetz '24:00+00')
extract(second from timetz '24:00+00')
extract(milliseconds from timetz '24:00+00')
extract(microseconds from timetz '24:00+00')
extract(epoch from timetz '24:00+00')
extract(timezone from timetz '24:00+00')
extract(timezone_hour from timetz '24:00+00')
extract(timezone_minute from timetz '24:00+00')
extract(day from timetz '24:00+00')
extract(dow from timetz '24:00+00')
extract(foo from timetz '24:00+00')
date_part('epoch', timetz '24:00+00')
timetz '00:00+05:30'::text
timetz '00:00+05:30'::time
timetz '00:00+05:30'::timetz(0)
timetz '00:00+05:30'::timetz(2)
timetz '00:00+05:30' + interval '15:30'
timetz '00:00+05:30' - interval '1 day 01:00'
interval '1 month 2 hours' + timetz '00:00+05:30'
date '2026-07-01' + timetz '00:00+05:30'
timetz '00:00+05:30' + date '2026-01-01'
timetz '00:00+05:30' AT TIME ZONE 'UTC'
timetz '00:00+05:30' AT TIME ZONE '+03'
timetz '00:00+05:30' AT TIME ZONE interval '-04:30'
timetz '00:00+05:30' AT LOCAL
timezone('EST', timetz '00:00+05:30')
to_json(timetz '00:00+05:30')
timetz '00:00+05:30' = time '10:00'
timetz '00:00+05:30' < time '10:00'
extract(hour from timetz '00:00+05:30')
extract(minute from timetz '00:00+05:30')
extract(second from timetz '00:00+05:30')
extract(milliseconds from timetz '00:00+05:30')
extract(microseconds from timetz '00:00+05:30')
extract(epoch from timetz '00:00+05:30')
extract(timezone from timetz '00:00+05:30')
extract(timezone_hour from timetz '00:00+05:30')
extract(timezone_minute from timetz '00:00+05:30')
extract(day from timetz '00:00+05:30')
extract(dow from timetz '00:00+05:30')
extract(foo from timetz '00:00+05:30')
date_part('epoch', timetz '00:00+05:30')
ROW(timetz '10:00+02' < '10:00+02', timetz '10:00+02' = '10:00+02', timetz '10:00+02' > '10:00+02')::text
ROW(timetz '10:00+02' < '08:00+00', timetz '10:00+02' = '08:00+00', timetz '10:00+02' > '08:00+00')::text
ROW(timetz '10:00+02' < '09:00+00', timetz '10:00+02' = '09:00+00', timetz '10:00+02' > '09:00+00')::text
ROW(timetz '10:00+02' < '13:30+05:30', timetz '10:00+02' = '13:30+05:30', timetz '10:00+02' > '13:30+05:30')::text
ROW(timetz '08:00+00' < '10:00+02', timetz '08:00+00' = '10:00+02', timetz '08:00+00' > '10:00+02')::text
ROW(timetz '08:00+00' < '08:00+00', timetz '08:00+00' = '08:00+00', timetz '08:00+00' > '08:00+00')::text
ROW(timetz '08:00+00' < '09:00+00', timetz '08:00+00' = '09:00+00', timetz '08:00+00' > '09:00+00')::text
ROW(timetz '08:00+00' < '13:30+05:30', timetz '08:00+00' = '13:30+05:30', timetz '08:00+00' > '13:30+05:30')::text
ROW(timetz '09:00+00' < '10:00+02', timetz '09:00+00' = '10:00+02', timetz '09:00+00' > '10:00+02')::text
ROW(timetz '09:00+00' < '08:00+00', timetz '09:00+00' = '08:00+00', timetz '09:00+00' > '08:00+00')::text
ROW(timetz '09:00+00' < '09:00+00', timetz '09:00+00' = '09:00+00', timetz '09:00+00' > '09:00+00')::text
ROW(timetz '09:00+00' < '13:30+05:30', timetz '09:00+00' = '13:30+05:30', timetz '09:00+00' > '13:30+05:30')::text
ROW(timetz '13:30+05:30' < '10:00+02', timetz '13:30+05:30' = '10:00+02', timetz '13:30+05:30' > '10:00+02')::text
ROW(timetz '13:30+05:30' < '08:00+00', timetz '13:30+05:30' = '08:00+00', timetz '13:30+05:30' > '08:00+00')::text
ROW(timetz '13:30+05:30' < '09:00+00', timetz '13:30+05:30' = '09:00+00', timetz '13:30+05:30' > '09:00+00')::text
ROW(timetz '13:30+05:30' < '13:30+05:30', timetz '13:30+05:30' = '13:30+05:30', timetz '13:30+05:30' > '13:30+05:30')::text
time '10:00'::timetz
time '10:00' = timetz '10:00+05:30'
time '10:00' AT TIME ZONE 'UTC'
time '10:00' AT LOCAL
timestamptz '2026-01-01 20:00+00'::timetz
timestamp '2026-01-01 20:00'::timetz
date '2026-01-01'::timetz
interval '1 hour'::timetz
timetz '10:00+02'::interval
timetz '10:00+02'::timestamptz
timetz '10:00+02' - timetz '09:00+02'
timetz '10:00+02' - time '09:00'
timetz '10:00+02' + timestamp '2026-01-01'
timetz '10:00+02' + 1
timetz(0) '10:00:00.5+02'
'10:00:00.5+02'::time(0) with time zone
timetz('10:00+02')
pg_typeof(current_time)
pg_typeof(current_time(2))
current_time = now()::timetz
current_time(0) = now()::timetz(0)
pg_typeof(timetz '10:00+02' + interval '1 h')
pg_typeof(date '2026-01-01' + timetz '10:00+02')
greatest(timetz '10:00+02', '09:00+00')
coalesce(time '10:00', timetz '10:00+02')
(timetz '10:00+02', timetz '12:00+02') OVERLAPS (timetz '11:00+02', timetz '13:00+02')
(timetz '10:00+02', timetz '12:00+02') OVERLAPS (timetz '10:00+00', timetz '13:00+00')
(timetz '10:00+02', interval '2 h') OVERLAPS (timetz '11:00+02', interval '1 h')
to_char(timetz '10:00+02', 'HH24')
date_trunc('hour', timetz '10:30+02')
'{10:00+02,NULL}'::timetz[]
(SELECT max(x)::text || min(x)::text FROM unnest('{10:00+02,09:00+00}'::timetz[]) x)
(SELECT sum(x) FROM unnest('{10:00+02}'::timetz[]) x)
(SELECT array_agg(x ORDER BY x) FROM unnest('{10:00+02,08:00+00,09:00+00,08:00-01,13:30+05:30}'::timetz[]) x)
timetz '10:00+02' BETWEEN '07:00+00' AND '09:00+00'
timetz '10:00+02' IN ('08:00+00', '10:00+02')
JSON_VALUE('"10:00:00+02"', '$.time_tz()' RETURNING timetz)
JSON_VALUE('"10:00:00+02"', '$' RETURNING timetz)
jsonb_build_object('a', timetz '10:00+02')
concat(timetz '10:00+02')
timetz '10:00+02' || 'x'
