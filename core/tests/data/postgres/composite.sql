-- mode: statements
-- Typy złożone (0.12.0, 24b): `CREATE TYPE ... AS (...)`, kolumny, zmiana atrybutów, funkcje, JSON, domeny w środku.


CREATE SCHEMA g0
-- search_path: g0, public

CREATE TYPE addr AS (street text, no int)
CREATE TABLE p (id int primary key, a addr, h addr[])
INSERT INTO p VALUES (1, ROW('Main', 5), ARRAY[ROW('x',1)::addr]), (2, '(Side,)', '{}'), (3, NULL, NULL), (4, ROW(NULL,NULL), NULL)
SELECT * FROM p ORDER BY id
SELECT id, (a).street, (a).no, (p.a).* FROM p
SELECT id, a IS NULL, a IS NOT NULL FROM p
UPDATE p SET a.no = 7 WHERE id = 1
UPDATE p SET a.street = 'new' WHERE id = 3
UPDATE p SET h[1].no = 42, h[2] = ROW('y', 2) WHERE id = 1
SELECT * FROM p ORDER BY a
CREATE INDEX pa ON p (a)
SELECT id FROM p WHERE a = ROW('Main', 7)::addr
SELECT id FROM p WHERE a = ('Main', 7)
CREATE VIEW v AS SELECT id, (a).street AS s FROM p
ALTER TYPE addr RENAME ATTRIBUTE street TO road
SELECT * FROM v ORDER BY id
ALTER TYPE addr ADD ATTRIBUTE zip varchar(5)
SELECT * FROM p ORDER BY id
SELECT id FROM p WHERE a = ROW('Main', 7, NULL)::addr
ALTER TYPE addr DROP ATTRIBUTE road
ALTER TYPE addr DROP ATTRIBUTE no
SELECT * FROM p ORDER BY id
ALTER TYPE addr ALTER ATTRIBUTE zip TYPE int
ALTER TYPE addr ADD ATTRIBUTE me addr
DROP TYPE addr
DROP TYPE addr CASCADE
SELECT * FROM p ORDER BY id
CREATE TYPE e AS ()
SELECT ROW()::e

CREATE SCHEMA g1
-- search_path: g1, public

