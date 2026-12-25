-- mode: statements
-- Właściciele, GRANT i REVOKE na obiektach oraz sprawdzanie uprawnień (0.13.0, 25a2). Role mają nazwy z jd_ i na końcu są usuwane.

CREATE ROLE jd_own;
CREATE ROLE jd_ann;
CREATE ROLE jd_bob;
CREATE ROLE jd_grp;
CREATE ROLE jd_none NOINHERIT;
GRANT jd_grp TO jd_bob;
GRANT jd_grp TO jd_none;
CREATE TABLE t (id int PRIMARY KEY, a text, b text);
INSERT INTO t VALUES (1, 'x', 'y'), (2, 'p', 'q');
CREATE TABLE plain (id int PRIMARY KEY, t_id int);
CREATE VIEW v AS SELECT id, a FROM t;
CREATE SEQUENCE q;
CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql AS 'SELECT x + 1';
CREATE FUNCTION peek() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM plain';
CREATE PROCEDURE p() LANGUAGE sql AS 'INSERT INTO plain VALUES (77, 1)';
CREATE TYPE mood AS ENUM ('ok', 'sad');
CREATE DOMAIN pos AS int CHECK (VALUE > 0);
CREATE SCHEMA app;
CREATE TABLE app.inner_t (id int);

-- Bez uprawnień nie ma nic
-- role: jd_ann
SELECT * FROM t;
SELECT 1 FROM t;
SELECT count(*) FROM t;
SELECT * FROM v;
INSERT INTO t VALUES (3, 'n', 'm');
INSERT INTO t DEFAULT VALUES;
UPDATE t SET a = 'n';
DELETE FROM t;
TRUNCATE t;
MERGE INTO t USING plain ON t.id = plain.id WHEN MATCHED THEN DELETE;
COPY t TO STDOUT;
SELECT nextval('q');
SELECT f(1);
SELECT peek();
CALL p();
SELECT 'ok'::mood;
SELECT * FROM app.inner_t;
CREATE TABLE mine (id int);
CREATE TABLE app.mine (id int);
CREATE SCHEMA mine;
CREATE TEMP TABLE mine (id int);
CREATE INDEX ti ON t (a);
CREATE VIEW mine AS SELECT 1;
CREATE FUNCTION mine() RETURNS int LANGUAGE sql AS 'SELECT 1';
ALTER TABLE t ADD c int;
ALTER TABLE t RENAME TO tt;
ALTER TABLE t OWNER TO jd_ann;
DROP TABLE t;
DROP TABLE nope;
DROP TABLE IF EXISTS nope;
DROP VIEW v;
DROP SEQUENCE q;
DROP FUNCTION f(int);
DROP TYPE mood;
DROP DOMAIN pos;
DROP SCHEMA app;
ALTER SEQUENCE q RESTART;
ALTER TYPE mood ADD VALUE 'meh';
ALTER SCHEMA app RENAME TO app2;
ALTER FUNCTION f(int) RENAME TO g;
COMMENT ON TABLE t IS 'x';
COMMENT ON SCHEMA app IS 'x';
CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f();
GRANT SELECT ON t TO jd_bob;
GRANT SELECT ON t TO jd_ann;
REVOKE SELECT ON t FROM jd_bob;
GRANT USAGE ON SCHEMA app TO jd_bob;

