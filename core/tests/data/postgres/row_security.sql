-- mode: statements
-- Polityki wierszy, RLS (0.13.0, 25a4). Role mają nazwy z jd_ i na końcu są usuwane.

CREATE ROLE jd_own;
CREATE ROLE jd_ann;
CREATE ROLE jd_bob;
CREATE ROLE jd_free BYPASSRLS;
CREATE TABLE t (id int PRIMARY KEY, who text, n int);
INSERT INTO t VALUES (1, 'jd_ann', 10), (2, 'jd_bob', 20), (3, 'jd_ann', 30), (4, 'jd_bob', 40);
GRANT ALL ON t TO PUBLIC;
ALTER TABLE t OWNER TO jd_own;
CREATE TABLE lim (who text PRIMARY KEY, top int);
INSERT INTO lim VALUES ('jd_ann', 25), ('jd_bob', 100);
GRANT SELECT ON lim TO PUBLIC;

-- Błędy definicji
CREATE POLICY p ON nope;
CREATE POLICY p ON t USING (nope);
CREATE POLICY p ON t USING (n);
CREATE POLICY p ON t USING (max(n) > 1);
CREATE POLICY p ON t USING (rank() OVER () > 1);
CREATE POLICY p ON t USING (generate_series(1, 2) > 1);
CREATE POLICY p ON t FOR INSERT USING (true);
CREATE POLICY p ON t FOR SELECT WITH CHECK (true);
CREATE POLICY p ON t FOR DELETE WITH CHECK (true);
CREATE POLICY p ON t FOR TRUNCATE USING (true);
CREATE POLICY p ON t AS UGLY USING (true);
CREATE POLICY p ON t TO jd_nope USING (true);
CREATE VIEW plain AS SELECT 1 AS x;
CREATE POLICY p ON plain USING (true);
ALTER TABLE plain ENABLE ROW LEVEL SECURITY;
ALTER POLICY p ON t USING (true);
DROP POLICY p ON t;
DROP POLICY p ON nope;
-- role: jd_ann
CREATE POLICY p ON t USING (true);
ALTER TABLE t ENABLE ROW LEVEL SECURITY;
-- role: default

-- Włączone, ale bez polityk
ALTER TABLE t ENABLE ROW LEVEL SECURITY;
-- role: jd_ann
SELECT * FROM t;
INSERT INTO t VALUES (9, 'jd_ann', 1);
UPDATE t SET n = 0;
DELETE FROM t;
SELECT row_security_active('t'), row_security_active('lim');
-- role: jd_own
SELECT count(*), row_security_active('t') FROM t;
-- role: jd_free
SELECT count(*), row_security_active('t') FROM t;
-- role: default
SELECT count(*), row_security_active('t') FROM t;
SELECT row_security_active('nope');

-- Każdy widzi swoje
CREATE POLICY own ON t USING (who = current_user);
CREATE POLICY own ON t USING (true);
-- role: jd_ann
SELECT * FROM t ORDER BY id;
SELECT count(*) FROM t WHERE id = 2;
SELECT l.who, t.id FROM lim l LEFT JOIN t ON t.who = l.who ORDER BY 1, 2;
UPDATE t SET n = n + 1 RETURNING id, n;
UPDATE t SET n = 0 WHERE id = 2;
UPDATE t SET who = 'jd_bob' WHERE id = 1;
UPDATE t SET who = 'jd_bob';
DELETE FROM t WHERE id = 4 RETURNING *;
INSERT INTO t VALUES (5, 'jd_ann', 5) RETURNING *;
INSERT INTO t VALUES (6, 'jd_bob', 5);
INSERT INTO t VALUES (2, 'jd_ann', 5);
INSERT INTO t VALUES (2, 'jd_ann', 5) ON CONFLICT DO NOTHING;
INSERT INTO t VALUES (2, 'jd_ann', 5) ON CONFLICT (id) DO UPDATE SET n = 1;
INSERT INTO t VALUES (2, 'jd_ann', 5) ON CONFLICT (id) DO UPDATE SET n = 1 WHERE t.n = 99;
INSERT INTO t VALUES (5, 'jd_ann', 6) ON CONFLICT (id) DO UPDATE SET n = excluded.n RETURNING *;
INSERT INTO t VALUES (5, 'jd_ann', 6) ON CONFLICT (id) DO UPDATE SET who = 'jd_bob';
INSERT INTO t VALUES (5, 'jd_bob', 6) ON CONFLICT (id) DO NOTHING;
MERGE INTO t USING (VALUES (5), (7)) v(i) ON id = i WHEN MATCHED THEN UPDATE SET n = 7 WHEN NOT MATCHED THEN INSERT VALUES (i, 'jd_ann', 0) RETURNING merge_action(), t.*;
MERGE INTO t USING (VALUES (5)) v(i) ON id = i WHEN MATCHED THEN UPDATE SET who = 'jd_bob';
MERGE INTO t USING (VALUES (8)) v(i) ON id = i WHEN NOT MATCHED THEN INSERT VALUES (i, 'jd_bob', 0);
MERGE INTO t USING (VALUES (2)) v(i) ON id = i WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN DO NOTHING;
WITH x AS (DELETE FROM t WHERE id > 4 RETURNING *) SELECT * FROM x ORDER BY id;
WITH x AS (UPDATE t SET who = 'jd_bob' RETURNING *) SELECT * FROM x;
SELECT id FROM t ORDER BY id FOR UPDATE;
-- role: default
SELECT * FROM t ORDER BY id;

