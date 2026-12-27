-- mode: statements
-- Własne typy zakresów (0.14.0, 26f2).
CREATE EXTENSION IF NOT EXISTS btree_gist
CREATE TYPE textrange AS RANGE (subtype = text, collation = "C")
CREATE TYPE textrange1 AS RANGE (subtype = text, multirange_type_name = multitextrange1, collation = "en-x-icu")
CREATE TYPE span AS RANGE (subtype = time)
CREATE TYPE f8range AS RANGE (subtype = float8, subtype_diff = float8mi)
SELECT textrange('a', 'b'), textrange('a', 'b', '[]'), textrange(NULL, 'x'), textrange('b', 'b'), textrange('[a,b]')
SELECT textrange('a', 'Z')
SELECT textrange1('a', 'Z') @> 'b'::text, textrange1('a', 'Z') @> 'Zz'::text
SELECT textrange('a', 'b') = textrange1('a', 'b')
SELECT textrange('a', 'b', 'x')
SELECT textrange(1, 2)
SELECT textmultirange(), textmultirange(textrange('a', 'c'), textrange('b', 'd')), textmultirange(VARIADIC ARRAY[textrange('x', NULL)]), textmultirange('{[a,b),[c,d)}')
SELECT multitextrange1(textrange1('a', 'c')), multitextrange1(textrange('a', 'c'))
SELECT multirange(textrange('a', 'c')), range_merge(textrange('a', 'c'), textrange('x', 'z')), range_merge('{[a,b),[y,z)}'::textmultirange)
SELECT pg_typeof(textrange('a', 'b')), pg_typeof(textmultirange()), pg_typeof(span_multirange()), pg_typeof(ARRAY[textrange('a', 'b')])
SELECT span('8:00', '16:00') * span('12:00', '20:00'), span('8:00', '9:00') + span('9:00', '10:00'), span('8:00', '9:00') -|- span('9:00', '10:00'), span('8:00', '9:00', '[]') -|- span('9:00', '10:00')
SELECT span('8:00', '9:00') + span('10:00', '11:00')
SELECT '[123.001, 5.e9)'::f8range @> 888.882::float8, f8range(1, 'NaN'), upper(f8range(1, 'infinity')), upper_inf(f8range(1, 'infinity')), f8range('-0', '0', '[]')
SELECT '(,)'::span, 'empty'::span, isempty(span('8:00', '8:00')), lower(span('8:00', NULL)), upper_inc(span('8:00', '9:00', '[]'))
SELECT int4range(1, 2)::f8range
SELECT x::textmultirange, x::text FROM textrange('a', 'b') x
SELECT * FROM unnest(textmultirange(textrange('a', 'b'), textrange('c', 'd'))) WITH ORDINALITY
SELECT span('8:00', '9:00') @> 1
SELECT span('8:00', '9:00') && textrange('a', 'b')
CREATE TYPE bogus AS RANGE (subtype = float8, subtype_diff = float4mi)
CREATE TYPE bogus AS RANGE (collation = "C")
CREATE TYPE bogus AS RANGE (subtype = int, collation = "C")
CREATE TYPE bogus AS RANGE (subtype = json)
CREATE TYPE bogus AS RANGE (subtype = nope)
CREATE TYPE bogus AS RANGE (subtype = int, whatever = 1)
CREATE TYPE bogus AS RANGE (subtype = int, subtype = int)
CREATE TYPE bogus AS RANGE (subtype = int, subtype_opclass = text_ops)
CREATE TYPE bogus AS RANGE (subtype = int, subtype_opclass = nope_ops)
CREATE TYPE bogus AS RANGE (subtype = int, multirange_type_name = span)
CREATE TYPE bogus AS RANGE (subtype = int, multirange_type_name = bogus)
CREATE TYPE span_multirange AS RANGE (subtype = int)
CREATE TYPE textrange AS RANGE (subtype = int)
CREATE TABLE shift (id int PRIMARY KEY, at span, free span_multirange, names textrange[] DEFAULT ARRAY[textrange('a', 'c')], EXCLUDE USING gist (at WITH &&))
INSERT INTO shift (id, at, free) VALUES (1, '[8:00,12:00)', '{[8:00,9:00),[9:00,10:00)}'), (2, span('12:00', '16:30', '[]'), '{}'), (3, 'empty', NULL)
INSERT INTO shift (id, at) VALUES (4, '[11:00,12:00]')
SELECT * FROM shift ORDER BY at
SELECT id FROM shift WHERE at @> time '16:30'
SELECT id FROM shift WHERE at && '[11:30,12:30)' ORDER BY id
SELECT range_agg(at), range_intersect_agg(at) FROM shift WHERE id < 3
SELECT json_agg(at ORDER BY id), to_jsonb(max(free::text)) FROM shift
CREATE INDEX shift_free ON shift (free)
SELECT count(*), at FROM shift GROUP BY at ORDER BY at
CREATE VIEW late AS SELECT id, span(lower(at), '23:00') AS rest FROM shift WHERE at <> span('1:00', '2:00')
SELECT * FROM late ORDER BY id
ALTER TYPE span RENAME TO hours
SELECT * FROM late ORDER BY id
SELECT pg_typeof(at), pg_typeof(free) FROM shift WHERE id = 1
SELECT column_name, data_type, udt_name FROM information_schema.columns WHERE table_name = 'shift' ORDER BY ordinal_position
SELECT rngtypid::regtype, rngsubtype::regtype, rngmultitypid::regtype, rngcollation::regcollation, opcname FROM pg_range JOIN pg_opclass o ON o.oid = rngsubopc WHERE rngtypid > 16383 ORDER BY rngtypid::regtype::text
SELECT typname, typtype, typcategory, typlen, typbyval, typalign, typstorage FROM pg_type WHERE oid IN (SELECT rngtypid FROM pg_range UNION SELECT rngmultitypid FROM pg_range) AND oid > 16383 ORDER BY 1
COMMENT ON TYPE hours IS 'working hours'
SELECT obj_description('hours'::regtype, 'pg_type')
DROP TYPE span_multirange
DROP TYPE hours
DROP TYPE hours CASCADE
SELECT * FROM shift ORDER BY id
SELECT to_regtype('hours'), to_regtype('span_multirange')
CREATE DOMAIN pos AS int CHECK (VALUE > 0)
CREATE TYPE posrange AS RANGE (subtype = pos)
SELECT posrange(1, 5), '[4,51)'::posrange @> 7, posrange(1, 5, '[]')
SELECT posrange(-1, 5)
SELECT '[-1,5)'::posrange
CREATE TYPE size AS ENUM ('s', 'm', 'l')
CREATE TYPE sizes AS RANGE (subtype = size)
CREATE TABLE cloth (id int, s sizes, CHECK (s <> '[s,m)'), CHECK (s <> sizes('m', 'l')))
INSERT INTO cloth VALUES (1, '[m,l]'), (2, '[s,s]')
ALTER TYPE size RENAME VALUE 'm' TO 'mid'
INSERT INTO cloth VALUES (3, '[s,mid)')
SELECT s, s @> 'mid'::size FROM cloth ORDER BY id
DROP TYPE size
CREATE TYPE pt AS (x int, y text)
CREATE TYPE pts AS RANGE (subtype = pt)
SELECT pts(ROW(1, 'a'), ROW(1, 'b')), (lower(pts(ROW(1, 'a'), ROW(1, 'b')))).y, row_to_json(upper(pts(ROW(1, 'a'), ROW(1, 'b'))))
SELECT pts(ROW(1, 'b'), ROW(1, 'a'))
CREATE TYPE arrayrange AS RANGE (subtype = int4[])
SELECT arrayrange(ARRAY[1,2], ARRAY[2,1]), ARRAY[1,1] <@ arraymultirange(arrayrange(ARRAY[1,2], ARRAY[2,1])), ARRAY[1,3] <@ arraymultirange(arrayrange(ARRAY[1,2], ARRAY[2,1]))
SELECT arrayrange(ARRAY[2,1], ARRAY[1,2])
CREATE FUNCTION longer(a f8range, by float8 DEFAULT 1) RETURNS f8range LANGUAGE plpgsql AS $$DECLARE r f8range := f8range(lower(a), upper(a) + by); BEGIN RETURN r; END$$
SELECT longer('[1,2)'), longer(f8range(1, 2), 0.5)
CREATE ROLE jd_range_owner
ALTER TYPE multitextrange1 OWNER TO jd_range_owner
ALTER TYPE textrange1 OWNER TO jd_range_owner
REVOKE USAGE ON TYPE multitextrange1 FROM public
REVOKE USAGE ON TYPE textrange1 FROM public
SELECT has_type_privilege('jd_range_owner', 'multitextrange1', 'usage'), has_type_privilege('jd_range_owner', 'textrange1', 'usage')
CREATE SCHEMA jd_ranges
ALTER TYPE textrange1 SET SCHEMA jd_ranges
SELECT 'jd_ranges.textrange1'::regtype, 'multitextrange1'::regtype
DROP OWNED BY jd_range_owner
SELECT to_regtype('jd_ranges.textrange1'), to_regtype('multitextrange1')
DROP ROLE jd_range_owner