-- Kolumny
-- role: default
GRANT SELECT (id, a), UPDATE (a), INSERT (id, b) ON t TO jd_ann;
-- role: jd_ann
SELECT id, a FROM t ORDER BY id;
SELECT * FROM t;
SELECT t FROM t;
SELECT count(*) FROM t;
SELECT id FROM t WHERE b = 'y';
SELECT id FROM t ORDER BY b;
SELECT id FROM t GROUP BY id HAVING max(b) = 'y';
SELECT x.id FROM t x JOIN t y ON x.id = y.id AND y.b = 'y';
SELECT (SELECT b FROM t WHERE id = 1);
SELECT id FROM t WHERE EXISTS (SELECT 1 FROM t y WHERE y.a = t.a) ORDER BY id;
UPDATE t SET a = 'z' WHERE id = 1;
UPDATE t SET a = b WHERE id = 1;
UPDATE t SET b = 'z';
UPDATE t SET a = 'zz' WHERE id = 1 RETURNING id, a;
UPDATE t SET a = 'zz' WHERE id = 1 RETURNING *;
INSERT INTO t (id, b) VALUES (3, 'n');
INSERT INTO t (id, a) VALUES (4, 'n');
INSERT INTO t (id, b) VALUES (5, 'n') RETURNING id;
INSERT INTO t (id, b) VALUES (6, 'n') RETURNING b;
INSERT INTO t (id, b) VALUES (5, 'n') ON CONFLICT DO NOTHING;
INSERT INTO t (id, b) VALUES (5, 'n') ON CONFLICT (id) DO NOTHING;
INSERT INTO t (id, b) VALUES (5, 'n') ON CONFLICT (id) DO UPDATE SET a = 'c';
INSERT INTO t (id, b) VALUES (5, 'n') ON CONFLICT (id) DO UPDATE SET a = excluded.b;
INSERT INTO t (id, b) VALUES (5, 'n') ON CONFLICT (id) DO UPDATE SET b = 'c';
COPY t (id, a) TO STDOUT;
COPY t (id, b) TO STDOUT;
SELECT id FROM t WHERE id = 1 FOR UPDATE;
SELECT id FROM t WHERE id = 1 FOR SHARE;
SELECT * FROM t NATURAL JOIN (SELECT 1 AS id) s;
SELECT x.* FROM (SELECT id, a FROM t) x ORDER BY id;
-- role: default
SELECT id, a, b FROM t ORDER BY id;
REVOKE SELECT (id) ON t FROM jd_ann;
-- role: jd_ann
SELECT id FROM t;
SELECT a FROM t WHERE a = 'zz';
UPDATE t SET a = 'k' WHERE id = 1;
UPDATE t SET a = 'k' WHERE a = 'zz';
UPDATE t SET a = 'k';
-- role: default
REVOKE ALL ON t FROM jd_ann;
-- role: jd_ann
SELECT a FROM t;

-- Cała tabela, PUBLIC i dziedziczenie
-- role: default
GRANT SELECT ON t TO jd_grp;
-- role: jd_bob
SELECT id FROM t ORDER BY id;
-- role: jd_none
SELECT id FROM t ORDER BY id;
-- role: default
GRANT INSERT, DELETE ON t TO jd_bob;
-- role: jd_bob
INSERT INTO t VALUES (10, 'b', 'b');
DELETE FROM t WHERE id = 10;
UPDATE t SET a = 'q';
SELECT id FROM t FOR UPDATE;
TRUNCATE t;
-- role: default
GRANT TRUNCATE ON plain TO PUBLIC;
-- role: jd_ann
TRUNCATE plain;
DELETE FROM plain;
-- role: default
REVOKE TRUNCATE ON plain FROM PUBLIC;
GRANT DELETE ON plain TO jd_ann;
-- role: jd_ann
DELETE FROM plain;
DELETE FROM plain WHERE id = 1;
DELETE FROM plain WHERE true;
DELETE FROM plain RETURNING 1;
DELETE FROM plain RETURNING id;

-- Widok czyta tabele uprawnieniami swojego właściciela
-- role: default
GRANT SELECT, UPDATE ON v TO jd_ann;
-- role: jd_ann
SELECT * FROM v ORDER BY id;
UPDATE v SET a = 'via' WHERE id = 2;
DELETE FROM v;
SELECT a FROM t;
-- role: default
ALTER VIEW v OWNER TO jd_own;
-- role: jd_ann
SELECT * FROM v ORDER BY id;
UPDATE v SET a = 'via' WHERE id = 2;
-- role: default
GRANT SELECT ON t TO jd_own;
-- role: jd_ann
SELECT * FROM v ORDER BY id;
UPDATE v SET a = 'via' WHERE id = 2;
-- role: default
SELECT * FROM v ORDER BY id;
ALTER VIEW v OWNER TO jd_missing;
ALTER VIEW v OWNER TO current_user;

