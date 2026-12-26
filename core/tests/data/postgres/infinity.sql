-- NaN i nieskończoność w `numeric`, nieskończone daty i interwały (0.14.0, 26c).
'NaN'::numeric
' nan '::numeric
'inf'::numeric
'+Infinity'::numeric
'-iNf'::numeric
'infinit'::numeric
'- inf'::numeric
'NaN'::numeric(5,2)
'Infinity'::numeric(5,2)
'NaN'::numeric = 'NaN'
'NaN'::numeric > 'Infinity'
'-Infinity'::numeric < -1e1000
'Infinity'::numeric + 1
'Infinity'::numeric - 'Infinity'
'Infinity'::numeric + '-Infinity'
'Infinity'::numeric * 0
'Infinity'::numeric * -2
'Infinity'::numeric / 'Infinity'
1 / 'Infinity'::numeric
'-Infinity'::numeric / -2
'Infinity'::numeric / 0
'NaN'::numeric / 0
0 / 'NaN'::numeric
5 % 'Infinity'::numeric
-5.5 % 'Infinity'::numeric
'Infinity'::numeric % 5
'Infinity'::numeric % 0
'NaN'::numeric % 0
div('Infinity'::numeric, 2)
div(2, 'Infinity'::numeric)
- 'Infinity'::numeric
- 'NaN'::numeric
abs('-Infinity'::numeric)
sign('-Infinity'::numeric)
sign('NaN'::numeric)
round('Infinity'::numeric, 2)
trunc('-Infinity'::numeric)
ceil('NaN'::numeric)
floor('Infinity'::numeric)
sqrt('Infinity'::numeric)
sqrt('-Infinity'::numeric)
sqrt('NaN'::numeric)
exp('Infinity'::numeric)
exp('-Infinity'::numeric)
ln('Infinity'::numeric)
ln('-Infinity'::numeric)
log('Infinity'::numeric)
log(10, 'Infinity'::numeric)
log('Infinity'::numeric, 10)
log('Infinity'::numeric, 'Infinity')
power('Infinity'::numeric, 2)
power('Infinity'::numeric, -1)
power('Infinity'::numeric, 0)
power('-Infinity'::numeric, 3)
power('-Infinity'::numeric, 2)
power('-Infinity'::numeric, 0.5)
power('NaN'::numeric, 0)
power(1, 'NaN'::numeric)
power(2, 'Infinity'::numeric)
power(0.5, 'Infinity'::numeric)
power(0, '-Infinity'::numeric)
power(-1, 'Infinity'::numeric)
power(-2, 'Infinity'::numeric)
gcd('Infinity'::numeric, 2)
lcm('NaN'::numeric, 2)
factorial(3) + 'Infinity'::numeric
width_bucket('Infinity'::numeric, 0, 10, 5)
width_bucket(5, 0, 'Infinity'::numeric, 5)
width_bucket('NaN'::numeric, 0, 10, 5)
scale('Infinity'::numeric)
min_scale('NaN'::numeric)
trim_scale('Infinity'::numeric)
greatest('NaN'::numeric, 'Infinity', 1)
least('NaN'::numeric, 'Infinity', 1)
'NaN'::numeric::int
'Infinity'::numeric::int
'-Infinity'::numeric::bigint
'NaN'::numeric::smallint
'Infinity'::numeric::float8
'NaN'::numeric::real
'NaN'::float8::numeric
'-Infinity'::real::numeric
'Infinity'::numeric::text
'NaN'::numeric::jsonb
to_json('NaN'::numeric)
to_jsonb('Infinity'::numeric)
to_jsonb('NaN'::float8)
to_char('NaN'::numeric, '999.9')
to_char('Infinity'::numeric, '999.9')
to_char('-Infinity'::numeric, 'S999')
to_char('Infinity'::numeric, '9.99EEEE')
to_number('NaN', '999')
'Infinity'::numeric::money
(SELECT sum(x) FROM (VALUES ('Infinity'::numeric), (1)) t(x))
(SELECT sum(x) FROM (VALUES ('Infinity'::numeric), ('-Infinity')) t(x))
(SELECT avg(x) FROM (VALUES ('Infinity'::numeric), (1)) t(x))
(SELECT max(x) FROM (VALUES ('Infinity'::numeric), ('NaN')) t(x))
(SELECT min(x) FROM (VALUES ('NaN'::numeric), ('-Infinity')) t(x))
(SELECT stddev(x) FROM (VALUES ('Infinity'::numeric), (1)) t(x))
(SELECT var_pop(x) FROM (VALUES ('NaN'::numeric), (1)) t(x))
(SELECT count(*) FROM generate_series(1, 'Infinity'::numeric))
(SELECT count(*) FROM generate_series('NaN'::numeric, 1))
(SELECT count(*) FROM generate_series(1, 2, 'Infinity'::numeric))
(SELECT string_agg(x::text, ',' ORDER BY x) FROM (VALUES ('NaN'::numeric), (1), ('-Infinity'), ('Infinity'), (0)) t(x))
-- daty
'infinity'::date + 1
'infinity'::date - 1
'-infinity'::date - 5
'infinity'::date - date '2024-01-01'
'infinity'::date - 'infinity'::date
'infinity'::date + time '10:00'
'infinity'::date::timestamp
'infinity'::date::timestamptz
'-infinity'::timestamp::date
'infinity'::timestamptz::date
'infinity'::timestamp::time
'infinity'::timestamptz::timetz
'infinity'::timestamp + interval '1 day'
'infinity'::timestamp + interval '-infinity'
'infinity'::timestamp - interval 'infinity'
'2024-01-01'::timestamp + interval 'infinity'
'2024-01-01'::timestamptz - interval 'infinity'
'2024-01-01'::date + interval '-infinity'
'10:00'::time + interval 'infinity'
'10:00'::time - interval '-infinity'
'10:00'::timetz + interval 'infinity'
'infinity'::timestamp - '2024-01-01'::timestamp
'2024-01-01'::timestamp - 'infinity'::timestamp
'infinity'::timestamp - 'infinity'::timestamp
'infinity'::timestamp - '-infinity'::timestamp
age('infinity'::timestamp, '2024-01-01')
age('2024-01-01'::timestamp, 'infinity')
age('infinity'::timestamp, 'infinity')
'infinity'::date > '9999-12-31'
'infinity'::date = 'infinity'::timestamp
'infinity'::date = 'infinity'::timestamptz
'-infinity'::date < '-infinity'::timestamp
'infinity'::timestamp > '294000-01-01'::date
isfinite('infinity'::date)
isfinite('-infinity'::timestamp)
isfinite('infinity'::interval)
isfinite(date '2024-01-01')
extract(year FROM 'infinity'::date)
extract(epoch FROM '-infinity'::date)
extract(century FROM 'infinity'::timestamp)
extract(month FROM 'infinity'::timestamp)
extract(day FROM 'infinity'::date)
extract(hour FROM 'infinity'::timestamptz)
extract(julian FROM '-infinity'::timestamp)
extract(isoyear FROM 'infinity'::timestamp)
extract(week FROM 'infinity'::timestamp)
extract(timezone FROM 'infinity'::timestamptz)
extract(nope FROM 'infinity'::timestamp)
date_part('epoch', 'infinity'::timestamp)
date_part('dow', 'infinity'::timestamp)
date_part('hour', date '2024-01-01')
date_trunc('day', 'infinity'::timestamp)
date_trunc('month', '-infinity'::timestamptz)
date_trunc('nope', 'infinity'::timestamp)
date_trunc('day', 'infinity'::timestamptz, 'Europe/Warsaw')
date_bin('1 day', 'infinity'::timestamp, '2024-01-01')
date_bin('1 day', '2024-01-01'::timestamp, 'infinity')
date_bin('infinity', '2024-01-01'::timestamp, '2024-01-01')
'infinity'::timestamptz AT TIME ZONE 'Europe/Warsaw'
'-infinity'::timestamp AT TIME ZONE 'UTC'
to_char('infinity'::timestamp, 'YYYY-MM-DD')
to_char('infinity'::interval, 'DD')
to_json('infinity'::date)
to_jsonb('-infinity'::timestamptz)
to_timestamp('Infinity'::float8)
to_timestamp('-Infinity'::float8)
to_timestamp('NaN'::float8)
'infinity'::timestamp(0)
('infinity'::date, 'infinity'::timestamp) OVERLAPS ('2024-01-01', '2024-02-01')
(SELECT count(*) FROM generate_series('2024-01-01'::timestamp, '2024-01-03', interval 'infinity'))
(SELECT count(*) FROM generate_series('infinity'::timestamp, '2024-01-03', interval '1 day'))
(SELECT max(d) FROM (VALUES ('infinity'::date), ('2024-01-01')) t(d))
-- interwały
'infinity'::interval
'-infinity'::interval
' Infinity '::interval
'infinity ago'::interval
'infinity 1 day'::interval
interval 'infinity' day
'infinity'::interval(2)
'infinity'::interval + '1 day'
'infinity'::interval - 'infinity'::interval
'infinity'::interval + '-infinity'::interval
- 'infinity'::interval
'infinity'::interval * 2
'infinity'::interval * -2
'infinity'::interval * 0
'infinity'::interval / 2
'infinity'::interval / -2
'infinity'::interval / 0
'infinity'::interval / 'Infinity'::float8
interval '1 day' * 'Infinity'::float8
interval '-1 day' * 'Infinity'::float8
interval '1 day' * 'NaN'::float8
interval '1 day' / 'Infinity'::float8
interval '0' * 'Infinity'::float8
'infinity'::interval > interval '100000000 years'
'-infinity'::interval < interval '-100000000 years'
'infinity'::interval = 'infinity'
extract(epoch FROM 'infinity'::interval)
extract(year FROM '-infinity'::interval)
extract(month FROM 'infinity'::interval)
extract(day FROM 'infinity'::interval)
extract(hour FROM 'infinity'::interval)
extract(week FROM interval '15 days')
extract(week FROM 'infinity'::interval)
date_trunc('hour', 'infinity'::interval)
justify_days('infinity'::interval)
justify_hours('-infinity'::interval)
justify_interval('infinity'::interval)
'infinity'::interval::time
to_json('infinity'::interval)
(SELECT sum(x) FROM (VALUES ('infinity'::interval), ('1 day')) t(x))
(SELECT sum(x) FROM (VALUES ('infinity'::interval), ('-infinity')) t(x))
(SELECT avg(x) FROM (VALUES ('infinity'::interval), ('1 day')) t(x))
(SELECT max(x) FROM (VALUES ('infinity'::interval), ('1 day')) t(x))
-- zakresy
'[2024-01-01,infinity]'::daterange
'[2024-01-01,infinity)'::daterange
'(-infinity,infinity)'::daterange
'[infinity,infinity]'::daterange
'(infinity,infinity]'::daterange
upper('[2024-01-01,infinity)'::daterange)
upper_inf('[2024-01-01,infinity)'::daterange)
upper_inf('[2024-01-01,)'::daterange)
'[2024-01-01,infinity)'::daterange @> 'infinity'::date
'[2024-01-01,infinity]'::daterange @> 'infinity'::date
'[2024-01-01,)'::daterange @> 'infinity'::date
'[2024-01-01,infinity)'::daterange = '[2024-01-01,)'
'[1,Infinity]'::numrange @> 'Infinity'::numeric
'[1,Infinity)'::numrange * '[5,NaN]'::numrange
'[2024-01-01,infinity]'::tstzrange - '[infinity,infinity]'::tstzrange
