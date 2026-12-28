-- mode: statements
-- tablefunc (0.15.0, 27d2): crosstab, connectby i normal_rand
SELECT * FROM crosstab('SELECT 1, 2, 3') AS c(a int, b int)
CREATE EXTENSION tablefunc
SELECT count(*), avg(normal_rand)::int FROM normal_rand(1000, 250, 0.2)
SELECT count(*) FROM normal_rand(0, 250, 0.2)
SELECT count(*) FROM normal_rand(-1, 250, 0.2)
SELECT count(*) FROM normal_rand(NULL, 250, 0.2)
SELECT count(*) FROM (SELECT normal_rand(7, 1, 1)) x
CREATE TABLE ct (id int, rowclass text, rowid text, attribute text, val text)
INSERT INTO ct VALUES (1,'g1','t1','a1','v1'), (2,'g1','t1','a2','v2'), (3,'g1','t1','a3','v3'), (4,'g1','t1','a4','v4'), (5,'g1','t2','a1','v5'), (6,'g1','t2','a2','v6'), (7,'g1','t2','a3','v7'), (8,'g1','t2','a4','v8'), (9,'g2','t3','a1','w1'), (10,'g2','t3','a2','w2'), (11,'g2','t3','a3','w3'), (12,'g2','t4','a1','w4'), (13,'g2',NULL,'a1','w5'), (14,'g2',NULL,'a2',NULL), (15,'g2',NULL,'a3','w7')
SELECT * FROM crosstab2('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' AND attribute IN (''a2'', ''a3'') ORDER BY 1, 2;')
SELECT * FROM crosstab2('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g2'' ORDER BY 1, 2')
SELECT * FROM crosstab3('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' AND attribute IN (''a2'', ''a3'') ORDER BY 1, 2;')
SELECT * FROM crosstab3('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g2'' ORDER BY 1, 2')
SELECT * FROM crosstab4('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' AND attribute IN (''a2'', ''a3'') ORDER BY 1, 2;')
SELECT * FROM crosstab4('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g2'' ORDER BY 1, 2')
SELECT * FROM crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') AS c(rowid text, a1 text)
SELECT * FROM crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') AS c(rowid text, a1 text, a2 text)
SELECT * FROM crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') AS c(rowid text, a1 text, a2 text, a3 text, a4 text, a5 text)
SELECT * FROM crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') AS c(rowid text)
SELECT * FROM crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') AS c(rowid int, a1 text, a2 text)
SELECT * FROM crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') AS c(rowid text, a1 text, a2 int)
SELECT * FROM crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') AS c(rowid varchar, a1 text)
SELECT * FROM crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') AS c(rowid text, a1 text, a1 text)
SELECT * FROM crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2', 7) AS c(rowid text, x text, y text)
SELECT * FROM crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2')
SELECT * FROM crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') AS c(a, b)
SELECT crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2')
SELECT crosstab2('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2')
SELECT (crosstab2('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2')).category_1
SELECT * FROM crosstab2('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') AS c(a text, b text, c text)
SELECT * FROM crosstab2('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') AS c(a, b, c)
SELECT c FROM crosstab2('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') c
SELECT * FROM crosstab2('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2') WITH ORDINALITY
SELECT * FROM crosstab('SELECT rowid, val FROM ct') AS c(a text, b text)
SELECT * FROM crosstab('SELECT rowid, val FROM ct WHERE false') AS c(a text)
SELECT * FROM crosstab('SELECT rowid, attribute, nope FROM ct') AS c(a text, b text)
SELECT * FROM crosstab('SELEC') AS c(a text, b text)
SELECT * FROM crosstab(NULL::text) AS c(a text, b text)
SELECT * FROM crosstab('SELECT rowid::varchar(5), attribute, id FROM ct WHERE id < 6 ORDER BY 1, 2') AS c(a varchar(5), b int, c int)
SELECT * FROM crosstab('SELECT rowid::varchar(5), attribute, id FROM ct WHERE id < 6 ORDER BY 1, 2') AS c(a varchar(6), b int, c int)
SELECT * FROM crosstab('SELECT rowid::varchar(5), attribute, id FROM ct WHERE id < 6 ORDER BY 1, 2') AS c(a varchar, b int, c int)
SELECT * FROM crosstab('INSERT INTO ct (id) VALUES (99) RETURNING id, id, id') AS c(a int, b int)
SELECT * FROM (VALUES ('g1'), ('g2')) g(n), LATERAL crosstab('SELECT rowid, attribute, val FROM ct WHERE rowclass = ' || quote_literal(n) || ' ORDER BY 1, 2') AS c(r text, x text, y text) ORDER BY 1, 2
CREATE VIEW ctv AS SELECT c.r, c.x FROM crosstab('SELECT rowid, attribute, val FROM public.ct ORDER BY 1, 2') AS c(r text, x text)
SELECT * FROM ctv ORDER BY 1
CREATE TABLE cth (id int, rowid text, rowdt timestamp, attribute text, val text)
INSERT INTO cth VALUES (1,'test1','2003-03-01','temperature','42'), (2,'test1','2003-03-01','test_result','PASS'), (3,'test1','2003-03-01','volts','2.6987'), (4,'test2','2003-03-02','temperature','53'), (5,'test2','2003-03-02','test_result','FAIL'), (6,'test2','2003-03-02','test_startdate','2003-03-01'), (7,'test2','2003-03-02','volts','3.1234'), (8,NULL,'2007-10-25','temperature','57'), (9,NULL,'2007-10-25','test_result','PASS'), (10,NULL,'2007-10-25','test_startdate','2007-10-24'), (11,NULL,'2007-10-25','volts','1.41234')
SELECT * FROM crosstab('SELECT rowid, rowdt, attribute, val FROM cth ORDER BY 1, id', 'SELECT DISTINCT attribute FROM cth ORDER BY 1') AS c(rowid text, rowdt timestamp, temperature int4, test_result text, test_startdate timestamp, volts float8)
SELECT * FROM crosstab('SELECT rowid, attribute, val FROM cth ORDER BY 1, id', 'SELECT DISTINCT attribute FROM cth ORDER BY 1') AS c(rowid text, a text, b text, c text, d text)
SELECT * FROM crosstab('SELECT rowid, rowdt, attribute, val FROM cth ORDER BY 1, id', 'SELECT ''volts''') AS c(rowid text, rowdt date, volts numeric(4,1))
SELECT * FROM crosstab('SELECT rowid, rowdt, attribute, val FROM cth ORDER BY 1, id', 'SELECT ''test_result''') AS c(rowid text, rowdt date, r int)
SELECT * FROM crosstab('SELECT rowid, rowdt, attribute, val FROM cth ORDER BY 1, id', 'SELECT ''test_result''') AS c(rowid text, rowdt date, r varchar(2))
SELECT * FROM crosstab('SELECT rowid, rowdt, attribute, val FROM cth ORDER BY 1, id', 'SELECT attribute FROM cth WHERE false') AS c(rowid text, rowdt timestamp, temperature int4, test_result text, test_startdate timestamp, volts float8)
SELECT * FROM crosstab('SELECT rowid, rowdt, attribute, val FROM cth ORDER BY 1, id', 'SELECT DISTINCT rowdt, attribute FROM cth ORDER BY 2') AS c(rowid text, rowdt timestamp, temperature int4, test_result text, test_startdate timestamp, volts float8)
SELECT * FROM crosstab('SELECT rowid, rowdt, attribute, val FROM cth ORDER BY 1, id', 'SELECT NULL::text') AS c(rowid text, rowdt timestamp, temperature int4, test_result text, test_startdate timestamp, volts float8)
SELECT * FROM crosstab('SELECT rowid, rowdt, attribute, val FROM cth ORDER BY 1, id', 'VALUES (''a''), (''a'')') AS c(rowid text, rowdt timestamp, temperature int4, test_result text, test_startdate timestamp, volts float8)
SELECT * FROM crosstab('SELECT rowid, rowdt, attribute, val FROM cth ORDER BY 1, id', 'SELECT 1, 2 WHERE false') AS c(rowid text, rowdt timestamp, temperature int4, test_result text, test_startdate timestamp, volts float8)
SELECT * FROM crosstab('SELECT rowid, rowdt, attribute, val FROM cth WHERE false', 'SELECT DISTINCT attribute FROM cth ORDER BY 1') AS c(a text, b text)
SELECT * FROM crosstab('SELECT rowid, rowdt, attribute, val FROM cth WHERE false', 'SELECT 1 WHERE false') AS c(a text, b text)
SELECT * FROM crosstab('SELECT rowid, attribute FROM cth ORDER BY 1', 'SELECT DISTINCT attribute FROM cth ORDER BY 1') AS c(rowid text, a text, b text, c text, d text)
SELECT * FROM crosstab('SELECT rowid, rowdt, rowdt, attribute, val FROM cth ORDER BY 1', 'SELECT DISTINCT attribute FROM cth ORDER BY 1') AS c(rowid text, rowdt timestamp, temperature int4, test_result text, test_startdate timestamp, volts float8)
SELECT * FROM crosstab('SELECT rowid, rowdt, attribute, val FROM cth ORDER BY 1, id', 'SELECT DISTINCT attribute FROM cth ORDER BY 1') AS c(rowid text)
SELECT * FROM crosstab('SELECT 1, true, 5 UNION ALL SELECT 1, false, 6', 'VALUES (false), (true)') AS c(id int, no int, yes int)
SELECT * FROM crosstab('SELECT 1, repeat(''x'', 62) || ''a'', 5', 'SELECT repeat(''x'', 62) || ''b''') AS c(id int, v int)
SELECT * FROM crosstab('SELECT 1, repeat(''x'', 61) || ''a'', 5', 'SELECT repeat(''x'', 61) || ''b''') AS c(id int, v int)
CREATE TABLE tr (keyid text, parent_keyid text, pos int)
INSERT INTO tr VALUES ('row1',NULL,0), ('row2','row1',0), ('row3','row1',0), ('row4','row2',1), ('row5','row2',0), ('row6','row4',0), ('row7','row3',0), ('row8','row6',0), ('row9','row5',0)
SELECT * FROM connectby('tr', 'keyid', 'parent_keyid', 'pos', 'row2', 0, '~') AS t(keyid text, parent_keyid text, level int, branch text, pos int)
SELECT * FROM connectby('tr', 'keyid', 'parent_keyid', 'pos', 'row2', 0) AS t(keyid text, parent_keyid text, level int, pos int)
SELECT * FROM connectby('tr', 'keyid', 'parent_keyid', 'pos desc', 'row1', 2, '->') AS t(keyid text, parent_keyid text, level int, branch text, pos int)
SELECT * FROM connectby('tr', 'keyid', 'parent_keyid', 'pos', 'none', 0, '~') AS t(keyid text, parent_keyid text, level int, branch text, pos int)
SELECT * FROM connectby('tr', 'keyid', 'parent_keyid', 'pos', 'row2', 0, '~') AS t(keyid text, parent_keyid text, level int, branch text, pos text)
SELECT * FROM connectby('tr', 'keyid', 'parent_keyid', 'pos', 'row2', 0) AS t(keyid text, parent_keyid text, level int, pos text)
SELECT * FROM connectby('tr', 'keyid', 'parent_keyid', 'pos', 'row2', 0) AS t(keyid text, parent_keyid text, level bigint, pos int)
SELECT * FROM connectby('tr', 'keyid', 'parent_keyid', 'row2', 0, '~') AS t(k text, p text, level int, branch text) ORDER BY branch
SELECT * FROM connectby('tr', 'keyid', 'parent_keyid', 'row2', 0) AS t(k text, p text, level int) ORDER BY 3, 1
CREATE TABLE ti (keyid int, parent_keyid int)
INSERT INTO ti VALUES (1,NULL), (2,1), (3,1), (4,2), (5,2), (6,4), (7,3), (8,6), (9,5)
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '2', 0, '~') AS t(k int, p int, level int, branch text) ORDER BY branch
INSERT INTO ti VALUES (2, 9)
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '2', 0, '~') AS t(k int, p int, level int, branch text)
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '2', 2, '~') AS t(k int, p int, level int, branch text) ORDER BY branch
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '2', 0, '~') AS t(k text, p int, level int, b text)
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '2', 0, '~') AS t(k float8, p float8, level int, b text)
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '2', 0, '~') AS t(k int, p float8, level int, b text)
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '2', 0) AS t(k int, p int, level int, b text)
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '2', 0, '~') AS t(k int, p int, level int)
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '2', 0) AS t(k int, p text, level int)
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '2', 0, '~') AS t(k int, p int, level float, b float)
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '2', 0, '~') AS t(k int, p int, level int, b float)
SELECT * FROM connectby('ti', '1; --', 'parent_keyid', '2', 0) AS t(k int, p int, level int)
SELECT * FROM connectby('ti', 'NULL::int, 1::int; --', 'parent_keyid', '2', 0) AS t(k int, p int, level int)
SELECT * FROM connectby('ti', '1::int, NULL::int; --', 'parent_keyid', '2', 0) AS t(k int, p int, level int)
SELECT * FROM connectby('ti', 'NULL::int, NULL::int; --', 'parent_keyid', '2', 0) AS t(k int, p int, level int)
DELETE FROM ti
INSERT INTO ti VALUES (11,NULL), (10,11), (111,11), (1,111)
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '11', 0, '-') AS t(k int, p int, level int, branch text) ORDER BY branch
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', '11', 0, '') AS t(k int, p int, level int, branch text) ORDER BY branch
SELECT * FROM connectby('ti', 'keyid', 'parent_keyid', 'x', 0) AS t(k int, p int, level int)
SELECT * FROM connectby('nope', 'keyid', 'parent_keyid', '11', 0) AS t(k int, p int, level int)
SELECT connectby('ti', 'keyid', 'parent_keyid', '11', 0)
SELECT typname, typtype FROM pg_type WHERE typname LIKE 'tablefunc%' ORDER BY 1
SELECT attname, format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'tablefunc_crosstab_2'::regclass ORDER BY attnum
SELECT proname, pg_get_function_arguments(p.oid), pg_get_function_result(p.oid), prosrc, provolatile, proisstrict, proretset FROM pg_proc p JOIN pg_depend d ON d.objid = p.oid AND d.classid = 'pg_proc'::regclass JOIN pg_extension e ON e.oid = d.refobjid WHERE d.deptype = 'e' AND extname = 'tablefunc' ORDER BY 1, 2
SELECT count(*) FROM pg_depend d JOIN pg_extension e ON e.oid = d.refobjid WHERE d.deptype = 'e' AND extname = 'tablefunc' AND d.classid = 'pg_proc'::regclass
DROP TYPE tablefunc_crosstab_2
DROP TYPE tablefunc_crosstab_2 CASCADE
DROP FUNCTION crosstab(text)
CREATE TYPE tablefunc_crosstab_2 AS (a int)
CREATE TABLE uses_type (a tablefunc_crosstab_2)
INSERT INTO uses_type VALUES (ROW('a', 'b', 'c'))
DROP EXTENSION tablefunc
DROP VIEW ctv
DROP EXTENSION tablefunc
CREATE SCHEMA tf
ALTER EXTENSION tablefunc SET SCHEMA tf
SELECT a, (a).category_2 FROM uses_type
SELECT * FROM tf.crosstab2('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2')
SELECT pg_get_function_result('tf.crosstab3(text)'::regprocedure)
SELECT * FROM crosstab2('SELECT rowid, attribute, val FROM ct WHERE rowclass = ''g1'' ORDER BY 1, 2')
DROP EXTENSION tablefunc CASCADE
SELECT * FROM uses_type
SELECT count(*) FROM pg_type WHERE typname LIKE 'tablefunc%'
