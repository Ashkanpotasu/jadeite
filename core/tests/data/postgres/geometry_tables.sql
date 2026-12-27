-- mode: statements
-- Typy geometryczne w tabelach i w katalogu (0.15.0, 27a).
CREATE TABLE g (id int PRIMARY KEY, p point, s lseg, h path, b box, o polygon, l line, c circle, a box[])
INSERT INTO g VALUES (1, '(1,2)', '[(0,0),(3,4)]', '[(0,0),(1,1)]', '(2,2),(0,0)', '((0,0),(4,0),(0,4))', '{1,-1,0}', '<(1,2),3>', '{(1,1),(0,0);(2,2),(1,1)}'), (2, '(5,5)', '[(1,1),(1,1)]', '((0,0),(1,1),(2,0))', '(9,9),(8,8)', '((5,5),(6,5),(6,6))', '{0,1,-2}', '<(0,0),1>', '{}'), (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)
SELECT * FROM g ORDER BY id
SELECT id, p <-> point '(0,0)' AS d FROM g ORDER BY d, id
SELECT id FROM g WHERE p <@ box '(3,3),(0,0)'
SELECT a.id, z.id FROM g a JOIN g z ON a.c = z.c ORDER BY 1, 2
SELECT a.id, z.id FROM g a JOIN g z ON a.p ~= z.p ORDER BY 1, 2
UPDATE g SET p[0] = 7 WHERE id = 1 RETURNING p
UPDATE g SET b[1] = '(-1,-1)' WHERE id = 1 RETURNING b
UPDATE g SET s[1][0] = 5 WHERE id = 1 RETURNING s
UPDATE g SET p[2] = 7 WHERE id = 1 RETURNING p
UPDATE g SET p[0:1] = '(1,1)' WHERE id = 1 RETURNING p
UPDATE g SET p[0] = NULL WHERE id = 1 RETURNING p
UPDATE g SET p[0] = 1 WHERE id = 3 RETURNING p
UPDATE g SET p[NULL] = 1 WHERE id = 1 RETURNING p
UPDATE g SET c[0] = 1 WHERE id = 1 RETURNING c
UPDATE g SET b = point '(3,3)' WHERE id = 3 RETURNING b
UPDATE g SET p = b WHERE id = 3 RETURNING p
UPDATE g SET o = b, h = o WHERE id = 1 RETURNING o, h
SELECT p FROM g ORDER BY p
SELECT DISTINCT c FROM g
SELECT count(DISTINCT p) FROM g
SELECT p FROM g GROUP BY p
SELECT c FROM g UNION SELECT c FROM g
SELECT count(*) FROM (SELECT c FROM g UNION ALL SELECT c FROM g) x
SELECT max(b) FROM g
SELECT (p, 1) = (p, 1) FROM g
SELECT (c, 1) = (c, 1) FROM g ORDER BY id
SELECT id FROM g WHERE c IN (SELECT c FROM g) ORDER BY id
SELECT id FROM g WHERE p IN (SELECT p FROM g) ORDER BY id
CREATE TABLE k (p point PRIMARY KEY)
CREATE TABLE k (c circle UNIQUE)
CREATE INDEX ON g (b)
CREATE INDEX ON g USING gin (p)
CREATE INDEX ON g USING hash (b)
CREATE INDEX i ON g ((p[0]))
CREATE TABLE w (a point DEFAULT '(1,1)', b box GENERATED ALWAYS AS (box(a)) STORED, x float8 GENERATED ALWAYS AS (a[0]) VIRTUAL, CHECK (a <-> '(0,0)' < 10))
INSERT INTO w DEFAULT VALUES RETURNING *
INSERT INTO w VALUES ('(100,0)')
CREATE DOMAIN near AS point CHECK (VALUE <-> '(0,0)' < 10)
SELECT '(1,2)'::near, ('(1,2)'::near)[1]
SELECT '(100,2)'::near
CREATE TYPE spot AS (name text, at point)
SELECT ('a', '(1,2)')::spot, (('a', '(1,2)')::spot).at[0]
CREATE FUNCTION mid(a point, b point) RETURNS point LANGUAGE sql IMMUTABLE AS 'SELECT (a + b) / point(2, 0)'
SELECT mid('(0,0)', '(4,2)')
DO $$ DECLARE p point := '(1,2)'; BEGIN p[0] := 5; RAISE EXCEPTION '%', p USING ERRCODE = 'JD001'; END $$
SELECT oid, typname, typlen, typcategory, typdelim, typelem, typarray, typsubscript, typinput, typalign, typstorage FROM pg_type WHERE typname IN ('point', 'lseg', 'path', 'box', 'polygon', 'line', 'circle') ORDER BY oid
SELECT typname, typdelim, typcategory FROM pg_type WHERE typname IN ('_box', '_point') ORDER BY 1
SELECT o.oid, oprname, oprleft::regtype, oprright::regtype, oprresult::regtype, oprcom, oprnegate, oprcode, oprrest, oprjoin FROM pg_operator o WHERE oprleft IN (600, 601, 602, 603, 604, 628, 718) OR oprright IN (600, 601, 602, 603, 604, 628, 718) ORDER BY o.oid
SELECT castsource::regtype, casttarget::regtype, castcontext FROM pg_cast WHERE castsource IN (600, 601, 602, 603, 604, 628, 718) AND casttarget IN (600, 601, 602, 603, 604, 628, 718) ORDER BY 1, 2
SELECT oid::regprocedure, prorettype::regtype, provolatile, proisstrict FROM pg_proc WHERE proname IN ('area', 'width', 'height', 'diagonal', 'bound_box', 'diameter', 'radius', 'center', 'npoints', 'isclosed', 'isopen', 'pclose', 'popen', 'slope', 'isvertical', 'ishorizontal', 'isparallel', 'isperp', 'point', 'lseg', 'line', 'box', 'path', 'polygon', 'circle') ORDER BY oid
SELECT data_type, udt_name FROM information_schema.columns WHERE table_name = 'g' ORDER BY ordinal_position