-- Polityki poleceń i ograniczające
DROP POLICY own ON t;
CREATE POLICY see ON t FOR SELECT USING (n < (SELECT top FROM lim WHERE who = current_user));
CREATE POLICY put ON t FOR INSERT TO jd_ann, jd_bob WITH CHECK (n > 0);
CREATE POLICY chg ON t FOR UPDATE USING (id < 3) WITH CHECK (n <> 13);
CREATE POLICY del ON t FOR DELETE USING (who = current_user);
CREATE POLICY few ON t AS RESTRICTIVE FOR UPDATE USING (true) WITH CHECK (n < 1000);
CREATE POLICY not_you ON t AS RESTRICTIVE FOR INSERT TO jd_bob WITH CHECK (who <> 'jd_ann');
-- role: jd_ann
SELECT id, n FROM t ORDER BY id;
INSERT INTO t VALUES (10, 'x', 0);
INSERT INTO t VALUES (10, 'x', 50);
INSERT INTO t VALUES (11, 'x', 51) RETURNING id;
INSERT INTO t VALUES (12, 'x', 5) RETURNING id;
UPDATE t SET n = 13;
UPDATE t SET n = 5000;
UPDATE t SET n = 60;
UPDATE t SET n = 61 WHERE id = 1;
UPDATE t SET n = 5;
UPDATE t SET n = 30 WHERE id = 1;
UPDATE t SET n = 24 WHERE id = 1 RETURNING id, n;
DELETE FROM t WHERE id = 2;
DELETE FROM t WHERE id = 1;
DELETE FROM t;
-- role: jd_bob
INSERT INTO t VALUES (13, 'jd_ann', 5);
INSERT INTO t VALUES (13, 'z', 5);
SELECT id, who, n FROM t ORDER BY id;
MERGE INTO t USING (VALUES (2), (4)) v(i) ON id = i WHEN MATCHED THEN UPDATE SET n = 6;
MERGE INTO t USING (VALUES (2)) v(i) ON id = i WHEN MATCHED THEN UPDATE SET n = 13;
MERGE INTO t USING (VALUES (2)) v(i) ON id = i WHEN MATCHED THEN DELETE;
MERGE INTO t USING (VALUES (10)) v(i) ON id = i WHEN MATCHED THEN DELETE;
-- role: default
SELECT * FROM t ORDER BY id;

-- FORCE dotyczy właściciela
ALTER TABLE t FORCE ROW LEVEL SECURITY;
-- role: jd_own
SELECT count(*) FROM t;
INSERT INTO t VALUES (20, 'x', 1);
TRUNCATE t;
-- role: default
SELECT count(*) FROM t;
ALTER TABLE t NO FORCE ROW LEVEL SECURITY;

