-- Pełne strefy czasowe (0.6.0): AT TIME ZONE, nazwy w literałach, skróty zależne od daty, zapis POSIX. Wyniki liczy zadanie CI `postgres`.
-- chwila -> czas na zegarze
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'Europe/Warsaw'
timestamptz '2024-01-01 12:00+00' AT TIME ZONE 'Europe/Warsaw'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'europe/WARSAW'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'America/New_York'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'Asia/Kolkata'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'Australia/Lord_Howe'
timestamptz '2024-01-01 12:00+00' AT TIME ZONE 'Australia/Sydney'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'UTC'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'Poland'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'Etc/GMT+5'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'America/Port-au-Prince'
timestamptz '2024-07-01 12:00:00.123456+00' AT TIME ZONE 'Europe/Warsaw'
timestamptz '1900-01-01 12:00+00' AT TIME ZONE 'Europe/Warsaw'
timestamptz '1944-07-01 12:00+00' AT TIME ZONE 'Europe/Warsaw'
timestamptz '1969-12-31 23:59:59.5+00' AT TIME ZONE 'Europe/Warsaw'
timestamptz '2500-07-01 12:00+00' AT TIME ZONE 'Europe/Warsaw'
timestamptz '2500-01-01 12:00+00' AT TIME ZONE 'America/New_York'
-- granice zmiany czasu
timestamptz '2024-03-31 00:59:59+00' AT TIME ZONE 'Europe/Warsaw'
timestamptz '2024-03-31 01:00:00+00' AT TIME ZONE 'Europe/Warsaw'
timestamptz '2024-10-27 00:59:59+00' AT TIME ZONE 'Europe/Warsaw'
timestamptz '2024-10-27 01:00:00+00' AT TIME ZONE 'Europe/Warsaw'
timestamp '2024-03-31 01:59:59' AT TIME ZONE 'Europe/Warsaw'
timestamp '2024-03-31 02:30:00' AT TIME ZONE 'Europe/Warsaw'
timestamp '2024-03-31 03:00:00' AT TIME ZONE 'Europe/Warsaw'
timestamp '2024-10-27 01:59:59' AT TIME ZONE 'Europe/Warsaw'
timestamp '2024-10-27 02:00:00' AT TIME ZONE 'Europe/Warsaw'
timestamp '2024-10-27 02:30:00' AT TIME ZONE 'Europe/Warsaw'
timestamp '2024-10-27 03:00:00' AT TIME ZONE 'Europe/Warsaw'
timestamp '2024-03-10 02:30:00' AT TIME ZONE 'America/New_York'
timestamp '2024-11-03 01:30:00' AT TIME ZONE 'America/New_York'
timestamp '2024-04-07 01:45:00' AT TIME ZONE 'Australia/Lord_Howe'
timestamp '2014-10-26 01:30:00' AT TIME ZONE 'Europe/Moscow'
timestamp '2011-12-30 12:00:00' AT TIME ZONE 'Pacific/Apia'
timestamp '2500-07-01 12:00:00' AT TIME ZONE 'Europe/Warsaw'
timestamp '1900-01-01 12:00:00' AT TIME ZONE 'Europe/Warsaw'
-- skróty i zapis POSIX
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'CET'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'cest'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'EST'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'EST5EDT'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'MSK'
timestamptz '2012-07-01 12:00+00' AT TIME ZONE 'MSK'
timestamp '2012-07-01 12:00' AT TIME ZONE 'MSK'
timestamp '2005-07-01 12:00' AT TIME ZONE 'MSK'
timestamptz '2012-07-01 12:00+00' AT TIME ZONE 'Europe/Moscow'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'SGT'
timestamptz '1975-07-01 12:00+00' AT TIME ZONE 'SGT'
timestamptz '2024-01-01 12:00+00' AT TIME ZONE 'CLT'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE '+02'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE '-05:30'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE '3'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'UTC+3'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'UTC-3'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE '<+0330>-3:30'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'FOO5BAR'
timestamptz '2024-01-01 12:00+00' AT TIME ZONE 'FOO5BAR'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'CET-1CEST,M3.5.0,M10.5.0/3'
timestamptz '2024-01-01 12:00+00' AT TIME ZONE 'CET-1CEST,M3.5.0,M10.5.0/3'
timestamptz '2024-01-01 12:00+00' AT TIME ZONE 'AEST-10AEDT,M10.1.0,M4.1.0/3'
timestamptz '2024-03-01 12:00+00' AT TIME ZONE 'AAA3BBB,J60/0,J300/0'
timestamptz '2024-02-29 12:00+00' AT TIME ZONE 'AAA3BBB,59/0,299/0'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'XXX3EDT4,0/0,J365/23'
-- strefa jako interwał
timestamptz '2024-07-01 12:00+00' AT TIME ZONE interval '2 hours'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE interval '-05:30'
timestamp '2024-07-01 12:00' AT TIME ZONE interval '02:00:30.9'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE interval '1 day'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE interval '1 month'
-- błędy i NULL
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'Europe/Nowhere'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'XYZ'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE ''
timestamptz '2024-07-01 12:00+00' AT TIME ZONE ' UTC'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE NULL
NULL::timestamptz AT TIME ZONE 'UTC'
1 AT TIME ZONE 'UTC'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 2
-- składnia i typy
'2024-07-01 12:00' AT TIME ZONE 'Europe/Warsaw'
date '2024-07-01' AT TIME ZONE 'Europe/Warsaw'
timestamp '2024-07-01 12:00' AT TIME ZONE 'America/New_York' AT TIME ZONE 'Europe/Warsaw'
timestamp '2024-07-01 12:00' + interval '1 day' AT TIME ZONE 'UTC'
(timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'Europe/Warsaw')::date
timestamptz '2024-07-01 12:00+00' AT TIME ZONE 'Europe/' || 'Warsaw'
timestamptz '2024-07-01 12:00+00' AT TIME ZONE ('Europe/' || 'Warsaw')
timezone('Europe/Warsaw', timestamptz '2024-07-01 12:00+00')
timezone('Europe/Warsaw', timestamp '2024-07-01 12:00')
timestamptz '2024-07-01 12:00+00' AT LOCAL
timestamp '2024-07-01 12:00' AT LOCAL
extract(hour FROM timestamptz '2024-07-01 23:00+00' AT TIME ZONE 'Europe/Warsaw')
to_char(timestamptz '2024-07-01 23:00+00' AT TIME ZONE 'Europe/Warsaw', 'YYYY-MM-DD HH24:MI')
-- strefa w literale
timestamptz '2024-07-01 12:00 Europe/Warsaw'
timestamptz '2024-01-01 12:00:00 Europe/Warsaw'
timestamptz '2024-07-01 12:00 europe/warsaw'
timestamptz '2024-07-01 12:00 Poland'
timestamptz '2024-07-01 Europe/Warsaw'
timestamptz '2024-07-01 CEST'
timestamptz '2024-07-01 12:00 America/Port-au-Prince'
timestamptz '2024-07-01 12:00 Etc/GMT+5'
timestamptz '2024-07-01 12:00 UTC+3'
timestamptz '2024-07-01 12:00 EST5EDT'
timestamptz '2024-07-01 12:00 Z+3'
timestamptz '2024-07-01 12:00 Europe/Nowhere'
timestamptz '2024-07-01 12:00 Nowhere'
timestamptz '2024-07-01 12:00 MSK'
timestamptz '2012-07-01 12:00 MSK'
timestamptz '2024-03-31 02:30 Europe/Warsaw'
timestamptz '2024-10-27 02:30 Europe/Warsaw'
timestamptz '2024-02-31 12:00 Europe/Warsaw'
timestamp '2024-07-01 12:00 Europe/Warsaw'
timestamp '2024-07-01 12:00 Europe/Nowhere'
date '2024-07-01 12:00 Europe/Warsaw'
time '12:00 Europe/Warsaw'
time '12:00 Etc/GMT+5'
time '12:00 MSK'
to_timestamp('2012-07-01 12:00 MSK', 'YYYY-MM-DD HH24:MI TZ')
to_timestamp('2024-07-01 12:00 SGT', 'YYYY-MM-DD HH24:MI TZ')
to_timestamp('2024-07-01 12:00 Europe/Warsaw', 'YYYY-MM-DD HH24:MI TZ')
-- date_trunc, date_add, date_subtract
date_trunc('day', timestamptz '2024-07-01 23:30+00', 'Europe/Warsaw')
date_trunc('month', timestamptz '2024-06-30 23:30+00', 'Europe/Warsaw')
date_trunc('year', timestamptz '2024-07-01 12:00+00', 'Europe/Warsaw')
date_trunc('week', timestamptz '2024-04-01 12:00+00', 'Europe/Warsaw')
date_trunc('hour', timestamptz '2024-07-01 12:40+00', 'Asia/Kolkata')
date_trunc('hour', timestamptz '2024-10-27 00:30+00', 'Europe/Warsaw')
date_trunc('hour', timestamptz '2024-10-27 01:30+00', 'Europe/Warsaw')
date_trunc('day', timestamptz '2024-07-01 23:30+00', 'MSK')
date_trunc('day', timestamptz '2024-07-01 23:30+00', 'EST')
date_trunc('day', timestamptz '2024-07-01 23:30+00', 'Europe/Nowhere')
date_trunc('bogus', timestamptz '2024-07-01 23:30+00', 'Europe/Warsaw')
date_trunc('day', timestamptz '2024-07-01 23:30+00', NULL)
date_trunc('day', timestamp '2024-07-01 23:30', 'Europe/Warsaw')
date_add(timestamptz '2024-03-30 12:00+01', interval '1 day', 'Europe/Warsaw')
date_add(timestamptz '2024-03-30 12:00+01', interval '24 hours', 'Europe/Warsaw')
date_add(timestamptz '2024-03-30 12:00+01', interval '1 day')
date_add(timestamptz '2024-01-31 12:00+01', interval '1 month', 'Europe/Warsaw')
date_add(timestamptz '2024-01-31 12:00+01', interval '2 months 3 days 4 hours', 'Europe/Warsaw')
date_add(timestamptz '2024-03-30 02:30+01', interval '1 day', 'Europe/Warsaw')
date_subtract(timestamptz '2024-10-28 00:00+01', interval '1 day', 'Europe/Warsaw')
date_subtract(timestamptz '2024-10-28 00:00+01', interval '1 day')
date_add(timestamptz '2024-10-28 00:00+01', interval '1 day', 'Europe/Nowhere')
date_add(timestamptz '2024-10-28 00:00+01', NULL, 'Europe/Warsaw')
-- generate_series w strefie
(SELECT min(x) FROM generate_series(timestamptz '2024-10-26 00:00+02', timestamptz '2024-10-29 00:00+01', interval '1 day', 'Europe/Warsaw') x)
(SELECT max(x) FROM generate_series(timestamptz '2024-10-26 00:00+02', timestamptz '2024-10-29 00:00+01', interval '1 day', 'Europe/Warsaw') x)
(SELECT count(*) FROM generate_series(timestamptz '2024-10-26 00:00+02', timestamptz '2024-10-29 00:00+01', interval '1 day', 'Europe/Warsaw') x)
(SELECT count(*) FROM generate_series(timestamptz '2024-10-26 00:00+02', timestamptz '2024-10-29 00:00+01', interval '1 day', 'Europe/Nowhere') x)