-- Funkcje, sekwencje, typy, schematy
REVOKE EXECUTE ON FUNCTION f(int) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION f(text) FROM PUBLIC;
REVOKE USAGE ON TYPE mood FROM PUBLIC;
REVOKE USAGE ON DOMAIN pos FROM PUBLIC;
GRANT USAGE ON SEQUENCE q TO jd_ann;
GRANT USAGE ON SCHEMA app TO jd_ann;
-- role: jd_ann
SELECT f(1);
SELECT nextval('q');
SELECT setval('q', 5);
SELECT 'ok'::mood;
CREATE TEMP TABLE r (m mood);
CREATE TEMP TABLE r (m pos);
SELECT * FROM app.inner_t;
CREATE TABLE app.mine (id int);
SELECT 5::pos;
-- role: default
GRANT CREATE ON SCHEMA app TO jd_ann;
GRANT SELECT ON app.inner_t TO jd_ann;
GRANT EXECUTE ON FUNCTION f TO jd_ann WITH GRANT OPTION;
-- role: jd_ann
CREATE TABLE app.mine (id serial PRIMARY KEY, n int GENERATED ALWAYS AS IDENTITY);
INSERT INTO app.mine DEFAULT VALUES;
SELECT * FROM app.mine;
SELECT * FROM app.inner_t;
CREATE INDEX ON app.mine (n);
CREATE INDEX ON app.inner_t (id);
CREATE TABLE app.ref (id int REFERENCES plain);
GRANT EXECUTE ON FUNCTION f(int) TO jd_bob;
GRANT SELECT ON app.mine TO jd_bob;
ALTER TABLE app.mine ADD z int;
ALTER TABLE app.mine SET SCHEMA public;
ALTER TABLE app.mine OWNER TO jd_bob;
DROP TABLE app.inner_t;
DROP SCHEMA app;
-- role: jd_bob
SELECT f(2);
SELECT * FROM app.mine;
-- role: default
SELECT f(2);
SELECT * FROM app.mine;
GRANT USAGE ON SCHEMA app TO jd_bob;
GRANT REFERENCES (id) ON plain TO jd_ann;
-- role: jd_ann
CREATE TABLE app.ref (id int REFERENCES plain);
CREATE TABLE app.ref2 (id int REFERENCES t);
DROP TABLE app.ref;
-- role: jd_bob
SELECT id, n, z FROM app.mine;
DROP TABLE app.mine;
INSERT INTO app.mine DEFAULT VALUES;

-- Klucze obce: praca silnika nie pyta o uprawnienia
-- role: default
GRANT INSERT, SELECT ON plain TO jd_ann;
ALTER TABLE plain ADD FOREIGN KEY (t_id) REFERENCES t ON DELETE CASCADE;
-- role: jd_ann
INSERT INTO plain VALUES (100, 1);
INSERT INTO plain VALUES (101, 999);
-- role: jd_bob
DELETE FROM t WHERE id = 1;
-- role: default
SELECT * FROM plain;

-- Prawo nadawania dalej
GRANT SELECT ON plain TO jd_ann WITH GRANT OPTION;
-- role: jd_ann
GRANT SELECT ON plain TO jd_bob;
GRANT INSERT ON plain TO jd_bob;
GRANT SELECT, INSERT ON plain TO jd_bob;
GRANT ALL ON plain TO jd_bob;
GRANT SELECT ON plain TO jd_bob GRANTED BY jd_bob;
-- role: default
SELECT grantor = current_user, grantee, privilege_type, is_grantable, with_hierarchy FROM information_schema.table_privileges WHERE table_name = 'plain' AND grantee LIKE 'jd%' ORDER BY 1, 2, 3;
REVOKE SELECT ON plain FROM jd_ann;
REVOKE GRANT OPTION FOR SELECT ON plain FROM jd_ann;
REVOKE GRANT OPTION FOR SELECT ON plain FROM jd_ann CASCADE;
SELECT grantee, privilege_type, is_grantable FROM information_schema.table_privileges WHERE table_name = 'plain' AND grantee LIKE 'jd%' ORDER BY 1, 2;
GRANT SELECT ON plain TO PUBLIC WITH GRANT OPTION;
GRANT SELECT ON plain TO jd_missing;
GRANT SHINY ON plain TO jd_ann;
GRANT USAGE ON plain TO jd_ann;
GRANT EXECUTE ON plain TO jd_ann;
GRANT SELECT ON SCHEMA app TO jd_ann;
GRANT DELETE (id) ON plain TO jd_ann;
GRANT SELECT (nope) ON plain TO jd_ann;
GRANT SELECT ON nope TO jd_ann;
GRANT SELECT ON SEQUENCE plain TO jd_ann;
GRANT SELECT ON TABLE q TO jd_ann;
GRANT USAGE ON TABLE q TO jd_ann;
GRANT EXECUTE ON FUNCTION p() TO jd_ann;
GRANT EXECUTE ON PROCEDURE p() TO jd_ann;
GRANT EXECUTE ON ROUTINE p() TO jd_ann;
GRANT USAGE ON TYPE pos TO jd_ann;
GRANT USAGE ON DOMAIN mood TO jd_ann;
GRANT USAGE ON SCHEMA nope TO jd_ann;
GRANT SELECT ON ALL TABLES IN SCHEMA app TO jd_none;
GRANT SELECT ON ALL TABLES IN SCHEMA nope TO jd_none;
GRANT USAGE ON ALL SEQUENCES IN SCHEMA public TO jd_none;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO jd_none;
GRANT SELECT ON plain, plain TO jd_none, jd_none;

