-- Ramki RANGE z przesunięciem dla każdego typu (przegląd przed 0.6.0). Wyniki liczy zadanie CI `postgres`.
-- liczba wierszy ramki przy każdym wierszu: przesunięcia RANGE każdego typu
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) n FROM (VALUES (1::float8), (2), (1e300), ('NaN'), ('Infinity'), ('-Infinity')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN 0.5 PRECEDING AND CURRENT ROW) n FROM (VALUES (1::real), (1.5), (2.25)) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN 0.1 PRECEDING AND 0.1 FOLLOWING) n FROM (VALUES (0.2::float8), (0.3), (0.4)) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN 0.1 PRECEDING AND 0.1 FOLLOWING) n FROM (VALUES (0.2::real), (0.3), (0.4)) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN 'Infinity' PRECEDING AND 'Infinity' FOLLOWING) n FROM (VALUES (1::real), (2), ('NaN'), ('Infinity'), ('-Infinity')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN 'Infinity' FOLLOWING AND 'Infinity' FOLLOWING) n FROM (VALUES (1::float8), ('NaN'), ('Infinity'), ('-Infinity')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN 'Infinity' PRECEDING AND 'Infinity' PRECEDING) n FROM (VALUES (1::float8), ('NaN'), ('Infinity'), ('-Infinity')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN 1.5 PRECEDING AND CURRENT ROW) n FROM (VALUES (1.5), (2), (3), (3.5)) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) n FROM (VALUES (2147483647), (2147483646), (-2147483648)) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN 1 FOLLOWING AND 9223372036854775807 FOLLOWING) n FROM (VALUES (9223372036854775807), (0), (-9223372036854775808)) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN '1 month' PRECEDING AND CURRENT ROW) n FROM (VALUES (date '2024-03-31'), ('2024-02-29'), ('2024-02-28')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN '1 month' PRECEDING AND CURRENT ROW) n FROM (VALUES (timestamptz '2024-03-31'), ('2024-02-29'), ('2024-02-28')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN '1 hour' PRECEDING AND '1 hour' FOLLOWING) n FROM (VALUES (time '00:30'), ('00:40'), ('23:30'), ('23:45')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN '1 mon 1 hour' PRECEDING AND CURRENT ROW) n FROM (VALUES (time '00:30'), ('02:00')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x RANGE BETWEEN '1 day' PRECEDING AND CURRENT ROW) n FROM (VALUES (interval '1 day'), ('48:00'), ('1 mon')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) n FROM (VALUES (1::float8), (2), (1e300), ('NaN'), ('Infinity'), ('-Infinity')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN 0.5 PRECEDING AND CURRENT ROW) n FROM (VALUES (1::real), (1.5), (2.25)) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN 0.1 PRECEDING AND 0.1 FOLLOWING) n FROM (VALUES (0.2::float8), (0.3), (0.4)) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN 0.1 PRECEDING AND 0.1 FOLLOWING) n FROM (VALUES (0.2::real), (0.3), (0.4)) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN 'Infinity' PRECEDING AND 'Infinity' FOLLOWING) n FROM (VALUES (1::real), (2), ('NaN'), ('Infinity'), ('-Infinity')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN 'Infinity' FOLLOWING AND 'Infinity' FOLLOWING) n FROM (VALUES (1::float8), ('NaN'), ('Infinity'), ('-Infinity')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN 'Infinity' PRECEDING AND 'Infinity' PRECEDING) n FROM (VALUES (1::float8), ('NaN'), ('Infinity'), ('-Infinity')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN 1.5 PRECEDING AND CURRENT ROW) n FROM (VALUES (1.5), (2), (3), (3.5)) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) n FROM (VALUES (2147483647), (2147483646), (-2147483648)) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN 1 FOLLOWING AND 9223372036854775807 FOLLOWING) n FROM (VALUES (9223372036854775807), (0), (-9223372036854775808)) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN '1 month' PRECEDING AND CURRENT ROW) n FROM (VALUES (date '2024-03-31'), ('2024-02-29'), ('2024-02-28')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN '1 month' PRECEDING AND CURRENT ROW) n FROM (VALUES (timestamptz '2024-03-31'), ('2024-02-29'), ('2024-02-28')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN '1 hour' PRECEDING AND '1 hour' FOLLOWING) n FROM (VALUES (time '00:30'), ('00:40'), ('23:30'), ('23:45')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN '1 mon 1 hour' PRECEDING AND CURRENT ROW) n FROM (VALUES (time '00:30'), ('02:00')) t(x) ORDER BY x) z
array_agg(x::text || '=' || n) FROM (SELECT x, count(*) OVER (ORDER BY x DESC RANGE BETWEEN '1 day' PRECEDING AND CURRENT ROW) n FROM (VALUES (interval '1 day'), ('48:00'), ('1 mon')) t(x) ORDER BY x) z
-- niedozwolone typy i wartości przesunięcia
count(n) FROM (SELECT count(*) OVER (ORDER BY x RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) n FROM (VALUES (date '2024-01-01')) t(x)) z
count(n) FROM (SELECT count(*) OVER (ORDER BY x RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) n FROM (VALUES ('a')) t(x)) z
count(n) FROM (SELECT count(*) OVER (ORDER BY x RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) n FROM (VALUES (true)) t(x)) z
count(n) FROM (SELECT count(*) OVER (ORDER BY x RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) n FROM (VALUES (1::smallint)) t(x)) z
count(n) FROM (SELECT count(*) OVER (ORDER BY x RANGE BETWEEN 1.5 PRECEDING AND CURRENT ROW) n FROM (VALUES (1)) t(x)) z
count(n) FROM (SELECT count(*) OVER (ORDER BY x RANGE BETWEEN 1.5::float8 PRECEDING AND CURRENT ROW) n FROM (VALUES (1.5)) t(x)) z
count(n) FROM (SELECT count(*) OVER (ORDER BY x RANGE BETWEEN 1.5 PRECEDING AND CURRENT ROW) n FROM (VALUES (1::float8)) t(x)) z
count(n) FROM (SELECT count(*) OVER (ORDER BY x RANGE BETWEEN 'NaN' PRECEDING AND CURRENT ROW) n FROM (VALUES (1::float8)) t(x)) z
count(n) FROM (SELECT count(*) OVER (ORDER BY x RANGE BETWEEN -1 PRECEDING AND CURRENT ROW) n FROM (VALUES (1)) t(x)) z
count(n) FROM (SELECT count(*) OVER (ORDER BY x RANGE BETWEEN '-1 day' PRECEDING AND CURRENT ROW) n FROM (VALUES (date '2024-01-01')) t(x)) z
count(n) FROM (SELECT count(*) OVER (ORDER BY x RANGE BETWEEN '-1 second' PRECEDING AND CURRENT ROW) n FROM (VALUES (time '10:00')) t(x)) z
count(n) FROM (SELECT count(*) OVER (ORDER BY x RANGE BETWEEN NULL PRECEDING AND CURRENT ROW) n FROM (VALUES (1)) t(x)) z
