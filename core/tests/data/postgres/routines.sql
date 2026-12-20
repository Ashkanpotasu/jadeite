-- mode: statements
-- Sonda zgodności funkcji SQL, PL/pgSQL, procedur, bloków DO, wyjątków, EXECUTE i kursorów (0.9.0, 21i).
-- Jedna instrukcja na linię; CI `postgres` liczy `.expected` na świeżej bazie `jd_probe`.

CREATE TABLE rt (id INT PRIMARY KEY, v INT, note TEXT);
CREATE TABLE rt_log (seq INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, msg TEXT);
CREATE SEQUENCE rt_seq START 10;

-- Funkcje SQL: skalarne, przeciążone, STRICT, domyślne, nazwane, VARIADIC, VOID, DML, sekwencje
CREATE FUNCTION f_add(a INT, b INT DEFAULT 10) RETURNS INT IMMUTABLE LANGUAGE sql AS 'SELECT a + b';
CREATE FUNCTION f_add(a TEXT) RETURNS TEXT IMMUTABLE LANGUAGE sql AS 'SELECT upper(a)';
SELECT f_add(3);
SELECT f_add(3, 4);
SELECT f_add(b => 5, a => 2);
SELECT f_add('hi');
SELECT f_add(NULL::int, 5);
CREATE FUNCTION f_strict(a INT, b INT) RETURNS INT IMMUTABLE STRICT LANGUAGE sql AS 'SELECT a + b';
SELECT f_strict(1, NULL);
SELECT f_strict(1, 2);
CREATE FUNCTION f_var(sep TEXT, VARIADIC items TEXT[]) RETURNS TEXT IMMUTABLE LANGUAGE sql AS 'SELECT array_to_string(items, sep)';
SELECT f_var('-', 'a', 'b', 'c');
SELECT f_var('-', VARIADIC ARRAY['x', 'y']);
CREATE FUNCTION f_void(x INT) RETURNS VOID LANGUAGE sql AS 'SELECT x';
SELECT f_void(1);
CREATE FUNCTION f_dml(p_id INT, p_v INT) RETURNS INT LANGUAGE sql AS 'INSERT INTO rt VALUES (p_id, p_v, ''sql'') RETURNING v';
SELECT f_dml(1, 100);
SELECT id, v, note FROM rt ORDER BY id;
CREATE FUNCTION f_multi(p_id INT, p_v INT) RETURNS INT LANGUAGE sql AS 'INSERT INTO rt VALUES (p_id, p_v, ''m''); UPDATE rt SET v = v + 1 WHERE id = p_id RETURNING v';
SELECT f_multi(2, 200);
CREATE FUNCTION f_next() RETURNS BIGINT LANGUAGE sql AS 'SELECT nextval(''rt_seq'')';
SELECT f_next();
SELECT f_next();
CREATE FUNCTION f_bad_ro() RETURNS INT IMMUTABLE LANGUAGE sql AS 'INSERT INTO rt VALUES (9, 9, ''bad'') RETURNING v';
SELECT f_bad_ro();
CREATE FUNCTION f_bad_ret() RETURNS INT LANGUAGE sql AS 'SELECT ''text''';
SELECT f_bad_ret();
CREATE FUNCTION f_bad_col() RETURNS INT LANGUAGE sql AS 'SELECT 1, 2';
SELECT f_bad_col();
CREATE FUNCTION f_dup(INT) RETURNS INT LANGUAGE sql AS 'SELECT $1';
CREATE FUNCTION f_dup(INT) RETURNS INT LANGUAGE sql AS 'SELECT $1 + 1';
CREATE OR REPLACE FUNCTION f_dup(INT) RETURNS INT LANGUAGE sql AS 'SELECT $1 + 2';
SELECT f_dup(5);
CREATE OR REPLACE FUNCTION f_dup(INT) RETURNS TEXT LANGUAGE sql AS 'SELECT $1::text';
DROP FUNCTION f_dup(INT);
DROP FUNCTION f_dup(INT);
DROP FUNCTION IF EXISTS f_dup(INT);

