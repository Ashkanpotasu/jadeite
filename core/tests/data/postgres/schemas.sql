-- mode: statements
-- Sonda zgodności wielu schematów, search_path, ALTER ... SET SCHEMA i zależności (0.10.0, 22a).
-- Jedna instrukcja na linię; CI `postgres` liczy `.expected` na świeżej bazie `jd_probe`.
-- Dyrektywa `-- search_path:` działa jak `-- timezone:` (bo pg-expected.py uruchamia każdą linię w osobnej sesji psql).

-- Tworzenie, duplikaty, nazwy zastrzeżone
SELECT current_schema();
SELECT current_schemas(false);
SELECT current_schemas(true);
SHOW search_path;
CREATE SCHEMA s1;
CREATE SCHEMA IF NOT EXISTS s1;
CREATE SCHEMA s1;
CREATE SCHEMA s2;
CREATE SCHEMA "My Schema";
CREATE SCHEMA pg_custom;
CREATE SCHEMA information_schema;
CREATE SCHEMA IF NOT EXISTS information_schema;

-- search_path: dyrektywy, quoting, nieistniejący schemat, pusta ścieżka
-- search_path: s1, s2, public
SELECT current_schema();
SELECT current_schemas(false);
SELECT current_schemas(true);
SHOW search_path;
-- search_path: 's2, s1'
SELECT current_schema();
-- search_path: "My Schema", public
SELECT current_schema();
-- search_path: nonexistent, s2
SELECT current_schema();
SELECT current_schemas(false);
-- search_path: nonexistent
SELECT current_schema();
-- search_path: ''
SELECT current_schema();
SELECT current_schemas(false);
-- search_path: default
SELECT current_schema();

-- Tabele w różnych schematach i przesłanianie (shadowing)
CREATE TABLE public.t (id INT PRIMARY KEY, v TEXT);
INSERT INTO public.t VALUES (1, 'public');
CREATE TABLE s1.t (id INT PRIMARY KEY, v TEXT);
INSERT INTO s1.t VALUES (1, 's1');
CREATE TABLE s2.t (id INT PRIMARY KEY, v TEXT);
INSERT INTO s2.t VALUES (1, 's2');
CREATE TABLE "My Schema".t (id INT PRIMARY KEY, v TEXT);
INSERT INTO "My Schema".t VALUES (1, 'my');
-- search_path: s1, public
SELECT v FROM t;
SELECT v FROM public.t;
SELECT v FROM s2.t;
SELECT v FROM "My Schema".t;
-- search_path: s2, s1
SELECT v FROM t;
-- search_path: default

-- Kolizje między tabelą a widokiem w różnych schematach
CREATE VIEW s1.shadow AS SELECT 'view_in_s1' AS src;
CREATE TABLE s2.shadow (src TEXT);
INSERT INTO s2.shadow VALUES ('table_in_s2');
-- search_path: s1, s2
SELECT src FROM shadow;
-- search_path: s2, s1
SELECT src FROM shadow;
-- search_path: default

-- Widoki przypięte do schematu z chwili utworzenia
-- search_path: s1
CREATE VIEW s1.pinned AS SELECT v FROM t;
-- search_path: s2
SELECT v FROM s1.pinned;
-- search_path: default

-- Klucze obce między schematami
CREATE TABLE s1.parent (id INT PRIMARY KEY);
INSERT INTO s1.parent VALUES (1), (2);
CREATE TABLE s2.child (id INT PRIMARY KEY, pid INT REFERENCES s1.parent(id) ON DELETE CASCADE);
INSERT INTO s2.child VALUES (10, 1), (20, 2);
DELETE FROM s1.parent WHERE id = 1;
SELECT id FROM s2.child ORDER BY id;

-- Sekwencje w różnych schematach
CREATE SEQUENCE s1.seq START 100;
CREATE SEQUENCE s2.seq START 200;
SELECT nextval('s1.seq');
SELECT nextval('s2.seq');
-- search_path: s1, s2
SELECT nextval('seq');
-- search_path: default

-- Funkcje i procedury w różnych schematach, przeciążanie
CREATE FUNCTION s1.greet(x TEXT) RETURNS TEXT IMMUTABLE LANGUAGE sql AS 'SELECT ''s1:'' || x';
CREATE FUNCTION s2.greet(x TEXT) RETURNS TEXT IMMUTABLE LANGUAGE sql AS 'SELECT ''s2:'' || x';
SELECT s1.greet('a'), s2.greet('a');
-- search_path: s1, s2
SELECT greet('a');
-- search_path: s2, s1
SELECT greet('a');
-- search_path: default
CREATE PROCEDURE s1.ins_t(p_id INT, p_v TEXT) LANGUAGE sql AS 'INSERT INTO s1.t VALUES (p_id, p_v)';
CALL s1.ins_t(2, 'from_proc');
SELECT id, v FROM s1.t ORDER BY id;

-- ALTER ... SET SCHEMA i kolizja nazwy
CREATE TABLE s1.movable (id INT PRIMARY KEY, x INT);
CREATE INDEX movable_x ON s1.movable (x);
INSERT INTO s1.movable VALUES (1, 42);
ALTER TABLE s1.movable SET SCHEMA s2;
SELECT id, x FROM s2.movable;
SELECT id FROM s1.movable;
CREATE TABLE s1.movable (id INT PRIMARY KEY);
ALTER TABLE s1.movable SET SCHEMA s2;
ALTER VIEW s1.pinned SET SCHEMA s2;
SELECT v FROM s2.pinned;
ALTER SEQUENCE s1.seq SET SCHEMA s2;
ALTER SEQUENCE s2.seq SET SCHEMA s1;
ALTER FUNCTION s1.greet(TEXT) SET SCHEMA s2;
DROP TABLE s1.movable;

-- ALTER SCHEMA ... RENAME TO
CREATE SCHEMA s_old;
CREATE TABLE s_old.item (id INT PRIMARY KEY, name TEXT);
INSERT INTO s_old.item VALUES (1, 'one');
CREATE VIEW s_old.item_v AS SELECT id, name FROM s_old.item;
ALTER SCHEMA s_old RENAME TO s_new;
SELECT id, name FROM s_new.item_v;
SELECT id FROM s_old.item;
ALTER SCHEMA s_new RENAME TO s1;

-- DROP SCHEMA RESTRICT vs CASCADE
DROP SCHEMA s1;
DROP SCHEMA s1 RESTRICT;
DROP SCHEMA s1 CASCADE;
DROP SCHEMA IF EXISTS s1;
DROP SCHEMA missing_schema;
DROP SCHEMA IF EXISTS missing_schema;
SELECT schema_name FROM information_schema.schemata WHERE schema_name IN ('s1', 's2', 's_new', 'public', 'My Schema') ORDER BY schema_name;

-- REINDEX SCHEMA i czyszczenie
CREATE SCHEMA s_idx;
CREATE TABLE s_idx.a (id INT PRIMARY KEY, k INT);
CREATE INDEX a_k ON s_idx.a (k);
INSERT INTO s_idx.a VALUES (1, 10), (2, 20);
REINDEX SCHEMA s_idx;
SELECT id, k FROM s_idx.a WHERE k = 20;
DROP SCHEMA s_idx CASCADE;
DROP SCHEMA s_new CASCADE;
DROP SCHEMA s2 CASCADE;
DROP SCHEMA "My Schema" CASCADE;
DROP TABLE public.t;