CREATE TYPE pt AS (x int, y numeric(6,2))
CREATE TYPE seg AS (a pt, b pt, tags text[])
CREATE TABLE t (id int, s seg, ps pt[])
INSERT INTO t VALUES (1, ROW(ROW(1,2), ROW(3,4.555), '{a,"b c"}'), ARRAY[ROW(9,9)::pt])
SELECT s FROM t
SELECT (s).a.x, ((s).b).y, (s).tags[2], ps[1].x, (ps[1]).x FROM t
SELECT ((s).a).x, (s).b FROM t
UPDATE t SET s.a.x = 100, s.tags[1] = 'z', ps[2].y = 1.239
SELECT * FROM t ORDER BY id
SELECT row_to_json(t), to_jsonb(s) FROM t
SELECT jsonb_populate_record(NULL::seg, '{"a":{"x":5},"tags":["q"]}')
SELECT jsonb_populate_record(s, '{"a":{"x":5}}') FROM t
SELECT * FROM jsonb_populate_record(NULL::pt, '{"x":5,"y":"1.5"}')
SELECT * FROM jsonb_to_record('{"p":{"x":1,"y":2},"l":[{"x":3}]}') AS r(p pt, l pt[])
CREATE FUNCTION mk(a int, b numeric) RETURNS pt LANGUAGE sql AS 'SELECT a, b'
SELECT mk(1,2), (mk(3,4)).y
SELECT * FROM mk(5,6)
CREATE FUNCTION len(p pt) RETURNS numeric LANGUAGE sql AS 'SELECT p.x + (p).y'
SELECT len(ROW(1,2)), len('(3,4)'), len(mk(1,1)), len((s).a) FROM t
CREATE FUNCTION pp(p pt) RETURNS pt LANGUAGE plpgsql AS 'DECLARE r pt; q pt := ''(7,8)''; BEGIN r := p; r.x := r.x + q.x; p.y := 0; IF p.y = 0 THEN r.y := 1; END IF; RETURN r; END'
SELECT pp(ROW(1,2)), pp(NULL)
CREATE OR REPLACE FUNCTION pp(p pt) RETURNS pt LANGUAGE plpgsql AS 'DECLARE r pt; q pt := ROW(7,8); BEGIN r := p; r.x := r.x + q.x; p.y := 0; IF p.y = 0 THEN r.y := 1; END IF; RETURN r; END'
SELECT pp(ROW(1,2)), pp(NULL)
CREATE FUNCTION many() RETURNS SETOF pt LANGUAGE plpgsql AS 'DECLARE r pt; BEGIN FOR i IN 1..2 LOOP r.x := i; RETURN NEXT r; END LOOP; RETURN QUERY SELECT 5, 5.5::numeric(6,2); END'
SELECT many()
SELECT * FROM many()
CREATE FUNCTION ins() RETURNS void LANGUAGE plpgsql AS 'DECLARE r pt; BEGIN r := ROW(1,1); INSERT INTO t(id, ps) VALUES (2, ARRAY[r]); SELECT 4, 5 INTO r; UPDATE t SET s.a = r WHERE id = 2; END'
SELECT ins()
SELECT * FROM t ORDER BY id
ALTER TYPE pt RENAME TO pnt
SELECT mk(1,2), len(ROW(1,2)), pp(ROW(1,2))
ALTER TYPE pnt ADD ATTRIBUTE z int
SELECT * FROM t ORDER BY id
SELECT pp(ROW(1,2,3))
DROP TYPE pnt
CREATE DOMAIN pos AS int CHECK (VALUE > 0)
CREATE TYPE dd AS (p pos, q text)
CREATE TABLE d (id int primary key, v dd)
INSERT INTO d VALUES (1, ROW(1,'a'))
INSERT INTO d VALUES (2, ROW(-1,'a'))
UPDATE d SET v.p = -5
UPDATE d SET v.q = 'zz', v = ROW(2,'x')
SELECT * FROM d WHERE v = ROW(2,'x')
SELECT count(*), v FROM d GROUP BY v
SELECT v.p FROM d
SELECT (d.v).p FROM d
SELECT (v).nope FROM d
UPDATE d SET v.nope = 1
UPDATE d SET id.nope = 1
SELECT ROW(1,2)::dd, ROW(1)::dd
SELECT ROW(1)::dd
SELECT '(1)'::dd
SELECT 5::dd
CREATE TABLE self (a self)
SELECT array_agg(v), array_agg(v)::text FROM d
SELECT v < ROW(3,'a')::dd, v = v FROM d
SELECT v::text, '(1,"a b")'::dd FROM d
ALTER DOMAIN pos ADD CHECK (VALUE > 5)
CREATE TABLE k (a dd PRIMARY KEY, b int UNIQUE)
INSERT INTO k VALUES (ROW(1,'a'),1),(ROW(1,'b'),2)
INSERT INTO k VALUES (ROW(1,'a'),3)
SELECT * FROM k WHERE a > ROW(1,'a')::dd ORDER BY a DESC

CREATE SCHEMA g2
-- search_path: g2, public