-- Widoki i funkcje
DROP POLICY see ON t;
DROP POLICY put ON t;
DROP POLICY chg ON t;
DROP POLICY few ON t;
DROP POLICY not_you ON t;
DROP POLICY IF EXISTS not_you ON t;
DROP POLICY del ON t;
INSERT INTO t VALUES (1, 'jd_ann', 1), (2, 'jd_bob', 2), (3, 'jd_ann', 3);
CREATE POLICY own ON t USING (who = current_user);
CREATE POLICY one ON t FOR SELECT TO jd_ann USING (id = 2);
CREATE VIEW admin_v AS SELECT * FROM t;
CREATE VIEW ann_v AS SELECT id, who, n FROM t WHERE n > 0;
ALTER VIEW ann_v OWNER TO jd_ann;
CREATE VIEW asks_v WITH (security_invoker = true) AS SELECT * FROM t;
GRANT ALL ON admin_v, ann_v, asks_v TO PUBLIC;
CREATE FUNCTION as_owner() RETURNS bigint LANGUAGE sql SECURITY DEFINER AS 'SELECT count(*) FROM t';
CREATE FUNCTION as_caller() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM t';
-- role: jd_bob
SELECT id FROM admin_v ORDER BY id;
SELECT id FROM ann_v ORDER BY id;
SELECT id FROM asks_v ORDER BY id;
SELECT as_owner(), as_caller();
UPDATE ann_v SET n = n + 10;
UPDATE ann_v SET n = n + 10 WHERE id = 1;
INSERT INTO ann_v VALUES (7, 'jd_ann', 1);
INSERT INTO ann_v VALUES (8, 'jd_bob', 1);
INSERT INTO asks_v VALUES (9, 'jd_ann', 1);
DELETE FROM ann_v WHERE id = 1;
DELETE FROM ann_v WHERE id = 8;
DELETE FROM asks_v;
-- role: default
SELECT * FROM t ORDER BY id;

-- Polityki czytające się nawzajem
CREATE TABLE a (id int);
CREATE TABLE b (id int);
INSERT INTO a VALUES (1), (2);
INSERT INTO b VALUES (2), (3);
GRANT ALL ON a, b TO jd_ann;
ALTER TABLE a ENABLE ROW LEVEL SECURITY;
ALTER TABLE b ENABLE ROW LEVEL SECURITY;
CREATE POLICY p ON a USING (id IN (SELECT id FROM b));
-- role: jd_ann
SELECT * FROM a;
-- role: default
CREATE POLICY p ON b USING (id > 0);
-- role: jd_ann
SELECT * FROM a;
UPDATE a SET id = 3 WHERE id = 2;
UPDATE a SET id = 4 WHERE id = 3;
-- role: default
CREATE POLICY q ON b USING (EXISTS (SELECT 1 FROM a));
-- role: jd_ann
SELECT * FROM a;
SELECT * FROM b;
INSERT INTO a VALUES (1);
DELETE FROM b;
-- role: default
SELECT * FROM a ORDER BY id;

-- Zależności
ALTER TABLE t DROP COLUMN who;
ALTER TABLE t ALTER COLUMN who TYPE varchar(20);
DROP TABLE b;
ALTER POLICY own ON t RENAME TO one;
ALTER POLICY own ON t RENAME TO mine;
ALTER POLICY mine ON t TO jd_bob WITH CHECK (n > 5);
COMMENT ON POLICY mine ON t IS 'x';
COMMENT ON POLICY own ON t IS 'x';
ALTER TABLE t RENAME who TO person;
ALTER TABLE t RENAME TO notes;
-- role: jd_bob
SELECT person FROM notes ORDER BY id;
INSERT INTO notes VALUES (30, 'zz', 1);
INSERT INTO notes VALUES (30, 'zz', 6);
-- role: default
DROP ROLE jd_bob;
ALTER TABLE notes DISABLE ROW LEVEL SECURITY;
-- role: jd_bob
SELECT id FROM notes ORDER BY id;
-- role: default

DROP VIEW admin_v, ann_v, asks_v;
DROP TABLE a, b CASCADE;
DROP TABLE notes;
DROP OWNED BY jd_own, jd_ann, jd_bob, jd_free;
DROP ROLE jd_own, jd_ann, jd_bob, jd_free;
