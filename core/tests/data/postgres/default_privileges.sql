-- mode: statements
-- ALTER DEFAULT PRIVILEGES, SECURITY DEFINER, security_invoker, REASSIGN OWNED i DROP OWNED (0.13.0, 25a3). Role mają nazwy z jd_ i na końcu są usuwane.

CREATE ROLE jd_own;
CREATE ROLE jd_ann;
CREATE ROLE jd_bob;
CREATE ROLE jd_new;
CREATE SCHEMA app;
ALTER SCHEMA app OWNER TO jd_own;
CREATE SCHEMA other;
ALTER SCHEMA other OWNER TO jd_own;
GRANT USAGE ON SCHEMA app, other TO PUBLIC;

-- Domyślne uprawnienia nowych obiektów
-- role: jd_own
CREATE TABLE app.before (id int);
ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO jd_ann;
ALTER DEFAULT PRIVILEGES IN SCHEMA app GRANT INSERT, UPDATE ON TABLES TO jd_ann WITH GRANT OPTION;
ALTER DEFAULT PRIVILEGES FOR ROLE jd_own GRANT USAGE ON SEQUENCES TO jd_bob;
ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;
ALTER DEFAULT PRIVILEGES IN SCHEMA app GRANT EXECUTE ON ROUTINES TO jd_bob;
ALTER DEFAULT PRIVILEGES REVOKE USAGE ON TYPES FROM PUBLIC;
CREATE TABLE app.t (id serial PRIMARY KEY, a int);
CREATE TABLE other.t (id int);
CREATE VIEW app.v AS SELECT id FROM app.t;
CREATE FUNCTION app.f() RETURNS int LANGUAGE sql AS 'SELECT 1';
CREATE FUNCTION other.f() RETURNS int LANGUAGE sql AS 'SELECT 1';
CREATE TYPE app.mood AS ENUM ('ok');
INSERT INTO app.t (a) VALUES (1), (2);
-- role: default
SELECT has_table_privilege('jd_ann', 'app.before', 'SELECT'), has_table_privilege('jd_ann', 'app.t', 'SELECT'), has_table_privilege('jd_ann', 'app.t', 'INSERT WITH GRANT OPTION');
SELECT has_table_privilege('jd_ann', 'other.t', 'SELECT'), has_table_privilege('jd_ann', 'other.t', 'INSERT');
SELECT has_table_privilege('jd_ann', 'app.v', 'SELECT'), has_table_privilege('jd_ann', 'app.v', 'UPDATE');
SELECT has_sequence_privilege('jd_bob', 'app.t_id_seq', 'USAGE'), has_sequence_privilege('jd_ann', 'app.t_id_seq', 'USAGE');
SELECT has_function_privilege('jd_bob', 'app.f()', 'EXECUTE'), has_function_privilege('jd_ann', 'app.f()', 'EXECUTE'), has_function_privilege('jd_bob', 'other.f()', 'EXECUTE');
SELECT has_type_privilege('jd_bob', 'app.mood', 'USAGE'), has_type_privilege('jd_own', 'app.mood', 'USAGE');

-- Błędy
ALTER DEFAULT PRIVILEGES GRANT SELECT (id) ON TABLES TO jd_ann;
ALTER DEFAULT PRIVILEGES GRANT EXECUTE ON TABLES TO jd_ann;
ALTER DEFAULT PRIVILEGES GRANT SELECT ON FUNCTIONS TO jd_ann;
ALTER DEFAULT PRIVILEGES GRANT CREATE ON SEQUENCES TO jd_ann;
ALTER DEFAULT PRIVILEGES GRANT SELECT ON TYPES TO jd_ann;
ALTER DEFAULT PRIVILEGES GRANT SELECT ON SCHEMAS TO jd_ann;
ALTER DEFAULT PRIVILEGES IN SCHEMA app GRANT USAGE ON SCHEMAS TO jd_ann;
ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO PUBLIC WITH GRANT OPTION;
ALTER DEFAULT PRIVILEGES FOR ROLE jd_nope GRANT SELECT ON TABLES TO jd_ann;
ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO jd_nope;
ALTER DEFAULT PRIVILEGES IN SCHEMA nope GRANT SELECT ON TABLES TO jd_ann;
ALTER DEFAULT PRIVILEGES GRANT nope ON TABLES TO jd_ann;
ALTER DEFAULT PRIVILEGES FOR ROLE jd_own FOR ROLE jd_ann GRANT SELECT ON TABLES TO jd_ann;
ALTER DEFAULT PRIVILEGES GRANT SELECT ON PROCEDURES TO jd_ann;
-- role: jd_ann
ALTER DEFAULT PRIVILEGES FOR ROLE jd_own GRANT SELECT ON TABLES TO jd_ann;
-- role: default
DROP ROLE jd_own;
DROP ROLE jd_bob;