CREATE TYPE pt AS (x int, y text)
CREATE TABLE t (id int primary key, p pt)
COMMENT ON COLUMN pt.x IS 'the x'
COMMENT ON TYPE pt IS 'pt'
COMMENT ON COLUMN pt.nope IS 'the x'
SELECT udt_name, attribute_name, ordinal_position, data_type, attribute_udt_name FROM information_schema.attributes WHERE udt_name = 'pt' ORDER BY 3
INSERT INTO t (id, p.x) VALUES (1, 2)
DELETE FROM t
INSERT INTO t VALUES (1, NULL), (2, ROW(1,'b')), (3, ROW(NULL,'b')), (4, ROW(NULL,NULL))
CREATE INDEX i ON t (p)
CREATE INDEX i2 ON t (((p).y))
CREATE UNIQUE INDEX i3 ON t (((p).x)) WHERE p IS NOT NULL
SELECT id FROM t WHERE p IS NULL ORDER BY id
SELECT id FROM t WHERE p IS NOT NULL ORDER BY id
SELECT id FROM t WHERE (p).y = 'b' ORDER BY id
SELECT id FROM t WHERE p IS DISTINCT FROM NULL ORDER BY id
SELECT id FROM t WHERE p IN (ROW(1,'b'), ROW(2,'c')) ORDER BY id
SELECT id FROM t WHERE p = '(1,b)' ORDER BY id
SELECT DISTINCT p FROM t ORDER BY p
SELECT p FROM t UNION SELECT ROW(5,'q')::pt
SELECT p FROM t UNION SELECT ROW(5,'q')
SELECT CASE WHEN id = 1 THEN p ELSE ROW(1,'x') END FROM t
SELECT COALESCE(p, ROW(0,'d')::pt), COALESCE(p, '(0,d)') FROM t
SELECT max(p), count(p), count(DISTINCT p) FROM t
SELECT a.id, b.id FROM t a JOIN t b ON a.p = b.p
ALTER TABLE t ADD COLUMN q pt DEFAULT ROW(7,'z')
ALTER TABLE t ADD CHECK ((q).x > 0)
UPDATE t SET q.x = -1 WHERE id = 1
SELECT * FROM t ORDER BY id
CREATE VIEW v AS SELECT (t.p).*, id FROM t
CREATE VIEW v2 AS SELECT ROW(1,'x')::pt AS c, (ROW(1,'x')::pt).y
ALTER TYPE pt RENAME ATTRIBUTE x TO xx
SELECT * FROM v ORDER BY id
SELECT * FROM v2
UPDATE t SET q.xx = -1 WHERE id = 1
ALTER TYPE pt ADD ATTRIBUTE z int
DROP VIEW v
UPDATE v2 SET c.xx = 3
DROP VIEW v2
ALTER TABLE t ALTER COLUMN q DROP DEFAULT
ALTER TYPE pt DROP ATTRIBUTE IF EXISTS z
ALTER TYPE pt ADD ATTRIBUTE z integer
UPDATE t SET p = (SELECT ROW(9,'n',3)::pt) WHERE id = 1
UPDATE t SET (p, q) = (SELECT ROW(9,'n',4)::pt, ROW(9,'n',3)::pt) WHERE id = 1
SELECT * FROM t ORDER BY id
CREATE TABLE u (LIKE t INCLUDING ALL)
INSERT INTO u SELECT * FROM t RETURNING p, (q).z
CREATE SCHEMA s
ALTER TYPE pt SET SCHEMA s
SELECT * FROM t ORDER BY id
ALTER SCHEMA s RENAME TO s2
ALTER TABLE t ALTER COLUMN p TYPE text
SELECT p FROM t ORDER BY 1
ALTER TABLE t ALTER COLUMN p TYPE s2.pt USING p::s2.pt
SELECT p FROM t ORDER BY 1
DROP SCHEMA s2
DROP SCHEMA s2 CASCADE
SELECT * FROM t ORDER BY id
CREATE TYPE bad AS (a record)
CREATE TYPE bad AS (a int, a int)
CREATE TYPE bad AS (a nosuch)
CREATE TYPE bad AS (a serial)
CREATE TYPE bad AS (a int NOT NULL)
CREATE TYPE base (input = x)
CREATE TYPE t AS (a int)
CREATE TABLE q (p text COLLATE "C")
CREATE TYPE ct AS (a text COLLATE "de-x-icu", b text)
SELECT (ROW('z','z')::ct).a < 'ä', (ROW('z','z')::ct).b < 'ä'
SELECT pg_typeof(ROW('z','z')::ct)
CREATE DOMAIN dct AS ct CHECK ((VALUE).a <> '')
SELECT ROW('','z')::dct
SELECT ROW('a','z')::dct, (ROW('a','z')::dct).a
CREATE TABLE dt (d dct)
INSERT INTO dt VALUES (ROW('a','b')), ('(q,)')
UPDATE dt SET d.a = ''
UPDATE dt SET d.b = 'k'
SELECT d, (d).a, d IS NULL FROM dt
SELECT ROW(d) IS NULL, ROW(d, 1) IS NOT NULL, dt IS NULL FROM dt

