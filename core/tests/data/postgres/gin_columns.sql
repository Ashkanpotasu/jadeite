-- mode: statements
-- Indeks GIN na kilku kolumnach i na zwykłych typach (0.12.0, 24g). Rozszerzenie `btree_gin` daje klasy zwykłym typom.

CREATE EXTENSION IF NOT EXISTS btree_gin
CREATE TABLE d (id int PRIMARY KEY, shop int, name text, tags text[], doc jsonb, at timestamp)
INSERT INTO d SELECT i, i % 7, 'n' || i % 50, ARRAY['t' || i % 5, 't' || i % 11], jsonb_build_object('k', i % 13), timestamp '2026-01-01' + i * interval '1 hour' FROM generate_series(1, 500) i
INSERT INTO d VALUES (1000, NULL, NULL, NULL, NULL, NULL), (1001, 1, '', '{}', '{}', '2026-01-01')
CREATE INDEX d_all ON d USING gin (shop, name, tags, doc jsonb_path_ops, at)
CREATE INDEX d_expr ON d USING gin (lower(name), (shop + 1)) WHERE shop > 2
SELECT count(*) FROM d WHERE shop = 3 AND tags @> '{t1}'
SELECT count(*) FROM d WHERE tags && '{t1,t7}' AND doc @> '{"k": 5}'
SELECT count(*) FROM d WHERE shop = 3 OR tags @> '{t1}'
SELECT count(*) FROM d WHERE shop BETWEEN 2 AND 4 AND name = 'n17'
SELECT count(*) FROM d WHERE shop IN (1, 5) AND at < '2026-01-05'
SELECT count(*) FROM d WHERE name LIKE 'n1%' AND doc @> '{"k": 5}'
SELECT count(*) FROM d WHERE shop IS NULL
SELECT count(*) FROM d WHERE tags @> '{}' AND shop = 1
SELECT count(*) FROM d WHERE lower(name) = 'n17' AND shop > 2
UPDATE d SET shop = 9, tags = '{x}' WHERE id BETWEEN 10 AND 20
SELECT count(*) FROM d WHERE shop = 9 AND tags @> '{x}'
DELETE FROM d WHERE shop = 9
SELECT count(*) FROM d WHERE shop = 9 OR tags @> '{x}'
CREATE INDEX ON d USING gin (shop, tags) INCLUDE (id)
CREATE UNIQUE INDEX ON d USING gin (shop, tags)
CREATE INDEX ON d USING gin (shop DESC, tags)
CREATE INDEX ON d USING gin (shop, tags jsonb_ops)
CREATE INDEX ON d USING gin (shop, name text_ops, tags array_ops)
CREATE TABLE j (a json)
CREATE INDEX ON j USING gin (a)
