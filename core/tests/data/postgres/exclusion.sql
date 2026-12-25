-- mode: statements
-- Ograniczenie `EXCLUDE` i indeks zakresów `USING gist` (0.12.0, 24d). Rozszerzenie `btree_gist` daje klasy zwykłym typom.

CREATE EXTENSION IF NOT EXISTS btree_gist
CREATE TABLE b (id int primary key, room int, during daterange, CONSTRAINT no_overlap EXCLUDE USING gist (room WITH =, during WITH &&))
INSERT INTO b VALUES (1, 1, '[2026-01-01,2026-01-05)'), (2, 1, '[2026-01-05,2026-01-07)'), (3, 2, '[2026-01-01,2026-02-01)')
INSERT INTO b VALUES (4, 1, '[2026-01-04,2026-01-05)')
INSERT INTO b VALUES (4, 3, '(,)'), (5, 3, '[2026-01-01,2026-01-02)')
INSERT INTO b VALUES (4, 1, 'empty'), (5, 1, 'empty'), (6, NULL, '(,)'), (7, NULL, '(,)'), (8, 1, NULL)
UPDATE b SET room = 1 WHERE id = 3
UPDATE b SET during = '[2026-01-02,2026-01-04)' WHERE id = 1
INSERT INTO b VALUES (9, 1, '[2026-01-03,2026-01-09)') ON CONFLICT DO NOTHING
INSERT INTO b VALUES (9, 1, '[2026-01-03,2026-01-09)') ON CONFLICT ON CONSTRAINT no_overlap DO NOTHING
INSERT INTO b VALUES (9, 1, '[2026-01-03,2026-01-09)') ON CONFLICT ON CONSTRAINT no_overlap DO UPDATE SET room = 9
INSERT INTO b VALUES (9, 1, '[2026-01-03,2026-01-09)') ON CONFLICT (room, during) DO NOTHING
INSERT INTO b VALUES (9, 1, '[2026-01-03,2026-01-09)') ON CONFLICT (id) DO NOTHING
SELECT * FROM b ORDER BY id
SELECT id FROM b WHERE during && '[2026-01-03,2026-01-06)' ORDER BY id
SELECT id FROM b WHERE room = 1 AND during && '[2026-01-03,2026-01-06)' ORDER BY id
SELECT id FROM b WHERE during @> date '2026-01-06' ORDER BY id
SELECT id FROM b WHERE during <@ '[2026-01-01,2026-01-09)' ORDER BY id
SELECT id FROM b WHERE during << '[2026-01-05,)' ORDER BY id
SELECT constraint_name, constraint_type FROM information_schema.table_constraints WHERE table_name = 'b' AND constraint_type <> 'CHECK' ORDER BY 1
SELECT constraint_name FROM information_schema.key_column_usage WHERE table_name = 'b'
DROP INDEX no_overlap
ALTER TABLE b DROP CONSTRAINT no_overlap
INSERT INTO b VALUES (9, 1, '[2026-01-03,2026-01-09)')
ALTER TABLE b ADD EXCLUDE USING gist (room WITH =, during WITH &&)
ALTER TABLE b ADD EXCLUDE USING gist (room WITH =, during WITH &&) WHERE (id < 9)
INSERT INTO b VALUES (10, 1, '[2026-01-03,2026-01-09)')
UPDATE b SET id = 0 WHERE id = 10
ALTER TABLE b DROP CONSTRAINT b_room_during_excl
CREATE TABLE d (id int, r int4range, CONSTRAINT dx EXCLUDE USING gist (r WITH &&) DEFERRABLE INITIALLY DEFERRED)
INSERT INTO d VALUES (1, '[1,5)'), (2, '[5,9)')
UPDATE d SET r = CASE id WHEN 1 THEN int4range(5, 9) ELSE int4range(1, 5) END
INSERT INTO d VALUES (3, '[1,15)')
INSERT INTO d VALUES (3, '[1,2)') ON CONFLICT DO NOTHING
SELECT * FROM d ORDER BY id
CREATE TABLE x1 (r int4range, EXCLUDE (r WITH &&))
CREATE TABLE x1 (r int4range, EXCLUDE USING gist (r WITH @>))
CREATE TABLE x1 (r int, EXCLUDE USING gist (r WITH &&))
CREATE TABLE x1 (r jsonb, EXCLUDE USING gist (r WITH =))
CREATE TABLE x1 (r int4range, EXCLUDE USING gin (r WITH &&))
CREATE TABLE x1 (r int4range, EXCLUDE USING nosuch (r WITH &&))
CREATE TABLE x1 (r int, EXCLUDE USING gist (z WITH =))
CREATE TABLE x1 (r int, EXCLUDE USING gist (r DESC WITH =))
CREATE TABLE x1 (r int, EXCLUDE USING gist (r text_ops WITH =))
CREATE TABLE x1 (r int, EXCLUDE USING gist (int4range(r, (random() * 5)::int) WITH &&))
CREATE TABLE x1 (r int, EXCLUDE USING gist (r))
CREATE UNIQUE INDEX ON d USING gist (r)
ALTER TABLE d ADD EXCLUDE USING gist (r WITH &&) NOT VALID
CREATE TABLE zoo (cage int, animal text, EXCLUDE USING gist (cage WITH =, animal WITH <>))
INSERT INTO zoo VALUES (1, 'lion'), (1, 'lion'), (2, 'zebra')
INSERT INTO zoo VALUES (1, 'zebra')
CREATE TABLE near (r numrange, EXCLUDE USING gist (r WITH -|-))
INSERT INTO near VALUES ('[1,5)'), ('[2,3]'), ('(5,6)')
INSERT INTO near VALUES ('[5,5]')
CREATE TABLE same (r int4range, n numeric, EXCLUDE USING gist (r WITH =), EXCLUDE USING hash (n WITH =))
INSERT INTO same VALUES ('[1,5)', 1), ('[1,4)', 2), ('empty', 3), (NULL, NULL), (NULL, NULL)
INSERT INTO same VALUES ('[1,4]', 9)
INSERT INTO same VALUES ('empty', 9)
INSERT INTO same VALUES ('[1,9]', 2.00)
CREATE TABLE made (a int, len int, EXCLUDE USING gist (int4range(a, a + len) WITH &&))
INSERT INTO made VALUES (1, 5), (6, 2)
INSERT INTO made VALUES (3, 1)
CREATE TABLE many (m int4multirange, EXCLUDE USING gist (m WITH &&))
INSERT INTO many VALUES ('{[1,3),[7,9)}'), ('{[3,7)}'), ('{}'), ('{}')
INSERT INTO many VALUES ('{[0,1),[8,20)}')
CREATE TABLE cp (LIKE near INCLUDING ALL)
INSERT INTO cp VALUES ('[1,2)'), ('[2,3)')
CREATE TABLE plain (id int, r int4range)
CREATE INDEX pi ON plain USING gist (r)
INSERT INTO plain SELECT g, int4range(g, g + 3) FROM generate_series(1, 20) g
SELECT id FROM plain WHERE r && '[4,6)' ORDER BY id
SELECT id FROM plain WHERE r @> '[4,6)' ORDER BY id
SELECT id FROM plain WHERE r @> 5 ORDER BY id
SELECT id FROM plain WHERE r -|- '[4,6)' ORDER BY id
SELECT id FROM plain WHERE r &< '[1,6)' ORDER BY id
SELECT id FROM plain WHERE r &> '[18,19)' ORDER BY id
SELECT id FROM plain WHERE r >> '[4,16)' ORDER BY id
ALTER TABLE plain ALTER COLUMN r TYPE int4multirange USING multirange(r)
SELECT id FROM plain WHERE r && '{[4,6)}'::int4multirange ORDER BY id
