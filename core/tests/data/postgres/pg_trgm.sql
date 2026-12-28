-- mode: statements
-- Rozszerzenie pg_trgm (0.15.0, 27e2): podobieństwo tekstów i indeks trójek
SELECT similarity('a', 'b')
SELECT 'a'::text % 'b'::text
CREATE TABLE early (w text) ;; CREATE INDEX ON early USING gin (w gin_trgm_ops)
CREATE EXTENSION pg_trgm
SELECT extversion FROM pg_extension WHERE extname = 'pg_trgm'
SELECT proname, pg_get_function_identity_arguments(oid), prorettype::regtype, provolatile, proisstrict FROM pg_proc WHERE proname IN ('set_limit', 'show_limit', 'show_trgm', 'similarity', 'similarity_op', 'similarity_dist', 'word_similarity', 'word_similarity_op', 'word_similarity_commutator_op', 'word_similarity_dist_op', 'word_similarity_dist_commutator_op', 'strict_word_similarity', 'strict_word_similarity_op', 'strict_word_similarity_commutator_op', 'strict_word_similarity_dist_op', 'strict_word_similarity_dist_commutator_op') ORDER BY proname
SELECT oprname, oprleft::regtype, oprright::regtype, oprresult::regtype, (SELECT c.oprname FROM pg_operator c WHERE c.oid = o.oprcom) AS other, oprcode::text FROM pg_operator o WHERE oid >= 16384 ORDER BY oprname
SELECT opcname, opcdefault, opcintype::regtype, amname FROM pg_opclass JOIN pg_am a ON a.oid = opcmethod WHERE opcname = 'gin_trgm_ops'
SELECT show_trgm(''), show_trgm('(*&^$@%@'), show_trgm('a b c'), show_trgm(' a b c '), show_trgm('aA bB cC'), show_trgm(' aA bB cC ')
SELECT show_trgm('a b C0*%^'), show_trgm('cat'), show_trgm('foo|bar'), show_trgm('a_b-c'), show_trgm('aaa aaaa'), show_trgm('x'), show_trgm(NULL)
SELECT show_trgm('żaba')
SELECT similarity('wow', 'WOWa '), similarity('wow', ' WOW '), similarity('---', '####---'), similarity('word', 'two words'), similarity('', ''), similarity('a', ''), similarity('abc', 'abc'), similarity('abc', 'xyz')
SELECT similarity('Kowalski', 'Kowalska'), similarity('Kowalski', 'Nowak'), similarity('Warszawa', 'warzsawa'), similarity('aaaa', 'aa'), similarity('a b', 'b a'), similarity(NULL, 'a')
SELECT similarity('żółw', 'żółwik'), similarity('ŻÓŁW', 'żółw'), similarity('zolw', 'żółw'), similarity('日本語', '日本'), similarity('łódź', 'Łodzianin')
SELECT word_similarity('word', 'two words'), word_similarity('two words', 'word'), strict_word_similarity('word', 'two words'), strict_word_similarity('two words', 'word'), similarity('word', 'words')
SELECT word_similarity('kan', 'Kazan and Kansas'), strict_word_similarity('kan', 'Kazan and Kansas'), word_similarity('baykal', 'Lake Baikal region'), strict_word_similarity('baykal', 'Lake Baikal region'), word_similarity('Baykal', 'kabankala')
SELECT word_similarity('', 'abc'), word_similarity('abc', ''), word_similarity('', ''), strict_word_similarity('abc', ''), strict_word_similarity('', 'abc'), word_similarity('abc', 'xyz abd ab'), strict_word_similarity('abc', 'xyz abd ab')
SELECT word_similarity('a b', 'b a c a b'), strict_word_similarity('a b', 'b a c a b'), word_similarity('one two', 'two one three one two'), strict_word_similarity('one two', 'two one three one two'), word_similarity('aaa', 'aa aaa aaaa'), strict_word_similarity('aaa', 'aa aaa aaaa')
SELECT word_similarity('żół', 'mały żółwik'), strict_word_similarity('żół', 'mały żółwik'), word_similarity('kot', 'kotek kot kocur'), strict_word_similarity('koty', 'kotek kot kocur')
SELECT 'word' % 'two words', 'word' <-> 'two words', 'word' <% 'two words', 'two words' %> 'word', 'word' <<% 'two words', 'two words' %>> 'word'
SELECT 'word' <<-> 'two words', 'two words' <->> 'word', 'word' <<<-> 'two words', 'two words' <->>> 'word', 'two words' <<-> 'word', 'word' <->> 'two words'
SELECT pg_typeof('a' <-> 'b'::text), pg_typeof(similarity('a', 'b')), 'a'::varchar % 'a'::varchar, 'a'::text % 'a'::varchar, 7 % 4, 7.5 % 2, 'a'::char(3) % 'a'
SELECT 1 % 'a'
SELECT '7' % '4'
SELECT '1' <-> '2'
SELECT show_limit() ;; SHOW pg_trgm.similarity_threshold ;; SHOW pg_trgm.word_similarity_threshold ;; SHOW pg_trgm.strict_word_similarity_threshold
SELECT set_limit(0.5), show_limit() ;; SELECT show_limit(), 'kot' % 'kotek', 'kot' % 'koty' ;; SHOW pg_trgm.similarity_threshold ;; RESET pg_trgm.similarity_threshold ;; SELECT show_limit()
SELECT show_limit() ;; SET pg_trgm.similarity_threshold = 0.7 ;; SELECT show_limit(), 'abc' % 'abcd', current_setting('pg_trgm.similarity_threshold')
SELECT show_limit() ;; SET pg_trgm.word_similarity_threshold = 0.9 ;; SET pg_trgm.strict_word_similarity_threshold = 0.2 ;; SELECT 'kot' <% 'kotek', 'kot' <<% 'kotek', 'kot' %> 'kotek', 'kot' %>> 'kotek'
SELECT show_limit() ;; SET pg_trgm.similarity_threshold = 0 ;; SELECT 'abc' % 'xyz', '' % '' ;; SET pg_trgm.similarity_threshold = 1 ;; SELECT 'abc' % 'abc', 'abc' % 'abcd'
SELECT show_limit() ;; SET pg_trgm.similarity_threshold = 1.5
SELECT show_limit() ;; SET pg_trgm.similarity_threshold = 'much'
SELECT show_limit() ;; SET pg_trgm.unknown = 1
SELECT set_limit(-1)
SELECT set_limit(1.5)
CREATE TABLE w (id int PRIMARY KEY, t text, v varchar(40), n int)
INSERT INTO w VALUES (1, 'the quick brown fox', 'Kowalski', 1), (2, 'Quick brown foxes', 'Kowalska', 1), (3, 'lazy dog', 'Nowak', 2), (4, 'quickly done', 'Nowakowski', 2), (5, '100% sure_thing', 'kowal', 3), (6, '', NULL, 3), (7, NULL, 'Żółkiewski', 4)
CREATE INDEX w_t ON w USING gin (t gin_trgm_ops)
CREATE INDEX w_v ON w USING gin (v gin_trgm_ops)
CREATE INDEX w_l ON w USING gin (lower(t) gin_trgm_ops) WHERE n < 3
SELECT indexdef FROM pg_indexes WHERE indexname LIKE 'w__' ORDER BY 1
SELECT id, similarity(t, 'quick fox') FROM w WHERE t % 'quick fox' ORDER BY 2 DESC, 1
SELECT id, t <-> 'quick fox' AS d FROM w ORDER BY d, id
SELECT id, word_similarity('quik', t) FROM w WHERE 'quik' <% t ORDER BY 2 DESC, 1
SELECT id FROM w WHERE t %> 'brown' ORDER BY id
SELECT id FROM w WHERE t %>> 'brown' ORDER BY id
SELECT id, similarity(v, 'Kowal') FROM w WHERE v % 'Kowal' ORDER BY 2 DESC, 1
SELECT id FROM w WHERE t LIKE '%quick%' ORDER BY id
SELECT id FROM w WHERE t ILIKE '%QUICK br%' ORDER BY id
SELECT id FROM w WHERE t LIKE '%0\%%' OR t LIKE '%e\_t%' ORDER BY id
SELECT id FROM w WHERE t LIKE '%' ORDER BY id
SELECT id FROM w WHERE t ~ 'qui(ck|et).*fox' ORDER BY id
SELECT id FROM w WHERE t ~* '^quick' ORDER BY id
SELECT id FROM w WHERE t ~ '(foo|dog)$' ORDER BY id
SELECT id FROM w WHERE v ILIKE '%ŻÓŁK%' ORDER BY id
SELECT id FROM w WHERE t = 'lazy dog'
SELECT id FROM w WHERE t % 'zzz'
SELECT a.id, b.id FROM w a JOIN w b ON a.v % b.v AND a.id < b.id ORDER BY 1, 2
SELECT show_limit() ;; SELECT id FROM w WHERE t LIKE '%row%' ORDER BY id ;; SELECT id FROM w WHERE t ~ 'b.own' ORDER BY id ;; SELECT id FROM w WHERE t % 'brown foxes' ORDER BY id
CREATE INDEX ON w USING gin (id gin_trgm_ops)
CREATE INDEX ON w USING gin (t gist_trgm_ops)
CREATE INDEX ON w USING gist (t gin_trgm_ops)
CREATE INDEX ON w (t gin_trgm_ops)
CREATE INDEX w_siglen ON w USING gist (t gist_trgm_ops(siglen = 64))
CREATE INDEX ON w USING gist (t gist_trgm_ops(siglen = 5000))
CREATE INDEX ON w USING gist (t gist_trgm_ops(len = 5))
SELECT id FROM w ORDER BY t <-> 'lazy dog', id LIMIT 2
CREATE INDEX ON w ((t OPERATOR(public.%) 'a'))
CREATE INDEX ON w (similarity(t, 'a'))
DROP INDEX w_siglen
DROP FUNCTION similarity(text, text)
DROP OPERATOR % (text, text)
DROP EXTENSION pg_trgm
CREATE SCHEMA ext ;; ALTER EXTENSION pg_trgm SET SCHEMA ext
SELECT 'a'::text % 'b'::text
SELECT 'a' OPERATOR(ext.%) 'a', ext.similarity('a', 'b')
SELECT id FROM w WHERE t LIKE '%quick%' ORDER BY id
DROP EXTENSION pg_trgm CASCADE
SELECT count(*) FROM pg_indexes WHERE indexname LIKE 'w__'
SELECT id FROM w WHERE t LIKE '%quick%' ORDER BY id
