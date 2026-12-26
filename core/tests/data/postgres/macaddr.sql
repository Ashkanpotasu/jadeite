-- mode: statements
-- Adresy kart sieciowych `macaddr` i `macaddr8` (0.14.0, 26f).

SELECT '08:00:2b:01:02:03'::macaddr, '08-00-2B-1-2-3'::macaddr, '08002b:010203'::macaddr, '08002b-010203'::macaddr, '0800.2b01.0203'::macaddr, '0800-2b01-0203'::macaddr, ' 08002b010203 '::macaddr
SELECT '08:00:2b:01:02'::macaddr
SELECT '08:00:2b:01:02:03:04'::macaddr
SELECT '08:00:2b:01:02:0g'::macaddr
SELECT '08:00:2b:01:02:103'::macaddr
SELECT '08:00:2b:01:02:03'::macaddr8, ' 08002b0102030405 '::macaddr8, '08002b:0102030405'::macaddr8, '0800.2b01.0203.0405'::macaddr8
SELECT '08-00:2b:01:02:03'::macaddr8
SELECT '08:00:2b:01:02:03:04'::macaddr8
SELECT '08:00:2b:01:02:03:04:05:06'::macaddr8
SELECT macaddr '08:00:2b:01:02:03' & 'ff:ff:ff:00:00:00', ~macaddr '08:00:2b:01:02:03', macaddr '08:00:2b:01:02:03' | '00:00:00:00:00:ff', trunc(macaddr '08:00:2b:01:02:03')
SELECT macaddr8 '08:00:2b:01:02:03:04:05' & 'ff:ff:ff:00:00:00:00:00', ~macaddr8 '01:02:03:04:05:06:07:08', trunc(macaddr8 '08:00:2b:01:02:03:04:05')
SELECT trunc(macaddr8 '08:00:2b:01:02:03:04:05'), macaddr8_set7bit('00:34:56:ab:cd:ef'), macaddr8('00:34:56:ab:cd:ef'::macaddr), macaddr('00:34:56:ff:fe:ab:cd:ef'::macaddr8)
SELECT '00:34:56:ff:ee:ab:cd:ef'::macaddr8::macaddr
CREATE EXTENSION IF NOT EXISTS btree_gist
CREATE EXTENSION IF NOT EXISTS btree_gin
CREATE TABLE d (m macaddr PRIMARY KEY, l macaddr8 UNIQUE, a macaddr[], EXCLUDE USING gist (m WITH =))
INSERT INTO d VALUES ('08:00:2b:01:02:03', '08:00:2b:01:02:03', '{08:00:2b:01:02:03,NULL}'), ('07-00-2b-01-02-03', '08:00:2b:01:02:03:04:05', NULL)
CREATE INDEX ON d USING gin (l, a)
SELECT * FROM d ORDER BY m
SELECT m FROM d WHERE m > '08:00:2b:01:02:02'
SELECT l FROM d WHERE l = '08:00:2b:01:02:03'
SELECT m::text, length(m::text), to_json(m), pg_typeof(l), m = ANY(a) FROM d
SELECT min(m) FROM d
SELECT m & l FROM d
SELECT m = l FROM d
INSERT INTO d (m, l) SELECT l, m FROM d WHERE a IS NOT NULL
SELECT 'x'::macaddr
SELECT ''::macaddr8
SELECT '08:00:2b:01:02:03'::macaddr < '08:00:2b:01:02:04', '08:00:2b:01:02:03'::macaddr8 = '08:00:2b:ff:fe:01:02:03'
SELECT macaddr8_set7bit('08:00:2b:01:02:03')
SELECT count(DISTINCT m), max(m::text) FROM d
SELECT m FROM d ORDER BY m DESC
SELECT 5::macaddr
SELECT m::int FROM d
SELECT m || 'x' FROM d ORDER BY 1
SELECT data_type, udt_name FROM information_schema.columns WHERE table_name = 'd' ORDER BY ordinal_position
