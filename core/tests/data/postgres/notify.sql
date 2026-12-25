-- mode: statements
-- `LISTEN`, `UNLISTEN`, `NOTIFY` (0.12.0, 24e). Odbieranie sprawdzają nasze testy; tu składnia, błędy i lista kanałów.

SELECT * FROM pg_listening_channels()
LISTEN orders
LISTEN orders
LISTEN Mail
LISTEN "Big"
SELECT * FROM pg_listening_channels()
SELECT count(*) FROM pg_listening_channels() c WHERE c = 'mail'
SELECT pg_listening_channels()
NOTIFY orders
NOTIFY orders, 'text'
NOTIFY orders, ''
SELECT pg_notify('orders', 'text')
SELECT pg_notify('orders', NULL)
SELECT pg_notify(NULL, 'x')
SELECT pg_notify('', 'x')
SELECT pg_notify(repeat('x', 63), 'x')
SELECT pg_notify(repeat('x', 64), 'x')
SELECT pg_notify('orders', repeat('x', 7999))
SELECT pg_notify('orders', repeat('x', 8000))
SELECT pg_notify('orders')
SELECT pg_notification_queue_usage()
UNLISTEN orders
UNLISTEN unknown
SELECT * FROM pg_listening_channels()
UNLISTEN *
SELECT * FROM pg_listening_channels()
LISTEN *
LISTEN a.b
LISTEN 'c'
NOTIFY orders, 5
NOTIFY orders,
DO $$ BEGIN LISTEN inner_one; NOTIFY inner_one, 'x'; PERFORM pg_notify('inner_one', 'y'); EXECUTE 'LISTEN inner_two'; END $$
SELECT * FROM pg_listening_channels()
CREATE FUNCTION f() RETURNS void LANGUAGE sql AS $$ LISTEN from_sql; NOTIFY from_sql, 'sql'; $$
SELECT f()
SELECT * FROM pg_listening_channels()
CREATE FUNCTION g() RETURNS int STABLE LANGUAGE plpgsql AS $$ BEGIN NOTIFY orders; RETURN 1; END $$
SELECT g()
CREATE FUNCTION h() RETURNS int STABLE LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_notify('orders', 'x'); RETURN 1; END $$
SELECT h()
DO $$ BEGIN LISTEN undone; RAISE EXCEPTION 'x'; END $$
SELECT count(*) FROM pg_listening_channels() c WHERE c = 'undone'
