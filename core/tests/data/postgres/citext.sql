-- mode: statements
-- Rozszerzenie citext (0.15.0, 27e1): tekst porównywany bez wielkości liter
CREATE TABLE early (a citext)
CREATE EXTENSION citext
SELECT extversion FROM pg_extension WHERE extname = 'citext'
SELECT typname, typtype, typcategory, typispreferred, typlen, typcollation = 100 FROM pg_type WHERE typname IN ('citext', '_citext') ORDER BY 1
SELECT 'Kot'::citext, 'Kot'::citext = 'KOT', 'Kot'::citext <> 'kot', 'a'::citext < 'B', 'B'::citext < 'a', 'Ab'::citext >= 'aB'
SELECT 'Żółw'::citext = 'żÓŁW', 'ŻÓŁW'::citext = 'żółw'::citext, 'ß'::citext = 'SS'
SELECT 'Kot'::citext = 'KOT'::text, 'KOT'::text = 'Kot'::citext, 'Kot'::citext = 'KOT'::varchar, 'Kot'::citext = 'KOT'::citext, 'Kot'::citext = 'Kot'::text
SELECT 'ab'::citext = 'AB '::char(4), 'ab '::citext = 'AB'
SELECT pg_typeof('a'::citext), pg_typeof('a'::citext || 'b'), pg_typeof('a'::citext || 'b'::citext), pg_typeof(lower('A'::citext)), pg_typeof(coalesce('a'::citext, 'b')), pg_typeof(coalesce('a'::citext, 'b'::text)), pg_typeof(coalesce('b'::text, 'a'::citext))
SELECT pg_typeof(ARRAY['a'::citext, 'b']), pg_typeof(CASE WHEN true THEN 'a'::citext ELSE 'b'::varchar END), pg_typeof(greatest('a'::citext, 'B')), greatest('a'::citext, 'B'), least('b'::citext, 'A')
SELECT 'a'::citext || 'b' = 'AB', upper('a'::citext) = 'a', lower('A'::citext) = 'A', ('a'::citext)::text = 'A', length('Ab'::citext)
SELECT 'Kot'::citext LIKE 'kO%', 'Kot'::citext LIKE 'kO%'::text, 'Kot'::text LIKE 'kO%'::citext, 'Kot' LIKE 'kO%'::citext, 'Kot'::citext NOT LIKE 'k%', 'Kot'::citext ILIKE 'KOT', 'Kot'::citext NOT ILIKE 'KOT'::text
SELECT 'Kot'::citext ~ '^kO', 'Kot'::citext ~ '^kO'::text, 'Kot'::text ~ '^kO'::citext, 'Kot'::citext !~ '^kO', 'Kot'::citext ~* '^kO', 'Kot'::citext !~* '^kO'
SELECT 'Kot'::citext SIMILAR TO 'k(O|a)t', 'Kot'::citext NOT SIMILAR TO 'k(O|a)t', 'Kot'::citext LIKE 'k!Ot' ESCAPE '!'
SELECT 'Kot'::citext ~~ 'kOT', 'Kot'::citext ~~* 'kOT', 'Kot'::citext !~~ 'kOT', 'Kot'::citext LIKE ANY (ARRAY['x', 'KO%']), 'Kot'::citext LIKE ALL (ARRAY['x', 'KO%'])
SELECT 'Kot'::citext IN ('pies', 'KOT'), 'Kot'::citext NOT IN ('pies', 'KOT'), 'Kot'::citext BETWEEN 'KOS' AND 'KOU', nullif('Kot'::citext, 'KOT'), 'Kot'::citext IS DISTINCT FROM 'KOT'
SELECT CASE 'Kot'::citext WHEN 'KOT' THEN 1 ELSE 2 END, 'Kot'::citext = ANY (ARRAY['KOT', 'x']), 'Kot'::citext = ANY (ARRAY['KOT', 'x']::text[]), 'KOT' = ANY (ARRAY['Kot']::citext[]), 'KOT'::text = ANY (ARRAY['Kot']::citext[])
SELECT ARRAY['Kot', 'pies']::citext[] = ARRAY['KOT', 'PIES']::citext[], ARRAY['Kot']::citext[] @> ARRAY['KOT']::citext[], ARRAY['a', 'B']::citext[] && '{b}', ARRAY['a']::citext[] < ARRAY['B']::citext[]
SELECT ARRAY['Kot']::citext[] = ARRAY['KOT']::text[]
SELECT ARRAY['Kot']::citext[] @> ARRAY['KOT']::text[]
SELECT array_position(ARRAY['a', 'B', 'b']::citext[], 'b'), array_positions(ARRAY['a', 'B', 'b']::citext[], 'b'), array_remove(ARRAY['a', 'B', 'b']::citext[], 'b'), array_replace(ARRAY['a', 'B']::citext[], 'b', 'X')
SELECT array_append(ARRAY['a']::citext[], 'B'), pg_typeof(array_append(ARRAY['a']::citext[], 'B')), pg_typeof(ARRAY['a']::citext[] || 'b'::citext), array_to_string(ARRAY['a', 'B']::citext[], '-')
SELECT replace('AbcabC'::citext, 'B', 'x'), replace('AbcabC'::citext, 'B', '[\&]'), replace('A.b.c'::citext, '.', '-'), replace('AbcabC'::citext, 'B'::text, 'x'), replace('AbcabC'::text, 'B'::citext, 'x'), replace('abc'::citext, 'z', 'x')
SELECT replace('AbcabC'::citext, 'B'::citext, 'x'::text), replace('AbcabC'::citext, 'B'::citext, 'x'::citext), pg_typeof(replace('a'::citext, 'a', 'b'))
SELECT replace('żółtaŻABA'::citext, 'Ż', 'z'), replace('a b'::citext, ' ', '_'), replace('a1b'::citext, '1', '2'), replace('a_B'::citext, '_b', '!'), replace(NULL::citext, 'a', 'b')
SELECT split_part('aXbxc'::citext, 'x', 2), split_part('aXbxc'::citext, 'x', 5), split_part('aXbxc'::citext, 'x', 0), split_part('aXbxc'::citext, 'x', -1), split_part('aXbxc'::text, 'x', -1), split_part('a.b'::citext, '.', 2)
SELECT split_part('aXbxc'::citext, 'x'::text, 2), split_part('aXbxc'::citext, 'X'::citext, 3)
SELECT strpos('abCdE'::citext, 'cD'), strpos('abCdE'::citext, 'cD'::text), strpos('abCdE'::text, 'cD'::citext), strpos('abCdE'::citext, 'z'), strpos('abc'::citext, ''), strpos('ŻÓŁW'::citext, 'łw'), position('CD' IN 'abcde'::citext)
SELECT translate('abcABC'::citext, 'aB', 'xy'), translate('abcABC'::citext, 'aB', 'x'), translate('abcABC'::citext, 'aB'::text, 'xy'), translate('abcdef'::citext, 'CB', 'bz')
SELECT regexp_match('fooBARbequeBAZ'::citext, '(bar)(BEQUE)'), regexp_match('fooBAR'::citext, 'bar', 'c'), regexp_match('fooBAR'::citext, 'bar', ''), regexp_match('fooBAR'::citext, 'bar'::text), regexp_match('fooBAR'::text, 'bar'::citext), regexp_match('fooBAR'::citext, 'zzz')
SELECT regexp_matches('fooBARbar'::citext, 'BaR', 'g')
SELECT regexp_matches('fooBARbar'::citext, 'BaR')
SELECT regexp_matches('fooBARbar'::citext, 'BaR', 'c')
SELECT * FROM regexp_matches('fooBARbar'::citext, 'BaR', 'g') m
SELECT regexp_replace('ThomasTHOMAS'::citext, 't', 'x'), regexp_replace('ThomasTHOMAS'::citext, 't', 'x', 'g'), regexp_replace('ThomasTHOMAS'::citext, 't', 'x', 'gc'), regexp_replace('Thomas'::citext, 'T(H)', '\1\&')
SELECT regexp_split_to_array('helloTworldthi'::citext, 't'), regexp_split_to_array('helloTworldthi'::citext, 't', 'c'), regexp_split_to_array('helloTworld'::citext, 't'::text)
SELECT regexp_split_to_table('helloTworldthi'::citext, 't')
SELECT * FROM regexp_split_to_table('helloTworldthi'::citext, 't', 'c') s
SELECT regexp_like('Kot'::citext, 'KOT'), regexp_count('aAa'::citext, 'a'), regexp_substr('xAa'::citext, 'a'), regexp_instr('xAa'::citext, 'a')
SELECT 'Kot'::citext COLLATE "C" = 'kot'
SELECT string_agg(DISTINCT x, ',' ORDER BY x), string_agg(x, ',' ORDER BY x || ''), string_agg(x, ',' ORDER BY x DESC) FROM (VALUES ('b'::citext), ('A'), ('a'), ('B')) v(x)
CREATE TABLE coll (a citext COLLATE "C" UNIQUE)
INSERT INTO coll VALUES ('x'), ('X')
SELECT true::citext, 12::citext, '1.5'::numeric::citext, 'x'::varchar(3)::citext, 'ab'::char(4)::citext || '|', '12'::citext::int, 'abcdef'::citext::varchar(3), 'abc'::citext::char(5), '2024-01-02'::citext::date
SELECT cast('A' AS citext), citext 'Ab', citext('Ab'), 'Ab'::citext::text, '"a"'::citext::jsonb, to_jsonb('Ab'::citext), json_build_object('k'::citext, 'V'::citext)
SELECT to_tsvector('english', 'The Cats'::citext), 'a'::citext::bytea, md5('A'::citext) = md5('A'), concat('a'::citext, 'B'), format('%s %L %I', 'A'::citext, 'B'::citext, 'C'::citext), quote_literal('A'::citext)
SELECT initcap('ab'::citext), reverse('Ab'::citext), left('Abc'::citext, 2), substring('Abc'::citext, 2), substring('Abc'::citext FROM 'B.*'), trim('  A '::citext), btrim('xAx'::citext, 'X'), rpad('A'::citext, 3, 'b'), starts_with('Abc'::citext, 'ab'), 'Abc'::citext ^@ 'ab'
CREATE TABLE users (id int PRIMARY KEY, email citext UNIQUE NOT NULL, nick varchar(20), tags citext[])
INSERT INTO users VALUES (1, 'Ala@Example.com', 'Ala', '{Kot,pies}'), (2, 'ola@example.com', 'OLA', '{KOT}'), (3, 'Ewa@example.COM', 'ewa', '{ryba}')
INSERT INTO users VALUES (4, 'ALA@example.com', 'x', NULL)
INSERT INTO users SELECT 5, 'Jan@example.com'::text, 'jan', ARRAY['x']::text[]
INSERT INTO users VALUES (1, 'EWA@example.com', 'x', '{}') ON CONFLICT (email) DO UPDATE SET nick = 'changed', email = excluded.email
SELECT * FROM users ORDER BY email
SELECT id FROM users WHERE email = 'OLA@EXAMPLE.COM'
SELECT id FROM users WHERE email = 'OLA@EXAMPLE.COM'::text
SELECT id FROM users WHERE nick = 'ola'::citext
SELECT id FROM users WHERE nick::citext = 'ola'
SELECT id FROM users WHERE email > 'b' ORDER BY email DESC
SELECT id FROM users WHERE email LIKE 'ALA%' OR email ~ '^ola' ORDER BY id
SELECT id FROM users WHERE tags @> '{kot}' ORDER BY id
SELECT id FROM users WHERE 'KOT' = ANY (tags) ORDER BY id
UPDATE users SET email = upper(email) WHERE id = 2
UPDATE users SET email = 'ala@EXAMPLE.com' WHERE id = 1
SELECT email FROM users WHERE id < 3 ORDER BY id
SELECT min(email), max(email), pg_typeof(max(email)), count(DISTINCT lower(email)) FROM users
SELECT array_agg(email ORDER BY email), string_agg(email, ',' ORDER BY email), pg_typeof(string_agg(email, ',')) FROM users
CREATE TABLE w (n int, a citext, b text)
INSERT INTO w VALUES (1, 'a', 'a'), (2, 'A', 'A'), (3, 'B', 'B'), (4, 'b', 'a'), (5, 'c', 'C'), (6, NULL, NULL)
SELECT lower(a::text), count(*) FROM w GROUP BY a, lower(a::text) ORDER BY 1
SELECT count(*), count(DISTINCT a), count(DISTINCT b) FROM w
SELECT count(*) FROM (SELECT DISTINCT a FROM w) x
SELECT count(*) FROM (SELECT a FROM w UNION SELECT 'C') x
SELECT count(*) FROM (SELECT a FROM w UNION SELECT 'C'::text) x
SELECT count(*) FROM (SELECT a FROM w INTERSECT SELECT 'C'::citext) x
SELECT x.n, y.n FROM w x JOIN w y ON x.a = y.a ORDER BY 1, 2
SELECT x.n, y.n FROM w x JOIN w y ON x.a = y.b ORDER BY 1, 2
SELECT n, rank() OVER (ORDER BY a), count(*) OVER (PARTITION BY a) FROM w ORDER BY n
SELECT n FROM w WHERE a IN (SELECT 'B'::citext) ORDER BY n
SELECT n FROM w WHERE (a, n) = ('B', 4) OR (a, n) > ('B', 4) ORDER BY n
CREATE INDEX w_a ON w (a citext_ops)
CREATE INDEX w_p ON w (a citext_pattern_ops)
CREATE INDEX w_x ON w (b citext_ops)
CREATE INDEX w_l ON w (lower(a))
CREATE TABLE dom_t (a int)
CREATE DOMAIN mail AS citext CHECK (VALUE ~ '^[a-z]+@[a-z]+$')
SELECT 'ALA@X'::mail, 'ALA@X'::mail = 'ala@x', pg_typeof('ALA@X'::mail), 'ALA'::mail
SELECT 'ALA@X'::mail, 'ALA@X'::mail = 'ala@x', pg_typeof('ALA@X'::mail), replace('ALA@X'::mail, 'a', 'b')
CREATE TABLE m (e mail PRIMARY KEY)
INSERT INTO m VALUES ('Ala@x'), ('ala@X')
CREATE TABLE parent (code citext PRIMARY KEY)
CREATE TABLE child (code citext REFERENCES parent)
CREATE TABLE child2 (code text REFERENCES parent)
INSERT INTO parent VALUES ('Abc')
INSERT INTO child VALUES ('ABC')
INSERT INTO child VALUES ('x')
DELETE FROM parent
SELECT * FROM parent NATURAL JOIN child
CREATE TABLE chk (a citext CHECK (a IN ('yes', 'no')), b citext DEFAULT 'Zero', c text GENERATED ALWAYS AS (replace(a, 'Y', 'x')) STORED)
INSERT INTO chk VALUES ('YES'), ('No')
INSERT INTO chk VALUES ('maybe')
SELECT * FROM chk ORDER BY a
CREATE VIEW v AS SELECT a, replace(a, 'E', '3') AS r FROM chk
SELECT * FROM v ORDER BY a
SELECT column_name, data_type, udt_schema, udt_name, collation_name, character_maximum_length FROM information_schema.columns WHERE table_name = 'users' ORDER BY ordinal_position
CREATE FUNCTION f(citext) RETURNS text LANGUAGE sql AS $$ SELECT 'citext ' || $1 $$
SELECT f('a'), f('a'::citext)
SELECT f('a'::text)
CREATE FUNCTION g(text) RETURNS text LANGUAGE sql AS $$ SELECT 'text ' || $1 $$
SELECT g('a'::citext)
CREATE FUNCTION h(a citext) RETURNS boolean LANGUAGE plpgsql AS $$ DECLARE b citext := 'KOT'; BEGIN RETURN a = b; END $$
SELECT h('kot')
ALTER TABLE w ALTER COLUMN b TYPE citext
SELECT count(DISTINCT b) FROM w
ALTER TABLE w ALTER COLUMN b TYPE text
SELECT count(DISTINCT b) FROM w
CREATE TABLE p (k citext, n int) PARTITION BY LIST (k)
CREATE TABLE p1 PARTITION OF p FOR VALUES IN ('a', 'b')
CREATE TABLE p2 PARTITION OF p FOR VALUES IN ('A')
INSERT INTO p VALUES ('A', 1), ('B', 2)
INSERT INTO p VALUES ('C', 1)
SELECT n FROM p WHERE k = 'a'
CREATE TYPE pair AS (x citext, y int)
SELECT ROW('A', 1)::pair = ROW('a', 1)::pair, (ROW('A', 1)::pair).x = 'a'
CREATE TYPE words AS RANGE (subtype = citext)
SELECT words('a', 'C') @> 'B'::citext, words('a', 'C') = words('A', 'c')
DROP TYPE citext
DROP EXTENSION citext
DROP FUNCTION replace(citext, citext, citext)
CREATE SCHEMA ext
ALTER EXTENSION citext SET SCHEMA ext
SELECT count(*) FROM users WHERE email = 'ALA@example.com'::ext.citext
SET search_path = public, ext
SELECT count(*) FROM users WHERE email = 'ALA@example.com'
SELECT 'x'::citext = 'X'
SELECT * FROM v ORDER BY a
DROP EXTENSION citext CASCADE
SELECT column_name FROM information_schema.columns WHERE table_name IN ('users', 'w', 'chk') ORDER BY table_name, ordinal_position
SELECT 'x'::citext