-- Funkcje zwracające wiersze (SETOF, TABLE, OUT, INOUT, wiersz tabeli)
CREATE FUNCTION f_set(n INT) RETURNS SETOF INT LANGUAGE sql AS 'SELECT g FROM generate_series(1, n) g';
SELECT x FROM f_set(3) x ORDER BY x;
CREATE FUNCTION f_tbl(n INT) RETURNS TABLE (k INT, label TEXT) LANGUAGE sql AS 'SELECT g, ''r'' || g FROM generate_series(1, n) g';
SELECT k, label FROM f_tbl(3) ORDER BY k;
CREATE FUNCTION f_out(x INT, OUT a INT, OUT b INT) LANGUAGE plpgsql AS $$ BEGIN a := x * 2; b := x * 3; END $$;
SELECT a, b FROM f_out(5);
CREATE FUNCTION f_inout(INOUT x INT, y INT) LANGUAGE plpgsql AS $$ BEGIN x := x + y; END $$;
SELECT f_inout(10, 7);
CREATE FUNCTION f_row(p_id INT) RETURNS rt LANGUAGE sql AS 'SELECT id, v, note FROM rt WHERE id = p_id';
SELECT id, v FROM f_row(1);
CREATE FUNCTION f_set_pl(n INT) RETURNS SETOF INT LANGUAGE plpgsql AS $$ BEGIN FOR i IN 1..n LOOP RETURN NEXT i * 10; END LOOP; RETURN; END $$;
SELECT x FROM f_set_pl(3) x ORDER BY x;
CREATE FUNCTION f_ret_query() RETURNS TABLE (id INT, v INT) LANGUAGE plpgsql AS $$ BEGIN RETURN QUERY SELECT r.id, r.v FROM rt r ORDER BY r.id; END $$;
SELECT id, v FROM f_ret_query() ORDER BY id;
CREATE FUNCTION f_no_ret() RETURNS INT LANGUAGE plpgsql AS $$ BEGIN NULL; END $$;
SELECT f_no_ret();
CREATE FUNCTION f_bad_out_ret(OUT x INT) RETURNS INT LANGUAGE plpgsql AS $$ BEGIN RETURN 1; END $$;

-- PL/pgSQL: zmienne, sterowanie, pętle, rekordy, tablice, FOUND, ROW_COUNT
CREATE FUNCTION pl_ctrl(n INT) RETURNS TEXT LANGUAGE plpgsql AS $$ DECLARE s text := ''; i int; BEGIN IF n < 0 THEN RETURN 'neg'; ELSIF n = 0 THEN RETURN 'zero'; END IF; FOR i IN 1..n LOOP IF i = 2 THEN CONTINUE; END IF; s := s || i; END LOOP; RETURN s; END $$;
SELECT pl_ctrl(-1);
SELECT pl_ctrl(0);
SELECT pl_ctrl(4);
CREATE FUNCTION pl_case(n INT) RETURNS TEXT LANGUAGE plpgsql AS $$ BEGIN CASE n WHEN 1 THEN RETURN 'one'; WHEN 2, 3 THEN RETURN 'few'; ELSE RETURN 'many'; END CASE; END $$;
SELECT pl_case(1);
SELECT pl_case(3);
SELECT pl_case(9);
CREATE FUNCTION pl_case_miss(n INT) RETURNS INT LANGUAGE plpgsql AS $$ BEGIN CASE n WHEN 1 THEN RETURN 1; END CASE; END $$;
SELECT pl_case_miss(2);
CREATE FUNCTION pl_while(n INT) RETURNS INT LANGUAGE plpgsql AS $$ DECLARE i int := 0; s int := 0; BEGIN WHILE i < n LOOP i := i + 1; s := s + i; END LOOP; RETURN s; END $$;
SELECT pl_while(5);
CREATE FUNCTION pl_rev() RETURNS TEXT LANGUAGE plpgsql AS $$ DECLARE s text := ''; BEGIN FOR i IN REVERSE 5..1 BY 2 LOOP s := s || i; END LOOP; RETURN s; END $$;
SELECT pl_rev();
CREATE FUNCTION pl_foreach(a INT[]) RETURNS INT LANGUAGE plpgsql AS $$ DECLARE x int; s int := 0; BEGIN FOREACH x IN ARRAY a LOOP s := s + coalesce(x, 0); END LOOP; RETURN s; END $$;
SELECT pl_foreach(ARRAY[1, NULL, 4, 5]);
CREATE FUNCTION pl_arr_assign() RETURNS INT[] LANGUAGE plpgsql AS $$ DECLARE a int[] := ARRAY[1, 2, 3]; BEGIN a[2] := 20; a[5] := 50; RETURN a; END $$;
SELECT pl_arr_assign();
CREATE FUNCTION pl_found(p_id INT) RETURNS TEXT LANGUAGE plpgsql AS $$ DECLARE v int; f1 boolean; f2 boolean; n bigint; BEGIN SELECT r.v INTO v FROM rt r WHERE r.id = p_id; f1 := FOUND; GET DIAGNOSTICS n = ROW_COUNT; PERFORM 1 FROM rt WHERE id = -1; f2 := FOUND; RETURN f1 || ':' || n || ':' || f2 || ':' || coalesce(v, -1); END $$;
SELECT pl_found(1);
SELECT pl_found(99);
CREATE FUNCTION pl_strict(p_id INT) RETURNS INT LANGUAGE plpgsql AS $$ DECLARE v int; BEGIN SELECT r.v INTO STRICT v FROM rt r WHERE r.id = p_id; RETURN v; END $$;
SELECT pl_strict(1);
SELECT pl_strict(99);
SELECT pl_strict(p_id) FROM (VALUES (1)) t(p_id);
CREATE FUNCTION pl_strict_many() RETURNS INT LANGUAGE plpgsql AS $$ DECLARE v int; BEGIN SELECT r.v INTO STRICT v FROM rt r; RETURN v; END $$;
SELECT pl_strict_many();
CREATE FUNCTION pl_assert(ok BOOLEAN) RETURNS VOID LANGUAGE plpgsql AS $$ BEGIN ASSERT ok, 'must be true'; END $$;
SELECT pl_assert(true);
SELECT pl_assert(false);
CREATE FUNCTION pl_const() RETURNS VOID LANGUAGE plpgsql AS $$ DECLARE c constant int := 1; BEGIN c := 2; END $$;
CREATE FUNCTION pl_nn() RETURNS VOID LANGUAGE plpgsql AS $$ DECLARE x int NOT NULL := 1; BEGIN x := NULL; END $$;
SELECT pl_nn();
CREATE FUNCTION pl_conflict(id INT) RETURNS INT LANGUAGE plpgsql AS $$ #variable_conflict use_column BEGIN RETURN (SELECT r.v FROM rt r WHERE r.id = pl_conflict.id); END $$;
SELECT pl_conflict(1);
CREATE FUNCTION pl_unassigned_rec() RETURNS INT LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN RETURN r.x; END $$;
SELECT pl_unassigned_rec();
CREATE FUNCTION pl_no_dest() RETURNS VOID LANGUAGE plpgsql AS $$ BEGIN SELECT 1; END $$;
SELECT pl_no_dest();

