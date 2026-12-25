-- mode: statements
-- Role, członkostwo i SET ROLE (0.13.0, 25a1). Nazwy zaczynają się od jd_, a na końcu pliku role są usuwane.

-- Tworzenie: opcje, powtórzenia, nazwy zastrzeżone
CREATE ROLE jd_a;
CREATE ROLE jd_a;
CREATE USER jd_b PASSWORD 'x' CONNECTION LIMIT 3 VALID UNTIL '2030-01-01';
CREATE GROUP jd_g ROLE jd_a;
CREATE ROLE jd_maker WITH CREATEROLE LOGIN;
CREATE ROLE jd_boss SUPERUSER;
CREATE ROLE jd_none NOINHERIT;
CREATE ROLE pg_mine;
CREATE ROLE "public";
CREATE ROLE none;
CREATE ROLE current_user;
CREATE ROLE jd_x LOGIN NOLOGIN;
CREATE ROLE jd_x LOGIN LOGIN;
CREATE ROLE jd_x SHINY;
CREATE ROLE jd_x CONNECTION LIMIT -5;
CREATE ROLE jd_x VALID UNTIL 'nonsense';
CREATE ROLE jd_x IN ROLE jd_missing;
CREATE ROLE jd_x UNENCRYPTED PASSWORD 'x';
CREATE ROLE "JD Mixed";

-- Członkostwo
GRANT jd_g TO jd_b;
GRANT jd_g TO jd_b;
GRANT jd_a TO jd_g;
GRANT jd_a TO jd_a;
GRANT jd_missing TO jd_a;
GRANT jd_a TO jd_missing;
GRANT jd_a TO jd_none;
GRANT jd_g TO jd_none WITH ADMIN OPTION;
GRANT jd_boss TO jd_none WITH INHERIT FALSE, SET FALSE;
GRANT jd_g TO jd_maker WITH ADMIN TRUE, INHERIT TRUE, SET FALSE;
GRANT jd_g TO jd_a WITH SHINY OPTION;
GRANT jd_g TO jd_b WITH ADMIN TRUE, ADMIN FALSE;
SELECT pg_has_role('jd_b', 'jd_g', 'MEMBER'), pg_has_role('jd_b', 'jd_g', 'usage'), pg_has_role('jd_b', 'jd_g', 'SET'), pg_has_role('jd_b', 'jd_g', 'USAGE WITH ADMIN OPTION');
SELECT pg_has_role('jd_none', 'jd_a', 'MEMBER'), pg_has_role('jd_none', 'jd_a', 'USAGE'), pg_has_role('jd_none', 'jd_a', 'SET');
SELECT pg_has_role('jd_none', 'jd_g', 'USAGE'), pg_has_role('jd_none', 'jd_g', 'MEMBER WITH ADMIN OPTION'), pg_has_role('jd_none', 'jd_g', 'USAGE, SET');
SELECT pg_has_role('jd_none', 'jd_boss', 'MEMBER'), pg_has_role('jd_none', 'jd_boss', 'SET');
SELECT pg_has_role('jd_maker', 'jd_g', 'SET'), pg_has_role('jd_maker', 'jd_g', 'USAGE');
SELECT pg_has_role('jd_boss', 'jd_a', 'USAGE'), pg_has_role('jd_a', 'jd_boss', 'USAGE'), pg_has_role('jd_a', 'jd_a', 'USAGE WITH ADMIN OPTION');
SELECT pg_has_role('jd_missing', 'jd_a', 'USAGE');
SELECT pg_has_role('jd_a', 'jd_b', 'SHINY');
SELECT pg_has_role('jd_a', NULL, 'USAGE');
SELECT pg_typeof(pg_has_role('jd_a', 'jd_b', 'USAGE'));

-- Kto działa
-- role: jd_b
SELECT current_user, current_role, user;
SELECT current_user = session_user;
SHOW role;
SHOW is_superuser;
SELECT current_setting('role');
SELECT pg_has_role('jd_g', 'USAGE'), pg_has_role('jd_a', 'USAGE');
SELECT role_name FROM information_schema.enabled_roles WHERE role_name LIKE 'jd%' ORDER BY 1;
SELECT grantee, role_name, is_grantable FROM information_schema.applicable_roles ORDER BY 1, 2;
CREATE ROLE jd_x;
DROP ROLE jd_a;
ALTER ROLE jd_a LOGIN;
ALTER ROLE jd_b PASSWORD 'y';
ALTER ROLE jd_b LOGIN;
ALTER ROLE jd_b SET search_path = jd;
ALTER ROLE jd_a SET search_path = jd;
GRANT jd_g TO jd_a;
REVOKE jd_g FROM jd_none;
COMMENT ON ROLE jd_b IS 'mine';
SELECT current_user();

