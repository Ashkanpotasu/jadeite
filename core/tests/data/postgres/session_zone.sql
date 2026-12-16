-- Strefa czasowa sesji (0.6.0): każda linia „timezone” ustawia strefę dla następnych wyrażeń. Wyniki liczy zadanie CI `postgres`.
-- timezone: Europe/Warsaw
-- tekst wartości i literał bez przesunięcia
timestamptz '2024-07-01 12:00Z'
timestamptz '2024-01-01 12:00Z'
timestamptz '2024-07-01 12:00'
timestamptz '2024-01-01 12:00:00.123456'
timestamptz '2024-07-01 12:00 America/New_York'
timestamptz '2024-07-01 12:00 EST'
timestamptz '2024-07-01'
timestamptz '1900-01-01 12:00Z'
timestamptz '1900-01-01 12:00'
timestamptz '0001-01-01 00:00Z'
timestamptz '1944-07-01 12:00'
timestamptz '2500-07-01 12:00'
('2024-07-01 12:00'::timestamptz)::text
ARRAY[timestamptz '2024-07-01 12:00Z', NULL]
'{2024-07-01 12:00,2024-01-01 12:00}'::timestamptz[]
timestamptz '2024-07-01 12:00Z' || ''
concat(timestamptz '2024-07-01 12:00Z', '!')
format('%s', timestamptz '2024-07-01 12:00Z')
to_jsonb(timestamptz '2024-07-01 12:00Z')
to_json(timestamptz '2024-01-01 12:00:00.5Z')
jsonb_build_object('at', timestamptz '2024-07-01 12:00Z')
-- zmiana czasu: godzina, której nie było, i godzina podwójna
timestamptz '2024-03-31 01:59:59'
timestamptz '2024-03-31 02:30'
timestamptz '2024-03-31 03:00'
timestamptz '2024-10-27 01:59:59'
timestamptz '2024-10-27 02:30'
timestamptz '2024-10-27 03:00'
timestamptz '2024-10-27 00:30Z'
timestamptz '2024-10-27 01:30Z'
-- rzutowania między typami
(timestamptz '2024-07-01 22:30Z')::date
(timestamptz '2024-07-01 22:30Z')::time
(timestamptz '2024-07-01 22:30Z')::timestamp
(timestamp '2024-07-01 12:00')::timestamptz
(timestamp '2024-03-31 02:30')::timestamptz
(date '2024-07-01')::timestamptz
(date '2024-01-01')::timestamptz
-- porównania typów mieszanych
timestamp '2024-07-01 14:00' = timestamptz '2024-07-01 12:00Z'
timestamp '2024-07-01 12:00' < timestamptz '2024-07-01 12:00Z'
date '2024-07-02' = timestamptz '2024-07-01 22:00Z'
date '2024-07-01' > timestamptz '2024-06-30 21:59Z'
timestamptz '2024-07-01 12:00Z' BETWEEN timestamp '2024-07-01 13:59' AND timestamp '2024-07-01 14:01'
timestamptz '2024-07-01 12:00Z' IN (timestamp '2024-07-01 14:00')
greatest(timestamptz '2024-07-01 12:00Z', timestamp '2024-07-01 13:00')
-- działania
timestamptz '2024-03-30 12:00' + interval '1 day'
timestamptz '2024-03-30 12:00' + interval '24 hours'
timestamptz '2024-10-26 12:00' + interval '1 day'
timestamptz '2024-10-26 12:00' + interval '24 hours'
timestamptz '2024-03-31 12:00' - interval '1 day'
timestamptz '2024-01-31 12:00' + interval '1 month'
timestamptz '2024-01-31 12:00' + interval '6 months'
timestamptz '2024-03-30 02:30' + interval '1 day'
timestamptz '2024-04-01 00:00' - timestamptz '2024-03-31 00:00'
timestamptz '2024-07-01 12:00Z' - timestamp '2024-07-01 12:00'
timestamp '2024-07-01 12:00' - timestamptz '2024-07-01 12:00Z'
age(timestamptz '2024-07-01 12:00', timestamptz '2024-01-01 12:00')
age(timestamptz '2024-04-01 00:00', timestamptz '2024-03-31 00:00')
age(timestamptz '2024-07-01 12:00Z', timestamp '2024-01-01 12:00')
-- pola i obcinanie
extract(hour FROM timestamptz '2024-07-01 22:30Z')
extract(day FROM timestamptz '2024-07-01 22:30Z')
extract(epoch FROM timestamptz '2024-07-01 12:00')
extract(timezone FROM timestamptz '2024-07-01 12:00Z')
extract(timezone_hour FROM timestamptz '2024-01-01 12:00Z')
extract(timezone_minute FROM timestamptz '2024-01-01 12:00Z')
extract(dow FROM timestamptz '2024-07-01 22:30Z')
date_part('hour', timestamptz '2024-07-01 22:30Z')
date_trunc('day', timestamptz '2024-07-01 22:30Z')
date_trunc('month', timestamptz '2024-06-30 22:30Z')
date_trunc('year', timestamptz '2024-07-01 12:00Z')
date_trunc('hour', timestamptz '2024-10-27 01:30Z')
date_trunc('hour', timestamptz '2024-10-27 00:30Z')
date_trunc('day', timestamptz '2024-10-27 12:00Z')
date_trunc('month', date '2024-07-15')
-- wzorce
to_char(timestamptz '2024-07-01 12:00Z', 'YYYY-MM-DD HH24:MI:SS TZ')
to_char(timestamptz '2024-01-01 12:00Z', 'HH24 TZ tz OF TZH:TZM')
to_char(timestamptz '1900-01-01 12:00Z', 'HH24:MI:SS TZ OF')
to_timestamp('2024-07-01 12:00', 'YYYY-MM-DD HH24:MI')
to_timestamp('2024-03-31 02:30', 'YYYY-MM-DD HH24:MI')
to_timestamp('2024-07-01 12:00 +05', 'YYYY-MM-DD HH24:MI TZH')
to_timestamp(0)
to_date('2024-07-01', 'YYYY-MM-DD')
-- AT TIME ZONE nie zależy od strefy sesji, ale wynik timestamptz wypisany jest w niej
timestamp '2024-07-01 12:00' AT TIME ZONE 'America/New_York'
timestamptz '2024-07-01 12:00Z' AT TIME ZONE 'America/New_York'
timestamptz '2024-07-01 12:00' AT TIME ZONE 'UTC'
-- timezone: Asia/Kolkata
timestamptz '2024-07-01 12:00Z'
timestamptz '2024-07-01 12:00'
timestamptz '2024-07-01 12:00 IST'
timestamptz '1800-01-01 00:00Z'
extract(timezone_minute FROM timestamptz '2024-01-01 12:00Z')
to_char(timestamptz '2024-07-01 12:00Z', 'HH24:MI TZ OF TZH:TZM')
date_trunc('hour', timestamptz '2024-07-01 12:10Z')
to_jsonb(timestamptz '2024-07-01 12:00Z')
(timestamptz '2024-07-01 18:30Z')::date
-- timezone: America/New_York
timestamptz '2024-07-01 12:00Z'
timestamptz '2024-03-10 02:30'
timestamptz '2024-11-03 01:30'
timestamptz '2024-11-03 05:30Z'
timestamptz '2024-11-03 06:30Z'
timestamptz '0001-01-01 00:00Z'
timestamptz '1883-11-18 12:00'
extract(timezone FROM timestamptz '1800-01-01 12:00Z')
to_char(timestamptz '2024-07-01 12:00Z', 'TZ OF')
date '2024-07-01' = timestamptz '2024-07-01 04:00Z'
timestamptz '2024-03-09 12:00' + interval '1 day 1 hour'
-- timezone: Australia/Lord_Howe
timestamptz '2024-07-01 12:00Z'
timestamptz '2024-01-01 12:00Z'
timestamptz '2024-04-07 01:45'
timestamptz '2024-10-06 02:15'
to_char(timestamptz '2024-07-01 12:00Z', 'TZ OF')
-- timezone: Etc/GMT+5
timestamptz '2024-07-01 12:00Z'
to_char(timestamptz '2024-07-01 12:00Z', 'TZ OF')
-- timezone: EST5EDT,M3.2.0,M11.1.0
timestamptz '2024-07-01 12:00Z'
timestamptz '2024-01-01 12:00'
to_char(timestamptz '2024-07-01 12:00Z', 'TZ OF')
-- timezone: <+0530>-5:30
timestamptz '2024-07-01 12:00Z'
to_char(timestamptz '2024-07-01 12:00Z', 'OF')
