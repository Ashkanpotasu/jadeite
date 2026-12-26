-- mode: statements
-- tsvector_update_trigger i indeks gist na tsvector (0.14.0)
CREATE TABLE film (id int PRIMARY KEY, title text, description varchar(200), note char(5), n int, fulltext tsvector)
CREATE TRIGGER film_fulltext BEFORE INSERT OR UPDATE ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('fulltext', 'pg_catalog.english', 'title', 'description')
INSERT INTO film (id, title, description, n) VALUES (1, 'The Dancing Cats', 'a story of the cats and dogs', 1), (2, 'Dogs', NULL, 2), (3, NULL, NULL, 3), (4, 'and the', 'and the runner', 4) RETURNING id, fulltext
SELECT id, fulltext FROM film ORDER BY id
UPDATE film SET n = 10, fulltext = 'mine:1' WHERE id = 2 RETURNING fulltext
UPDATE film SET description = 'running <b' WHERE id = 2 RETURNING fulltext
UPDATE film SET title = title WHERE id = 1 RETURNING fulltext
UPDATE film SET fulltext = NULL WHERE id = 1 RETURNING fulltext
INSERT INTO film (id, title) VALUES (2, 'Birds') ON CONFLICT (id) DO UPDATE SET n = 5 RETURNING fulltext
INSERT INTO film (id, title) VALUES (2, 'Birds') ON CONFLICT (id) DO UPDATE SET title = excluded.title RETURNING title, fulltext
MERGE INTO film f USING (VALUES (3, 'Horses'), (9, 'Whales')) s(id, title) ON f.id = s.id WHEN MATCHED THEN UPDATE SET title = s.title WHEN NOT MATCHED THEN INSERT (id, title) VALUES (s.id, s.title)
SELECT id, fulltext FROM film ORDER BY id
SELECT pg_get_triggerdef(oid) FROM pg_trigger WHERE tgname = 'film_fulltext'
SELECT tgfoid::regproc FROM pg_trigger WHERE tgname = 'film_fulltext'
SELECT DISTINCT action_statement FROM information_schema.triggers WHERE trigger_name = 'film_fulltext'
DROP TRIGGER film_fulltext ON film
CREATE TRIGGER t BEFORE INSERT ON film FOR EACH ROW EXECUTE FUNCTION pg_catalog.tsvector_update_trigger(fulltext, 'pg_catalog.simple', title)
INSERT INTO film (id, title) VALUES (20, 'The Cats') RETURNING fulltext
UPDATE film SET title = 'Other' WHERE id = 20 RETURNING fulltext
CREATE OR REPLACE TRIGGER t BEFORE INSERT ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('fulltext', 'pg_catalog.simple')
INSERT INTO film (id, title) VALUES (21, 'a')
CREATE OR REPLACE TRIGGER t BEFORE INSERT ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('nope', 'pg_catalog.simple', 'title')
INSERT INTO film (id, title) VALUES (21, 'a')
CREATE OR REPLACE TRIGGER t BEFORE INSERT ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('title', 'pg_catalog.simple', 'title')
INSERT INTO film (id, title) VALUES (21, 'a')
CREATE OR REPLACE TRIGGER t BEFORE INSERT ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('fulltext', 'simple', 'title')
INSERT INTO film (id, title) VALUES (21, 'a')
CREATE OR REPLACE TRIGGER t BEFORE INSERT ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('fulltext', 'pg_catalog.klingon', 'title')
INSERT INTO film (id, title) VALUES (21, 'a')
CREATE OR REPLACE TRIGGER t BEFORE INSERT ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('fulltext', 'nowhere.simple', 'title')
INSERT INTO film (id, title) VALUES (21, 'a')
CREATE OR REPLACE TRIGGER t BEFORE INSERT ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('fulltext', 'pg_catalog.simple', 'title', 'nope')
INSERT INTO film (id, title) VALUES (21, 'a')
CREATE OR REPLACE TRIGGER t BEFORE INSERT ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('fulltext', 'pg_catalog.simple', 'n')
INSERT INTO film (id, title) VALUES (21, 'a')
CREATE OR REPLACE TRIGGER t BEFORE INSERT ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('fulltext', 'pg_catalog.simple', 'note')
INSERT INTO film (id, title) VALUES (21, 'a')
CREATE OR REPLACE TRIGGER t AFTER INSERT ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('fulltext', 'pg_catalog.simple', 'title')
INSERT INTO film (id, title) VALUES (21, 'a')
CREATE OR REPLACE TRIGGER t BEFORE INSERT ON film FOR EACH STATEMENT EXECUTE FUNCTION tsvector_update_trigger('fulltext', 'pg_catalog.simple', 'title')
INSERT INTO film (id, title) VALUES (21, 'a')
CREATE OR REPLACE TRIGGER t BEFORE DELETE ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('fulltext', 'pg_catalog.simple', 'title')
DELETE FROM film WHERE id = 20
DROP TRIGGER t ON film
CREATE INDEX film_gist ON film USING gist (fulltext)
SELECT id FROM film WHERE fulltext @@ to_tsquery('english', 'dancing | bird') ORDER BY id
SELECT id FROM film WHERE fulltext @@ to_tsquery('english', '!hors') ORDER BY id
CREATE INDEX film_gist2 ON film USING gist (to_tsvector('english', title) tsvector_ops) WHERE n > 1
CREATE UNIQUE INDEX ON film USING gist (fulltext)
CREATE INDEX ON film USING gist (title tsvector_ops)
ALTER TABLE film ADD EXCLUDE USING gist (fulltext WITH =)
ALTER TABLE film ADD EXCLUDE USING gist (fulltext WITH &&)