-- Rola, która może tworzyć inne
-- role: jd_maker
CREATE ROLE jd_new;
CREATE ROLE jd_x SUPERUSER;
CREATE ROLE jd_x CREATEDB;
CREATE ROLE jd_x BYPASSRLS;
CREATE ROLE jd_x REPLICATION;
CREATE ROLE jd_x IN ROLE jd_a;
CREATE ROLE jd_x IN ROLE jd_g;
SELECT role_name, is_grantable FROM information_schema.applicable_roles WHERE grantee = 'jd_maker' ORDER BY 1;
SELECT role_name FROM information_schema.administrable_role_authorizations WHERE grantee = 'jd_maker' ORDER BY 1;
SELECT pg_has_role('jd_new', 'MEMBER'), pg_has_role('jd_new', 'USAGE'), pg_has_role('jd_new', 'SET'), pg_has_role('jd_new', 'USAGE WITH ADMIN OPTION');
ALTER ROLE jd_new LOGIN;
ALTER ROLE jd_new CREATEDB;
ALTER ROLE jd_new SUPERUSER;
ALTER ROLE jd_a LOGIN;
ALTER ROLE jd_boss LOGIN;
ALTER ROLE jd_a PASSWORD 'z';
COMMENT ON ROLE jd_new IS 'made by jd_maker';
COMMENT ON ROLE jd_a IS 'not mine';
GRANT jd_new TO jd_a;
GRANT jd_boss TO jd_a;
GRANT jd_new TO jd_maker;
ALTER ROLE jd_new RENAME TO jd_newer;
ALTER ROLE jd_maker RENAME TO jd_newer2;
DROP ROLE jd_x;
DROP ROLE jd_newer;
DROP ROLE jd_a;
DROP ROLE jd_boss;
DROP ROLE jd_maker;
-- role: default

-- Prawo nadawania i odbieranie
CREATE ROLE jd_1;
CREATE ROLE jd_2;
CREATE ROLE jd_3;
CREATE ROLE jd_top;
GRANT jd_top TO jd_1 WITH ADMIN OPTION;
-- role: jd_1
GRANT jd_top TO jd_2 WITH ADMIN OPTION;
GRANT jd_top TO jd_2 GRANTED BY jd_3;
-- role: jd_2
GRANT jd_top TO jd_3;
GRANT jd_top TO jd_1 WITH ADMIN OPTION;
REVOKE jd_top FROM jd_1;
-- role: default
SELECT grantee, is_grantable FROM information_schema.applicable_roles WHERE role_name = 'jd_top' ORDER BY 1;
DROP ROLE jd_2;
REVOKE jd_top FROM jd_1;
REVOKE ADMIN OPTION FOR jd_top FROM jd_1;
REVOKE jd_top FROM jd_3;
REVOKE jd_top FROM jd_3 GRANTED BY jd_2;
REVOKE INHERIT OPTION FOR jd_top FROM jd_1;
SELECT pg_has_role('jd_1', 'jd_top', 'USAGE'), pg_has_role('jd_1', 'jd_top', 'SET');
REVOKE jd_top FROM jd_1 CASCADE;
SELECT count(*) FROM information_schema.applicable_roles WHERE role_name = 'jd_top';
REVOKE jd_missing FROM jd_1;

-- Zmiany
ALTER ROLE jd_1 RENAME TO jd_2;
ALTER ROLE jd_1 RENAME TO pg_one;
ALTER ROLE jd_1 RENAME TO jd_one;
ALTER ROLE jd_missing LOGIN;
ALTER ROLE jd_one CONNECTION LIMIT 7;
ALTER ROLE jd_one PASSWORD NULL;
ALTER ROLE jd_one VALID UNTIL 'infinity';
ALTER ROLE jd_one IN ROLE jd_2;
ALTER ROLE jd_one SET search_path TO a, b;
ALTER ROLE jd_one SET work_mem FROM CURRENT;
ALTER ROLE jd_one SET no_such_parameter = 1;
ALTER ROLE jd_one RESET search_path;
ALTER ROLE jd_one RESET ALL;
ALTER ROLE jd_one IN DATABASE jd_missing SET search_path = a;
ALTER GROUP jd_2 ADD USER jd_one, jd_3;
SELECT pg_has_role('jd_3', 'jd_2', 'MEMBER');
ALTER GROUP jd_2 DROP USER jd_3;
SELECT pg_has_role('jd_3', 'jd_2', 'MEMBER');

-- SET ROLE i SET SESSION AUTHORIZATION
SET ROLE jd_missing;
SET ROLE 'jd_b';
SET ROLE none;
SET SESSION ROLE jd_b;
SET LOCAL ROLE jd_b;
SET role TO jd_b;
SET SESSION AUTHORIZATION jd_b;
SET SESSION AUTHORIZATION jd_missing;
SET SESSION AUTHORIZATION DEFAULT;
RESET ROLE;
RESET SESSION AUTHORIZATION;
SHOW role;

-- current_user w zapisanych wyrażeniach
CREATE TABLE jd_t (id int, who text DEFAULT current_user, CHECK (who <> session_user || '!'));
CREATE INDEX jd_i ON jd_t ((current_user || who));
CREATE TABLE jd_t2 (who text GENERATED ALWAYS AS (current_user) STORED);
SELECT column_default FROM information_schema.columns WHERE table_name = 'jd_t' AND column_name = 'who';

-- Usuwanie
DROP TABLE jd_t;
DROP ROLE current_user;
DROP ROLE IF EXISTS jd_missing, jd_x;
DROP ROLE jd_missing;
DROP ROLE jd_one, jd_2, jd_3, jd_top;
DROP USER jd_b;
DROP GROUP jd_g;
DROP ROLE IF EXISTS jd_a, jd_maker, jd_boss, jd_none, jd_new, jd_newer, "JD Mixed";
SELECT count(*) FROM information_schema.enabled_roles WHERE role_name LIKE 'jd%';
