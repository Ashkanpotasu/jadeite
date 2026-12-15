-- Operatory `^`, `|/`, `||/` i width_bucket (0.6.0). Wyniki liczy zadanie CI `postgres`.
2 ^ 10
2 ^ 3 ^ 2
-2 ^ 2
- 2.0 ^ 2
-(2 ^ 2)
2 * 3 ^ 2
2 ^ 3 * 2
2 ^ 2 + 1
2 ^ -1
2.0 ^ -1
2.5 ^ 2
2 ^ 0.5
2 ^ 0.5::float8
2.0 ^ 0.5::float8
2::real ^ 2
'2' ^ '3'
'2' ^ 3
2.0 ^ '3'
2 ^ NULL
0 ^ 0
0 ^ -1
(-8) ^ 0.5
10 ^ 400
10.0 ^ 400 > 1
'a'::text ^ 2
2::bigint ^ 62
2 ^ 2 = 4
|/ 25
|/ 25 + 11
(|/ 25) + 11
|/ 2
|/ 2.0
|/ 25 * 4
|/ 16 ^ 2
|/ -(-4)
|/ '16'
|/ (-1)
|/ true
||/ 27
||/ 27.0
||/ -27
||/ 10
||/ NULL::int
|/ |/ 16
|/ 4 || 'x'
width_bucket(5.35, 0.024, 10.06, 5)
width_bucket(5.35::float8, 0.024, 10.06, 5)
width_bucket(0, 1, 10, 3)
width_bucket(1, 1, 10, 3)
width_bucket(4, 1, 10, 3)
width_bucket(9.9999999, 1, 10, 3)
width_bucket(10, 1, 10, 3)
width_bucket(10, 10, 0, 10)
width_bucket(9.5, 10, 0, 10)
width_bucket(9, 10, 0, 10)
width_bucket(9.0, 10, 0, 10)
width_bucket(0, 10, 0, 10)
width_bucket(0.0, 10, 0, 10)
width_bucket(11, 10, 0, 10)
width_bucket('5', '0', '10', 5)
width_bucket(5, 0, 10, 5::bigint)
width_bucket(5, 0, 10, '5')
width_bucket(0.3, 0, 1, 10)
width_bucket(0.3::float8, 0, 1, 10)
width_bucket(0.7::float8, 0, 1, 10)
width_bucket(0.9999999999999999::float8, 0, 1, 10)
width_bucket(1e308::float8, -1.7e308, 1.7e308, 10)
width_bucket(0.333333333333333333333, 0, 1, 3)
width_bucket(0.333333333333333333334, 0, 1.000000000000000000002, 3)
width_bucket(5.0, 3.0, 4.0, 0)
width_bucket(5.0, 3.0, 4.0, -5)
width_bucket(5.0, 3.0, 3.0, 888)
width_bucket(5.0::float8, 3.0::float8, 3.0::float8, 888)
width_bucket('NaN'::float8, 3.0::float8, 4.0::float8, 888)
width_bucket(0::float8, 'NaN', 4.0::float8, 888)
width_bucket(0::float8, '-inf', 4.0::float8, 888)
width_bucket('inf'::float8, 3.0::float8, 4.0::float8, 888)
width_bucket('-inf'::float8, 3.0::float8, 4.0::float8, 888)
width_bucket(9, 1, 2, 2147483647)
width_bucket(9.0, 1, 2, 2147483647)
width_bucket(1.5, 1, 2, 2147483647)
width_bucket(NULL, 1, 2, 3)
width_bucket(5, ARRAY[1, 3, 4, 6])
width_bucket(5, '{1, 3, 4, 6}'::int[])
width_bucket(0, ARRAY[1, 3, 4])
width_bucket(3, ARRAY[1, 3, 4])
width_bucket(9, ARRAY[1, 3, 4])
width_bucket(3, ARRAY[1, 3, 3, 3, 4])
width_bucket(5.5, ARRAY[1, 3, 4])
width_bucket(3, ARRAY[1.5, 2.5, 3.5])
width_bucket('b', ARRAY['a', 'b', 'c'])
width_bucket('b'::text, ARRAY['a', 'c'])
width_bucket(date '2026-12-15', ARRAY[date '2026-01-01', date '2026-12-15', date '2027-01-01'])
width_bucket(now(), ARRAY['yesterday'::text])
width_bucket(1, '{}'::int[])
width_bucket(NULL, ARRAY[1, 2])
width_bucket(1, NULL::int[])
width_bucket(5, ARRAY[3, 4, NULL])
width_bucket(5, ARRAY[[1, 2], [3, 4]])
width_bucket(5, '[0:2]={1,3,9}'::int[])
width_bucket('NaN'::float8, ARRAY[1, 2]::float8[])
width_bucket(1, 'x'::text)
width_bucket(1, 2)