-- has_*_privilege
SELECT has_table_privilege('jd_ann', 'plain', 'SELECT'), has_table_privilege('jd_ann', 'plain', 'insert'), has_table_privilege('jd_ann', 'plain', 'UPDATE, DELETE');
SELECT has_table_privilege('jd_bob', 't', 'SELECT'), has_table_privilege('jd_none', 't', 'SELECT'), has_table_privilege('public', 't', 'SELECT');
SELECT has_table_privilege('plain', 'SELECT WITH GRANT OPTION'), has_table_privilege('jd_ann', 'plain', 'SELECT WITH GRANT OPTION');
SELECT has_table_privilege('jd_ann', 'plain', 'shiny');
SELECT has_table_privilege('jd_ann', 'plain', 'USAGE');
SELECT has_table_privilege('jd_ann', 'nope', 'SELECT');
SELECT has_table_privilege('jd_missing', 'plain', 'SELECT');
SELECT has_table_privilege('jd_ann', NULL, 'SELECT');
SELECT has_table_privilege('jd_ann', 'public.plain', ' select ,update ');
SELECT has_table_privilege('jd_ann', 'q', 'SELECT');
SELECT has_column_privilege('jd_ann', 't', 'a', 'SELECT'), has_column_privilege('jd_bob', 't', 'a', 'SELECT'), has_any_column_privilege('jd_ann', 't', 'SELECT');
SELECT has_column_privilege('jd_ann', 't', 'nope', 'SELECT');
SELECT has_column_privilege('jd_ann', 't', 'a', 'DELETE');
SELECT has_schema_privilege('jd_ann', 'app', 'USAGE'), has_schema_privilege('jd_ann', 'app', 'CREATE'), has_schema_privilege('jd_bob', 'app', 'CREATE'), has_schema_privilege('jd_bob', 'public', 'USAGE'), has_schema_privilege('jd_bob', 'public', 'CREATE');
SELECT has_schema_privilege('jd_ann', 'nope', 'USAGE');
SELECT has_schema_privilege('jd_ann', 'information_schema', 'USAGE'), has_schema_privilege('jd_ann', 'pg_catalog', 'CREATE');
SELECT has_sequence_privilege('jd_ann', 'q', 'USAGE'), has_sequence_privilege('jd_ann', 'q', 'UPDATE'), has_sequence_privilege('jd_none', 'q', 'USAGE');
SELECT has_sequence_privilege('jd_ann', 'plain', 'USAGE');
SELECT has_function_privilege('jd_ann', 'f(int)', 'EXECUTE'), has_function_privilege('jd_own', 'f(integer)', 'EXECUTE'), has_function_privilege('jd_own', 'peek()', 'EXECUTE');
SELECT has_function_privilege('jd_ann', 'f(text)', 'EXECUTE');
SELECT has_function_privilege('jd_ann', 'f', 'EXECUTE');
SELECT has_function_privilege('jd_ann', 'lower(text)', 'EXECUTE');
SELECT has_type_privilege('jd_ann', 'mood', 'USAGE'), has_type_privilege('jd_ann', 'pos', 'USAGE'), has_type_privilege('jd_ann', 'int', 'USAGE');
SELECT has_type_privilege('jd_ann', 'nope', 'USAGE');
SELECT has_database_privilege('jd_ann', current_database(), 'TEMP'), has_database_privilege('jd_ann', current_database(), 'CREATE'), has_database_privilege('jd_ann', current_database(), 'CONNECT');
SELECT has_database_privilege('jd_ann', 'jd_nope', 'CONNECT');
SELECT pg_typeof(has_table_privilege('plain', 'SELECT'));
SELECT has_table_privilege('plain');

