-- mode: statements
-- Sonda zależności między obiektami: usuwanie, CASCADE, zmiana nazwy i schematu (audyt 0.10.0, grudzień 2026).
-- Jedna instrukcja na linię; CI `postgres` liczy `.expected` na świeżej bazie `jd_probe`.

CREATE TABLE a (id serial PRIMARY KEY, x int)
CREATE TABLE b (id int DEFAULT nextval('a_id_seq'), t text DEFAULT 'a_id_seq')
DROP TABLE a
ALTER TABLE a DROP COLUMN id
DROP SEQUENCE a_id_seq
DROP TABLE a CASCADE
INSERT INTO b VALUES (DEFAULT, DEFAULT) RETURNING id, t
CREATE SEQUENCE sq
CREATE TABLE c (t text DEFAULT 'sq', n int DEFAULT 1)
DROP SEQUENCE sq
CREATE SEQUENCE sq
CREATE DOMAIN dn AS int DEFAULT nextval('sq')
CREATE TABLE d (n dn, m int)
DROP SEQUENCE sq
DROP SEQUENCE sq CASCADE
INSERT INTO d (m) VALUES (1) RETURNING n, m
CREATE TABLE e (id serial, k int DEFAULT 3)
ALTER TABLE e ALTER COLUMN k SET DEFAULT nextval('e_id_seq')
ALTER TABLE e DROP COLUMN id
ALTER TABLE e DROP COLUMN id CASCADE
INSERT INTO e DEFAULT VALUES RETURNING k
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)
CREATE DOMAIN nick AS text COLLATE ci CHECK (VALUE <> 'ROOT')
CREATE DOMAIN only_check AS text CHECK (VALUE <> 'x' COLLATE ci)
CREATE TABLE p (id int PRIMARY KEY, n nick UNIQUE, o only_check)
INSERT INTO p VALUES (1, 'root', 'a')
INSERT INTO p VALUES (1, 'al', 'X')
INSERT INTO p VALUES (1, 'al', 'a')
DROP COLLATION ci
DROP COLLATION ci CASCADE
SELECT * FROM p
INSERT INTO p VALUES (2, 'X')
SELECT count(*) FROM information_schema.domains
CREATE TYPE mood AS ENUM ('a', 'b')
CREATE FUNCTION fm(t text DEFAULT ('a'::mood)::text) RETURNS text LANGUAGE sql AS 'SELECT t'
CREATE DOMAIN dc AS text CHECK (VALUE <> ('b'::mood)::text)
CREATE TABLE q (id int, v dc, w mood)
INSERT INTO q VALUES (1, 'zz', 'a')
SELECT fm()
DROP TYPE mood
DROP TYPE mood CASCADE
SELECT * FROM q
SELECT fm()
CREATE FUNCTION g1() RETURNS int LANGUAGE sql AS 'SELECT 1'
CREATE FUNCTION g2(x int DEFAULT g1()) RETURNS int LANGUAGE sql AS 'SELECT x'
DROP FUNCTION g1()
DROP FUNCTION g1() CASCADE
SELECT g2(1)
CREATE SCHEMA ds
CREATE COLLATION ds.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)
CREATE TABLE dk (id int PRIMARY KEY, name text COLLATE ds.ci, other text)
CREATE INDEX dki ON dk (lower(other COLLATE ds.ci), other COLLATE ds.ci)
CREATE VIEW dkv AS SELECT id FROM dk WHERE other = 'x' COLLATE ds.ci
INSERT INTO dk VALUES (1, 'Ab', 'X')
ALTER COLLATION ds.ci SET SCHEMA public
SELECT id FROM dk WHERE name = 'AB' AND other = 'x' COLLATE public.ci
SELECT * FROM dkv
CREATE TABLE ds.t (id int, u int)
INSERT INTO ds.t VALUES (1, 2)
CREATE FUNCTION all_t() RETURNS SETOF ds.t LANGUAGE plpgsql AS $$ BEGIN RETURN QUERY SELECT 7, 8; END $$
CREATE VIEW dv AS WITH x AS (SELECT id FROM ds.t) SELECT x.id, t.u FROM x JOIN ds.t ON t.id = x.id
ALTER SCHEMA ds RENAME TO ds2
SELECT * FROM all_t()
SELECT * FROM dv
ALTER TABLE ds2.t RENAME TO x
SELECT * FROM dv
ALTER TABLE ds2.x RENAME TO u
SELECT * FROM dv
DROP TABLE ds2.u
DROP SCHEMA ds2
DROP SCHEMA ds2 CASCADE
SELECT * FROM dv
CREATE DOMAIN dpos AS int CHECK (VALUE > 0)
CREATE FUNCTION df(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * 2'
CREATE FUNCTION df(x bigint) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x - 7'
SELECT df(4::dpos), df(4), df(4::bigint)
SELECT df(4::smallint)
CREATE SEQUENCE dsq
CREATE TABLE dg (id int, n bigint GENERATED ALWAYS AS (nextval('dsq')) STORED)
CREATE TABLE dg (id int)
CREATE INDEX ON dg ((nextval('dsq')))
CREATE VIEW dga AS SELECT id, count(*) AS n FROM dg GROUP BY id
INSERT INTO dga VALUES (1, 2)
UPDATE dga SET id = 1
DELETE FROM dga
SELECT ARRAY[1,2,3][2]
SELECT 1 < 2 = true
CREATE FUNCTION pdb(a int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a + 1'
CREATE FUNCTION pdu(n int DEFAULT pdb(1)) RETURNS int LANGUAGE sql AS 'SELECT n * 2'
SELECT pdu()
DROP FUNCTION pdb(int)
DROP FUNCTION pdb(int) CASCADE
SELECT pdu()
