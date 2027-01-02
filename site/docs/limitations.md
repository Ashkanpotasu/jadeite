# Limitations

What the current version does not do yet. Unsupported PostgreSQL syntax gives an error, usually `0A000` (feature not
supported); an unknown function or operator gives `42883`. Jadeite never silently does something different.

## SQL

- **Not yet supported:**
    - `CREATE TABLE ... AS` (0.10.0) does not take a query with a data change in `WITH`.
    - [Table inheritance](features.md#table-inheritance) (0.15.0): a temporary table cannot inherit from a permanent one, `NOT NULL NO INHERIT` is not supported in the definition of a column (use `ALTER TABLE ONLY ... SET NOT NULL`), and there can be at most 32 levels. On a table with children, `SELECT ... FOR UPDATE` locks the whole database, `WHERE CURRENT OF` returns `0A000` (both work with `ONLY`), `GROUP BY` the primary key does not allow the other columns, and `ORDER BY ... LIMIT` avoids sorting only when every table of the family has a matching index. `LOCK TABLE ONLY` also locks the children.
    - [Partitioned tables](features.md#partitioned-tables) (0.13.0): `ATTACH PARTITION` needs the columns in the same order as in the partitioned table. A change of a function or type that would move rows to other partitions is refused (`55000`; `0A000` for the attributes of a composite type in the key), while PostgreSQL accepts it and then cannot find the rows. Partitions are skipped by conditions with constants and parameters; in a join only when the rows are looked up through a key or an index.
    - `CREATE DOMAIN` (0.10.0): arrays of domains over arrays return `0A000`, and `NOT VALID` is not supported for domain `NOT NULL` constraints.
    - `CREATE OPERATOR CLASS` and `CREATE OPERATOR FAMILY`.
    - `CREATE AGGREGATE` (0.12.0): no ordered-set or hypothetical-set aggregates and no `anyelement` arguments, and the name of a built-in function cannot be used (`0A000`). The options for parallel queries and moving windows are accepted with a warning and do nothing: a window with a moving start computes the aggregate again for each row.
    - Queries: subqueries in `RETURNING`. (`ROLLUP` / `CUBE` / `GROUPING SETS`, `WITHIN GROUP`, `FETCH ... WITH TIES`,
      `EXCLUDE` in window frames and windows based on another window work since 0.11.0.)
    - `ANALYZE` is accepted since 0.14.0 and does nothing, because the planner does not need statistics.
    - `EXPLAIN` options other than `ANALYZE`, `COSTS`, `TIMING`, `SUMMARY` and `FORMAT TEXT` (no `BUFFERS`, `VERBOSE` or JSON output). `EXPLAIN ANALYZE` counts the time of triggers and foreign keys in the data-changing node, and does not
      show the join between the target and the `FROM` / `USING` source as a separate node.
    - Functions:
        - `txid_current` and `pg_current_xact_id` (0.14.0) return the number of the commit the transaction will become, so they take the write slot and fail in a read-only transaction (`25006`). The number of a transaction that was rolled back or changed nothing can be used again.
        - `pg_column_size` (0.14.0) returns the size in Jadeite's own format, which is usually smaller than in PostgreSQL. `pg_input_is_valid` and `pg_input_error_info` do not work in `DEFAULT`, `CHECK` and indexes.
        - `convert_to` and `convert_from` know only `UTF8`.
        - Not available: `convert`, `to_ascii`, `getdatabaseencoding`, `length(bytea, encoding)`, `error_on_null`, `range_minus_multi`, `uuidv7(interval)`, `pg_timezone_names()` and `pg_available_extensions()` as functions (the views work), the operators `@>` and `<@` for `tsquery`, and `substring`, `overlay` and `position` for bit strings.
        - `nextval` and `setval` take only a constant sequence name (`0A000`).
    - Queries (an error, never a different result): a subquery cannot compute an aggregate over columns of the outer query (`0A000`), or repeat an expression from its `GROUP BY` or `GROUPING(...)` (`42803`); group by the column itself, or compute the value in a subquery in `FROM`.
      A recursive reference inside a nested `WITH` gives `42P19`, and `SELECT FROM t` without any column `42601` (write `SELECT 1 FROM t`).
    - Tables: foreign keys with `MATCH FULL` (`0A000`), named `NOT NULL` constraints (`CONSTRAINT x NOT NULL a`, `ADD CONSTRAINT x NOT NULL a`; use `SET NOT NULL`), `CREATE RULE` (use triggers), and in `ALTER SEQUENCE` the options `START`, `MINVALUE`, `MAXVALUE`, `CACHE` and `CYCLE`.
    - Types and casts: `tid`, `aclitem`, functions with `anyelement`, casts between `bytea` and integers or `uuid`, `jsonb` subscripts (`j['a']`; use `j -> 'a'` and `jsonb_set`), `COLLATION FOR`, and `substring(x SIMILAR p ESCAPE e)` (use `substring(x FROM p FOR e)`).
      `ROW('abcdef')::t`, where the attribute is `varchar(3)`, gives `22001`; PostgreSQL cuts the text.
    - Smaller syntax: strings such as `U&'\0041'` (use `E'\u0041'`), and a negative scale in `numeric(p, s)`.
    - `currval` and `lastval` (0.10.0) need a session (a JDBC connection, or `Db::session()` in Rust), and
      `currval` a constant name; after `ALTER SEQUENCE` or `TRUNCATE ... RESTART IDENTITY` they are undefined (`55000`) until the next `nextval`.
- **`LISTEN` / `NOTIFY`** (0.12.0): notifications travel between connections of one process, or of one server. They need a session, like `currval`, and do not carry the number of the sender. They are kept in memory: when more than 64 MiB wait for a connection that listens but does not read them, `NOTIFY` to its channels fails (`54000`).
- **`PREPARE` / `EXECUTE`** (0.14.0) need a session, like `currval`. `nextval` in the arguments of `EXECUTE` is an error (`25006`); put it in the prepared statement. In Java, `PreparedStatement` is the better choice: it is as fast and safer to use. After a change of its tables the statement is planned again, while PostgreSQL refuses it (`0A000`) when the result columns are different.
- **`LOCK TABLE`** (0.14.0) stops other writers, but never readers, not even in `ACCESS EXCLUSIVE` mode: they see the state before your transaction, as always. Without `concurrentWrites=true` only one transaction writes at a time, so every mode stops all writers until the transaction ends.
- **`TABLESAMPLE`** (0.14.0): `SYSTEM` chooses single rows like `BERNOULLI`, not whole pages, so it is not faster. Both read the whole table. The arguments cannot contain subqueries or your own functions (`0A000`).
- **Advisory locks** (0.11.0) and `setseed` need a session, like `currval`. The locks live in the memory of the process that opened the database. As in PostgreSQL, waiting for one has no time limit unless you set one (`setQueryTimeout`).
  A transaction that has already changed data keeps the only write slot while it waits, so take the advisory lock before the first change.
- **Roles and privileges** (0.13.0): an embedded connection starts as the administrator, and its privileges are checked after `SET ROLE`. Logging in as a role needs [server mode](getting-started.md#log-in-as-a-role); who can read the file is not limited by roles.
    - There are no predefined roles (`pg_read_all_data`...), no `ALTER ROLE ALL`, and MD5 password hashes are refused. Dropping or disabling a role does not close its open connections; a dropped role loses its privileges at once.
    - Row-level security: `COPY ... FROM` into a table whose policies limit you is an error (`0A000`), as in PostgreSQL; use `INSERT`. `SELECT ... FOR UPDATE` through a view checks the policies for reading only, not those for `UPDATE`.
    - A function used in an index must stay `IMMUTABLE`: `ALTER FUNCTION ... VOLATILE` is then an error (`42P17`), which PostgreSQL does not report.
    - Built-in types and functions always belong to everyone; their privileges cannot be changed. The `has_*_privilege` functions take names, not OIDs or column numbers, and do not work in `DEFAULT`, `CHECK` and indexes.
    - A function used in `CHECK`, an index or a generated column is checked when it is put there, not again for every row. A trigger function is checked by `CREATE TRIGGER`.
    - A query that is wrong in two ways may report the missing privilege where PostgreSQL reports the unknown column, and the owner of a view needs `SELECT` on the columns the view reads also for an `INSERT` through it.
    - JDBC `DatabaseMetaData` lists all objects, also those the role cannot use, as the PostgreSQL driver does.
- **Clauses and settings without effect** (0.11.0): `TABLESPACE`, `UNLOGGED`, `fillfactor` and other storage parameters, `CLUSTER ON`, `REPLICA IDENTITY`, `CREATE STATISTICS`, and settings such as `statement_timeout` are accepted with a warning
  and do nothing. Set a time limit with `setQueryTimeout` in JDBC. `SHOW` and `current_setting` return the value that really applies. An unknown setting without a dot in its name is `0A000` too.
- **`set_config`** (0.11.0): inside a function it changes only your own parameters (`app.user`); built-in ones (`search_path`, `TimeZone`) give `0A000` there. Your own parameters and `current_setting` need a session, like `currval`.
- **`ADD PRIMARY KEY USING INDEX`** (0.14.0): rows are stored in the order of the primary key, so the statement rewrites the table instead of reusing the index, and `INCLUDE` columns of the index are lost. An index of a partitioned table, or one attached to it, cannot become a constraint (`0A000`).
- **`ALTER SEQUENCE ... OWNED BY`** (0.11.0): a column can own one sequence, and a generated column none (`0A000`).
- **Function bodies without quotes** (0.11.0): `RETURN ...` and `BEGIN ATOMIC` are checked when the function is created, but stored as text, so names are looked up again at each call. PostgreSQL links them to the tables, so there dropping such a table is refused.
- **`USING hash`** (0.11.0) creates a B-tree index.
- **[`pg_catalog`](features.md#system-catalog)** (0.13.0) is read-only.
    - The number (`oid`) of a `NOT NULL` constraint changes when its column is renamed. All other objects keep their numbers.
    - `CHECK`, `DEFAULT`, indexes, generated columns, `WHEN` of triggers and defaults of function parameters cannot read the catalog (`0A000`). A view can, but it cannot contain a constant such as `'person'::regclass` for one of your own objects.
    - Expressions are shown as you wrote them, so `pg_get_viewdef` and `pg_get_constraintdef` differ from PostgreSQL in brackets, casts and line breaks.
    - `pg_amop` and `pg_amproc` are empty. The functions behind built-in operators (`int4eq`) are not in `pg_proc`. There are no statistics (`pg_stats`), and views about replication, locks and progress have no rows. `ctid`, `xmin` and other system columns except `tableoid` cannot be read.
    - Columns cannot have the type `regclass` or another `reg...` type (`0A000`); use `oid` or `text`. `name` is stored as `varchar(63)` and `"char"` as `varchar(1)`.
    - `information_schema.tables` and `columns` list the system tables too (0.14.0), as in PostgreSQL, but `information_schema.schemata` and `views` list only your own objects and `information_schema`.
    - There is no `server_version_num`, because Jadeite does not pretend to be a version of PostgreSQL.
- **[Extensions](features.md#extensions)** (0.15.0): only those written for Jadeite: `citext`, `fuzzystrmatch`, `hstore`, `ltree`, `pg_trgm`, `pgcrypto`, `tablefunc`, `unaccent` and `uuid-ossp`. Functions in C (`LANGUAGE C`) do not exist, so your own variant of `crosstab` for other column types has to be a function in SQL or a query with a column definition list. Others give `0A000`, because libraries of PostgreSQL cannot be loaded.
    - Vectors, `btree_gist`, `btree_gin` and `plpgsql` are always enabled: `CREATE EXTENSION vector` does nothing, and `DROP EXTENSION vector` gives `0A000`.
    - Every extension has one version. `ALTER EXTENSION ... ADD` and `DROP` give `0A000`, and so does `CREATE OR REPLACE FUNCTION` for a function of an extension.
    - `citext` has no functions behind its operators (`citext_eq`, `citext_cmp`...) and takes only byte collations such as `COLLATE "C"` (others give `0A000`): letters are compared by their lower-case form, in the order of their bytes. The type cannot be renamed (`0A000`). It ignores case in every session; PostgreSQL compares `citext` as ordinary text when the schema of the extension is not in the `search_path`. A foreign key from a `citext` column to a `text` column gives `0A000`. As in PostgreSQL, it cannot be used in `USING gist` or in a `VIRTUAL` column.
    - `pg_trgm`: an index with `gist_trgm_ops` is built as `gin_trgm_ops`, with a warning. It finds the same rows, but `ORDER BY name <-> 'text' LIMIT 10` reads the whole table. `show_trgm` shows the letters also outside ASCII, where PostgreSQL shows a hash such as `0x8c1a2b`. The operators cannot be used in the expression of an index, as in PostgreSQL, and in a `CHECK` or `DEFAULT` they are written with a schema: `OPERATOR(public.<->)`.
    - `hstore`: an index with `gist_hstore_ops` (or plain `USING gist (h)`) is built as `gin_hstore_ops`, with a warning (`EXCLUDE USING gist (h WITH =)` uses ordinary `gist`). In stored expressions (`CHECK`, `DEFAULT`, indexes), write extension operators with their schema, such as `OPERATOR(public.?)`. Subscripting an array element needs parentheses (`(hs[1])['x']`), and `=>` is not an operator (as in PostgreSQL 14+). In JDBC, values are sent and returned as `String` (no automatic `java.util.Map` binding).
    - `ltree`: indexes with `gist_ltree_ops` and `gist__ltree_ops` (or plain `USING gist`) are built as GIN, with a warning (`EXCLUDE USING gist (p WITH =)` uses ordinary `gist`). `USING gin (p)` has no default operator class (`42704`, as in PostgreSQL), while `USING gin (arr)` uses `array_ops`. In stored expressions (`CHECK`, `DEFAULT`, indexes), write extension operators with their schema, such as `OPERATOR(public.<@)`. In JDBC, values are sent and returned as `String` (and `createArrayOf("ltree", ...)`, `createArrayOf("lquery", ...)` work).
    - `pgcrypto` knows a fixed list of digests: `md5`, `sha1`, `sha224`, `sha256`, `sha384`, `sha512`, `sha512-224`, `sha512-256`, `sha3-224` to `sha3-512`, `ripemd160`, `blake2b512` and `blake2s256`. PostgreSQL takes them from its OpenSSL library, which can have more. The ciphers `bf`, `des` and `cast5` always work here, while a PostgreSQL with OpenSSL 3 usually rejects them.
    - Public keys of OpenPGP can have at most 16384 bits (`0A000`). As in PostgreSQL there are no signatures, no elliptic curve keys and no `bzip2`, so modern keys of GnuPG (Curve25519) do not work.
    - The option `debug=1` has no effect, and the setting `pgcrypto.builtin_crypto_enabled` cannot be turned off (`0A000`).
    - When your own function has the same name as one of the extension and is used in a view, constraint or index, `CREATE EXTENSION` and `ALTER EXTENSION ... SET SCHEMA` can give `0A000` instead of changing what the stored expression means.
- **Also not supported:**
    - In `WITH RECURSIVE`, a query that refers to one listed after it.
    - Row locks on a table whose `PRIMARY KEY` is `DEFERRABLE` (0.10.0): `SELECT ... FOR UPDATE` locks the whole database there. Rows of such a table are also not stored in key order, so prefer an ordinary key.
    - Forms of `ALTER INDEX` other than `RENAME TO` (and `SET (fillfactor = ...)`, which does nothing).
    - A `LATERAL` subquery referring to an outer query beyond the tables to its left (clear `0A000`).
- **Functions:** the regex operators `~`, `~*`, `!~`, `!~*`, the `regexp_*` functions, `substring(x FROM pattern)`,
  `substring(... FOR escape)` and `SIMILAR TO` work (0.5.0). A pattern with a back reference
  (`\1`) that needs too many attempts gives `54000`. The embedded options `(?b)` and `(?e)` and collating elements with names (`[[.zero.]]`) are not supported (`2201B`).
  Without a year in a `to_date`/`to_timestamp`
  pattern PostgreSQL yields a BC date; Jadeite has no BC years and gives `22008`. In SQL/JSON path, the `id` values from `.keyvalue()` number
  the objects from 0, while PostgreSQL derives them from its internal storage layout. Aggregate `ORDER BY` is not implemented for window functions (`0A000`).
- **User-defined functions** (0.9.0): `LANGUAGE sql` or `LANGUAGE plpgsql`. Parameters and single results of type `record` are not supported. All rows a function returns are collected in memory first.
  `RETURNS record` needs `OUT` parameters (no column definition list in the query), and a set-returning function of your own cannot be used in `INSERT ... VALUES`. Renaming or dropping a column of a table
  does not update the views that read it through a function returning rows of that table; recreate such views.
  Only an `IMMUTABLE` function can be used in `RETURNING`. Functions in `CHECK`, index expressions, `USING` and trigger `WHEN` may read tables but not change them (`0A000`). An index expression and a partition key accept only functions marked `IMMUTABLE` (`42P17`); PostgreSQL also accepts an unmarked `LANGUAGE sql` function whose body is a simple immutable expression.
  As in PostgreSQL, a `CHECK` is verified only when its row is written, not when another table it reads changes. Recursion depth scales with the remaining OS thread stack (raises `54001` before running out; in Java, increase `-Xss` if deeper recursion is needed; falls back to a fixed limit if the OS cannot be queried).
- **Triggers** (0.9.0): triggers can start other triggers at most 32 levels deep (`54001`). `ENABLE` / `DISABLE TRIGGER { name | ALL | USER }` is supported; `ENABLE REPLICA` / `ALWAYS TRIGGER` is not (`0A000`). Foreign-key cascades run before all `AFTER` triggers of the statement; PostgreSQL orders them together by name.
  The rows of transition tables and of deferred trigger calls are kept in memory.
- **PL/pgSQL** (0.9.0): a row kept in a field of a record variable can be read as a whole, but not field by field (`(r.f).x`).
  `EXECUTE` does not accept `SET` (including `SET CONSTRAINTS`), `SAVEPOINT`, `VACUUM` or `BACKUP`.
  `COMMIT` and `ROLLBACK` work only in a `DO` block or procedure started outside a transaction, and not inside a block with `EXCEPTION` (`2D000`).
  A built-in function cannot be overloaded or replaced. Recursion depth scales with the thread stack (in Java, `-Xss`) and raises `54001` before overflowing. As in PostgreSQL, dropping a table does not
  drop the functions that read it. A new variant that would change which function an existing view, default, constraint, index or trigger calls is rejected (`0A000`).
  `ALTER FUNCTION ... SET SCHEMA` or `RENAME TO` (0.12.0) is rejected (`0A000`) when it would change which variant an existing object calls (0.10.0).
- **Domains in index expressions** (0.10.0): `ALTER DOMAIN ... SET NOT NULL` or `ADD CHECK` (also `NOT VALID`) fails when an index casts to the domain and an existing row does not pass. PostgreSQL accepts it and keeps the old index entries.
- **`CREATE TABLE (LIKE ...)`** (0.11.0): `INCLUDING COMPRESSION`, `STATISTICS` and `STORAGE` are accepted and do nothing. As in PostgreSQL, a copied `nextval(...)` default uses the sequence of the source table, while an `IDENTITY` column gets its own.
- **`BETWEEN SYMMETRIC`** (0.11.0) does not use an index.
- **Generated columns** (0.10.0): replacing a function with `CREATE OR REPLACE FUNCTION` does not recompute stored values (as in PostgreSQL); use `ALTER COLUMN ... SET EXPRESSION` to recompute them. Changing the type of a generated column
  computes its values again from the expression, while PostgreSQL casts the stored ones.
- **Composite types** (0.12.0): `ALTER ATTRIBUTE ... TYPE` works only while no table column uses the type, as in PostgreSQL. `ADD` and `DROP ATTRIBUTE` are refused (`2BP01`) when a view or a stored expression would stop working, for example a `DEFAULT ROW(...)` with a fixed number of values. Types can be nested up to 24 levels, with up to 10,000 attributes in total.
- **Your own operators** (0.14.0, `CREATE OPERATOR`):
    - Where the syntax implies an operator (`IN`, `BETWEEN`, `CASE x WHEN`, `NULLIF`, `IS DISTINCT FROM`, `LIKE`, `USING`), only built-in operators work; if yours would be chosen there, you get `0A000`. Write the operator explicitly, for example `x = ANY (...)`.
    - A built-in operator that matches the types exactly always wins, even with `pg_catalog` at the end of `search_path`. Use `OPERATOR(schema.=)` to choose yours.
    - In a stored expression, an operator with the sign of a built-in one must be written with its schema: `CHECK (a OPERATOR(public.<) b)`. In a view, an operation such as `a * 2 + 1` with your own `*` needs parentheses.
    - `HASHES`, `MERGES`, `RESTRICT` and `JOIN` are stored but have no effect. Your operators cannot be used in `EXCLUDE` or in `VIRTUAL` columns, and the types `regoper` and `regoperator` do not exist.
- **Your own range types** (0.14.0, `CREATE TYPE ... AS RANGE`): `CANONICAL` returns `42P17` (it needs a function in C, as in PostgreSQL), and `SUBTYPE_DIFF` is checked but has no effect. A range type and a function cannot have the same name in one schema (`42723`); PostgreSQL only refuses the same argument types. The constructor function always has the
  name of the type, also after `ALTER TYPE ... RENAME TO`, and is not listed in `pg_proc`. `ADD`, `DROP` and `ALTER ATTRIBUTE` return `0A000` for a composite type that is the subtype of a range type. Functions with `anyrange` arguments are not supported.
- **`inet` and `cidr`** (0.12.0): `=`, `<`, `>` and `ORDER BY` use an index, but `<<`, `<<=`, `>>`, `>>=` and `&&` do not (there is no GiST operator class for addresses). `inet_client_addr()` and similar functions do not exist.
- **Cursors** (0.14.0): a cursor reads its whole result when it is opened and spills to temporary files once it exceeds `work_mem` (0.16.0); for very large forward-only reads, `setFetchSize` is still faster because it reads rows in batches without staging them. A `BINARY` cursor returns the same rows as a normal one. `refcursor` cannot be the type of a column in a table. `WHERE CURRENT OF` needs a table with a primary key, not a view, and does not work for a cursor opened with `OPEN ... FOR EXECUTE`. A table can be dropped or altered while a cursor reads it, and the cursor keeps its rows; PostgreSQL refuses this (`55006`). In Rust, SQL cursors need a session (`Db::session()`).
- **Geometric types** (0.15.0): GiST indexes exist for `point`, `box`, `polygon` and `circle`, as in PostgreSQL, but not for `lseg`, `line` and `path`. The nearest rows come from the index only with `LIMIT` and a constant point (or one from an outer table). As in PostgreSQL these types have no ordering, so they cannot be a primary key and do not work on their own in `ORDER BY`, `GROUP BY` and `DISTINCT`, and `=` allows a small tolerance (for `box`, `path` and `circle` it compares only the size). Rows that contain them cannot be compared (`(c, 1) = (c, 1)` gives `0A000`). New user-defined types cannot have the names of these types.
- **`xml`** (0.13.0): `cursor_to_xml`, `cursor_to_xmlschema`, `xmlvalidate` and a `DEFAULT` namespace in `XMLNAMESPACES` return `0A000`. Entities defined in a DTD are not supported. A query given to `query_to_xml` can only read: a function in it that writes, or `nextval`, returns `0A000` (PostgreSQL allows these). `table_to_xml` and similar functions cannot be used in a stored expression such as `DEFAULT` or `CHECK`. Documents can be nested up to 256 levels. As in PostgreSQL, `xml` has no `=` or ordering, so it cannot be indexed, grouped or sorted; index `(xpath(...))[1]::text` instead.
- **`money`** (0.13.0): dollars by default; `SET lc_monetary = 'pl_PL'` (or `ALTER ROLE ... SET`) changes the text of amounts to another currency, without converting them. Only currencies with two decimal places are available, the minus always comes first, and all sessions share the same stored number, so keep one currency per column. `SHOW lc_monetary` gives the short name (`pl_PL`). For new tables `numeric(12,2)` is usually the better choice.
- **`time with time zone`** (0.12.0): a value without an offset takes today's offset of the session time zone, as in PostgreSQL. Hibernate stores `OffsetTime` in a plain `time` column (also on PostgreSQL); add `@JdbcTypeCode(SqlTypes.TIME_WITH_TIMEZONE)` for `timetz`.
- **`ANY` / `ALL`**: `= ANY (...)` can use an index; `LIKE ANY`, `~ ANY` and other operators check every row, as in PostgreSQL. Renaming a function that a view uses in `ROWS FROM (...)` is refused (`0A000`).
- **Keys with a period** (`WITHOUT OVERLAPS`, `PERIOD`, 0.14.0): foreign keys with `PERIOD` have only `NO ACTION`, as in PostgreSQL. `INCLUDE` and `NULLS NOT DISTINCT` are not accepted together with `WITHOUT OVERLAPS`. Without an index on the referencing columns every change of a referenced row reads the whole referencing table.
- **GiST indexes and `EXCLUDE`** (0.12.0): for ranges, multiranges, ordinary scalar types and, since 0.15.0, [geometric types](features.md#geometric-types) (no `tsquery`), without `INCLUDE`. Since 0.14.0, `USING gist` is also accepted for `tsvector`, but the index is built as GIN (with a warning), so it cannot be combined with a range column. A query uses such an index when every ordinary column in it is compared with a constant by `=`; an index on `(room, during)` does not help a condition on `during` alone. Joins do not use it. `EXCLUDE ... (a WITH <>)` without any `=` or range part compares each new row with all others.
- **`VIRTUAL` generated columns** (0.12.0) have PostgreSQL's restrictions: no user-defined types or functions, and no index, primary key, `UNIQUE` or foreign key on the column (`0A000`). Create an index on the expression instead: a condition on the column uses it.
  `SELECT b ... GROUP BY a`, where `b` is computed from `a`, is accepted, while PostgreSQL wants `b` in `GROUP BY`.
- **Comments** (0.10.0): JDBC `DatabaseMetaData` (`REMARKS`) covers tables, views, columns, functions, procedures and types; read the others with `obj_description` or from `pg_description` (0.13.0).
  `COMMENT ON` for a `NOT NULL` constraint gives `42704`, because these constraints have no names here.
- **Temporary tables** (0.10.0): their rows are stored in the database file and its log until the session ends, so they are not faster than permanent tables. Creating or dropping one makes all sessions plan their
  cached queries again, so prefer `ON COMMIT DELETE ROWS` over creating a table for every request. With a connection pool, a temporary table lives as long as the physical connection, not until `close()`.
  They need a session: in Rust use `Db::session()`, because `Db::execute` gives `0A000`. A read-only transaction cannot write to them. Functions, types and collations cannot be temporary.
- **Views:** the only `WITH (...)` options with an effect are `check_option` and `security_invoker` (0.13.0); `security_barrier` is accepted with a warning. `ALTER VIEW` supports
  only `RENAME`, `SET SCHEMA` (0.10.0), `OWNER TO`, `SET` / `RESET` of these options (0.13.0) and `ALTER COLUMN ... SET` / `DROP DEFAULT` (0.14.0). Writing works through simple views or `INSTEAD OF` triggers (0.9.0); there are no rules.
  A view cannot use `nextval`, parameters or `FOR UPDATE`. `information_schema.views.view_definition` is the
  stored query text (with `*` expanded and columns qualified), not PostgreSQL's reformatted text. Views can be
  nested up to 32 levels.
- **Materialized views:** `ALTER MATERIALIZED VIEW`
  supports only `RENAME`, `SET SCHEMA` (0.10.0) and `OWNER TO` (0.13.0). `REFRESH ... CONCURRENTLY` replaces all rows like a normal `REFRESH` (with one writer at a
  time, it would not let other writers in anyway). `REFRESH` holds the new rows in memory before writing them. Liquibase `dropAll` does not drop
  materialized views (it does not with PostgreSQL either), unless they read a table that it drops.
- **Rows as values** (0.11.0): a row (`ROW(1, 'a')`, `SELECT t FROM t`) cannot be stored in a column, or passed as a parameter. Its type is always `record`, so `pg_typeof(t)` does not show the table name. A cast to a table's type (`ROW(...)::my_table`) works in queries,
  but not in `CHECK`, `DEFAULT`, indexes and generated columns, and a view can only use it on `NULL` and text (`0A000`).
  Rows can be nested up to 24 levels. `CHECK` constraints and indexes cannot use the whole row of their table. When a view reads a column through a row value (`(q.r).name`), that column cannot be renamed (`0A000`).
- **Time:** years from 1 to 294246 (no years BC), and zone offsets are limited to 18 hours. Dates are always printed in ISO format; there is no other `DateStyle` or `IntervalStyle`, so `1/8/1999` is always January 8. A `DEFAULT`, `CHECK`, view or index cannot contain `'today'`, `'now'`, `'tomorrow'` or `'yesterday'` as a date (`0A000`): PostgreSQL silently stores the day on which the object was created. Use `current_date` or `now()`. Outside UTC, a view, `CHECK`, `DEFAULT` or index expression
  cannot contain a `timestamptz` literal without an offset (`0A000`). In Rust, a `Value` printed outside a query is always in UTC. Time zone rules are part of the library: if a new
  version changes the rules of a zone, recreate indexes on `AT TIME ZONE` expressions that use it.
- **Full-text search:** no `CREATE TEXT SEARCH PARSER` or `TEMPLATE`. An `ispell` dictionary whose word list has malformed flags is rejected when it is created, while PostgreSQL may report them only when such a word is looked up; the files must be in UTF-8. The built-in configurations and dictionaries cannot be changed; copy one with `CREATE TEXT SEARCH CONFIGURATION mine (COPY = english)`. A configuration cannot be dropped while an index uses it for rows that name it in a `regconfig` column (`2BP01`). An own object with the name of a built-in one must be written with its schema. `ts_rewrite` keeps the order of words in the query, while PostgreSQL may sort them; the meaning is the same.
  The default configuration is always `english`.
- **Bit strings:** no `substring`, `overlay` or `position`.
- **Collations** (0.8.0): no `libc` provider, no custom ICU `rules` and `ALTER COLLATION` supports only `SET SCHEMA` (0.10.0). `LIKE`, `position` and `replace` with a
  nondeterministic (case-insensitive) collation compare piece by piece, so they are slow on long text and do not use an index. Regular
  expressions and `ILIKE` reject such collations, as in PostgreSQL.
- **SQL/JSON** (0.11.0): `RETURNING` and the columns of `JSON_TABLE` do not accept the row type of a table. A column of a table whose row type a view uses (`jsonb_populate_record(NULL::my_table, ...)`) cannot be renamed while the view exists (`0A000`).
- **`SET`** supports `search_path` (0.10.0), `TIME ZONE` (0.6.0), `synchronous_commit` (0.7.0), `lc_monetary` (0.13.0), `default_text_search_config` (0.14.0), `check_function_bodies`, `row_security`, `pg_trgm.*`, `work_mem` and `maintenance_work_mem` (0.16.0), and the `hnsw.*` parameters.
- **Size limits:** a primary key or index key is at most 512 bytes; a value is at most 1 GiB. `BYTEA`/`Blob` values stream in chunks over FFI and TCP (`InputStream`/`OutputStream`, `Blob.getBinaryStream`, `setBinaryStream`, since 0.16.0); staged buffers above 2 MiB spill to temporary files (encrypted when the database is encrypted).

## Indexes

- **`CREATE INDEX CONCURRENTLY` and `DROP INDEX CONCURRENTLY`** are supported since 0.16.0 (not supported inside transaction blocks or on partitioned tables; `DROP INDEX CONCURRENTLY` accepts one index at a time and does not support `CASCADE`). `ASC`/`DESC`, `NULLS FIRST/LAST` and `INCLUDE` work per key column
  (0.5.0); GIN and HNSW do not take these options.
- **Partial indexes** are used when the query's `WHERE` contains the index condition or, since 0.10.0, a stronger comparison
  of the same expression with a constant (`x > 10`, `x = 7` or `x IN (6, 7)` for an index `WHERE x > 5`). Implications that need several columns are not proven.
- **Foreign keys** can refer only to a unique index on plain columns without `WHERE`.
- **GIN:**
    - Up to 32 columns or expressions (0.12.0; one before). `IS NULL` does not use the index, and enums in it support only `=` and `IN`.
    - Posting lists are compressed since 0.16.0 (format 32); indexes created in earlier versions keep working and switch to compressed posting lists on `REINDEX`.
    - No `fastupdate` and no operator class parameters.
- **Vectors:** no IVFFlat indexes.
- **HNSW:**
    - Results are approximate, as in pgvector.
    - The build runs in parallel in memory while it fits in `maintenance_work_mem` (0.16.0); beyond that limit, remaining rows are inserted directly into the on-disk graph.
    - The memory limit of `hnsw.iterative_scan` is approximate.
    - Pages of deleted nodes are reused, and return to the file on `VACUUM`, `DROP INDEX`, or `DELETE` without `WHERE`.
    - With a very small `m` (2 to 4), a few rows can become unreachable after many deletes; `REINDEX` restores them.
    - An index built before 0.8.0 can miss a small group of nearly identical vectors far from all others, until you run `REINDEX`.

## Concurrency

- **One writing transaction at a time** by default, with any number of readers. Readers never wait.
- **`concurrentWrites=true`** (0.13.0) lets several READ COMMITTED transactions write at once. It stays **off by default** (confirmed for 1.0) and is recommended only as opt-in for transactions that write, wait for something, and write again:
    - Statements still take turns; only the time between them is shared. Typical read-then-write workloads (such as Hibernate flushing at commit) see no gain, bulk updates are 29–37% slower, single-threaded updates on compressed GIN indexes are ~20% slower, and many threads updating the same hot row with `sync=full` are 3.4–8.2× slower (row locks must stay held until `fsync`).
    - As in PostgreSQL, two transactions that change the same rows in a different order can get `40P01`, and a transaction sees what others committed after its own first change.
    - Schema changes, `TRUNCATE`, `VACUUM`, vector indexes, SERIALIZABLE transactions, `importDump` and very large transactions (more than 10,000 locked rows and values, or more changed pages than the cache holds, `cachePages`) wait until other transactions with changes finish, and then have the database to themselves.
    - The first connection decides for the whole database.
- **`SELECT ... FOR UPDATE` locks single rows** in JDBC transactions at the default READ COMMITTED level (0.7.0), but only one
  transaction writes at a time. A transaction that starts writing next to row locks younger than one second waits up to that second.
  Rows of a table without a primary key, of a view or of a subquery, more than 10,000 rows in one transaction, and `FOR UPDATE` in a
  SERIALIZABLE transaction or in a Rust `db.begin()` transaction lock the whole database until commit.
- **A long-running reader** keeps the WAL file growing until it finishes.
- **`ORDER BY ... LIMIT` over a join** stops early only when all `ORDER BY` columns come from one table, an index gives their order, and the
  table is joined with `INNER` or `LEFT JOIN`. Otherwise all matching rows are joined and sorted first.

## JDBC

- **Not yet supported:** updatable result sets, `TYPE_SCROLL_SENSITIVE`, and `{fn ...}` escapes.
- **jOOQ code generator:** `io.github.ashkanpotasu.jadeite.jooq.JadeiteDatabase` is the recommended class (see [Getting started](getting-started.md#other-java-frameworks)); jOOQ's own `org.jooq.meta.postgres.PostgresDatabase`
  works since 0.14.0. `DSLContext.meta()` works since 0.13.0. With Jadeite's class, indexes on expressions are left out, and a function that returns `SETOF` a single value (`SETOF bigint`) becomes an ordinary function, not a table. Since 0.15.0, `JadeiteDatabase` automatically maps `bit`/`varbit`, `vector`/`halfvec`/`sparsevec`, `tsvector`/`tsquery`, geometric, network/MAC, `money`, `jsonpath`, range/multirange, and extension types to `String` with `CastBinding` SQL casts, so no manual cast is needed when writing them (with `org.jooq.meta.postgres.PostgresDatabase`, add a cast or configure a `<forcedType>`).
- **Several statements in one call** (0.10.0) work with `execute`, `executeUpdate`, `executeQuery` and `PreparedStatement` batches, but not in a `CallableStatement`. Their rows are kept in memory.
- **Scrollable result sets** (0.10.0) keep all their rows in memory; use the default forward-only type for large results.
- **Named parameters in `CallableStatement`** (0.10.0) work for `?` placeholders in procedure and function calls. If overloaded routines put the name in different places, you get `42725`; use the index or `name => ?`.
- **Liquibase:** `createProcedure` works; `createTrigger` and `createFunction` exist only in the paid Liquibase, so create triggers in `<sql splitStatements="false">`. `diff` is not tested,
  and `generateChangelog` only in basic use.
- **`Blob` and `Clob`** (0.6.0): since 0.16.0, `Blob` values ≥ 256 KiB stream in chunks over FFI and TCP (`getBinaryStream`, `setBinaryStream`, `PreparedStatement.setBlob`, `ResultSet.getBlob`/`getObject(i, InputStream.class)`) and spill to temporary files above 2 MiB; `Clob` is still an in-memory copy of the whole value. Changes reach the database only through `setBlob` / `setClob`. A large `Blob` (≥ 256 KiB) belongs to its connection: read it before the connection is closed (or returned to a pool that closes it); afterwards it fails with `55000`. One connection can have at most 4096 large values open at a time (`53200`), including all rows of a scrollable result; read large values with an ordinary forward-only result, and call `Blob.free()` when you keep many `Blob` objects.
- **`COPY`** (0.11.0): no `FORMAT binary`, no `PROGRAM`, and only UTF-8 files. `COPY ... FROM STDIN` needs `JadeiteConnection.copyIn` (a plain `Statement` has no way to send the data), and its input is held in memory, up to 2 GiB.
  It cannot be used inside functions.
- **`importDump` and `RUNSCRIPT`** (0.11.0): only plain SQL in UTF-8, for one database. psql commands other than `\restrict` and `\unrestrict` (`\connect`, `\i`, variables), `ROLLBACK` and savepoints inside the script are errors, and `BEGIN` and `COMMIT` do nothing.
  Data of a table with triggers or with a foreign key to itself is held in memory while it loads, as is data in CSV format; other tables are read in pieces.
- **`Statement.cancel` and `setQueryTimeout`** (0.6.0) check cancellation during external disk sorts (0.16.0), though small in-memory sorts stop right after finishing; they do not interrupt a checkpoint or a backup made with `backupTo` (they do stop `BACKUP TO`, 0.9.0).
- **Settings are per database:** `busyTimeout` and the other settings are taken from the first connection to a
  database.
- **In-memory databases** cannot be shut down while connections are open: `stopKeepAlive()` (0.6.0) lets the database go with its last
  connection. There is no `SHUTDOWN` statement.

## Server mode

- **The protocol is Jadeite's own**, not PostgreSQL's: psql and pgAdmin do not connect. JDBC tools (DBeaver,
  DataGrip) work with the driver JAR added manually.
- **`restore`, `pruneArchive` and `recover` are local static file operations** — run them on the server host; they do not run over a server connection.
- **One writer per database** unless `concurrentWrites=true`, as embedded; `busyTimeout` applies on the server.
- Backup targets and the WAL archive directory are confined to the server directory.

## Encryption, backup and recovery

- **Encryption is chosen when a database is created.** To encrypt or decrypt an existing database, make a backup
  with the new setting and replace the file.
- **Page signatures** of an encrypted database detect modified and swapped pages, but not a page replaced with its own older version.
- **Compression** applies to each large value (over about 1 KB) separately. Tree pages are not compressed.
- **Compression and encryption together** reveal how well data compresses. If you store secrets in the same value
  as data supplied by an attacker, you can turn compression off.
- **Backups** are page-for-page copies, the same size as the database.
- **Offline recovery (`recover`, 0.17.0):**
    - Writes to a brand-new target file (never modifies the damaged source or overwrites an existing target).
    - Rows stored on a damaged page are lost. Intact pages below a damaged tree node are found by scanning the file (0.17.1), but a page that fits
      more than one damaged table is left out and reported in the warnings, not guessed at.
    - Encrypted files require their password; if both file key blocks and the WAL lack a valid committed key block, recovery fails.
    - All secondary indexes (B-tree, `UNIQUE`, GIN, GiST, HNSW) are rebuilt from scratch; foreign keys whose referenced parent rows were lost are marked `NOT VALID`; materialized views whose query entry was lost are converted to regular tables to preserve surviving rows; broken views, triggers, policies, or extensions referencing missing dependencies are dropped with warnings.
    - Owners and privileges are kept (0.17.0 and 0.17.1 lost them). When a role is lost, its objects go to the administrator. Privileges stored on the damaged page itself are gone, so review them after recovering a database with roles.
- **Point-in-time recovery:**
    - It needs a backup made with the same encryption. A decrypted or re-keyed backup starts a new history that the old archive does not fit.
    - The archive receives transactions at checkpoints, so the newest ones are only in the database's own WAL until
      the next checkpoint. `checkpoint()` archives them at once. A long-running reader can delay this.
    - The archive directory must exist when the database is opened. If a later write to the archive fails, commits still succeed and the WAL grows until a later write works. An explicit `checkpoint()` reports the error.
    - A restore point stays even if its transaction is rolled back, as in PostgreSQL. `pg_create_restore_point` works only in the select list
      of a plain `SELECT`.
