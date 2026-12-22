-- mode: statements
-- Sonda zgodności typów wyliczeniowych ENUM (0.10.0, 22b1).
-- Jedna instrukcja na linię; CI `postgres` liczy `.expected` na świeżej bazie `jd_probe`.

CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
CREATE TYPE color AS ENUM ('red', 'green', 'blue');
CREATE TYPE empty_enum AS ENUM ();
CREATE TYPE mood AS ENUM ('x');
CREATE TYPE dup_enum AS ENUM ('a', 'a');
CREATE TABLE mood (id int);

CREATE TABLE person (id int PRIMARY KEY, m mood NOT NULL, c color);
INSERT INTO person VALUES (1, 'happy', 'blue'), (2, 'sad', NULL), (3, 'ok', 'red');
INSERT INTO person VALUES (4, 'unknown', 'red');
SELECT id, m FROM person ORDER BY m;
SELECT id FROM person WHERE m > 'sad' ORDER BY m;
SELECT mood 'happy', 'ok'::mood, CAST('sad' AS mood);
SELECT m::text, m::varchar(2) FROM person WHERE id = 2;
SELECT 'ok'::text::mood;
SELECT 'sad'::mood = 'red'::color;
SELECT 'sad'::mood::color;

SELECT enum_first(NULL::mood);
SELECT enum_last(NULL::mood);
SELECT enum_first(NULL::empty_enum);
SELECT enum_last(NULL::empty_enum);
SELECT enum_range(NULL::empty_enum);
SELECT enum_range(NULL::mood);
SELECT enum_range('ok'::mood, 'happy'::mood);
SELECT enum_range('happy'::mood, 'sad'::mood);
SELECT enum_range(NULL::mood, 'ok'::mood);
SELECT enum_range('ok'::mood, NULL::mood);
SELECT enum_first(NULL);
SELECT enum_range(NULL, NULL);
SELECT enum_range('sad'::mood, 'red'::color);

ALTER TYPE mood ADD VALUE 'ecstatic' AFTER 'happy';
ALTER TYPE mood ADD VALUE IF NOT EXISTS 'happy';
ALTER TYPE mood ADD VALUE 'happy';
ALTER TYPE mood ADD VALUE 'very_sad' BEFORE 'sad';
ALTER TYPE mood ADD VALUE 'x' BEFORE 'missing';
SELECT enum_range(NULL::mood);

ALTER TYPE mood RENAME VALUE 'very_sad' TO 'awful';
ALTER TYPE mood RENAME VALUE 'missing' TO 'z';
ALTER TYPE mood RENAME VALUE 'ok' TO 'happy';
SELECT enum_range(NULL::mood);

SELECT data_type, udt_schema, udt_name FROM information_schema.columns WHERE table_name = 'person' AND column_name = 'm';
SELECT count(*) FROM information_schema.user_defined_types;

CREATE TYPE _under AS ENUM ('one', 'two');
CREATE TABLE ut (k _under, ks _under[]);
SELECT data_type, udt_name FROM information_schema.columns WHERE table_name = 'ut' ORDER BY ordinal_position;

DROP TYPE color;
DROP TYPE color CASCADE;
DROP TYPE IF EXISTS color;
