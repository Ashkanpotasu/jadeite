-- mode: statements
-- Własne operatory (0.14.0, 26f3).
CREATE FUNCTION near(a int, b int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT abs(a - b) <= 1'
CREATE FUNCTION far(a int, b int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT abs(a - b) > 1'
CREATE FUNCTION twice(a bigint) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT a * 2'
CREATE FUNCTION plain(a int, b int) RETURNS int LANGUAGE sql AS 'SELECT a * 10 + b'
CREATE FUNCTION many(a int, b int) RETURNS SETOF int LANGUAGE sql AS 'SELECT a'
CREATE FUNCTION glue(a text, b text) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT a || '+' || b $$
CREATE OPERATOR === (LEFTARG = int, RIGHTARG = int, FUNCTION = near, COMMUTATOR = ===, NEGATOR = !===)
CREATE OPERATOR !=== (LEFTARG = int, RIGHTARG = int, PROCEDURE = far, COMMUTATOR = !===, NEGATOR = ===, RESTRICT = neqsel, JOIN = neqjoinsel)
CREATE OPERATOR @#@ (RIGHTARG = bigint, FUNCTION = twice)
CREATE OPERATOR ==> (LEFTARG = int, RIGHTARG = int, FUNCTION = plain)
CREATE OPERATOR + (LEFTARG = text, RIGHTARG = text, FUNCTION = glue)
SELECT 1 === 2, 1 === 3, 1 !=== 3, NOT 1 === 3, 1 + 1 === 1 + 2, NULL === 1
SELECT @#@ 5, @#@ @#@ 5, 1 + @#@ 5, @#@ 1 + 2, - @#@ 3
SELECT 1 ==> 2 ==> 3, 1 ==> 2 * 3, 1 ==> 2 = 12, 1 ==> 2 BETWEEN 1 AND 20
SELECT 'a'::text + 'b'::text, 1 + 2, '1' + 2, 'a'::varchar + 'b'::varchar
SELECT 'a'::text + 'b'
SELECT 'a' + 'b'
SELECT 'a'::text + 1
SELECT 1 OPERATOR(public.===) 2, OPERATOR(public.@#@) 4, 1 OPERATOR(pg_catalog.+) 2, 'a'::text OPERATOR(public.+) 'b'
SELECT 1 OPERATOR(public.+) 2
SELECT 1 OPERATOR(pg_catalog.===) 2
SELECT 1 OPERATOR(nowhere.===) 2
SELECT '1' === 2, 1 === '2', 1::smallint === 2::smallint
SELECT 'a' === 1
SELECT 1::bigint === 1
SELECT 'a'::text === 1
SELECT @#@ 24.0
SELECT @@##@@ 24
SELECT 1 <=> 1
SELECT 1 === ANY (ARRAY[5, 2]), 1 === ALL ('{1,2}'), 1 !=== ANY (SELECT 5), 1 === ANY (SELECT 5), 1 OPERATOR(public.===) ANY (ARRAY[2])
SELECT 1 ==> ANY (ARRAY[1])
SELECT 1 <=> ANY (ARRAY[1])
SELECT 1 !=-1
SELECT 2 !=/**/ 1, 2<=-1, 2>=-1, true<>-1 BETWEEN 1 AND 1
SELECT 10 !=-
CREATE OPERATOR === (LEFTARG = int, RIGHTARG = int, FUNCTION = near)
CREATE OPERATOR => (RIGHTARG = bigint, FUNCTION = twice)
CREATE OPERATOR #@%# (RIGHTARG = bigint, FUNCTION = twice, INVALID_ATT = int)
CREATE OPERATOR #@%1 (FUNCTION = twice)
CREATE OPERATOR #@%% (FUNCTION = twice)
CREATE OPERATOR #@%% (LEFTARG = bigint, FUNCTION = twice)
CREATE OPERATOR #@%% (RIGHTARG = bigint)
CREATE OPERATOR #@%% (LEFTARG = SETOF int, RIGHTARG = int, FUNCTION = near)
CREATE OPERATOR #@%% (LEFTARG = text, RIGHTARG = text, FUNCTION = near)
CREATE OPERATOR #@%% (LEFTARG = brak, RIGHTARG = int, FUNCTION = near)
CREATE OPERATOR #@%% (LEFTARG = int, RIGHTARG = int, FUNCTION = brak)
CREATE OPERATOR brak.#@%% (LEFTARG = int, RIGHTARG = int, FUNCTION = near)
CREATE OPERATOR #@%% (LEFTARG = int, RIGHTARG = int, FUNCTION = near, NEGATOR = #@%%)
CREATE OPERATOR #@%% (LEFTARG = int, RIGHTARG = int, FUNCTION = near, NEGATOR = ===)
CREATE OPERATOR #@%% (LEFTARG = int, RIGHTARG = int, FUNCTION = near, COMMUTATOR = ===)
CREATE OPERATOR #@%% (LEFTARG = int, RIGHTARG = int, FUNCTION = near, COMMUTATOR = <<)
CREATE OPERATOR #@%% (LEFTARG = int, RIGHTARG = int, FUNCTION = near, NEGATOR = <<)
CREATE OPERATOR #@%% (LEFTARG = int, RIGHTARG = int, FUNCTION = plain, NEGATOR = #@%)
CREATE OPERATOR #@%% (LEFTARG = int, RIGHTARG = int, FUNCTION = plain, HASHES)
CREATE OPERATOR #@%% (LEFTARG = int, RIGHTARG = int, FUNCTION = plain, MERGES)
CREATE OPERATOR #@%% (LEFTARG = int, RIGHTARG = int, FUNCTION = plain, RESTRICT = eqsel)
CREATE OPERATOR #@%% (LEFTARG = int, RIGHTARG = int, FUNCTION = near, RESTRICT = brak)
CREATE OPERATOR #@%% (RIGHTARG = bigint, FUNCTION = twice, COMMUTATOR = #@%)
CREATE OPERATOR <~~> (LEFTARG = int, RIGHTARG = int, FUNCTION = int4eq, COMMUTATOR = <~~>, HASHES, MERGES)
SELECT 1 <~~> 1, 1 <~~> 2
SELECT oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, oprcode, oprrest, oprjoin FROM pg_operator WHERE oprnamespace = 'public'::regnamespace ORDER BY oprname COLLATE "C", oprleft
SELECT o.oprname, c.oprname, n.oprname FROM pg_operator o LEFT JOIN pg_operator c ON c.oid = o.oprcom LEFT JOIN pg_operator n ON n.oid = o.oprnegate WHERE o.oprname IN ('===', '!===', '<~~>', '==>') ORDER BY o.oprname COLLATE "C"
SELECT oid, oprname, oprkind, oprcanmerge, oprcanhash, oprcom, oprnegate, oprresult::regtype FROM pg_operator WHERE oprleft = 'integer'::regtype AND oprright = 'integer'::regtype AND oid < 16384 ORDER BY oid
SELECT oid, oprname, oprleft::regtype, oprresult::regtype FROM pg_operator WHERE oprright = 'text'::regtype AND oid < 16384 AND oprname IN ('||', '=', '~~', '->', '^@') ORDER BY oid
COMMENT ON OPERATOR === (int, int) IS 'blisko'
COMMENT ON OPERATOR @#@ (NONE, bigint) IS 'dwa razy'
COMMENT ON OPERATOR ###### (NONE, int) IS 'x'
COMMENT ON OPERATOR ###### (int, NONE) IS 'x'
SELECT oprname, obj_description(oid, 'pg_operator'), pg_operator_is_visible(oid) FROM pg_operator WHERE oprname IN ('===', '@#@') ORDER BY 1
ALTER OPERATOR ==> (int, int) SET (RESTRICT = NONE, JOIN = NONE)
ALTER OPERATOR ==> (int, int) SET (NEGATOR = ==>)
ALTER OPERATOR <~~> (int, int) SET (HASHES = false)
ALTER OPERATOR <~~> (int, int) SET (HASHES, MERGES)
ALTER OPERATOR <~~> (int, int) SET (COMMUTATOR = ===)
ALTER OPERATOR <~~> (int, int) SET (BRAK = 1)
ALTER OPERATOR <~~> (int, int) SET (LEFTARG = int)
ALTER OPERATOR #### (int, int) SET (RESTRICT = NONE)
CREATE TABLE t (id int PRIMARY KEY, a int, b int CHECK (b === 5), c boolean DEFAULT (1 === 2), g boolean GENERATED ALWAYS AS (a === 10) STORED)
CREATE INDEX near_ten ON t ((a === 10))
INSERT INTO t (id, a, b) VALUES (1, 9, 4), (2, 50, 6)
INSERT INTO t (id, b) VALUES (3, 9)
SELECT * FROM t ORDER BY id
CREATE VIEW v AS SELECT id, a === 9 AS near_nine FROM t WHERE b === 5
SELECT * FROM v ORDER BY id
SELECT x.id FROM t x JOIN t y ON x.b === y.b - 1 ORDER BY 1
DROP OPERATOR === (int, int)
DROP FUNCTION near(int, int)
CREATE SCHEMA lib
ALTER OPERATOR === (int, int) SET SCHEMA lib
SELECT 1 === 1
SELECT 1 OPERATOR(lib.===) 1
SELECT * FROM v ORDER BY id
DROP SCHEMA lib
DROP SCHEMA lib CASCADE
SELECT column_name FROM information_schema.columns WHERE table_name = 't' ORDER BY ordinal_position
SELECT to_regclass('v'), to_regclass('near_ten')
SELECT o.oprnegate FROM pg_operator o WHERE o.oprname = '!==='
DROP OPERATOR IF EXISTS #### (int, int)
DROP OPERATOR IF EXISTS #### (brak, int)
DROP OPERATOR #### (int, int)
DROP OPERATOR @#@ (bigint)
DROP OPERATOR @#@ (NONE, bigint), ==> (int, int)
SELECT 1 ==> 1
CREATE TYPE pt AS (x int, y int)
CREATE FUNCTION first_eq(a pt, b pt) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT (a).x = (b).x'
CREATE OPERATOR = (LEFTARG = pt, RIGHTARG = pt, FUNCTION = first_eq)
SELECT ROW(1, 2)::pt = ROW(1, 3)::pt, ROW(1, 2)::pt OPERATOR(pg_catalog.=) ROW(1, 3)::pt, ROW(1, 2) = ROW(1, 3)
SELECT count(DISTINCT p) FROM (VALUES (ROW(1, 2)::pt), (ROW(1, 3)::pt)) x(p)
DROP FUNCTION first_eq(pt, pt)
DROP TYPE pt CASCADE
SELECT count(*) FROM pg_operator WHERE oprnamespace = 'public'::regnamespace AND oprname = '='
