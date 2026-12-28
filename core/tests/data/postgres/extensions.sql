-- mode: statements
-- Rozszerzenia (0.15.0, 27d): CREATE, ALTER i DROP EXTENSION, uuid-ossp i fuzzystrmatch
SELECT soundex('Anne')
CREATE EXTENSION fuzzystrmatch
CREATE EXTENSION fuzzystrmatch
CREATE EXTENSION IF NOT EXISTS fuzzystrmatch
CREATE EXTENSION no_such_extension
CREATE EXTENSION "uuid-ossp" VERSION '0.1'
CREATE EXTENSION "uuid-ossp" SCHEMA no_such_schema
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Schmidt'), (1, 'Thompson'), (2, 'Jackson'), (3, 'Wright'), (4, 'Knight'), (5, 'Pfister')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Schmidt'), (1, 'Thompson'), (2, 'Jackson'), (3, 'Wright'), (4, 'Knight'), (5, 'Pfister')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Czerny'), (1, 'Washington'), (2, 'Xavier'), (3, 'Zhao'), (4, 'Ghislane'), (5, 'Hugh')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Czerny'), (1, 'Washington'), (2, 'Xavier'), (3, 'Zhao'), (4, 'Ghislane'), (5, 'Hugh')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Laugh'), (1, 'Cough'), (2, 'Tough'), (3, 'Michael'), (4, 'Chianti'), (5, 'Chorus')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Laugh'), (1, 'Cough'), (2, 'Tough'), (3, 'Michael'), (4, 'Chianti'), (5, 'Chorus')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Architect'), (1, 'Orchestra'), (2, 'McHugh'), (3, 'Bacchus'), (4, 'Accident'), (5, 'Success')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Architect'), (1, 'Orchestra'), (2, 'McHugh'), (3, 'Bacchus'), (4, 'Accident'), (5, 'Success')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Focaccia'), (1, 'Edge'), (2, 'Edgar'), (3, 'Raj'), (4, 'Jose'), (5, 'San Jacinto')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Focaccia'), (1, 'Edge'), (2, 'Edgar'), (3, 'Raj'), (4, 'Jose'), (5, 'San Jacinto')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Bajador'), (1, 'Yankelovich'), (2, 'Campbell'), (3, 'Raspberry'), (4, 'Rogier'), (5, 'Hochmeier')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Bajador'), (1, 'Yankelovich'), (2, 'Campbell'), (3, 'Raspberry'), (4, 'Rogier'), (5, 'Hochmeier')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Island'), (1, 'Carlisle'), (2, 'Sugar'), (3, 'Heim'), (4, 'Smith'), (5, 'Snider')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Island'), (1, 'Carlisle'), (2, 'Sugar'), (3, 'Heim'), (4, 'Smith'), (5, 'Snider')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Schneider'), (1, 'Schenker'), (2, 'Schooner'), (3, 'Resnais'), (4, 'Artois'), (5, 'Nation')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Schneider'), (1, 'Schenker'), (2, 'Schooner'), (3, 'Resnais'), (4, 'Artois'), (5, 'Nation')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Thomas'), (1, 'Thames'), (2, 'Filipowicz'), (3, 'Arnow'), (4, 'Uomo'), (5, 'Breaux')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Thomas'), (1, 'Thames'), (2, 'Filipowicz'), (3, 'Arnow'), (4, 'Uomo'), (5, 'Breaux')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Gnome'), (1, 'Psychology'), (2, 'Whale'), (3, 'Who'), (4, 'Cabrillo'), (5, 'Gallegos')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Gnome'), (1, 'Psychology'), (2, 'Whale'), (3, 'Who'), (4, 'Cabrillo'), (5, 'Gallegos')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Danger'), (1, 'Ranger'), (2, 'Manger'), (3, 'Agiotage'), (4, 'Biaggi'), (5, 'Tagliaro')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Danger'), (1, 'Ranger'), (2, 'Manger'), (3, 'Agiotage'), (4, 'Biaggi'), (5, 'Tagliaro')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Caesar'), (1, 'Wicz'), (2, 'Bough'), (3, 'Night'), (4, 'Wachtler'), (5, 'Tichner')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Caesar'), (1, 'Wicz'), (2, 'Bough'), (3, 'Night'), (4, 'Wachtler'), (5, 'Tichner')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Mac Caffrey'), (1, 'Mac Gregor'), (2, 'Czech'), (3, 'Tsar'), (4, 'Tzar'), (5, 'Szczepan')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Mac Caffrey'), (1, 'Mac Gregor'), (2, 'Czech'), (3, 'Tsar'), (4, 'Tzar'), (5, 'Szczepan')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Rzeszów'), (1, 'Łódź'), (2, 'Müller'), (3, 'Straße'), (4, 'François'), (5, 'Peña')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Zażółć'), (1, 'Ţepeş'), (2, 'Moskowitz'), (3, 'Peters'), (4, 'Auerbach'), (5, 'Uhrbach')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (2, 'Moskowitz'), (3, 'Peters'), (4, 'Auerbach'), (5, 'Uhrbach')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Lipshitz'), (1, 'Lewinsky'), (2, 'Levinski'), (3, 'Szlamawicz'), (4, 'Goldberg'), (5, 'Ohrbach')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Lipshitz'), (1, 'Lewinsky'), (2, 'Levinski'), (3, 'Szlamawicz'), (4, 'Goldberg'), (5, 'Ohrbach')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Jeżewski'), (1, 'Kowalczyk'), (2, 'Dombrowska'), (3, 'Ćwikła'), (4, 'dumb'), (5, 'sceptre')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (1, 'Kowalczyk'), (2, 'Dombrowska'), (4, 'dumb'), (5, 'sceptre')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'science'), (1, 'school'), (2, 'scythe'), (3, 'judge'), (4, 'judgy'), (5, 'aggie')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'science'), (1, 'school'), (2, 'scythe'), (3, 'judge'), (4, 'judgy'), (5, 'aggie')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'badge'), (1, 'sign'), (2, 'signed'), (3, 'Phone'), (4, 'Quick'), (5, 'Ox')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'badge'), (1, 'sign'), (2, 'signed'), (3, 'Phone'), (4, 'Quick'), (5, 'Ox')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, 'Wh'), (1, 'aeiou'), (2, 'AEROSOL'), (3, 'x'), (4, '42'), (5, 'a1b2')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, 'Wh'), (1, 'aeiou'), (2, 'AEROSOL'), (3, 'x'), (4, '42'), (5, 'a1b2')) x(n, w) ORDER BY n
SELECT w, soundex(w), dmetaphone(w), dmetaphone_alt(w), daitch_mokotoff(w), difference(w, 'Smith') FROM (VALUES (0, '-'), (1, ''), (2, 'O''Neill')) x(n, w) ORDER BY n
SELECT w, metaphone(w, 20), metaphone(w, 3) FROM (VALUES (0, '-'), (1, ''), (2, 'O''Neill')) x(n, w) ORDER BY n
SELECT levenshtein('GUMBO', 'GAMBOL'), levenshtein('', 'abc'), levenshtein('abc', ''), levenshtein('', ''), levenshtein('żółw', 'żółty'), levenshtein('zolw', 'żółw')
SELECT levenshtein('GUMBO', 'GAMBOL', 2, 1, 1), levenshtein('GAMBOL', 'GUMBO', 2, 1, 1), levenshtein('GUMBO', 'GAMBOL', 1, 1, 2000000000), levenshtein('kitten', 'sitting', 3, 5, 9)
SELECT levenshtein('GUMBO', 'GAMBOL', 2000000000, 2000000000, 2000000000)
SELECT d, levenshtein_less_equal('extensive', 'exhaustive', d), levenshtein_less_equal('kitten', 'sitting', d), levenshtein_less_equal('ab', 'wxyzab', d) FROM generate_series(-2, 8) d ORDER BY d
SELECT d, levenshtein_less_equal('extensive', 'exhaustive', 2, 3, 4, d), levenshtein_less_equal('żółw', 'żółty', 1, 2, 5, d) FROM generate_series(-1, 20, 3) d ORDER BY d
SELECT levenshtein_less_equal('aaa', 'aaaaa', 1073741824, 0, 1073741824, 10)
SELECT levenshtein_less_equal('abc', 'xyz', 2147483647), levenshtein_less_equal('abc', 'abcdef', 0)
SELECT levenshtein(repeat('a', 255), repeat('b', 255))
SELECT levenshtein(repeat('a', 256), 'b')
SELECT levenshtein(repeat('ż', 255), 'ż')
SELECT metaphone('abc', 0)
SELECT metaphone('abc', -1)
SELECT metaphone('', 0)
SELECT metaphone('abc', 256)
SELECT metaphone(repeat('a', 256), 4)
SELECT soundex(NULL), levenshtein('a', NULL), daitch_mokotoff(NULL), metaphone(NULL, 1)
SELECT text_soundex('Margaret'), text_soundex('')
SELECT unnest(daitch_mokotoff('Rosochowaciec'))
SELECT daitch_mokotoff('Schwartzenegger') && daitch_mokotoff('Shwarzenegger')
SELECT proname, prosrc, provolatile, proisstrict, pronargs FROM pg_proc p JOIN pg_depend d ON d.objid = p.oid AND d.classid = 'pg_proc'::regclass JOIN pg_extension e ON e.oid = d.refobjid WHERE deptype = 'e' AND extname = 'fuzzystrmatch' ORDER BY prosrc COLLATE "C"
SELECT extname, extversion, extrelocatable, obj_description(oid, 'pg_extension') FROM pg_extension WHERE extname = 'fuzzystrmatch'
SELECT name, default_version, installed_version, comment FROM pg_available_extensions WHERE name IN ('fuzzystrmatch', 'uuid-ossp') ORDER BY 1
CREATE EXTENSION "uuid-ossp"
SELECT uuid_nil(), uuid_ns_dns(), uuid_ns_url(), uuid_ns_oid(), uuid_ns_x500()
SELECT uuid_generate_v3(uuid_ns_dns(), 'www.widgets.com'), uuid_generate_v5(uuid_ns_dns(), 'www.widgets.com'), uuid_generate_v3(uuid_ns_url(), ''), uuid_generate_v5(uuid_ns_url(), 'zażółć')
SELECT uuid_generate_v5(NULL, 'x'), uuid_generate_v5(uuid_nil(), NULL)
SELECT substr(uuid_generate_v1()::text, 15, 1), substr(uuid_generate_v1mc()::text, 15, 1), substr(uuid_generate_v4()::text, 15, 1)
SELECT get_byte(uuid_send(uuid_generate_v1mc()), 10) & 3
SELECT prosrc, provolatile, proisstrict FROM pg_proc WHERE proname LIKE 'uuid\_%' AND oid > 16383 ORDER BY 1
SELECT external_language, routine_body FROM information_schema.routines WHERE routine_name = 'uuid_nil'
CREATE TABLE t (id uuid DEFAULT uuid_generate_v4() PRIMARY KEY, w text CHECK (levenshtein(w, 'nie') > 0), s text GENERATED ALWAYS AS (soundex(w)) STORED)
CREATE INDEX t_m ON t (metaphone(w, 4))
CREATE INDEX t_u ON t ((uuid_generate_v4()))
CREATE VIEW v AS SELECT w, dmetaphone(w) AS d FROM t
INSERT INTO t (w) VALUES ('Smith'), ('Smyth'), ('Jones')
INSERT INTO t (w) VALUES ('nie')
SELECT w, s FROM t WHERE metaphone(w, 4) = 'SM0' ORDER BY w
SELECT * FROM v ORDER BY w
DROP EXTENSION fuzzystrmatch
DROP EXTENSION "uuid-ossp"
DROP FUNCTION soundex(text)
DROP FUNCTION uuid_nil() CASCADE
COMMENT ON EXTENSION fuzzystrmatch IS 'sounds'
SELECT obj_description(oid, 'pg_extension') FROM pg_extension WHERE extname = 'fuzzystrmatch'
COMMENT ON EXTENSION no_such_extension IS 'x'
CREATE SCHEMA ext
ALTER EXTENSION fuzzystrmatch SET SCHEMA ext
SELECT soundex('Anne')
SELECT ext.soundex('Anne')
INSERT INTO t (w) VALUES ('Brown') RETURNING s
SELECT * FROM v ORDER BY w
SELECT extnamespace::regnamespace FROM pg_extension WHERE extname = 'fuzzystrmatch'
ALTER EXTENSION fuzzystrmatch UPDATE
ALTER EXTENSION fuzzystrmatch UPDATE TO '99'
ALTER EXTENSION no_such_extension UPDATE
ALTER EXTENSION fuzzystrmatch SET SCHEMA no_such_schema
DROP SCHEMA ext
DROP SCHEMA ext CASCADE
SELECT count(*) FROM pg_extension WHERE extname = 'fuzzystrmatch'
SELECT * FROM v
SELECT s FROM t
DROP EXTENSION "uuid-ossp" CASCADE
INSERT INTO t (w) VALUES ('Green')
DROP EXTENSION "uuid-ossp"
DROP EXTENSION IF EXISTS "uuid-ossp", fuzzystrmatch
CREATE FUNCTION soundex(text) RETURNS text LANGUAGE sql AS 'SELECT $1'
CREATE EXTENSION fuzzystrmatch
CREATE EXTENSION fuzzystrmatch SCHEMA public SCHEMA public
CREATE SCHEMA ext
CREATE EXTENSION fuzzystrmatch WITH SCHEMA ext VERSION '1.2' CASCADE
SELECT soundex('Anne'), ext.soundex('Anne')
ALTER EXTENSION fuzzystrmatch SET SCHEMA public
ALTER FUNCTION ext.difference(text, text) SET SCHEMA public
ALTER EXTENSION fuzzystrmatch SET SCHEMA public
DROP EXTENSION fuzzystrmatch