-- information_schema pokazuje tylko to, do czego rola ma jakieś prawo
GRANT SELECT (a), UPDATE (b) ON t TO jd_ann;
SELECT grantee, column_name, privilege_type, is_grantable FROM information_schema.column_privileges WHERE table_name = 't' AND grantee LIKE 'jd%' ORDER BY 1, 2, 3;
SELECT grantee, routine_name, privilege_type, is_grantable FROM information_schema.routine_privileges WHERE routine_schema = 'public' AND grantee <> current_user ORDER BY 2, 1;
SELECT grantee, object_name, object_type, privilege_type, is_grantable FROM information_schema.usage_privileges WHERE object_schema = 'public' AND grantee <> current_user ORDER BY 2, 1;
-- role: jd_ann
SELECT table_schema, table_name FROM information_schema.tables WHERE table_schema IN ('public', 'app') ORDER BY 1, 2;
SELECT table_name, column_name FROM information_schema.columns WHERE table_schema IN ('public', 'app') ORDER BY 1, 2;
SELECT table_name, constraint_type FROM information_schema.table_constraints WHERE table_schema = 'public' AND constraint_type <> 'CHECK' ORDER BY 1, 2;
SELECT table_name, view_definition IS NULL FROM information_schema.views WHERE table_schema = 'public';
SELECT routine_name, routine_definition IS NULL FROM information_schema.routines WHERE routine_schema = 'public' ORDER BY 1;
SELECT sequence_schema, sequence_name FROM information_schema.sequences ORDER BY 1, 2;
SELECT domain_name FROM information_schema.domains WHERE domain_schema = 'public';
SELECT schema_name FROM information_schema.schemata WHERE schema_name IN ('public', 'app') ORDER BY 1;
SELECT grantee, table_name, privilege_type FROM information_schema.role_table_grants WHERE table_schema = 'public' ORDER BY 1, 2, 3;
SELECT grantee, table_name, column_name, privilege_type FROM information_schema.role_column_grants WHERE table_schema = 'public' ORDER BY 1, 2, 3, 4;
-- role: jd_own
SELECT table_name FROM information_schema.tables WHERE table_schema IN ('public', 'app') ORDER BY 1;

-- Właściciele
-- role: default
ALTER TABLE plain OWNER TO jd_own;
SELECT grantee, privilege_type FROM information_schema.table_privileges WHERE table_name = 'plain' AND grantee = 'jd_own' ORDER BY 2;
ALTER TABLE plain OWNER TO jd_missing;
ALTER TABLE nope OWNER TO jd_own;
ALTER TABLE IF EXISTS nope OWNER TO jd_own;
ALTER FUNCTION f(int) OWNER TO jd_own;
ALTER SEQUENCE q OWNER TO jd_own;
ALTER TYPE mood OWNER TO jd_own;
ALTER DOMAIN pos OWNER TO jd_own;
ALTER SCHEMA app OWNER TO jd_own;
ALTER PROCEDURE p() OWNER TO jd_own;
SELECT schema_name, schema_owner FROM information_schema.schemata WHERE schema_name = 'app';
-- role: jd_own
ALTER TABLE plain ADD extra int;
SELECT * FROM plain;
INSERT INTO plain (id, t_id) VALUES (1, 2);
REVOKE SELECT ON plain FROM jd_own;
SELECT * FROM plain;
GRANT SELECT ON plain TO jd_own;
SELECT count(*) FROM plain;
ALTER TABLE plain OWNER TO jd_ann;
ALTER TABLE plain RENAME TO plain2;
CREATE TABLE app.x (id int);
DROP TABLE app.inner_t;
ALTER TYPE mood ADD VALUE 'meh';
ALTER SEQUENCE q RESTART WITH 50;
SELECT nextval('q');
DROP FUNCTION f(int);
ALTER SCHEMA app RENAME TO app2;
DROP SCHEMA app CASCADE;
CREATE INDEX plain_t ON plain (t_id);
-- role: default
SELECT grantee, privilege_type FROM information_schema.table_privileges WHERE table_name = 'plain' ORDER BY 1, 2;
CREATE SCHEMA AUTHORIZATION jd_ann;
CREATE SCHEMA named AUTHORIZATION jd_bob;
CREATE SCHEMA other AUTHORIZATION jd_missing;
SELECT schema_name, schema_owner FROM information_schema.schemata WHERE schema_owner LIKE 'jd%' ORDER BY 1;
-- role: jd_ann
CREATE TABLE jd_ann.t (id int);
SELECT table_schema FROM information_schema.tables WHERE table_name = 't' ORDER BY 1;
SELECT * FROM t;
CREATE TABLE named.t (id int);
CREATE MATERIALIZED VIEW jd_ann.m AS SELECT 1 AS a;
REFRESH MATERIALIZED VIEW jd_ann.m;

-- Usuwanie ról
-- role: default
DROP ROLE jd_ann;
DROP ROLE jd_none;
DROP SCHEMA jd_ann CASCADE;
DROP SCHEMA named CASCADE;
DROP SCHEMA public CASCADE;
CREATE SCHEMA public;
DROP ROLE jd_ann, jd_bob, jd_grp, jd_none, jd_own;
SELECT count(*) FROM information_schema.applicable_roles WHERE grantee LIKE 'jd%';
