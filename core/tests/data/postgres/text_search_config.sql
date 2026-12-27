-- mode: statements
-- Własne konfiguracje i słowniki pełnego tekstu, kolumny regconfig i funkcje ts_* (0.14.0, 26g).
SELECT * FROM ts_debug('english', 'The fast-moving cats, a@b.pl')
SELECT ts_debug('running')
SELECT * FROM ts_debug('simple', 'x') AS t(a, b, c, d, e, f)
SELECT * FROM ts_parse('default', 'foo 12-3 <b>') WITH ORDINALITY
SELECT * FROM ts_parse(3722, 'foo 12')
SELECT * FROM ts_parse('nope', 'foo 12')
SELECT ts_parse('default', 'foo')
SELECT * FROM ts_token_type('default')
SELECT * FROM ts_token_type('nope')
SELECT ts_lexize('english_stem', 'stars'), ts_lexize('english_stem', 'a'), ts_lexize('simple', 'ABC'), ts_lexize('english_stem', NULL)
SELECT ts_lexize('nope', 'stars')
SELECT get_current_ts_config(), pg_typeof(get_current_ts_config())
SELECT * FROM ts_stat('SELECT to_tsvector(''simple'', x) FROM (VALUES (''a b a''), (''b c''), (NULL)) v(x)') ORDER BY word
SELECT * FROM ts_stat('SELECT ''a:1A,2B c:3''::tsvector', 'a')
SELECT * FROM ts_stat('SELECT ''a:1A,2B c:3''::tsvector', 'ab') ORDER BY word
SELECT * FROM ts_stat('SELECT 1')
SELECT * FROM ts_stat('SELECT ''a''::tsvector, 1')
SELECT * FROM unnest('a:1A,2 b'::tsvector)
SELECT unnest('a:1A,2 b'::tsvector)
SELECT ts_rewrite('a & b', 'a', 'c'), ts_rewrite('a & b', 'a', ''), ts_rewrite('a', 'a', ''), ts_rewrite('a & b', 'x', 'y')
SELECT ts_rewrite('a & b & c', 'a & c', 'x | y')
SELECT ts_rewrite('a & b & c', 'c & a', 'x')
SELECT ts_rewrite('a:* & b', 'a', 'x'), ts_rewrite('a:A & b', 'a', 'x')
SELECT ts_rewrite('a <-> b & !c', 'a <-> b', 'q'), ts_rewrite('a <2> b', 'a <-> b', 'q'), ts_rewrite('!a', 'a', '')
SELECT ts_rewrite('foo & bar & qq & new & york', 'new & york', 'big & apple | nyc')
SELECT 'x y'::tsvector @@ ts_rewrite('a & b & c', 'a & c', 'x & y'), 'b x y'::tsvector @@ ts_rewrite('a & b & c', 'a & c', 'x & y')
CREATE TABLE al (t tsquery, s tsquery)
INSERT INTO al VALUES ('a', 'c'), ('b', 'd')
SELECT ts_rewrite('a & b', 'SELECT t, s FROM al')
SELECT ts_rewrite('a & b', 'SELECT t FROM al')
SELECT ts_rewrite('a & b', 'SELECT 1, 2')
SELECT to_tsvector('english', '{"a": "the fat cats", "b": ["dogs run", 5], "c": {"d": "hats"}}'::jsonb), to_tsvector('{"a": "the fat cats"}'::json)
SELECT to_tsvector('english', '{"b": "one two", "a": "three", "a": "four"}'::json), to_tsvector('english', '{"b": "one two", "a": "three"}'::jsonb)
SELECT jsonb_to_tsvector('english', '{"cat": "The Fat Rats", "dog": 123, "x": true}'::jsonb, '["key","numeric","boolean"]')
SELECT json_to_tsvector('simple', '{"cat": "The Fat Rats", "dog": 1.50, "n": null}'::json, '"all"'), json_to_tsvector('{"a": "cats"}', '["STRING"]')
SELECT json_to_tsvector('{"a":1}', '{}')
SELECT json_to_tsvector('{"a":1}', '"foo"')
SELECT json_to_tsvector('{"a":1}', '[1]')
SELECT json_to_tsvector('{"a":1}', '[]'), json_to_tsvector('{"a":1}', 'null')
SELECT ts_headline('english', '{"cat": "the \"fat\" cats", "n": [1, "cat"], "z": null}'::json, 'cat')
SELECT ts_headline('{"z": "fat cats", "a": 1}'::jsonb, 'cat', 'StartSel=<, StopSel=>'), ts_headline('fat cats'::text, 'cat', 'StartSel=<, StopSel=>')
CREATE TEXT SEARCH DICTIONARY few (TEMPLATE = simple, Accept = false)
CREATE TEXT SEARCH DICTIONARY few (TEMPLATE = simple)
CREATE TEXT SEARCH DICTIONARY eng (TEMPLATE = snowball, Language = english, StopWords = english)
CREATE TEXT SEARCH DICTIONARY nostop (TEMPLATE = snowball, Language = 'english')
CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = nope)
CREATE TEXT SEARCH DICTIONARY x (Accept = false)
CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = simple, Foo = 1)
CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = simple, StopWords = '../x')
CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = simple, StopWords = brak)
CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = snowball)
CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = snowball, Language = klingon)
CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = synonym)
CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = thesaurus)
SELECT ts_lexize('few', 'Cats'), ts_lexize('eng', 'the'), ts_lexize('nostop', 'the'), ts_lexize('public.nostop', 'cats')
SELECT dictname, dictnamespace::regnamespace, dictinitoption FROM pg_ts_dict WHERE oid >= 16384 ORDER BY 1
ALTER TEXT SEARCH DICTIONARY few (Accept = true)
ALTER TEXT SEARCH DICTIONARY few (Foo = 1)
ALTER TEXT SEARCH DICTIONARY few (Accept = maybe)
SELECT ts_lexize('few', 'Cats'), dictinitoption FROM pg_ts_dict WHERE dictname = 'few'
ALTER TEXT SEARCH DICTIONARY few (Accept)
SELECT dictinitoption FROM pg_ts_dict WHERE dictname = 'few'
CREATE TEXT SEARCH CONFIGURATION c1 (COPY = english)
CREATE TEXT SEARCH CONFIGURATION c1 (COPY = english)
CREATE TEXT SEARCH CONFIGURATION c0 (PARSER = default)
CREATE TEXT SEARCH CONFIGURATION x (COPY = nope)
CREATE TEXT SEARCH CONFIGURATION x (PARSER = nope)
CREATE TEXT SEARCH CONFIGURATION x (COPY = english, PARSER = default)
CREATE TEXT SEARCH CONFIGURATION x (FOO = english)
CREATE TEXT SEARCH CONFIGURATION x
CREATE TEXT SEARCH CONFIGURATION nope.x (COPY = english)
SELECT to_tsvector('c0', 'cats dogs')
ALTER TEXT SEARCH CONFIGURATION c0 ADD MAPPING FOR asciiword, word WITH few, eng
ALTER TEXT SEARCH CONFIGURATION c0 ADD MAPPING FOR word WITH simple
ALTER TEXT SEARCH CONFIGURATION c0 ALTER MAPPING FOR nope WITH simple
ALTER TEXT SEARCH CONFIGURATION c0 ALTER MAPPING FOR word WITH nope
SELECT to_tsvector('c0', 'cats dogs 12')
ALTER TEXT SEARCH CONFIGURATION c0 ALTER MAPPING REPLACE few WITH nostop
SELECT to_tsvector('c0', 'the cats 12')
ALTER TEXT SEARCH CONFIGURATION c0 ALTER MAPPING FOR asciiword REPLACE nostop WITH eng
SELECT to_tsvector('c0', 'the cats')
ALTER TEXT SEARCH CONFIGURATION c0 DROP MAPPING FOR int
ALTER TEXT SEARCH CONFIGURATION c0 DROP MAPPING IF EXISTS FOR int
ALTER TEXT SEARCH CONFIGURATION c0 DROP MAPPING FOR word
SELECT maptokentype, mapseqno, mapdict::regdictionary FROM pg_ts_config_map WHERE mapcfg = 'c0'::regconfig ORDER BY 1, 2
SELECT cfgname, cfgnamespace::regnamespace, cfgparser FROM pg_ts_config WHERE oid >= 16384 ORDER BY 1
SELECT to_tsquery('c1', 'cats & the'), plainto_tsquery('c1', 'the running cats'), phraseto_tsquery('c1', 'big cats'), websearch_to_tsquery('c1', '"big cats" -dogs')
CREATE TABLE d (id int PRIMARY KEY, lang regconfig, body text, v tsvector GENERATED ALWAYS AS (to_tsvector('c1', body)) STORED)
INSERT INTO d VALUES (1, 'c1', 'the running cats'), (2, 'simple', 'running cats')
INSERT INTO d VALUES (3, 'nope', 'x')
SELECT *, to_tsvector(lang, body) FROM d ORDER BY id
SELECT id FROM d WHERE lang = 'c1'::regconfig
SELECT id FROM d WHERE lang = 'c1'
SELECT id, lang::text, lang::oid > 0, pg_typeof(lang) FROM d ORDER BY lang::text
CREATE VIEW vw AS SELECT id, to_tsvector('c1', body) @@ 'cat' AS hit FROM d
ALTER TEXT SEARCH CONFIGURATION c1 RENAME TO c2
SELECT * FROM vw ORDER BY id
SELECT id, lang FROM d ORDER BY id
DROP TEXT SEARCH CONFIGURATION c2
DROP TEXT SEARCH DICTIONARY eng
CREATE SCHEMA o
ALTER TEXT SEARCH CONFIGURATION c2 SET SCHEMA o
ALTER TEXT SEARCH CONFIGURATION o.c2 SET SCHEMA nope
SELECT * FROM vw ORDER BY id
SELECT id, lang FROM d ORDER BY id
SELECT 'o.c2'::regconfig, 'o.nope'::regconfig
SELECT 'c2'::regconfig
CREATE TABLE dd (a regconfig DEFAULT 'o.c2', b regdictionary DEFAULT 'few', c regconfig[] DEFAULT '{simple,o.c2}')
INSERT INTO dd DEFAULT VALUES RETURNING *
CREATE TABLE k (c regconfig PRIMARY KEY)
INSERT INTO k VALUES ('english'), ('simple')
INSERT INTO k VALUES ('english')
SELECT c FROM k ORDER BY c
SELECT min(c), max(c) FROM k
SELECT c::text FROM k WHERE c > 'simple'::regconfig
CREATE TABLE tr (id int, lang regconfig, body text, title text, v tsvector)
CREATE TRIGGER tg BEFORE INSERT OR UPDATE ON tr FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger_column(v, lang, title, body)
INSERT INTO tr VALUES (1, 'english', 'the cats', 'dogs'), (2, 'simple', 'the cats', NULL) RETURNING v
INSERT INTO tr VALUES (3, NULL, 'the cats', 'dogs')
UPDATE tr SET lang = 'simple' WHERE id = 1 RETURNING v
UPDATE tr SET body = 'the cat' WHERE id = 1 RETURNING v
CREATE TABLE tw (id int, body text, v tsvector)
CREATE TRIGGER tg BEFORE INSERT ON tw FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger_column(v, id, body)
INSERT INTO tw VALUES (1, 'x')
SHOW default_text_search_config
SET default_text_search_config = 'nope'
SET default_text_search_config = 'simple';; SELECT to_tsvector('the cats'), get_current_ts_config();; SHOW default_text_search_config
CREATE TABLE bad (b text, v tsvector GENERATED ALWAYS AS (to_tsvector(b)) STORED)
CREATE INDEX bad_i ON d (to_tsvector(body::regconfig, body))
COMMENT ON TEXT SEARCH CONFIGURATION o.c2 IS 'moja'
COMMENT ON TEXT SEARCH DICTIONARY few IS 'mało'
SELECT obj_description('o.c2'::regconfig, 'pg_ts_config'), obj_description('few'::regdictionary, 'pg_ts_dict')
ALTER TEXT SEARCH CONFIGURATION nope RENAME TO x
ALTER TEXT SEARCH DICTIONARY nope RENAME TO x
ALTER TEXT SEARCH DICTIONARY few RENAME TO eng
ALTER TEXT SEARCH DICTIONARY few RENAME TO less
ALTER TEXT SEARCH DICTIONARY less SET SCHEMA o
SELECT 'o.less'::regdictionary, b FROM dd
DROP TEXT SEARCH CONFIGURATION nope
DROP TEXT SEARCH CONFIGURATION IF EXISTS nope, nope.x
DROP SCHEMA o
CREATE FUNCTION f(l regconfig, t text) RETURNS tsvector LANGUAGE sql IMMUTABLE AS 'SELECT to_tsvector(l, t)'
SELECT f('english', 'cats'), f('simple', 'cats')
DROP TEXT SEARCH CONFIGURATION o.c2 CASCADE
SELECT * FROM vw
SELECT id, body FROM d ORDER BY id
SELECT cfgname FROM pg_ts_config WHERE oid >= 16384