-- przypisanie w głąb zmiennej PL/pgSQL i nazwy, które są raz zmienną, raz tabelą
CREATE TYPE pl_geo AS (lat int, tags text[])
CREATE TYPE pl_ct AS (a int, b int[], g pl_geo)
CREATE TYPE pl_en AS ENUM ('a','b')
CREATE TABLE pl_t (id int, x pl_ct, xs pl_ct[])
CREATE FUNCTION pl_trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.x.b := ARRAY[NEW.id]; NEW.x.g.tags[2] = 'z'; NEW.xs[2].a := 5; RETURN NEW; END $$
CREATE TRIGGER pl_tt BEFORE INSERT ON pl_t FOR EACH ROW EXECUTE FUNCTION pl_trg()
INSERT INTO pl_t (id) VALUES (7) RETURNING *
CREATE FUNCTION pl_f() RETURNS text LANGUAGE plpgsql AS $$ <<b>> DECLARE r pl_ct; q pl_ct[]; rec record; BEGIN b.r.a := 1; r.g.lat := 3.6; r.g.tags := '{a,b}'; r.b[2] := 1; q[1].g.lat := (r.g).lat + 1; SELECT * INTO rec FROM pl_t; rec.x.g.lat := 8; RETURN concat_ws(' ', r, q, rec); END $$
SELECT pl_f()
DO $$ DECLARE r pl_ct; BEGIN r.g.nope := 3; END $$
DO $$ DECLARE r pl_ct; BEGIN r.a.nope := 3; END $$
DO $$ DECLARE r pl_ct; BEGIN r.g.lat := 'x'; END $$
DO $$ DECLARE e pl_en; BEGIN e.x := 'a'; END $$
DO $$ DECLARE e pl_en := 'a'; BEGIN RAISE NOTICE '%', e.x; END $$
CREATE TABLE pl_e (x int)
INSERT INTO pl_e VALUES (42)
DO $$ DECLARE e pl_en := 'a'; n int; BEGIN SELECT e.x INTO n FROM pl_e e; UPDATE pl_e e SET x = e.x + n; END $$
SELECT * FROM pl_e
CREATE DOMAIN pl_de AS pl_en
CREATE TABLE pl_pe (e pl_en PRIMARY KEY)
CREATE TABLE pl_ce (e pl_de REFERENCES pl_pe)
INSERT INTO pl_pe VALUES ('a')
INSERT INTO pl_ce VALUES ('a')
INSERT INTO pl_ce VALUES ('b')
CREATE DOMAIN pl_dr AS int4range
CREATE TABLE pl_pr (r pl_dr PRIMARY KEY)
CREATE TABLE pl_cr (r int4range REFERENCES pl_pr ON UPDATE CASCADE)
INSERT INTO pl_pr VALUES ('[1,5)')
INSERT INTO pl_cr VALUES ('[1,4]')
UPDATE pl_pr SET r = '[2,3)'
SELECT * FROM pl_cr
CREATE TABLE pl_bad (r pl_en REFERENCES pl_pr)
CREATE TYPE ip_pt AS (x int, y numeric(6,2))
CREATE TYPE ip_seg AS (a ip_pt, b ip_pt, tags text[])
CREATE DOMAIN ip_dom AS ip_pt CHECK ((VALUE).x > 0)
CREATE TABLE ip (id int PRIMARY KEY, p ip_pt DEFAULT '(8,8)', s ip_seg, a int[], ps ip_pt[], d ip_dom)
INSERT INTO ip (id, p.x) VALUES (1, 2) RETURNING *
INSERT INTO ip (id, p.y, p.x) VALUES (2, 2.266, '7'), (3, 1, NULL) RETURNING p
INSERT INTO ip (id, s.a.x, s.b.y, s.a.y, s.tags[2]) VALUES (4, 1, 2, 3, 'z') RETURNING s
INSERT INTO ip (id, a[2], a[3]) VALUES (5, 1, 2) RETURNING a
INSERT INTO ip (id, p.x, a[1:2]) SELECT 6, '5', '{8,9}' RETURNING p, a
INSERT INTO ip (id, p.x) VALUES (1, 100) ON CONFLICT (id) DO UPDATE SET p.y = (excluded.p).x RETURNING p
INSERT INTO ip (id, p.x, p.x) VALUES (7, 5, 6) RETURNING p
INSERT INTO ip (id, d.x) VALUES (8, 5) RETURNING d
INSERT INTO ip (id, d.x) VALUES (9, -5)
INSERT INTO ip (id, p, p.x) VALUES (9, NULL, 6)
INSERT INTO ip (id, p.x, p) VALUES (9, 6, NULL)
INSERT INTO ip (id, p.z) VALUES (9, 6)
INSERT INTO ip (id.z) VALUES (9)
INSERT INTO ip (id, p.x) VALUES (9, DEFAULT)
INSERT INTO ip (id, a[1]) VALUES (9, DEFAULT)
INSERT INTO ip (id, p.x, p.y) VALUES (9, 1)
INSERT INTO ip (id, p.x) VALUES (9, 1, 2)
INSERT INTO ip (id, p.x) VALUES (9, 'abc')
MERGE INTO ip USING (VALUES (20, 5)) v(i, q) ON ip.id = v.i WHEN NOT MATCHED THEN INSERT (id, p.x, p.y) VALUES (v.i, v.q, v.q + 1)
CREATE VIEW ip_v AS SELECT id, p AS q FROM ip
INSERT INTO ip_v (id, q.x, q.y) VALUES (30, 1, 2) RETURNING *
SELECT id, p, d FROM ip ORDER BY id
