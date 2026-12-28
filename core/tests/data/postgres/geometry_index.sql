-- mode: statements
-- Indeks `gist` na figurach, szukanie najbliższych i `EXCLUDE` (0.15.0, 27b).
CREATE EXTENSION IF NOT EXISTS btree_gist
CREATE TABLE stand (id int PRIMARY KEY, name text, place box, CONSTRAINT free EXCLUDE USING gist (place WITH &&))
INSERT INTO stand VALUES (1, 'a', '(2,2),(0,0)'), (2, 'b', '(5,5),(3,3)'), (3, 'c', NULL), (4, 'd', NULL)
INSERT INTO stand VALUES (5, 'e', '(3,3),(1,1)')
INSERT INTO stand VALUES (5, 'e', '(7,3),(5,1)')
INSERT INTO stand VALUES (5, 'e', '(7,3),(5.1,1)') RETURNING id
INSERT INTO stand VALUES (6, 'f', '(6,2),(5.5,1)') ON CONFLICT DO NOTHING RETURNING id
INSERT INTO stand VALUES (6, 'f', '(5.1000005,0),(5,1)') RETURNING id
UPDATE stand SET place = place + point(1.5,1.5) WHERE id = 1
UPDATE stand SET place = place + point(0.5,0.5) WHERE id = 1 RETURNING place
SELECT pg_get_constraintdef(oid), contype FROM pg_constraint WHERE conname = 'free'
SELECT o.oid, o.oprname, o.oprleft::regtype FROM pg_constraint c JOIN pg_operator o ON o.oid = ANY(c.conexclop) WHERE conname = 'free'
CREATE TABLE slot (hall int, place circle, during int4range, EXCLUDE USING gist (hall WITH =, place WITH &&, during WITH &&) WHERE (hall > 0) DEFERRABLE)
INSERT INTO slot VALUES (1, '<(0,0),1>', '[1,5)'), (1, '<(1,1),1>', '[5,9)'), (2, '<(1,1),1>', '[1,9)'), (0, '<(0,0),5>', '[1,9)'), (0, '<(0,0),5>', '[1,9)')
INSERT INTO slot VALUES (1, '<(1,0),0.5>', '[4,6)')
SET CONSTRAINTS ALL DEFERRED ;; INSERT INTO slot VALUES (1, '<(1,0),0.5>', '[4,5)') ;; DELETE FROM slot WHERE during = '[4,5)'
CREATE TABLE f (id int PRIMARY KEY, p point, b box, g polygon, c circle, l lseg, s path, i line, n int, r int4range)
CREATE INDEX i1 ON f USING gist (p)
CREATE INDEX i2 ON f USING gist (b box_ops, c circle_ops, g poly_ops, r)
CREATE INDEX i3 ON f USING gist (n, box(p, p + point(1,1))) WHERE n > 0
SELECT c.relname, string_agg(o.opcname, ',' ORDER BY k.i) FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid CROSS JOIN LATERAL unnest(x.indclass::oid[]) WITH ORDINALITY AS k(oid, i) JOIN pg_opclass o ON o.oid = k.oid WHERE c.relname IN ('i1', 'i2') GROUP BY 1 ORDER BY 1
SELECT opcname, opcintype::regtype, opcdefault FROM pg_opclass WHERE opcname IN ('point_ops', 'box_ops', 'poly_ops', 'circle_ops') AND opcmethod = (SELECT oid FROM pg_am WHERE amname = 'gist') ORDER BY 1
CREATE INDEX ON f USING gist (l)
CREATE INDEX ON f USING gist (s)
CREATE INDEX ON f USING gist (i)
CREATE INDEX ON f (p)
CREATE INDEX ON f USING hash (b)
CREATE INDEX ON f USING gin (b)
CREATE INDEX ON f USING gist (p box_ops)
CREATE INDEX ON f USING gist (n point_ops)
CREATE INDEX ON f USING gist (b point_opss)
CREATE UNIQUE INDEX ON f USING gist (b)
ALTER TABLE f ADD EXCLUDE USING gist (p WITH &&)
ALTER TABLE f ADD EXCLUDE USING gist (p WITH =)
ALTER TABLE f ADD EXCLUDE USING gist (n WITH ~=)
ALTER TABLE f ADD EXCLUDE USING gist (b WITH =)
ALTER TABLE f ADD EXCLUDE USING gist (b WITH <<|)
ALTER TABLE f ADD EXCLUDE USING gist (b WITH <<)
ALTER TABLE f ADD EXCLUDE USING gist (g WITH |&>)
ALTER TABLE f ADD EXCLUDE USING gist (p WITH <^)
ALTER TABLE f ADD EXCLUDE USING gist (c WITH OPERATOR(pg_catalog.@>))
ALTER TABLE f ADD EXCLUDE (b WITH =)
CREATE TABLE w (p point, r int4range, UNIQUE (p, r WITHOUT OVERLAPS))
INSERT INTO f SELECT x * 40 + y, point(x, y), box(point(x, y), point(x + y % 3, y + 0.5)), polygon(box(point(x, y), point(x + 1, y + x % 4))), circle(point(x, y), y / 10.0), NULL, NULL, NULL, x % 3, int4range(x, x + 2) FROM generate_series(0, 39) x, generate_series(0, 39) y
INSERT INTO f (id) VALUES (2002)
SELECT id FROM f WHERE p <@ box '(3.5,4.5),(2.5,3.5)' ORDER BY id
SELECT id FROM f WHERE circle '<(20,20),1>' @> p ORDER BY id
SELECT id FROM f WHERE p <@ polygon '((0,0),(1.5,0),(0,1.5))' ORDER BY id
SELECT id FROM f WHERE p ~= '(7.0000009,8)'
SELECT id FROM f WHERE p << '(1,0)' AND p <<| '(0,2)' ORDER BY id
SELECT id FROM f WHERE p >> '(38,0)' AND p |>> '(0,37)' ORDER BY id
SELECT id FROM f WHERE p >^ '(0,38)' AND p << '(3,0)' ORDER BY id
SELECT id FROM f WHERE b && box '(3.2,4.2),(3.1,4.1)' ORDER BY id
SELECT id FROM f WHERE b @> box '(3.2,4.2),(3.1,4.1)' ORDER BY id
SELECT id FROM f WHERE b <@ box '(3.2,4.7),(2.9,2.9)' ORDER BY id
SELECT id FROM f WHERE b &< box '(1,4),(0,2)' AND b |&> box '(3,39),(0,38)' ORDER BY id
SELECT id FROM f WHERE b >> box '(38,4),(0,2)' AND b &<| box '(1,3),(0,2)' ORDER BY id
SELECT count(*) FROM f WHERE b &> box '(3,4),(2,2)'
SELECT id FROM f WHERE g && polygon '((3.2,4.2),(3.1,4.1),(3.1,4.2))' ORDER BY id
SELECT id FROM f WHERE g @> polygon '((3.2,4.2),(3.1,4.1),(3.1,4.2))' ORDER BY id
SELECT count(*), min(id), max(id) FROM f WHERE c && circle '<(39,39),0.5>'
SELECT count(*), min(id), max(id) FROM f WHERE c @> circle '<(20,20),0.5>'
SELECT count(*) FROM f WHERE c << circle '<(5,5),1>'
SELECT id FROM f ORDER BY p <-> '(10.1,10.3)' LIMIT 4
SELECT id, p <-> '(10.1,10.3)' AS d FROM f WHERE n = 1 AND id % 2 = 0 ORDER BY d LIMIT 3
SELECT id, round((g <-> point '(-3,-4)')::numeric, 6) FROM f WHERE id < 2000 ORDER BY g <-> point '(-3,-4)' LIMIT 2
SELECT id FROM f WHERE id < 2000 ORDER BY b <-> point '(-3,50.2)' LIMIT 1
SELECT id FROM f WHERE id < 2000 ORDER BY c <-> point '(-30,38)' LIMIT 1
SELECT id FROM f WHERE id BETWEEN 1595 AND 2002 ORDER BY p <-> '(39,39)', id LIMIT 8
SELECT v.x, n.id FROM (VALUES (0.2), (17.9), (300)) AS v(x), LATERAL (SELECT id FROM f WHERE id < 2000 ORDER BY p <-> point(v.x, 0.1) LIMIT 1) n ORDER BY 1
SELECT count(*) FROM f WHERE p <@ NULL::box
DELETE FROM f WHERE p <@ box '(30,40),(0,0)'
SELECT id FROM f WHERE id < 2000 ORDER BY p <-> '(0,0)' LIMIT 2
ALTER TABLE f ALTER c TYPE path USING NULL
DROP INDEX i3 ;; ALTER TABLE f ALTER p TYPE box
SELECT id FROM f WHERE p <@ box '(31,2),(31,0)' ORDER BY id
-- NaN i nieskończoność osobno, bez indeksu: w PostgreSQL `gist` gubi przez nie wiersze, i to za każdym razem inne (remisy przy układaniu drzewa rozstrzyga losowo)
CREATE TABLE odd (id int PRIMARY KEY, p point, b box, c circle)
INSERT INTO odd VALUES (1, '(3,1)', '(4,5),(3,4)', '<(3,1),1>'), (2, '(NaN,1)', '(Infinity,5),(1,4)', '<(1,1),Infinity>'), (3, '(Infinity,1)', NULL, '<(NaN,0),1>'), (4, NULL, NULL, NULL)
SELECT id FROM odd WHERE b && box '(3.2,4.2),(3.1,4.1)' ORDER BY id
SELECT id FROM odd WHERE b @> box '(3.2,4.2),(3.1,4.1)' ORDER BY id
SELECT id FROM odd WHERE c && circle '<(39,39),0.5>' ORDER BY id
SELECT id FROM odd WHERE c @> circle '<(20,20),0.5>' ORDER BY id
SELECT id FROM odd WHERE p <@ box '(30,40),(0,0)' ORDER BY id
SELECT id, p <-> '(3,5)' FROM odd ORDER BY p <-> '(3,5)', id
