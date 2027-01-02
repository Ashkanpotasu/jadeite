# Features

## SQL

Jadeite implements a large part of PostgreSQL's SQL. Where it behaves like PostgreSQL, it does so exactly. What Jadeite
does not support gives an error, usually `0A000` (feature not supported). See the [limitations](limitations.md).

| Area | What works |
|---|---|
| Statements | `CREATE` / `ALTER` / `DROP SCHEMA` (0.10.0), `CREATE` / `DROP TABLE`, `CREATE TABLE ... AS` (0.10.0) and `(LIKE ... INCLUDING ALL)` (0.11.0), `INSERT` (also `ON CONFLICT DO NOTHING / DO UPDATE`, 0.6.0, and `DO SELECT`, 0.14.0), `SELECT`, `UPDATE` (also `UPDATE ... FROM`, 0.5.0, and `SET (a, b) = (SELECT ...)`, 0.11.0), `DELETE` (also `DELETE ... USING`, 0.5.0), `MERGE` (`WHEN [NOT] MATCHED [BY TARGET/SOURCE]`, `RETURNING` + `merge_action()`, 0.6.0), `RETURNING` (also `old.*`, `new.*` and whole rows `old`, `new`, 0.11.0), `TRUNCATE` (0.2.0), `CREATE` / `DROP` / `ALTER VIEW` with writing through simple views and `CHECK OPTION` (0.2.0), defaults of view columns and `CREATE RECURSIVE VIEW` (0.14.0), materialized views with `REFRESH [CONCURRENTLY]` and indexes (0.2.0), `INSERT ... SELECT`, `ALTER TABLE`, `ALTER SEQUENCE`, `ALTER ... SET SCHEMA` (0.10.0), `ALTER INDEX ... RENAME TO` (0.8.0), `REINDEX` (also `REINDEX SCHEMA`, 0.10.0), `VACUUM` (0.8.0), `EXPLAIN [ANALYZE]` for queries and data changes (0.10.0; earlier only `EXPLAIN SELECT`), `PREPARE` / `EXECUTE` / `DEALLOCATE` (0.14.0) |
| Queries | `WHERE`, `ORDER BY`, `LIMIT` / `OFFSET` / `FETCH`, `GROUP BY`, `HAVING`, `DISTINCT`, `DISTINCT ON` (0.10.0), `TABLESAMPLE` (0.14.0), aggregates (`string_agg`, `json_agg`, `json_object_agg`, `stddev` and `variance` (0.10.0), `FILTER (WHERE ...)`, `ORDER BY` inside aggregates — 0.8.0), your own aggregates with `CREATE AGGREGATE` (0.12.0), `CASE` |
| Reports (0.11.0) | `GROUP BY` with `ROLLUP`, `CUBE`, `GROUPING SETS` and `DISTINCT`, `GROUPING(...)`; `percentile_cont`, `percentile_disc`, `mode`, `rank(value)` and similar with `WITHIN GROUP (ORDER BY ...)`; `FETCH FIRST n ROWS WITH TIES` |
| Joins | `INNER`, `LEFT`, `RIGHT`, `FULL`, `CROSS`, `NATURAL` (0.6.0), `USING` |
| Subqueries | `IN`, `EXISTS`, `ANY` / `ALL` with any operator (`LIKE ANY`... since 0.12.0), in `FROM`, correlated, `LATERAL` before a subquery (0.5.0) |
| Composition | `WITH` (also `RECURSIVE`, and data-modifying `WITH d AS (INSERT/UPDATE/DELETE ... RETURNING)` with PostgreSQL snapshot isolation, 0.6.0; before `INSERT`/`UPDATE`/`DELETE`/`MERGE` and with `MERGE` inside, 0.7.0), `UNION`, `INTERSECT`, `EXCEPT`, `VALUES` |
| Window functions | `row_number`, `rank`, `lag`, `lead`, `sum(...) OVER`, `ROWS`/`RANGE`/`GROUPS` frames (0.6.0), `EXCLUDE` and windows based on another window (0.11.0), and more |
| Constraints | `PRIMARY KEY`, `UNIQUE`, `CHECK`, `NOT NULL`, `DEFAULT`, foreign keys (`CASCADE`, `SET NULL`, `SET DEFAULT`, `RESTRICT`); `UNIQUE NULLS NOT DISTINCT` (0.11.0); `EXCLUDE`, e.g. no overlapping bookings (0.12.0); keys with a period of validity, `PRIMARY KEY (item, valid WITHOUT OVERLAPS)` and `FOREIGN KEY (item, PERIOD during)` (0.14.0); foreign keys, `UNIQUE` (0.8.0) and `PRIMARY KEY` (0.10.0) can be `DEFERRABLE`, with `SET CONSTRAINTS`; `NOT VALID` and `VALIDATE CONSTRAINT` (0.11.0); `UNIQUE` or `PRIMARY KEY` from an existing index with `USING INDEX` (0.14.0) |
| Generated values | `GENERATED ... AS IDENTITY`, sequences (`nextval`, `setval`; `currval`, `lastval` and `ALTER COLUMN ... ADD GENERATED` since 0.10.0; `OWNED BY` since 0.11.0), generated columns `GENERATED ALWAYS AS (price * quantity) STORED` with `SET EXPRESSION` / `DROP EXPRESSION` (0.10.0), and `VIRTUAL` ones, computed when read (0.12.0) |
| Indexes | `CREATE [UNIQUE] INDEX` (also `CONCURRENTLY` since 0.16.0, and `DROP INDEX CONCURRENTLY`), per-column `ASC`/`DESC`, `NULLS FIRST/LAST` and `INCLUDE` (0.5.0; in `UNIQUE` constraints 0.13.0), on expressions (`lower(email)`, `(body->>'email')`), partial (`WHERE deleted_at IS NULL`), GIN (since 0.12.0 also on several columns and on ordinary types; compressed posting lists since 0.16.0), HNSW (parallel in-memory build since 0.16.0), GiST on ranges (0.12.0) and [geometric types](#geometric-types) (0.15.0); `LIKE 'abc%'` reads a range of the index (0.11.0) |
| User-defined functions | `CREATE [OR REPLACE] FUNCTION ... LANGUAGE sql` (one or more SQL statements, including DML and sequences in `VOLATILE` functions), overloading, recursion, default values, `OUT` / `INOUT` / `VARIADIC` parameters, named arguments, `STRICT`, `IMMUTABLE` / `STABLE` / `VOLATILE`, `RETURNS void`; `DROP FUNCTION` (0.9.0); bodies without quotes: `RETURN x + 1`, `BEGIN ATOMIC ... END` (0.11.0) |
| User-defined operators (0.14.0) | `CREATE OPERATOR === (LEFTARG = int, RIGHTARG = int, FUNCTION = near)`, prefix operators, existing signs for your own types (`+` for a composite type), `COMMUTATOR`, `NEGATOR`, `ALTER` / `DROP OPERATOR`, `OPERATOR(schema.===)`, `=== ANY (...)`, use in `CHECK`, `DEFAULT`, views, policies and indexes on expressions, `pg_operator` |
| Functions in table definitions | your own functions in `DEFAULT`, `CHECK`, index expressions and predicates, `ALTER COLUMN ... USING` and trigger `WHEN`; replacing a function rebuilds the indexes that use it (0.9.0) |
| Functions returning rows | `RETURNS SETOF`, `RETURNS TABLE (...)`, a table's row or several `OUT` parameters; `RETURN NEXT`, `RETURN QUERY [EXECUTE]` in PL/pgSQL (0.9.0) |
| Cursors | `DECLARE ... [SCROLL] CURSOR [WITH HOLD]`, `FETCH`, `MOVE`, `CLOSE`, `UPDATE`/`DELETE ... WHERE CURRENT OF`; a function can return a `refcursor`, which JDBC reads as a `ResultSet` (0.14.0) |
| PL/pgSQL functions | `LANGUAGE plpgsql`: variables, `IF`, `CASE`, loops, `SELECT INTO`, `PERFORM`, `RAISE` (`NOTICE`/`INFO`/`WARNING` delivered as JDBC `SQLWarning`), `ASSERT`, DML (`RETURNING INTO [STRICT]`, `FOR ... IN DML`, `ROW_COUNT`/`FOUND`), sequences, `EXCEPTION` blocks, `EXECUTE`, cursors and `refcursor` (0.14.0), schema changes, cached `IF [NOT] EXISTS` plans, error line numbers (`Where:` and `PG_EXCEPTION_CONTEXT`) (0.9.0; see [limitations](limitations.md)) |
| Procedures | `CREATE [OR REPLACE] PROCEDURE`, `CALL` (with `OUT` parameters as a result row), JDBC `CallableStatement` (`{call ...}`, `{? = call ...}`, `IN`/`OUT`/`INOUT`, by index or, since 0.10.0, by name), `DO $$ ... $$`, with `COMMIT` and `ROLLBACK` outside an explicit transaction (0.9.0) |
| Triggers | `BEFORE` and `AFTER`, `FOR EACH ROW` and `FOR EACH STATEMENT` (`INSERT`, `UPDATE [OF ...]`, `DELETE`, `TRUNCATE`), `INSTEAD OF` on views, deferrable `CONSTRAINT TRIGGER`, transition tables (`REFERENCING`), `WHEN (...)`, `NEW` / `OLD` / `TG_*`, `RETURN NULL` to skip row, FK cascades firing the child table's triggers, depth limit 32 (`54001`), `ALTER TRIGGER ... RENAME TO`, `ALTER TABLE ... ENABLE \| DISABLE TRIGGER { name \| ALL \| USER }`, `information_schema.triggers` (0.9.0) |
| Dollar-quoted strings | `$$it's$$`, `$body$ ... $body$` (0.9.0) |
| Named arguments | `make_interval(days => 3)`, `jsonb_set(..., create_if_missing => false)`, for built-in functions whose parameters have names in PostgreSQL (0.8.0) and your own functions (0.9.0) |
| Binary text formats | `encode` / `decode` with `hex`, `base64`, `base64url`, `base32hex`, `escape` (0.8.0) |
| Row comparisons | `(a, b) = (1, 2)`, `(a, b) IN ((1, 2), (3, 4))`, `(a, b) IN (SELECT ...)`, `(a, b) = (SELECT ...)`, `(a, b) > ($1, $2)`, `ROW(...)` (0.7.0) |
| Transactions | `BEGIN` / `COMMIT` / `ROLLBACK`, savepoints (0.2.0; they also undo schema changes and `SET`), `SELECT ... FOR UPDATE` / `FOR SHARE` (`NOWAIT`, `SKIP LOCKED`, `OF`), row-level locks in JDBC transactions (0.7.0), `LOCK TABLE` (0.14.0) |
| Schemas | Multiple schemas (0.10.0): `CREATE` / `ALTER RENAME` / `DROP SCHEMA [IF EXISTS] [CASCADE \| RESTRICT]` (including `public`), `ALTER ... SET SCHEMA`, `SET [LOCAL] search_path`, `current_schema()`, `current_schemas(bool)`, qualified `schema.object` names everywhere, schema pinning in views, JDBC `Connection.setSchema`/`getSchema`, Flyway and Liquibase multi-schema support |
| Comments | `COMMENT ON TABLE`, `COLUMN`, `VIEW`, `INDEX`, `FUNCTION`, `SCHEMA`, `TYPE` and more (0.10.0); returned in `REMARKS` by JDBC `DatabaseMetaData`, set by Hibernate `@Comment` and Liquibase `remarks` |
| Sessions | `SET`, `SET LOCAL`, `RESET`, `SHOW`: `search_path` (0.10.0), `TIME ZONE` (0.6.0), `synchronous_commit` (0.7.0), `lc_monetary` (0.13.0), `default_text_search_config` (0.14.0), `check_function_bodies`, `row_security`, `pg_trgm.*`, `work_mem` and `maintenance_work_mem` (0.16.0), and the `hnsw.*` parameters; your own parameters (`SET app.user = 'anna'`), `set_config` and `current_setting` (0.11.0); `SHOW ALL` and `DISCARD` (0.14.0) |
| Roles (0.13.0) | `CREATE` / `ALTER` / `DROP ROLE`, `GRANT role TO role`, `SET ROLE`, `SET SESSION AUTHORIZATION`, `current_user`, `session_user`, `pg_has_role` |
| Privileges (0.13.0) | `GRANT` / `REVOKE` on tables, columns, sequences, functions, types, schemas and the database, `WITH GRANT OPTION`, `PUBLIC`, `OWNER TO`, `ALTER DEFAULT PRIVILEGES`, `SECURITY DEFINER`, `security_invoker` views, `REASSIGN OWNED`, `DROP OWNED`, `has_table_privilege(...)` and similar functions, `information_schema.table_privileges`; see [Roles and privileges](#roles-and-privileges) |
| Partitioned tables (0.13.0) | `PARTITION BY RANGE` / `LIST` / `HASH`, `PARTITION OF`, `DEFAULT` partitions, several levels, `ATTACH` / `DETACH PARTITION`; see [Partitioned tables](#partitioned-tables) |
| Table inheritance (0.15.0) | `INHERITS (a, b)`, `ONLY`, `ALTER TABLE ... INHERIT` / `NO INHERIT`, `CHECK (...) NO INHERIT`; see [Table inheritance](#table-inheritance) |
| Row-level security (0.13.0) | `CREATE` / `ALTER` / `DROP POLICY` (`FOR`, `TO`, `AS RESTRICTIVE`, `USING`, `WITH CHECK`), `ENABLE` / `FORCE ROW LEVEL SECURITY`, `BYPASSRLS`, `row_security`, `row_security_active(...)`; see [Row-level security](#row-level-security) |
| Scrollable results | JDBC `TYPE_SCROLL_INSENSITIVE` (0.10.0) |
| Metadata | `information_schema` across all schemas (tables, columns, constraints, sequences, views, routines, triggers, collations...); JDBC `DatabaseMetaData` includes `getFunctions`, `getFunctionColumns`, `getProcedures`, `getProcedureColumns` (0.9.0) and schema-aware `getIndexInfo` / key metadata (0.10.0) |
| Errors | SQLSTATE codes as in PostgreSQL (`23505`, `23503`, `42P01`, `25P02`...), with `Where:` line context for functions and triggers (0.9.0) |

The **planner** estimates costs from the live B+trees (no `ANALYZE` needed). It chooses between the primary key,
ranges and indexes, orders joins, and reads `ORDER BY ... LIMIT` directly from an index without sorting. Plans are
cached per SQL text.

### EXPLAIN

`EXPLAIN` shows how a statement will run, without running it. `EXPLAIN ANALYZE` (0.10.0) runs it and adds the measured time, rows and loops of each step:

```sql
EXPLAIN ANALYZE SELECT * FROM cat c JOIN item i ON i.cat_id = c.id WHERE c.id < 4 AND i.price < 10;

Nested Loop (actual time=0.784..2.349 rows=150.00 loops=1)
  ->  Index Scan using cat_pkey on cat  (rows=3) (actual time=0.004..0.008 rows=3.00 loops=1)
  ->  Index Scan using item_cat on item (actual time=0.759..0.759 rows=50.00 loops=3)
        Rows Removed by Filter: 150
Planning Time: 0.040 ms
Execution Time: 2.492 ms
```

Time and rows are averages per loop, as in PostgreSQL; `(rows=3)` is the planner's estimate. Both forms also accept `INSERT`, `UPDATE`, `DELETE` and `MERGE`. `EXPLAIN ANALYZE` really changes the data, so run it in a transaction and roll back if you only want to measure.

### COPY <small>0.11.0</small>

`COPY` moves many rows between a table and a file, in the text, CSV or JSON format of PostgreSQL:

```sql
COPY customer FROM '/data/customers.csv' (FORMAT csv, HEADER);
COPY (SELECT id, name FROM customer WHERE active) TO '/data/active.csv' (FORMAT csv, HEADER);
```

- `FROM` accepts `WHERE`, `DEFAULT`, `HEADER match`, `ON_ERROR ignore | set_null` and `REJECT_LIMIT`. Triggers, constraints and generated columns work as with `INSERT`.
- `TO` accepts a table or a query, also one with `RETURNING`. `FORMAT json` writes one object per line, or an array with `FORCE_ARRAY`.
- An error names the line, the column and the value: `COPY customer, line 3, column id: "x"`. Nothing is loaded then.
- From Java you can use streams instead of files, see [Getting started](getting-started.md#loading-and-saving-data-with-copy).

### Loading pg_dump files and SQL scripts <small>0.11.0</small>

```sql
RUNSCRIPT FROM '/data/dump.sql';
RUNSCRIPT FROM '/data/dump.sql' (CONTINUE_ON_ERROR);
```

- Loads a plain-format `pg_dump` file, with its `COPY ... FROM stdin` data, or any other SQL script. From Java use `importDump`, from a terminal `JadeiteImport`: see [Getting started](getting-started.md#moving-a-postgresql-database-into-jadeite).
- Everything is one transaction: an error undoes the whole file and names its line (`script line 120`). With `CONTINUE_ON_ERROR` failing statements are skipped instead, and each one leaves a warning.
- The result is the number of inserted, updated and deleted rows. `SET` commands in the script do not change your session.
- Publications and planner statistics are skipped with a warning, because Jadeite has none of them. So are `GRANT`, `REVOKE` and policies for roles that do not exist in the database: create the roles first to keep the privileges.

### Roles and privileges

Since 0.13.0, with the rules of PostgreSQL:

```sql
CREATE ROLE clerk;
GRANT SELECT, INSERT ON invoice TO clerk;
GRANT SELECT (id, name) ON customer TO clerk;   -- only these two columns

SET ROLE clerk;
SELECT id, name FROM customer;                  -- works
SELECT * FROM customer;                         -- 42501: permission denied for table customer
RESET ROLE;
```

- A connection starts as the administrator (`jadeite`), who may do everything. Privileges are checked after `SET ROLE`.
- `RESET ROLE` gives the administrator's rights back, so `SET ROLE` protects against mistakes in your own statements, not against somebody who can run any SQL on the same connection. To protect the data from the application itself, run a [server](getting-started.md#log-in-as-a-role) and let the application log in as a role.
- A role without `GRANT ... ON` can only use the schema `public`, call functions and use types. The privileges are stored in the database file.
- A view reads its tables with the privileges of its owner: give a role the view and it sees only those rows and columns.
  With `CREATE VIEW ... WITH (security_invoker = true)` the view reads with the privileges of whoever asks.
- A function runs with the privileges of its caller, or of its owner when it is created with `SECURITY DEFINER`. The second kind lets a role do one exact thing without access to the tables.
- `ALTER DEFAULT PRIVILEGES IN SCHEMA app GRANT SELECT ON TABLES TO clerk` also covers tables created later, for example by the next migration. It applies to objects created by the role that ran it, or by the role after `FOR ROLE`.
- Before `DROP ROLE clerk`, use `REASSIGN OWNED BY clerk TO boss` and then `DROP OWNED BY clerk`: the first hands over the objects, the second takes back the privileges. `DROP OWNED` on its own also deletes the role's objects.
- Without `SET ROLE` nothing changes: a database without roles works as before.

### Row-level security

Since 0.13.0. A policy decides which rows of a table a role may see and change, for example one database for many customers or users:

```sql
CREATE TABLE note (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, owner text DEFAULT current_user, body text);
GRANT ALL ON note TO anna, ben;
ALTER TABLE note ENABLE ROW LEVEL SECURITY;
CREATE POLICY own ON note USING (owner = current_user);

SET ROLE anna;
SELECT * FROM note;                                   -- only her notes
UPDATE note SET owner = 'ben';                        -- 42501: she may not give them away
```

- `USING` chooses the existing rows, `WITH CHECK` limits the new ones (without it, `USING` does both). A policy can be `FOR` one command and `TO` some roles, and may read other tables.
- Rows must pass at least one ordinary policy and all `RESTRICTIVE` ones. A table with row-level security and no policy shows nothing.
- An application that logs in once can use its own setting instead of roles: `USING (tenant = current_setting('app.tenant')::int)`, after `SET ROLE app` and `SET app.tenant = '7'`.
- The administrator, roles with `BYPASSRLS` and the owner of the table see everything; `FORCE ROW LEVEL SECURITY` includes the owner.

### Partitioned tables

Since 0.13.0. One large table is kept as several smaller ones, for example one per month:

```sql
CREATE TABLE event (id bigint GENERATED ALWAYS AS IDENTITY, at date NOT NULL, body text, PRIMARY KEY (id, at))
    PARTITION BY RANGE (at);
CREATE TABLE event_2026_01 PARTITION OF event FOR VALUES FROM ('2026-01-01') TO ('2026-02-01');
CREATE TABLE event_2026_02 PARTITION OF event FOR VALUES FROM ('2026-02-01') TO ('2026-03-01');
CREATE TABLE event_other PARTITION OF event DEFAULT;

INSERT INTO event (at, body) VALUES ('2026-02-10', 'hello');       -- goes to event_2026_02
SELECT * FROM event WHERE at >= '2026-02-01' AND at < '2026-03-01'; -- reads event_2026_02 only
DROP TABLE event_2026_01;                                           -- removes a month at once
```

- The application uses `event` like any other table. Use partitions when you regularly delete old data or when most queries need only one part of a very large table; for a small table they only add work.
- `LIST` is for values such as countries or tenants, `HASH` spreads rows evenly. A partition can be partitioned again.
- A primary key or unique constraint must contain the partition key, as in PostgreSQL.
- The key can also be an expression with your own `IMMUTABLE` function: `PARTITION BY LIST (region(code))`.
- `ALTER TABLE event DETACH PARTITION event_2026_01` turns a partition into an ordinary table without copying rows, and `ATTACH PARTITION` does the opposite after checking them.

### Table inheritance

Since 0.15.0. A table can take the columns of another table and add its own:

```sql
CREATE TABLE vehicle (id int PRIMARY KEY, name text NOT NULL);
CREATE TABLE car (doors int, PRIMARY KEY (id)) INHERITS (vehicle);

INSERT INTO vehicle VALUES (1, 'bicycle');
INSERT INTO car VALUES (2, 'Fiat', 5);

SELECT id, name FROM vehicle;                     -- both rows
SELECT id, name FROM ONLY vehicle;                -- the bicycle
SELECT tableoid::regclass, name FROM vehicle;     -- vehicle, car
UPDATE vehicle SET name = upper(name);            -- changes both tables
```

- Columns, defaults, `NOT NULL` and `CHECK` constraints are inherited. Indexes, primary keys, unique constraints, foreign keys, triggers and policies are not, as in PostgreSQL: create them on every table that needs them. This also means that the same `id` can appear in `vehicle` and `car`, and a foreign key that references `vehicle` does not see the rows of `car`.
- `INSERT` and `COPY` always use the named table.
- `ALTER TABLE vehicle ADD COLUMN ...` and other changes of columns and `CHECK` constraints also change the children. `DROP TABLE vehicle` needs `CASCADE` when it has children.
- To split one large table into parts, use [partitioned tables](#partitioned-tables). `SINGLE_TABLE` and `JOINED` of Hibernate do not need table inheritance.

### System catalog

*0.13.0.* `pg_catalog` describes the database in the same tables and views as PostgreSQL 19, so queries of tools and scripts written for PostgreSQL work. It is read-only.

```sql
SELECT relname, pg_size_pretty(pg_total_relation_size(oid)) FROM pg_class WHERE relkind = 'r' AND relnamespace = 'public'::regnamespace;
SELECT indexrelid::regclass, pg_get_indexdef(indexrelid) FROM pg_index WHERE indrelid = 'person'::regclass;
SELECT tableoid::regclass, count(*) FROM sales GROUP BY 1;   -- rows in each partition
```

- `pg_get_indexdef`, `pg_get_constraintdef`, `pg_get_viewdef`, `pg_get_functiondef`, `pg_get_triggerdef`, `pg_get_expr`, `pg_get_partkeydef` and `format_type` print definitions; `obj_description` and `col_description` print comments.
- `pg_tables`, `pg_indexes`, `pg_views`, `pg_sequences`, `pg_policies`, `pg_roles`, `pg_settings` and `pg_timezone_names` are easier to read.
- `oid` is a type for columns, arrays and parameters; in Java it is a `Long`. `regclass`, `regtype`, `regproc` and the other `reg...` types turn names into numbers and back in queries.
- `information_schema` and JDBC `DatabaseMetaData` work as before and are the better choice for new code.

See [limitations](limitations.md) for the differences from PostgreSQL.

### Temporary tables

```sql
CREATE TEMP TABLE import (id INT PRIMARY KEY, name TEXT) ON COMMIT DELETE ROWS;
```

`CREATE TEMP TABLE`, `TEMP VIEW` and `TEMP SEQUENCE` (0.10.0) create objects that only your session sees. They hide permanent objects with
the same name and disappear when the connection closes. `ON COMMIT PRESERVE ROWS` (default), `DELETE ROWS` and `DROP` work as in PostgreSQL.

### Types

`smallint`, `integer`, `bigint`, `numeric(p,s)`, `real`, `double precision`, `boolean`, `text`, `varchar(n)`,
`char(n)`, `bytea`, `uuid`, `date`, `time`, `timestamp`, `timestamptz`, `interval` (with fields and precision, e.g.
`interval day to second(3)`), `json`, `jsonb`, `jsonpath`, `tsvector`, `tsquery`, `vector(n)`, `halfvec(n)`, `sparsevec(n)`,
`bit(n)`, `bit varying(n)`, user-defined `ENUM` types and `DOMAIN`s (0.10.0), composite types `CREATE TYPE ... AS (...)` (0.12.0), range and multirange types such as `daterange` and `int4multirange` (0.12.0), your own range types `CREATE TYPE span AS RANGE (subtype = time)` (0.14.0), network addresses `inet` and `cidr` (0.12.0), `macaddr` and `macaddr8` (0.14.0), `time with time zone` (0.12.0), `money` and `xml` (0.13.0), [geometric types](#geometric-types) such as `point` and `polygon` (0.15.0), `citext`, `hstore`, `ltree`, `lquery` and `ltxtquery` from [extensions](#extensions) (0.15.0), and arrays of any of them (0.3.0).

Bit strings support `B'1010'` and `X'A5'` literals, `&`, `|`, `#`, `~`, `<<`, `>>`, `||`, `length`, `bit_count`, `get_bit`, `set_bit` and casts
to and from integers.

### Arrays

Arrays behave as in PostgreSQL: up to 6 dimensions, custom lower bounds and `NULL` elements.

```sql
CREATE TABLE post (id INT PRIMARY KEY, tags TEXT[], grid INT[][]);
INSERT INTO post VALUES (1, '{rust,"embedded db"}', ARRAY[[1,2],[3,4]]);
SELECT tags[1], grid[2][1], grid[1:2][2:2] FROM post;           -- rust | 3 | {{2},{4}}
SELECT id FROM post WHERE 'rust' = ANY(tags);
UPDATE post SET tags[3] = 'sql' WHERE id = 1;                    -- {rust,"embedded db",sql}
SELECT tag FROM post, unnest(post.tags) tag;
```

- `ARRAY[...]`, `ARRAY(SELECT ...)`, subscripts, slices and element assignment.
- Comparison and ordering as in PostgreSQL. Arrays can be in keys and B-tree indexes.
- `= ANY(array)`, `<> ALL(array)`, `LIKE ANY(array)` (0.12.0), and array operators `||`, `@>`, `<@`, `&&`.
- Array functions: `array_append/prepend/cat`, `array_length/lower/upper/ndims/dims`, `cardinality`,
  `array_position(s)`, `array_remove/replace`, `array_to_string`, `string_to_array`, `array_fill`, `trim_array`,
  `array_reverse`, `array_sort`, `array_shuffle`, `array_sample`, `array_agg`, and `VARIADIC` calls.
- Works with JSON (`to_jsonb(array)`, `jsonb - text[]`, paths and key lists from `text[]`), full-text search
  (`tsvector_to_array`, `array_to_tsvector`, `ts_delete`, `setweight`, `ts_filter`, `ts_rank`) and vectors
  (`vector::real[]`, `halfvec::real[]`, numeric arrays to vectors).
- Full JDBC support (`createArrayOf`, `setArray`, `getArray`, `setObject`/`getObject` with Java arrays) and Hibernate
  array mappings (`List<String>`, `String[]`, `int[]`) with Flyway and Liquibase.
- GIN indexes (`USING gin (tags)` / `array_ops`) for `@>`, `<@`, `&&` and `=`.

### Geometric types

`point`, `line`, `lseg` (line segment), `box`, `path`, `polygon` and `circle` (0.15.0) work as in PostgreSQL. They describe shapes on a flat plane, not on the globe.

```sql
CREATE TABLE shop (id INT PRIMARY KEY, name TEXT, place POINT, area POLYGON);
INSERT INTO shop VALUES (1, 'Bakery', '(2,3)', '((0,0),(4,0),(4,4),(0,4))');

SELECT name, place <-> point '(0,0)' AS distance FROM shop ORDER BY distance;
SELECT name FROM shop WHERE place <@ box '(0,0),(5,5)';       -- inside
SELECT name FROM shop WHERE area && polygon '((3,3),(9,3),(9,9))'; -- overlap
UPDATE shop SET place[0] = 2.5;                               -- x coordinate
```

A GiST index makes these conditions fast, and also finds the nearest rows without reading the whole table:

```sql
CREATE INDEX ON shop USING gist (place);
SELECT name FROM shop ORDER BY place <-> point '(2,2)' LIMIT 10;

-- the nearest shop for every customer
SELECT c.id, s.name
FROM customer c, LATERAL (SELECT name FROM shop ORDER BY place <-> c.home LIMIT 1) s;

-- stands may not overlap
CREATE TABLE stand (id INT PRIMARY KEY, place BOX, EXCLUDE USING gist (place WITH &&));
```

Indexes work for `point`, `box`, `polygon` and `circle`, as in PostgreSQL.

All operators and functions of PostgreSQL for these types are available. In Java, read them with `getString` or `getObject` (text such as `(2,3)`) and write them with a cast: `INSERT INTO shop (place) VALUES (?::point)`.

### Collations

Since 0.8.0, text can be compared by language rules or without regard to case, as in PostgreSQL:

```sql
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE users (login TEXT COLLATE ci PRIMARY KEY, name TEXT COLLATE "pl-x-icu");
INSERT INTO users VALUES ('Anna', 'Żaba'), ('bob', 'Ćma');
SELECT login FROM users WHERE login = 'ANNA';                    -- Anna (uses the primary key)
INSERT INTO users VALUES ('ANNA', 'x');                          -- 23505 duplicate key
SELECT name FROM users ORDER BY name;                            -- Ćma, Żaba
```

- `ks-level2` ignores case, `ks-level1` also ignores accents, and `kn` sorts numbers inside text by value (`f9` before `f10`).
- Built in: `"<language>-x-icu"` (for example `"de-x-icu"`), `"unicode"`, `"C"`.
- Works in keys, indexes, foreign keys, joins, grouping, `DISTINCT`, set operations, window functions, `LIKE` and arrays.
- Without `COLLATE`, text is compared by its UTF-8 bytes, as before.

### Functions

PostgreSQL functions with PostgreSQL result types and error codes:

- **Text:** `substring`, `position`, `trim`, `left`, `right`, `lpad`, `rpad`, `replace`, `split_part`, `concat`,
  `concat_ws`, `initcap`, `upper`, `lower`, and more; since 0.11.0 also `translate`, `quote_ident`, `quote_literal`, `normalize`, `IS NORMALIZED`,
  `unistr`, `parse_ident`, `string_to_table` and the prefix operator `^@`.
- **Bytes** (0.11.0): `length`, `substring`, `position`, `overlay`, `trim` and `reverse` on `bytea`, `get_byte`, `set_bit` and similar, `sha224` to `sha512`, `crc32`, `crc32c`, `convert_to`, `convert_from`.
- **Numbers:** `round`, `trunc`, `ceil`, `floor`, `mod`, `power`, `sqrt`, `exp`, `ln`, `log` (also exact on `numeric`, 0.6.0), `width_bucket`, operators `^`, `|/`, `||/` (0.6.0), trigonometry, `random`,
  `greatest`, `least`. Since 0.11.0 also `gcd`, `lcm`, `div`, `factorial`, `scale`, `to_hex`, `to_number`, `random(min, max)`, `random_normal`, `setseed`, and trigonometry in degrees and hyperbolic.
- **Statistics** (0.11.0): `corr`, `covar_pop`, `covar_samp` and the `regr_*` family, `bit_and`, `bit_or`, `bit_xor`, `any_value`; all also work as window functions.
- **Time zones** (0.6.0): `AT TIME ZONE 'Europe/Warsaw'`, zone names and abbreviations in `timestamptz` literals, and a zone argument in
  `date_trunc`, `date_add`, `date_subtract` and `generate_series`. The IANA database is built in. `SET TIME ZONE` changes the zone of one
  session; the default is always UTC, whatever the zone of the computer or the JVM.
- **Dates:** `now`, `extract`, `date_part`, `date_trunc`, `age`, `justify_*`, `make_interval`, and arithmetic as in
  PostgreSQL (`now() - interval '1 day'`). Formatting: `to_char` (datetimes, numbers and, since 0.6.0, intervals), `to_date`, `to_timestamp`
  (pattern and epoch seconds) with PostgreSQL template patterns (0.5.0). Since 0.11.0 also `make_date`, `make_time`, `make_timestamp`, `make_timestamptz`, `date_bin`,
  `clock_timestamp`, `statement_timestamp`, `OVERLAPS` and `extract(julian ...)`. Since 0.14.0 dates can also be written as `'January 8, 1999'`, `'1/8/1999'`, `'04:05 PM'`, `'today'` or `'tomorrow 14:30'`.
- **Special values** (0.14.0): `infinity` and `-infinity` in dates, timestamps and intervals (handy for "valid until further notice"), and `NaN`, `Infinity` and `-Infinity` in `numeric`. In Java an infinite date is `LocalDate.MAX`, as in the PostgreSQL driver.
- **`LISTEN` / `NOTIFY`** (0.12.0): connections tell each other about changes instead of polling a table, also from triggers with `pg_notify`. See [Getting started](getting-started.md#notifications).
- **Advisory locks** (0.11.0): `pg_advisory_lock`, `pg_try_advisory_lock`, `pg_advisory_unlock` and the `_shared` and `_xact_` variants, for example to let only one instance of an application run a job.
  Session locks end with the connection, `_xact_` locks with the transaction. Two sessions waiting for each other get `40P01`.
- **Other** (0.11.0): `pg_typeof`, `num_nulls`, `num_nonnulls`, `pg_sleep`, `uuid_extract_version`, `uuid_extract_timestamp`, and type names called as functions, such as `date(x)`.
- **Formatting:** `format` with `%s`, `%I`, `%L`, positional `%n$` and width specifiers (0.5.0).
- **Regular expressions:** operators `~`, `~*`, `!~`, `!~*` and functions `regexp_replace`, `regexp_match`,
  `regexp_matches`, `regexp_split_to_array`, `regexp_split_to_table`, `regexp_count`, `regexp_instr`,
  `regexp_like`, `regexp_substr`, `substring(x FROM pattern)`, `substring(... FOR escape)` and `SIMILAR TO`
  with a from-scratch ARE engine (0.5.0): the same choice of the match as in PostgreSQL (also with lazy quantifiers such as `.*?`), classes with POSIX `[:alpha:]`,
  backreferences, lookahead and lookbehind, word boundaries, `(?#comments)`, embedded options
  `(?i)`/`(?n)`/`(?q)`/`(?x)`/`(?w)` and function flags `i`/`g`/`c`/`n`/`x`/`w`/`q` (PostgreSQL 19 semantics).
- **Set-returning functions in `FROM`:** `generate_series`, `generate_subscripts`, `unnest`, `jsonb_array_elements`, `jsonb_each`,
  `jsonb_object_keys`, `jsonb_path_query`, `regexp_matches`, `regexp_split_to_table`. They support `WITH ORDINALITY` and are implicitly lateral.
- **Rows as values** (0.11.0): `SELECT t FROM t`, `ROW(1, 'a')`, `(row).column`, `row_to_json(t)`, `json_agg(t)`; functions with several columns in the select list (`(f(id)).*`) and `ROWS FROM (f(...), g(...))`.
- **Set-returning functions in the select list** (0.8.0), also in `GROUP BY` and `ORDER BY`: `SELECT unnest(tags) AS tag, count(*) FROM posts GROUP BY tag`.

### Extensions
<small>0.15.0</small>

Some functions known from the extensions of PostgreSQL are part of Jadeite. As in PostgreSQL, they exist only after `CREATE EXTENSION`, so the same migration works on both databases:

```sql
CREATE EXTENSION IF NOT EXISTS "uuid-ossp";
CREATE EXTENSION IF NOT EXISTS fuzzystrmatch;

CREATE TABLE person (id uuid DEFAULT uuid_generate_v4() PRIMARY KEY, name text);
CREATE INDEX ON person (dmetaphone(name));

SELECT name FROM person WHERE dmetaphone(name) = dmetaphone('Smith');   -- also Smyth and Smithe
SELECT name FROM person WHERE levenshtein_less_equal(name, 'Jonson', 2) <= 2;
```

| Extension | Functions |
|---|---|
| `uuid-ossp` | `uuid_generate_v1`, `uuid_generate_v1mc`, `uuid_generate_v3`, `uuid_generate_v4`, `uuid_generate_v5`, `uuid_nil`, `uuid_ns_dns`, `uuid_ns_url`, `uuid_ns_oid`, `uuid_ns_x500` |
| `fuzzystrmatch` | `levenshtein`, `levenshtein_less_equal`, `soundex`, `difference`, `metaphone`, `dmetaphone`, `dmetaphone_alt`, `daitch_mokotoff` |
| `pgcrypto` | `crypt`, `gen_salt`, `digest`, `hmac`, `encrypt`, `decrypt`, `encrypt_iv`, `decrypt_iv`, `gen_random_bytes`, `gen_random_uuid`, `pgp_sym_encrypt`, `pgp_sym_decrypt`, `pgp_pub_encrypt`, `pgp_pub_decrypt` (each also with `_bytea`), `pgp_key_id`, `armor`, `dearmor`, `pgp_armor_headers`, `fips_mode` |
| `tablefunc` | `crosstab`, `crosstab2`, `crosstab3`, `crosstab4`, `connectby`, `normal_rand` |
| `citext` | the type `citext` and its variants of `replace`, `split_part`, `strpos`, `translate`, `regexp_match`, `regexp_matches`, `regexp_replace`, `regexp_split_to_array`, `regexp_split_to_table` |
| `pg_trgm` | `similarity`, `word_similarity`, `strict_word_similarity`, `show_trgm`, `set_limit`, `show_limit`, the operators `%`, `<%`, `%>`, `<<%`, `%>>`, `<->`, `<<->`, `<->>`, `<<<->`, `<->>>` and the index class `gin_trgm_ops` |
| `hstore` | the type `hstore`, `tconvert`, `akeys`, `avals`, `skeys`, `svals`, `each`, `slice`, `defined`, `exist`, `delete`, `populate_record`, `hstore_to_array`, `hstore_to_matrix`, `hstore_to_json*`, the operators `->`, `\|\|`, `?`, `?\|`, `?&`, `@>`, `<@`, `-`, `%%`, `%#`, `#=`, `h['key']` subscripting, and the index classes `btree_hstore_ops`, `gin_hstore_ops`, `gist_hstore_ops` |
| `ltree` | the types `ltree`, `lquery`, `ltxtquery`, `nlevel`, `subltree`, `subpath`, `index`, `lca`, `text2ltree`, `ltree2text`, the operators `@>`, `<@`, `~`, `?`, `@`, `\|\|`, `?@>`, `?<@`, `?~`, `?@`, and the index classes `ltree_ops`, `gist_ltree_ops`, `gist__ltree_ops` |
| `unaccent` | `unaccent`, and the text search dictionary and template with the same name |

`tablefunc` makes pivot tables and reads trees. As in PostgreSQL, you name the columns of the result:

```sql
SELECT * FROM crosstab(
  'SELECT product, month, amount FROM sales ORDER BY 1, 2',      -- row name, category, value
  $$VALUES ('jan'), ('feb'), ('mar')$$                            -- one column for each category
) AS report(product text, jan int, feb int, mar int);

SELECT * FROM connectby('department', 'id', 'parent_id', '1', 0, ' > ')
  AS tree(id int, parent_id int, level int, path text);
```

`citext` is text that ignores case in every comparison, but keeps what you wrote:

```sql
CREATE EXTENSION citext;
CREATE TABLE account (id int PRIMARY KEY, email citext UNIQUE);
INSERT INTO account VALUES (1, 'Ala@Example.com');

SELECT email FROM account WHERE email = 'ala@example.com';        -- Ala@Example.com, found through the index
SELECT email FROM account WHERE email LIKE 'ALA@%';               -- the same row
INSERT INTO account VALUES (2, 'ALA@EXAMPLE.COM');                -- 23505
```

!!! warning "Parameters in Java"
    `citext` compared with `text` or `varchar` is an ordinary, case-sensitive comparison, and `setString` sends `varchar`. The PostgreSQL driver behaves the same way. Write `WHERE email = ?::citext`, or use `setObject(1, email, Types.OTHER)`.

`pg_trgm` finds similar text and makes a search inside a text fast. It compares the groups of three letters that two texts share:

```sql
CREATE EXTENSION pg_trgm;
CREATE INDEX person_name ON person USING gin (name gin_trgm_ops);

SELECT name FROM person WHERE name ILIKE '%wals%';                -- any part of the text, through the index
SELECT name FROM person WHERE name ~ 'Kowalsk[ai]';               -- also regular expressions

SELECT name, similarity(name, 'Kowalsky') AS s                    -- finds Kowalski despite the typo
FROM person WHERE name % 'Kowalsky' ORDER BY s DESC LIMIT 5;
SELECT title FROM book WHERE 'wether' <% title;                   -- a similar word anywhere in the title

SET pg_trgm.similarity_threshold = 0.5;                           -- how similar is similar enough for % (0.3)
```

- In a table with 100,000 rows of 80 characters, `LIKE '%abc12%'` took 0.2 ms with the index and 24 ms without it.
- The index needs at least three letters or digits in a row (`'%ab%'` reads the whole table), or fewer at the start or end of a word.
- It has an entry for every three letters, so it is larger than the text, and writing to the table takes longer.

`hstore` stores sets of text key/value pairs in a single column:

```sql
CREATE EXTENSION hstore;
CREATE TABLE item (id int PRIMARY KEY, attrs hstore);
CREATE INDEX item_attrs ON item USING gin (attrs);

INSERT INTO item VALUES (1, 'color=>red, size=>L, note=>NULL');
SELECT id, attrs -> 'color', attrs['size'] FROM item WHERE attrs ? 'note' AND attrs @> 'color=>red';
UPDATE item SET attrs['size'] = 'XL' WHERE id = 1;
```

`ltree` stores hierarchical dot-separated label paths (`ltree`), pattern queries (`lquery`), and boolean label queries (`ltxtquery`):

```sql
CREATE EXTENSION ltree;
CREATE TABLE category (id int PRIMARY KEY, path ltree);
CREATE INDEX category_path ON category USING gist (path gist_ltree_ops);

INSERT INTO category VALUES (1, 'Top.Science.Astronomy');
SELECT id, nlevel(path), subpath(path, 0, 2) FROM category
WHERE path <@ 'Top.Science' AND path ~ 'Top.*{1,2}.Astro*' AND path @ 'Astronomy & !Sport';
```

`unaccent` removes accents, in a function and in full-text search:

```sql
SELECT unaccent('Zażółć gęślą jaźń');                             -- Zazolc gesla jazn

CREATE TEXT SEARCH CONFIGURATION fr (COPY = french);
ALTER TEXT SEARCH CONFIGURATION fr ALTER MAPPING FOR hword, hword_part, word WITH unaccent, french_stem;
SELECT to_tsvector('fr', 'Hôtel de la Mer') @@ to_tsquery('fr', 'hotel');   -- true

-- an index needs an IMMUTABLE function, as in PostgreSQL
CREATE FUNCTION f_unaccent(text) RETURNS text LANGUAGE sql IMMUTABLE STRICT
  AS $$ SELECT public.unaccent('public.unaccent', $1) $$;
CREATE INDEX ON person (f_unaccent(lower(name)));

-- your own rules: from the file tsearch_data/german.rules next to the database, or here
CREATE TEXT SEARCH DICTIONARY german (TEMPLATE = unaccent, RuleList = 'ä ae, ö oe, ü ue, ß ss');
```

`pgcrypto` hashes passwords and encrypts single values:

```sql
CREATE EXTENSION pgcrypto;

-- store only the hash of a password (bcrypt), then check it
INSERT INTO account (login, password) VALUES ('anna', crypt('secret', gen_salt('bf', 10)));
SELECT login FROM account WHERE login = 'anna' AND password = crypt('secret', password);

SELECT digest('text', 'sha256'), hmac('text', 'key', 'sha256');

-- one encrypted column; the key comes from the application
INSERT INTO patient (name, notes) VALUES ('Ben', pgp_sym_encrypt('allergic to nuts', $1));
SELECT pgp_sym_decrypt(notes, $1) FROM patient;

-- with a public key everybody can write, and only the owner of the secret key can read
SELECT pgp_pub_encrypt('text', dearmor('-----BEGIN PGP PUBLIC KEY BLOCK----- ...'));
```

- Pass keys and passwords as parameters, not in the text of the statement.
- For new passwords use `bf` or `sha512crypt`. `md5`, `des` and `xdes` are there for data that already exists.
- To protect the whole database, [encryption of the file](getting-started.md#connection-url) is simpler and also covers indexes.

About all extensions:

- `WITH SCHEMA name` puts the functions into another schema, and `ALTER EXTENSION ... SET SCHEMA` moves them.
- `DROP EXTENSION` refuses to remove functions that a view, column or index uses; `CASCADE` removes those too.
- A role needs the `CREATE` privilege on the database to create an extension.
- `SELECT * FROM pg_available_extensions` lists all of them. For random identifiers alone you do not need an extension: `gen_random_uuid()` is always there.

## JSON

`jsonb` (binary, keys sorted, comparable and indexable) and `json` (validated text), with PostgreSQL operators and
functions:

- **Operators:** `->`, `->>`, `#>`, `#>>`, `@>`, `<@`, `?`, `?|`, `?&`, `||`, `-`, `#-`.
- **Functions:** `jsonb_set`, `jsonb_insert`, `jsonb_build_object`, `jsonb_strip_nulls`, `jsonb_pretty`, and more.
- **Aggregates:** `json_agg`, `json_object_agg`, `jsonb_agg`, `jsonb_object_agg`, and their `_strict` and `_unique` variants (0.11.0).
- **SQL/JSON standard** (0.11.0): `JSON_VALUE`, `JSON_QUERY`, `JSON_EXISTS`, `JSON_TABLE`, `IS JSON`, `JSON_OBJECT`, `JSON_ARRAY`, `JSON_OBJECTAGG`, `JSON_ARRAYAGG`, `JSON_SCALAR`, `JSON_SERIALIZE`:

    ```sql
    SELECT o.id, i.*
    FROM orders o, JSON_TABLE(o.body, '$.items[*]' COLUMNS (
      line FOR ORDINALITY,
      sku text,
      price numeric(10, 2) DEFAULT 0 ON EMPTY
    )) i;
    ```

- **Documents as rows** (0.11.0): `jsonb_to_recordset(j) AS x(id int, name text)`, `jsonb_populate_recordset(NULL::my_table, j)` and their `json_` and single-row variants.
- **Indexes:** GIN with `jsonb_ops` (`@>`, `?`, `?|`, `?&`) or the smaller `jsonb_path_ops` (`@>` only).
- **SQL/JSON path:** the `jsonpath` type, operators `@?` and `@@`, and functions `jsonb_path_exists`,
  `jsonb_path_match`, `jsonb_path_query_first`, `jsonb_path_query_array`, `jsonb_path_query` (in `FROM`).
  The full PostgreSQL 19 path language: `lax`/`strict` modes, filters, variables, subscript lists (`[0, 2 to last]`), recursive
  descent with level bounds (`.**{1 to 2}`), `like_regex` flags and all item methods: `.size()`, `.type()`, `.keyvalue()`, numbers
  (`.double()`, `.number()`, `.decimal()`, `.integer()`, `.bigint()`, `.floor()`, `.ceiling()`, `.abs()`), `.boolean()`, `.string()` and
  text (`.lower()`, `.upper()`, `.initcap()`, `.ltrim()`, `.rtrim()`, `.btrim()`, `.replace()`, `.split_part()`, 0.7.0). Dates and times: `.datetime()` (with an optional template), `.date()`, `.time()`, `.time_tz()`, `.timestamp()`
  and `.timestamp_tz()` (0.6.0). Conversions that need the session time zone work in the `_tz` variants of the functions, such as
  `jsonb_path_query_tz`.

```sql
CREATE TABLE doc (id INT PRIMARY KEY, body JSONB);
CREATE INDEX ON doc USING gin (body);
CREATE INDEX doc_email ON doc ((body->>'email'));
SELECT body->>'name' FROM doc WHERE body @> '{"tags": ["a"]}';
```

## XML <small>0.13.0</small>

The type `xml` keeps a checked document or fragment. Build it with `XMLELEMENT`, `XMLFOREST`, `XMLCONCAT` and `XMLAGG`, and read it with XPath 1.0:

```sql
SELECT xmlelement(name person, xmlattributes(id), xmlforest(name, email)) FROM person;

SELECT xpath('//item[@price > 10]/name/text()', body) FROM doc;

SELECT t.*
FROM doc, XMLTABLE('/order/item' PASSING body
                   COLUMNS line FOR ORDINALITY, sku text PATH '@sku', amount int PATH 'amount' DEFAULT 1) t;
```

`XMLPARSE`, `XMLSERIALIZE(... INDENT)`, `XMLROOT`, `XMLPI`, `IS DOCUMENT`, `XMLEXISTS`, `xpath_exists`, `xml_is_well_formed`, `xmlcomment` and `xmltext` work as in PostgreSQL.
`table_to_xml`, `query_to_xml`, `schema_to_xml` and `database_to_xml` turn whole tables and query results into XML, and `table_to_xmlschema` and similar functions describe them as XML Schema.
In JDBC the column is a `java.sql.SQLXML` (`getSQLXML`, `setSQLXML`, `createSQLXML`), and `getString` gives the text.

## Full-text search

PostgreSQL full-text search, checked against a real PostgreSQL 19 server:

- **Search:** `to_tsvector`, `to_tsquery`, `plainto_tsquery`, `phraseto_tsquery` and `websearch_to_tsquery`, matched
  with the `@@` operator. Queries support phrases (`<->`), prefixes (`cat:*`) and weights.
- **Ranking:** `ts_rank` and `ts_rank_cd`.
- **Highlighting:** `ts_headline` with all its options.
- **Editing vectors and queries:** `setweight`, `strip`, `ts_delete`, `ts_filter`, `numnode`, `querytree`, and the operators `||`, `&&` and `!!`.
- **Configurations:** `simple` and 31 languages, as in PostgreSQL 19, using the latest Snowball stemmers. Polish
  has its own stop-word list, which PostgreSQL lacks.
- **Indexes:** GIN on a `tsvector` column or on an expression such as `to_tsvector('polish', body)`.
- **Keeping the column up to date:** a generated column (`GENERATED ALWAYS AS (to_tsvector('english', body)) STORED`) or the trigger functions `tsvector_update_trigger` and `tsvector_update_trigger_column` (0.14.0).
- **Your own word lists and languages (0.14.0):** `CREATE TEXT SEARCH DICTIONARY` with stop words, synonyms, phrases or a stemmer, and `CREATE TEXT SEARCH CONFIGURATION`, which says which dictionaries each kind of word goes through. A column of type `regconfig` gives every row its own language.
- **Looking inside (0.14.0):** `ts_debug` shows how a text is split and which dictionary recognised each word, `ts_stat` counts words in a table, `ts_rewrite` replaces parts of a query.

```sql
CREATE TABLE doc (id INT PRIMARY KEY, title TEXT, body TEXT, v TSVECTOR);
CREATE INDEX ON doc USING gin (v);
UPDATE doc SET v = setweight(to_tsvector('english', title), 'A') || to_tsvector('english', body);

SELECT id, ts_headline('english', body, q)
FROM doc, websearch_to_tsquery('english', 'cheap laptops -used') q
WHERE v @@ q
ORDER BY ts_rank(v, q) DESC
LIMIT 10;
```

A search that skips your own common words and knows that `pg` means `postgresql`:

```sql
CREATE TEXT SEARCH DICTIONARY my_stop (TEMPLATE = snowball, Language = english, StopWordList = 'the, and, please');
CREATE TEXT SEARCH DICTIONARY my_syn (TEMPLATE = synonym, SynonymList = 'pg postgresql, postgres postgresql');
CREATE TEXT SEARCH CONFIGURATION my_english (COPY = english);
ALTER TEXT SEARCH CONFIGURATION my_english ALTER MAPPING FOR asciiword WITH my_syn, my_stop;

SELECT to_tsvector('my_english', 'please update pg');   -- 'postgresql':3 'updat':2
```

A longer list can be a file, as in PostgreSQL: `StopWords = my_words` reads `tsearch_data/my_words.stop` next to the database file
(`Synonyms` reads `.syn`, `DictFile` of a thesaurus reads `.ths`). The file is read once, by `CREATE` or `ALTER`, and its content is kept in the database, so backups are complete.

An `ispell` dictionary knows real words and their forms. It takes a word list and inflection rules in the Ispell, MySpell or Hunspell format
(`DictFile = pl, AffFile = pl` reads `tsearch_data/pl.dict` and `pl.affix`, both in UTF-8), or straight from SQL. Put it before a stemmer, which then gets only the words the dictionary does not know:

```sql
CREATE TEXT SEARCH DICTIONARY my_forms (TEMPLATE = ispell, DictList = 'sky/A
goose/B', AffList = 'SFX A Y 1
SFX A y ies [^aeiou]y
SFX B Y 1
SFX B oose eese goose');
ALTER TEXT SEARCH CONFIGURATION my_english ALTER MAPPING FOR asciiword WITH my_syn, my_forms, my_stop;

SELECT to_tsvector('my_english', 'geese in the skies');   -- 'goose':1 'in':2 'sky':4
```

No word lists are included; dictionaries of LibreOffice and Firefox use the Hunspell format (rename `.dic` to `.dict` and `.aff` to `.affix`, and convert them to UTF-8).

After changing a dictionary, stored `tsvector` values stay as they were, as in PostgreSQL; indexes are rebuilt automatically.

## Vectors

Compatible with pgvector (same results, messages and error codes, checked against PostgreSQL with pgvector):

- **Types:** `vector` (float4, up to 16,000 dimensions), `halfvec` (float2), `sparsevec` and `bit`.
- **Distances:** `<->` (L2), `<#>` (negative inner product), `<=>` (cosine), `<+>` (L1), `<~>` (Hamming) and
  `<%>` (Jaccard), plus functions, arithmetic, `l2_normalize`, `binary_quantize`, `subvector`, `avg` and `sum`.
- **HNSW indexes:**
    - All of pgvector's operator classes, with `WITH (m, ef_construction)`.
    - Built in parallel in memory within `maintenance_work_mem` (0.16.0), falling back to on-disk insertion beyond that budget.
    - Search tuning with `SET hnsw.ef_search` and `hnsw.iterative_scan`.
    - Partial and expression indexes.
    - Deleting a row repairs the graph immediately, so `VACUUM` is not needed.
- **From Java**, a vector is a `float[]`: `setObject(1, new float[] {...})`, `getObject(1, float[].class)`.

```sql
CREATE TABLE item (id INT PRIMARY KEY, embedding VECTOR(3));
CREATE INDEX ON item USING hnsw (embedding vector_cosine_ops);
SET hnsw.ef_search = 100;
SELECT id FROM item ORDER BY embedding <=> '[1,0.5,0.05]' LIMIT 5;

SET hnsw.iterative_scan = relaxed_order;     -- with WHERE: keep searching until LIMIT rows are found
SELECT id FROM item WHERE id > 1 ORDER BY embedding <=> '[1,0.5,0.05]' LIMIT 5;
```

The index is used for `ORDER BY column <operator> value LIMIT n` when the operator matches the index's operator class. Without an index, the
search reads the whole table.

## Storage and reliability

| Area | Details |
|---|---|
| File | One file (`.jdt`) plus a write-ahead log (`.jdt-wal`); 4 KiB pages with CRC32C checksums seeded with the page number |
| Transactions | ACID; crash recovery from the WAL; durability `full` (fsync per commit) or `normal` |
| Crash testing | A simulated disk crashes at every write operation, including during recovery, and loses or tears unsynced writes |
| Concurrency | MVCC: readers see a consistent snapshot and never block the writer; group commit; one writing transaction at a time, or several with `concurrentWrites=true` (0.13.0) |
| Large values | Up to 1 GiB per value; LZ4 compression when it saves space; streaming BLOBs ≥ 256 KiB over FFI/TCP with temporary-file spill above 2 MiB (0.16.0) |
| Disk spilling | `ORDER BY`, `GROUP BY`, `DISTINCT`, set operations, hash/nested joins, `WITH`, cursors, write-tx `SELECT`, `RETURNING`, and index builds spill to temporary files beyond `work_mem` / `maintenance_work_mem`, encrypted with an ephemeral XAES-256-GCM key for encrypted databases (0.16.0) |
| Encryption | Optional, database and WAL: XAES-256-GCM per page, detects modified and swapped pages; key protected by a password (Argon2id) |
| Backup | `backupTo`, or `BACKUP TO 'file'` in SQL (0.9.0): online, from a snapshot, atomic (the file appears only when complete), every page verified; can encrypt, decrypt or re-key |
| Point-in-time recovery | WAL archive; restore to the end of the archive, a moment, a transaction number or a named restore point (`pg_create_restore_point`) |
| Offline recovery | `jadeite::recover`, `JadeiteDriver.recover`, and `JadeiteRecover` CLI (0.17.0): salvage surviving KV entries, SQL schema, and table rows from damaged `.jdt` files (plus intact WAL prefix) into a new verified file; rebuilds all secondary indexes from scratch |
| Disk space | Pages freed by deletes are reused; `VACUUM` (0.8.0) also merges half-empty pages and shrinks the file |
| Corruption | Damaged data gives an error, never a crash; `check_integrity()` verifies the whole file |
| In-memory | Same engine without a disk (0.2.0) |

## Server mode <small>0.4.0</small>

Like H2: a server started from the driver JAR (`JadeiteServer` with `main()` or `JadeiteServer.builder(port, dir)`, 0.17.0; flags `--dir`, `--port`, `--password`,
`--bind`, `--tls-keystore`, `--tls-password`, `--max-connections`, `--help`; passwords also from `JADEITE_SERVER_PASSWORD` and `JADEITE_TLS_PASSWORD`, 0.11.0), and the application only changes its URL to
`jdbc:jadeite:tcp://host:port/path`.

- Jadeite's own protocol over TCP (the embedded FFI format framed), not PostgreSQL's.
- One server, many databases; paths (including backups and WAL archives, with symlink checks) confined to the server
  directory, also in `BACKUP TO` (0.9.0), `COPY` and `RUNSCRIPT` (0.11.0); `mem:` databases in the server process.
- Password authentication (constant-time comparison with failed-password backoff) and TLS with certificate and hostname
  verification; loopback by default, other interfaces require both.
- Connection limit (`--max-connections`, default 100), incremental frame reading, TCP keepalive, and client
  `socketTimeout` (0.5.0).
- `Statement.cancel()` and `setQueryTimeout()` work over the network and embedded (0.6.0): a stopped statement gives
  SQLState `57014`, as in PostgreSQL.
- Everything works as embedded: transactions, MVCC, savepoints, streaming, arrays, Hibernate/Flyway/Liquibase,
  `backupTo`, `importDump`, `checkpoint`, `changePassword`, `lastCommit`. A disconnected client's transaction is rolled back.

## Performance

Measured on a MacBook Air (Apple Silicon), 1 million rows. These are Jadeite's own numbers,
from the Rust API. For JDBC, and for H2 and SQLite, see the [comparison](comparison.md#benchmark).

| Operation | Throughput |
|---|---|
| SQL `INSERT`, one transaction | ~1,680,000 rows/s |
| SQL `SELECT` by primary key | ~1,240,000 /s |
| SQL `SELECT` by `UNIQUE` column | ~940,000 /s |
| SQL `UPDATE` by primary key, one transaction | ~1,220,000 /s |
| SQL `JOIN` 1M × 1M on the primary key | ~1,250,000 rows/s |
| SQL `GROUP BY`, 100 groups | ~10,400,000 rows/s |
| Autocommit `INSERT`: in memory / file `normal` / file `full` | ~580,000 / ~139,000 / ~260 /s |
| Key–value `get`, 1 / 8 threads | ~1,410,000 / ~3,660,000 /s |
| HNSW search, 100k × `vector(128)`, `ef_search` 40 | ~4,000 queries/s |

With `sync=full`, every commit waits for a real fsync. On macOS that limits a single thread to about 250 commits
per second, and group commit shares one fsync between threads (about 1,500 commits per second with 8 threads). Use `sync=normal` or batch work into transactions
when you need more. `SET synchronous_commit = off` (0.7.0) does the same as `sync=normal` for one session, and `SET LOCAL` for one transaction.