-- EXCEPTION, SQLSTATE, SQLERRM, RAISE, GET STACKED DIAGNOSTICS
CREATE FUNCTION pl_exc(mode TEXT) RETURNS TEXT LANGUAGE plpgsql AS $$ DECLARE s text; m text; d text; h text; BEGIN BEGIN INSERT INTO rt_log (msg) VALUES ('inner'); IF mode = 'div' THEN PERFORM 1 / 0; ELSIF mode = 'dup' THEN INSERT INTO rt VALUES (1, 1, 'dup'); ELSIF mode = 'custom' THEN RAISE EXCEPTION 'boom' USING ERRCODE = 'U0042', DETAIL = 'dt', HINT = 'ht'; ELSIF mode = 'reraise' THEN RAISE EXCEPTION 'again'; END IF; RETURN 'ok'; EXCEPTION WHEN division_by_zero THEN RETURN SQLSTATE; WHEN unique_violation THEN RETURN SQLSTATE; WHEN sqlstate 'U0042' THEN GET STACKED DIAGNOSTICS s = RETURNED_SQLSTATE, m = MESSAGE_TEXT, d = PG_EXCEPTION_DETAIL, h = PG_EXCEPTION_HINT; RETURN s || '|' || m || '|' || d || '|' || h; WHEN OTHERS THEN RAISE; END; END $$;
SELECT pl_exc('ok');
SELECT pl_exc('div');
SELECT pl_exc('dup');
SELECT pl_exc('custom');
SELECT pl_exc('reraise');
SELECT count(*) FROM rt_log;
DO $$ BEGIN RAISE; END $$;
DO $$ DECLARE s text; BEGIN GET STACKED DIAGNOSTICS s = MESSAGE_TEXT; END $$;
CREATE FUNCTION pl_exc_assert() RETURNS TEXT LANGUAGE plpgsql AS $$ BEGIN BEGIN ASSERT false; EXCEPTION WHEN OTHERS THEN RETURN 'caught'; END; END $$;
SELECT pl_exc_assert();