-- Funkcje działające jako właściciel
-- role: jd_own
CREATE TABLE app.secret (id int PRIMARY KEY, a text);
REVOKE ALL ON app.secret FROM jd_ann;
INSERT INTO app.secret VALUES (1, 'x');
CREATE FUNCTION app.inv() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM app.secret';
CREATE FUNCTION app.def() RETURNS bigint LANGUAGE sql SECURITY DEFINER AS 'SELECT count(*) FROM app.secret';
CREATE FUNCTION app.who() RETURNS text LANGUAGE sql EXTERNAL SECURITY DEFINER AS 'SELECT current_user::text';
CREATE FUNCTION app.nested() RETURNS bigint LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN RETURN app.inv(); END $$;
CREATE PROCEDURE app.add(i int) LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN INSERT INTO app.secret VALUES (i, current_user); END $$;
CREATE PROCEDURE app.done() LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN COMMIT; END $$;
GRANT EXECUTE ON ALL ROUTINES IN SCHEMA app TO jd_ann;
-- role: jd_ann
SELECT app.inv();
SELECT app.def();
SELECT app.who(), current_user;
SELECT app.nested();
CALL app.add(2);
CALL app.done();
SELECT * FROM app.secret;
ALTER FUNCTION app.def() SECURITY INVOKER;
-- role: jd_own
SELECT * FROM app.secret ORDER BY id;
ALTER FUNCTION app.inv() SECURITY DEFINER;
ALTER FUNCTION app.def() SECURITY INVOKER STABLE STRICT COST 10;
ALTER ROUTINE app.who IMMUTABLE;
ALTER FUNCTION app.inv() SECURITY DEFINER SECURITY INVOKER;
ALTER FUNCTION app.inv() ROWS 10;
ALTER FUNCTION app.nope() STABLE;
ALTER PROCEDURE app.add(int) STRICT;
ALTER ROUTINE app.add(int) IMMUTABLE;
ALTER PROCEDURE app.add(int) SECURITY INVOKER;
CREATE FUNCTION app.two() RETURNS int LANGUAGE sql SECURITY DEFINER SECURITY INVOKER AS 'SELECT 1';
-- role: jd_ann
SELECT app.inv();
SELECT app.def();
CALL app.add(3);
-- role: default
SELECT routine_name, security_type, is_deterministic, is_null_call FROM information_schema.routines WHERE specific_schema = 'app' ORDER BY routine_name;

-- Widoki czytające z prawami pytającego
-- role: jd_own
CREATE VIEW app.vd AS SELECT id, a FROM app.secret WHERE id > 0;
CREATE VIEW app.vi WITH (security_invoker) AS SELECT id, a FROM app.secret WHERE id > 0;
CREATE VIEW app.over AS SELECT * FROM app.vi;
GRANT ALL ON app.vd, app.vi, app.over TO jd_ann;
-- role: jd_ann
SELECT count(*) FROM app.vd;
SELECT count(*) FROM app.vi;
SELECT count(*) FROM app.over;
INSERT INTO app.vd VALUES (10, 'd');
INSERT INTO app.vi VALUES (11, 'i');
UPDATE app.over SET a = 'z';
DELETE FROM app.vi;
-- role: jd_own
GRANT SELECT ON app.secret TO jd_ann;
-- role: jd_ann
SELECT count(*) FROM app.vi;
SELECT count(*) FROM app.over;
UPDATE app.over SET a = 'z';
ALTER VIEW app.vi SET (security_invoker = false);
-- role: jd_own
REVOKE SELECT ON app.secret FROM jd_ann;
ALTER VIEW app.vi SET (security_invoker = false, check_option = local);
-- role: jd_ann
SELECT count(*) FROM app.vi;
INSERT INTO app.vi VALUES (-1, 'i');
-- role: jd_own
ALTER VIEW app.vi SET (security_invoker = on);
ALTER VIEW app.vi RESET (security_invoker, check_option);
ALTER VIEW app.vi SET (security_invoker = maybe);
ALTER VIEW app.vi SET (security_invoker = true, security_invoker = false);
ALTER VIEW app.vi SET (nope = true);
ALTER VIEW app.vi SET (check_option = global);
ALTER VIEW app.nope SET (security_invoker);
CREATE VIEW app.grouped AS SELECT count(*) AS n FROM app.secret;
ALTER VIEW app.grouped SET (check_option = local);
CREATE VIEW app.bad WITH (security_invoker = 2) AS SELECT 1 AS a;

-- Przekazanie i usunięcie wszystkiego, co należy do roli
-- role: jd_ann
REASSIGN OWNED BY jd_own TO jd_ann;
DROP OWNED BY jd_own;
-- role: default
REASSIGN OWNED BY jd_nope TO jd_new;
REASSIGN OWNED BY jd_own TO jd_nope;
DROP OWNED BY jd_nope;
REASSIGN OWNED BY jd_own TO jd_new;
DROP OWNED BY jd_own;
DROP ROLE jd_own;
SELECT has_table_privilege('jd_new', 'app.t', 'DELETE'), has_table_privilege('jd_ann', 'app.t', 'INSERT');
CREATE TABLE app.mine (id int REFERENCES app.t, m app.mood);
DROP OWNED BY jd_new;
SELECT count(*) FROM app.t;
DROP OWNED BY jd_new CASCADE;
SELECT count(*) FROM information_schema.tables WHERE table_schema IN ('app', 'other');
DROP OWNED BY jd_new, jd_ann, jd_bob;
DROP ROLE jd_new, jd_ann, jd_bob;
