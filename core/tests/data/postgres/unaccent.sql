-- mode: statements
-- unaccent (0.15.0, 27d2): funkcja i słownik pełnego tekstu, który usuwa znaki diakrytyczne
SELECT unaccent('ą')
CREATE TEXT SEARCH DICTIONARY early (TEMPLATE = unaccent, RULES = 'unaccent')
CREATE EXTENSION unaccent
SELECT unaccent('foobar'), unaccent('unaccent', 'foobar'), ts_lexize('unaccent', 'foobar')
SELECT unaccent('ёлка'), unaccent('unaccent', 'ёлка'), ts_lexize('unaccent', 'ёлка')
SELECT unaccent('ЁЖИК'), unaccent('unaccent', 'ЁЖИК'), ts_lexize('unaccent', 'ЁЖИК')
SELECT unaccent('˃˖˗˜'), unaccent('unaccent', '˃˖˗˜'), ts_lexize('unaccent', '˃˖˗˜')
SELECT unaccent('À'), unaccent('unaccent', 'À'), ts_lexize('unaccent', 'À')
SELECT unaccent('℃℉'), unaccent('unaccent', '℃℉'), ts_lexize('unaccent', '℃℉')
SELECT unaccent('℗'), unaccent('unaccent', '℗'), ts_lexize('unaccent', '℗')
SELECT unaccent('1½'), unaccent('unaccent', '1½'), ts_lexize('unaccent', '1½')
SELECT unaccent('〝'), unaccent('unaccent', '〝'), ts_lexize('unaccent', '〝')
SELECT unaccent('ℌ'), unaccent('unaccent', 'ℌ'), ts_lexize('unaccent', 'ℌ')
SELECT unaccent('Zażółć gęślą jaźń'), unaccent('unaccent', 'Zażółć gęślą jaźń'), ts_lexize('unaccent', 'Zażółć gęślą jaźń')
SELECT unaccent('ŁÓDŹ Øresund Straße Æther œuvre'), unaccent('unaccent', 'ŁÓDŹ Øresund Straße Æther œuvre'), ts_lexize('unaccent', 'ŁÓDŹ Øresund Straße Æther œuvre')
SELECT unaccent('ﬁrst ﬃ ㎞ № ™ ² Ⅳ ⓐ ⒜ Ａ！'), unaccent('unaccent', 'ﬁrst ﬃ ㎞ № ™ ² Ⅳ ⓐ ⒜ Ａ！'), ts_lexize('unaccent', 'ﬁrst ﬃ ㎞ № ™ ² Ⅳ ⓐ ⒜ Ａ！')
SELECT unaccent('Ά ώ ᾧ ϓ'), unaccent('unaccent', 'Ά ώ ᾧ ϓ'), ts_lexize('unaccent', 'Ά ώ ᾧ ϓ')
SELECT unaccent('ệ ḥ ṩ'), unaccent('unaccent', 'ệ ḥ ṩ'), ts_lexize('unaccent', 'ệ ḥ ṩ')
SELECT unaccent('漢字 かな'), unaccent('unaccent', '漢字 かな'), ts_lexize('unaccent', '漢字 かな')
SELECT unaccent(''), unaccent('unaccent', ''), ts_lexize('unaccent', '')
SELECT unaccent('Đorđe ħ ı ŋ þ'), unaccent('unaccent', 'Đorđe ħ ı ŋ þ'), ts_lexize('unaccent', 'Đorđe ħ ı ŋ þ')
SELECT unaccent('e' || chr(769) || chr(803) || ' a' || chr(8413) || ' o' || chr(867) || ' ' || chr(173) || ' ' || chr(160) || 'x')
SELECT unaccent(NULL), unaccent('unaccent', NULL), unaccent(NULL::regdictionary, 'ą')
SELECT unaccent('simple', 'The ŻÓŁW'), unaccent('english_stem', 'Running'), unaccent('english_stem', 'the')
SELECT unaccent('nope', 'x')
SELECT unaccent('ą'::varchar), unaccent('unaccent'::regdictionary, 'ą'), pg_typeof(unaccent('ą'))
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(160, 591) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(592, 767) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(768, 1023) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(1024, 1327) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(1328, 7423) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(7424, 7679) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(7680, 8191) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(8192, 8335) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(8352, 8447) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(8448, 8591) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(8592, 9215) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(9216, 9727) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(9728, 11263) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(11264, 11775) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(11776, 13311) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(13312, 42783) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(42784, 42943) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(43824, 43887) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(63744, 65535) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(65536, 119807) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(119808, 120777) i WHERE unaccent(chr(i)) <> chr(i)
SELECT count(*), md5(string_agg(i || unaccent(chr(i)), ',' ORDER BY i)) FROM generate_series(127232, 127487) i WHERE unaccent(chr(i)) <> chr(i)
SELECT i, unaccent(chr(i)) FROM generate_series(383, 603) i WHERE unaccent(chr(i)) <> chr(i) AND i % 7 = 0
CREATE TEXT SEARCH CONFIGURATION fr (COPY = french)
ALTER TEXT SEARCH CONFIGURATION fr ALTER MAPPING FOR hword, hword_part, word WITH unaccent, french_stem
SELECT to_tsvector('fr', 'Hôtels de la Mer'), to_tsvector('fr', 'Hôtels de la Mer') @@ to_tsquery('fr', 'Hotels')
SELECT to_tsquery('fr', 'Hôtel & été'), plainto_tsquery('fr', 'les élèves'), phraseto_tsquery('fr', 'élève à côté')
SELECT ts_headline('fr', 'Hôtel de la Mer', to_tsquery('fr', 'Hôtels'))
SELECT ts_headline('fr', 'Hôtel de la Mer', to_tsquery('fr', 'hotel'))
SELECT * FROM ts_debug('fr', 'Hôtel de été')
CREATE TEXT SEARCH CONFIGURATION bare (COPY = simple)
ALTER TEXT SEARCH CONFIGURATION bare ALTER MAPPING FOR word, asciiword WITH unaccent
SELECT to_tsvector('bare', 'żółw idzie żwawo')
ALTER TEXT SEARCH CONFIGURATION bare ALTER MAPPING FOR word, asciiword WITH unaccent, unaccent, simple
SELECT to_tsvector('bare', 'żółw idzie żwawo')
CREATE TEXT SEARCH DICTIONARY d1 (TEMPLATE = unaccent)
CREATE TEXT SEARCH DICTIONARY d1 (TEMPLATE = unaccent, RULES = 'unaccent', nope = 'x')
CREATE TEXT SEARCH DICTIONARY d1 (TEMPLATE = unaccent, RULES = 'no_such_rules')
CREATE TEXT SEARCH DICTIONARY d1 (TEMPLATE = unaccent, RULES = 'unaccent')
SELECT unaccent('d1', 'żółw'), ts_lexize('d1', 'kot')
SELECT dictname, dictinitoption, tmplname FROM pg_ts_dict d JOIN pg_ts_template t ON t.oid = d.dicttemplate WHERE dictname IN ('unaccent', 'd1') ORDER BY 1
SELECT t.typname FROM pg_ts_template x JOIN pg_depend d ON d.objid = x.oid AND d.deptype = 'e' JOIN pg_extension e ON e.oid = d.refobjid JOIN pg_type t ON t.typname = 'text' WHERE tmplname = 'unaccent'
SELECT pg_get_function_arguments(oid), pg_get_function_result(oid), prosrc, provolatile, proisstrict FROM pg_proc WHERE proname = 'unaccent' ORDER BY 1
CREATE TABLE t (id int PRIMARY KEY, a text)
INSERT INTO t VALUES (1, 'Żółw'), (2, 'zolw'), (3, 'kot')
SELECT id FROM t WHERE unaccent(lower(a)) = 'zolw' ORDER BY 1
CREATE INDEX i ON t (unaccent(a))
CREATE FUNCTION plain(text) RETURNS text LANGUAGE sql IMMUTABLE STRICT AS $$ SELECT public.unaccent('public.unaccent'::regdictionary, $1) $$
CREATE INDEX i ON t (plain(lower(a)))
SELECT id FROM t WHERE plain(lower(a)) = 'zolw' ORDER BY 1
DROP TEXT SEARCH DICTIONARY unaccent
DROP TEXT SEARCH DICTIONARY unaccent CASCADE
DROP EXTENSION unaccent
DROP TEXT SEARCH CONFIGURATION fr, bare
DROP EXTENSION unaccent
DROP TEXT SEARCH DICTIONARY d1
DROP EXTENSION unaccent
CREATE SCHEMA ext
CREATE EXTENSION unaccent SCHEMA ext
SELECT unaccent('ą')
SELECT ext.unaccent('ą'), ext.unaccent('ext.unaccent', 'ą')
SELECT ext.unaccent('unaccent', 'ą')
CREATE TEXT SEARCH DICTIONARY d2 (TEMPLATE = unaccent, RULES = 'unaccent')
CREATE TEXT SEARCH DICTIONARY d2 (TEMPLATE = ext.unaccent, RULES = 'unaccent')
ALTER EXTENSION unaccent SET SCHEMA public
SELECT unaccent('ą'), unaccent('d2', 'ą')
ALTER TEXT SEARCH DICTIONARY unaccent RENAME TO other
SELECT unaccent('ą')
SELECT unaccent('other', 'ą')
DROP EXTENSION unaccent CASCADE
SELECT count(*) FROM pg_ts_dict WHERE dictname IN ('other', 'd2')
SELECT count(*) FROM pg_ts_template WHERE tmplname = 'unaccent'
