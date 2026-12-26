-- mode: statements
-- Klucze z okresem ważności: `WITHOUT OVERLAPS` i `PERIOD` (0.14.0, 26e). Rozszerzenie `btree_gist` daje klasy zwykłym typom.

CREATE EXTENSION IF NOT EXISTS btree_gist
CREATE TABLE price (item int, valid daterange, amount int, PRIMARY KEY (item, valid WITHOUT OVERLAPS))
INSERT INTO price VALUES (1, '[2026-01-01,2026-02-01)', 10), (1, '[2026-02-01,2026-03-01)', 12), (2, '(,)', 5)
INSERT INTO price VALUES (1, '[2026-01-31,2026-02-02)', 0)
INSERT INTO price VALUES (3, 'empty', 0)
INSERT INTO price VALUES (NULL, '(,)', 0)
INSERT INTO price VALUES (3, NULL, 0)
UPDATE price SET valid = 'empty' WHERE item = 2
UPDATE price SET item = 1 WHERE item = 2
INSERT INTO price VALUES (1, '(,)', 0) ON CONFLICT DO NOTHING
INSERT INTO price VALUES (1, '(,)', 0) ON CONFLICT ON CONSTRAINT price_pkey DO NOTHING
INSERT INTO price VALUES (1, '(,)', 0) ON CONFLICT (item, valid) DO NOTHING
INSERT INTO price VALUES (1, '(,)', 0) ON CONFLICT ON CONSTRAINT price_pkey DO UPDATE SET amount = 1
ALTER TABLE price ALTER COLUMN valid DROP NOT NULL
ALTER TABLE price ADD PRIMARY KEY (amount)
SELECT item, valid, amount FROM price GROUP BY item, valid ORDER BY amount
SELECT amount FROM price GROUP BY item
SELECT constraint_name, constraint_type FROM information_schema.table_constraints WHERE table_name = 'price' AND constraint_type <> 'CHECK' ORDER BY 1
SELECT column_name, ordinal_position FROM information_schema.key_column_usage WHERE table_name = 'price' ORDER BY 2
SELECT contype, conperiod, pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'price_pkey'
SELECT indisunique, indisprimary, indisexclusion, pg_get_indexdef(indexrelid) FROM pg_index WHERE indexrelid = 'price_pkey'::regclass
CREATE TABLE sale (id int PRIMARY KEY, item int, during daterange, CONSTRAINT priced FOREIGN KEY (item, PERIOD during) REFERENCES price (item, PERIOD valid))
INSERT INTO sale VALUES (1, 1, '[2026-01-20,2026-02-10)'), (2, NULL, '(,)'), (3, 7, NULL)
INSERT INTO sale VALUES (4, 1, '[2026-02-20,2026-03-02)')
INSERT INTO sale VALUES (4, 2, 'empty')
INSERT INTO sale VALUES (4, 3, '[2026-01-01,2026-01-02)')
DELETE FROM price WHERE amount = 12
UPDATE price SET item = 9 WHERE amount = 10
UPDATE price SET valid = '[2026-01-21,2026-02-01)' WHERE amount = 10
UPDATE price SET valid = '[2026-01-15,2026-02-01)' WHERE amount = 10
TRUNCATE price
SELECT conperiod, pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'priced'
SELECT unique_constraint_name, update_rule, delete_rule FROM information_schema.referential_constraints
UPDATE sale SET during = '[2026-01-22,2026-02-09)' WHERE id = 1
UPDATE sale SET during = '[2026-01-10,2026-02-09)' WHERE id = 1
UPDATE sale SET during = 'empty' WHERE id = 1
DELETE FROM price WHERE item = 1
SELECT * FROM sale ORDER BY id
ALTER TABLE price DROP CONSTRAINT price_pkey CASCADE
CREATE TABLE bad (r daterange, PRIMARY KEY (r WITHOUT OVERLAPS))
CREATE TABLE bad (a int, PRIMARY KEY (a, z WITHOUT OVERLAPS))
CREATE TABLE bad (a int, r daterange, UNIQUE (r, a WITHOUT OVERLAPS))
CREATE TABLE p (id int, r int4range, PRIMARY KEY (id, r WITHOUT OVERLAPS))
CREATE TABLE plain (id int, r int4range, UNIQUE (id, r))
CREATE TABLE late (id int, r int4range, UNIQUE (id, r WITHOUT OVERLAPS) DEFERRABLE)
CREATE TABLE bad (a int, r int4range, FOREIGN KEY (a, r) REFERENCES p (id, PERIOD r))
CREATE TABLE bad (a int, r int4range, FOREIGN KEY (a, r) REFERENCES p)
CREATE TABLE bad (a int, r int4range, FOREIGN KEY (a, PERIOD r) REFERENCES p (id, r))
CREATE TABLE bad (a int, r int4range, FOREIGN KEY (a, r) REFERENCES p (id, r))
CREATE TABLE bad (a int, r int4range, FOREIGN KEY (a, PERIOD a) REFERENCES p (id, PERIOD id))
CREATE TABLE bad (a int, r int4range, FOREIGN KEY (a, PERIOD r) REFERENCES p (r, PERIOD id))
CREATE TABLE bad (a int, r int4range, FOREIGN KEY (a, PERIOD r) REFERENCES plain (id, PERIOD r))
CREATE TABLE bad (a int, r int4range, FOREIGN KEY (a, PERIOD r) REFERENCES plain)
CREATE TABLE bad (a int, r int4range, FOREIGN KEY (a, PERIOD r) REFERENCES late (id, PERIOD r))
CREATE TABLE bad (a int, r daterange, FOREIGN KEY (a, PERIOD r) REFERENCES p)
CREATE TABLE bad (a int, r int4range, FOREIGN KEY (a, PERIOD r) REFERENCES p ON DELETE CASCADE)
CREATE TABLE bad (a int, r int4range, FOREIGN KEY (a, PERIOD r) REFERENCES p ON UPDATE RESTRICT)
CREATE TABLE u (a int, b text, m int4multirange, UNIQUE (a, b, m WITHOUT OVERLAPS))
INSERT INTO u VALUES (1, 'x', '{[1,3),[7,9)}'), (1, NULL, '{[1,3)}'), (1, NULL, '{[1,3)}'), (1, 'x', NULL)
INSERT INTO u VALUES (1, 'x', '{[8,20)}')
INSERT INTO u VALUES (1, NULL, '{}')
INSERT INTO u VALUES (1, 'x', '{[3,7)}')
CREATE TABLE c (y int, x varchar(5), r int4multirange, FOREIGN KEY (x, y, PERIOD r) REFERENCES u (b, a, PERIOD m))
INSERT INTO c VALUES (1, 'x', '{[1,2),[5,8)}')
INSERT INTO c VALUES (1, 'x', '{[1,2),[5,10)}')
UPDATE u SET m = '{[3,6)}' WHERE m = '{[3,7)}'
UPDATE u SET m = '{[1,2),[7,8)}' WHERE m @> 7
CREATE TABLE copy (LIKE u INCLUDING INDEXES)
SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = 'copy'::regclass
CREATE TABLE old (a int, r int4range)
INSERT INTO old VALUES (1, '[1,5)'), (1, '[4,9)')
ALTER TABLE old ADD PRIMARY KEY (a, r WITHOUT OVERLAPS)
UPDATE old SET r = 'empty' WHERE r = '[4,9)'
ALTER TABLE old ADD PRIMARY KEY (a, r WITHOUT OVERLAPS)
DELETE FROM old WHERE isempty(r)
ALTER TABLE old ADD PRIMARY KEY (a, r WITHOUT OVERLAPS)
ALTER TABLE old ALTER COLUMN r TYPE int8range USING int8range(lower(r), upper(r))
INSERT INTO old VALUES (1, '[4,5)')
CREATE TABLE parts (id int, r int4range, PRIMARY KEY (id, r WITHOUT OVERLAPS)) PARTITION BY LIST (id)
CREATE TABLE parts1 PARTITION OF parts FOR VALUES IN (1)
INSERT INTO parts VALUES (1, '[1,5)')
INSERT INTO parts VALUES (1, '[4,9)')
CREATE TABLE bad (id int, r int4range, x int, UNIQUE (id, r WITHOUT OVERLAPS)) PARTITION BY LIST (x)
CREATE TABLE bad (id int, r int4range, UNIQUE (id, r WITHOUT OVERLAPS)) PARTITION BY LIST (r)
CREATE TABLE named (period int, without int, x int, PRIMARY KEY (period, without), FOREIGN KEY (x, period) REFERENCES named (period, without))