-- EXECUTE dynamiczny SQL i kursory
CREATE FUNCTION pl_exec(n INT) RETURNS INT LANGUAGE plpgsql AS $$ DECLARE r int; BEGIN EXECUTE 'SELECT $1 * 3' INTO STRICT r USING n; RETURN r; END $$;
SELECT pl_exec(7);
CREATE FUNCTION pl_exec_null() RETURNS VOID LANGUAGE plpgsql AS $$ BEGIN EXECUTE NULL; END $$;
SELECT pl_exec_null();
CREATE FUNCTION pl_exec_loop() RETURNS INT LANGUAGE plpgsql AS $$ DECLARE r record; s int := 0; BEGIN FOR r IN EXECUTE 'SELECT id FROM rt ORDER BY id' LOOP s := s + r.id; END LOOP; RETURN s; END $$;
SELECT pl_exec_loop();
CREATE FUNCTION pl_cursor() RETURNS TEXT LANGUAGE plpgsql AS $$ DECLARE c SCROLL CURSOR(lo int) FOR SELECT id FROM rt WHERE id >= lo ORDER BY id; x int; out text := ''; BEGIN OPEN c(1); FETCH FIRST FROM c INTO x; out := out || x; FETCH LAST FROM c INTO x; out := out || ',' || x; FETCH PRIOR FROM c INTO x; out := out || ',' || x; CLOSE c; RETURN out; END $$;
SELECT pl_cursor();
CREATE FUNCTION pl_cursor_err() RETURNS VOID LANGUAGE plpgsql AS $$ DECLARE c NO SCROLL CURSOR FOR SELECT id FROM rt; x int; BEGIN OPEN c; FETCH c INTO x; FETCH PRIOR FROM c INTO x; END $$;
SELECT pl_cursor_err();
CREATE FUNCTION pl_cursor_closed() RETURNS VOID LANGUAGE plpgsql AS $$ DECLARE c refcursor; x int; BEGIN FETCH c INTO x; END $$;
SELECT pl_cursor_closed();

-- DO, procedury, CALL i kontrola transakcji
DO $$ BEGIN INSERT INTO rt VALUES (3, 300, 'do'); END $$;
SELECT id, v, note FROM rt WHERE id = 3;
CREATE PROCEDURE p_add(a INT, b INT, INOUT total INT) LANGUAGE plpgsql AS $$ BEGIN total := total + a + b; END $$;
DO $$ DECLARE t int := 5; BEGIN CALL p_add(2, 3, t); INSERT INTO rt_log (msg) VALUES ('total=' || t); END $$;
SELECT msg FROM rt_log ORDER BY seq DESC LIMIT 1;
CREATE PROCEDURE p_tx() LANGUAGE plpgsql AS $$ BEGIN INSERT INTO rt VALUES (10, 10, 'c'); COMMIT; INSERT INTO rt VALUES (11, 11, 'r'); ROLLBACK; END $$;
CALL p_tx();
SELECT id FROM rt WHERE id >= 10 ORDER BY id;
CREATE PROCEDURE p_commit() LANGUAGE plpgsql AS $$ BEGIN COMMIT; END $$;
DO $$ BEGIN PERFORM 1; BEGIN CALL p_commit(); END; END $$;
CREATE PROCEDURE p_subtx() LANGUAGE plpgsql AS $$ BEGIN BEGIN COMMIT; END; END $$;
CALL p_subtx();
DROP PROCEDURE f_add(INT, INT);
DROP FUNCTION p_tx();
DROP ROUTINE p_tx();
DROP PROCEDURE IF EXISTS p_tx();

-- Funkcje w DEFAULT, CHECK i indeksach
CREATE FUNCTION d_tag() RETURNS TEXT IMMUTABLE LANGUAGE sql AS 'SELECT ''def''';
CREATE FUNCTION c_pos(x INT) RETURNS BOOLEAN IMMUTABLE LANGUAGE sql AS 'SELECT x > 0';
CREATE FUNCTION i_key(s TEXT) RETURNS TEXT IMMUTABLE LANGUAGE sql AS 'SELECT lower(s)';
CREATE TABLE rt_fn (id INT PRIMARY KEY, v INT CHECK (c_pos(v)), tag TEXT DEFAULT d_tag(), name TEXT);
CREATE INDEX rt_fn_name ON rt_fn (i_key(name));
INSERT INTO rt_fn (id, v, name) VALUES (1, 5, 'Alice');
INSERT INTO rt_fn (id, v, name) VALUES (2, -1, 'Bob');
SELECT id, tag, i_key(name) FROM rt_fn WHERE i_key(name) = 'alice';
DROP FUNCTION d_tag();
DROP FUNCTION i_key(TEXT);
DROP TABLE rt_fn;
