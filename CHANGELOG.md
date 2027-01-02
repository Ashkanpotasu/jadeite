# Changelog

All notable changes to Jadeite are listed here, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/) (before 1.0, a minor version may change public APIs).

Maven coordinates: `io.github.ashkanpotasu:jadeite`. The Rust crate is `jadeite`.

## [0.17.3] – 2027-01-02

**Upgrading from 0.17.2:** replace the JAR; the file format (32), the internal protocol (29) and the public API are unchanged. Recommended for everyone: it fixes cases
where a statement gave a wrong result. If you have an **index on an expression** or a stored generated column with a regular expression function (`regexp_replace`, `substring(x FROM ...)`...) and a pattern
that mixes greedy and lazy quantifiers (`.*?` next to `.*`) or repeats a group in parentheses, run `REINDEX TABLE` after upgrading, and update the rows of such a generated column: the function may now return a different value.

### Added

- `regexp_replace` with a start position and the number of the match to replace (`regexp_replace(text, pattern, replacement, start, n, flags)`), and `regexp_substr` with the number of a group as the sixth argument.

### Changed

- **Regular expressions no longer become slow or fail with "too complex".** The matching engine is new: patterns such as `(a+)+b` take time proportional to the text instead of growing exponentially.
  Common searches with `~` are about two to three times faster; `regexp_match` with several groups is up to twice slower. Only patterns with back references (`\1`) can still be rejected as too complex (`54000`).

- **Reading many rows is faster.** Reading a whole table through JDBC is about 7% faster than in 0.17.2 and as fast as in 0.14.0. Filtering a table in the engine is about 15% faster,
  `UNION` 6% and `GROUP BY` 5%.

### Fixed

The first group was found by running the regression tests of PostgreSQL against Jadeite.

- **A `CHECK` of a domain could be skipped.** An explicit cast to a domain in an assignment (`INSERT INTO t VALUES (x::positive)`) to a column of the base type did not check the domain, and neither did
  `jsonb_populate_record` and `jsonb_populate_recordset` with a domain over a composite type.
- **`WITH` inside a correlated subquery could read the wrong row** or fail, when the query in `WITH` used a column of the outer query and was itself read from a deeper subquery.
- **Regular expressions chose a different match than PostgreSQL** when a pattern mixed greedy and lazy quantifiers, or repeated a group: `substring('XY1234Z', 'Y*?([0-9]{1,3})')` is `1`, not `123`. Also fixed: what a repeated group returns, parentheses in lookahead and
  lookbehind (they do not capture), octal and hexadecimal escapes, `\B`, `[[:<:]]` and `[[:>:]]`, and errors for invalid patterns that were accepted.
- `regexp_split_to_array` and `regexp_split_to_table` with a pattern that can match nothing returned extra or missing parts.
- `WITH RECURSIVE` with `FOR UPDATE` in the recursive part never ended; it is now an error (`0A000`), as in PostgreSQL.
- PL/pgSQL: `INSERT`, `UPDATE` and `DELETE ... RETURNING ... INTO` with more than one row silently took the first one. It is now an error (`P0003`), as in PostgreSQL.
- Full text search: a query with a weight (`'cat:A'`) did not match a `tsvector` without positions (after `strip`).
- JDBC: fractions of a microsecond in `LocalDateTime`, `Timestamp`, `LocalTime`, `OffsetDateTime`, `Instant` and `Duration` parameters are rounded, as in the PostgreSQL driver. They were cut off.
- Smaller differences: `covar_*`, `corr` and `regr_*` with infinite values, `log(b, x)` with an infinite number or base 1, `decode` of wrongly padded `base64url` and `base32hex`, `array_sample` with a wrong size, `array_agg` of empty arrays, and `#-` on an empty `jsonb` array or object.
- **`ALTER TABLE ... ADD COLUMN` on a partitioned table could fail with "database corruption"** (0.14.0 to 0.17.2). It happened when a view or a row security policy read the
  partitioned table together with one of its own partitions. Nothing was damaged: the statement was rolled back, but the column could not be added.
- **Empty temporary files are cleaned up.** On Linux and macOS, killing the process at the exact moment it created a temporary file could leave an empty `jadeite-*.tmp` file
  in the temporary directory. The first process that later needs a temporary file removes the empty ones older than an hour. They never contained data.

## [0.17.2] – 2026-12-31

**Upgrading from 0.17.1:** replace the JAR; the file format (32), the internal protocol (29) and the public API are unchanged. Recommended for everyone who recovers damaged
databases with roles, and for faster reads through JDBC.

### Changed

- **`SELECT DISTINCT`** is about 7% faster when the result fits into `work_mem`.

### Fixed

- **`recover` lost object owners and privileges** (0.17.0 and 0.17.1). Tables, views, functions and other objects of a recovered database belonged to
  the administrator and had default privileges, and the report did not say so. A `SECURITY DEFINER` function of an ordinary role then ran with the
  administrator's rights and could be called by everyone. Owners and `GRANT`s are now kept. If the owner itself is lost, the object goes to the
  administrator and nobody gains rights to it; the report has a warning. Databases without roles are not affected. If you recovered a database with
  roles using 0.17.0 or 0.17.1, recover it again from the damaged file or restore its owners and `GRANT`s by hand.
- **Reading results through JDBC was slower since 0.16.0.** Reading a whole table took about 13% longer than in 0.15.0 and short queries 4 to 5% longer,
  because every value was checked for being a large BLOB. Short queries are as fast as in 0.15.0 again, and a full read is within about 2% of it.

## [0.17.1] – 2026-12-30

**Upgrading from 0.16.0 or 0.17.0:** recommended for everyone, because of the wrong `ORDER BY` results described below. Replace the JAR; the file format (32), the internal protocol (29) and the public API are unchanged.

### Changed

- **Offline recovery finds rows below a damaged tree node.** A single damaged page near the root of a table used to cost every row below it,
  up to the whole table. `recover` now scans the file for intact pages that no longer have a path leading to them and returns their rows to the
  right table, so one damaged page costs only what was stored on it. When page 0 is damaged, key-value entries are found the same way. A page that
  could belong to more than one table is never guessed at; the report says how many such pages were left out.
- **Temporary files** (`work_mem`, index builds, large BLOBs) no longer stay on disk when the process is killed.

### Fixed

- **`ORDER BY` with a join could return rows in the wrong order, and with `LIMIT` the wrong rows** (0.16.0 and 0.17.0). It happened when the right side
  of an `INNER` or `LEFT JOIN` had no usable index and was larger than `work_mem` (4 MB by default), and the sort order came from the primary key or an
  index of the first table. On 0.16.0 and 0.17.0, `SET work_mem = '1GB'` avoids it.

## [0.17.0] – 2026-12-30

**Upgrading from 0.16.0:** open the database with 0.17.0; no conversion is needed (file format remains 32, bidirectionally compatible with 0.16.0). Internal FFI/TCP protocol version is bumped to 29 for offline recovery. Review the pre-1.0 Rust and Java API stabilization notes below if you construct options structs directly or use the removed 6-argument `JadeiteServer` constructor.

### Added

- **Offline recovery of damaged databases (29d, protocol 29)**:
  - **Rust API**: added `jadeite::recover(source, target, options)`, `RecoverOptions` (`password`, `encryption`, defaulting to `Encryption::Same`), and `Recovered` (`tables`, `rows`, `rows_skipped`, `kv_entries`, `kv_skipped`, `damaged_pages`, `warnings`). Opens the damaged source file and its WAL read-only, never modifies the source, verifies CRC32C checksums on every read page, performs two-stage catalog salvage (tolerant B+-tree walk plus fallback full-file scan of intact non-freelist catalog leaves when page 0 or the catalog root is damaged), replays any intact committed WAL prefix, salvages surviving key-value entries and SQL rows (skipping damaged cells and broken overflow chains), rebuilds all secondary indexes (`B-tree`, `UNIQUE`, compressed `GIN`, `GiST`, `HNSW`) from scratch, marks broken foreign keys `NOT VALID` while preserving child rows, verifies the new file with `check_integrity()`, and writes it atomically (refusing existing targets with `AlreadyExists`).
  - **Java API & CLI**: added `JadeiteDriver.recover(Path, Path)` / `recover(Path, Path, String)`, `RecoverResult`, and the `JadeiteRecover` command-line tool (`--help`, `--password`, `JADEITE_PASSWORD`; exit codes `0` clean, `1` error, `2` bad arguments, `3` recovered with data loss or warnings). Internal FFI/TCP protocol version bumped from `28` to `29` (new `jd_recover` / opcode `27`). File format stays `32`.

### Changed

- **Rust public API stabilization (29a, pre-1.0)**:
  - Marked `Options`, `BackupOptions`, `RestoreOptions`, `ImportOptions`, `Imported`, `Skipped`, `StatementInfo`, `IndexInfo`, `IndexMethod`, `IndexPart`, `ColumnInfo`, `TreeStats`, `Restored`, `Notice`, `Error`, `SyncMode`, `Encryption`, `Until`, `RangeKind`, `RegKind`, and `BaseKind` as `#[non_exhaustive]` and added fluent builder methods (`new()` and setters) on `Options`, `BackupOptions`, and `RestoreOptions`.
  - Moved internal FFI-only re-exports into `#[doc(hidden)] pub mod __ffi`, moved leaked codec/helper methods to `pub(crate)`, removed three dead `#[doc(hidden)]` helpers, hid `StatementInfo` routing fields behind `#[doc(hidden)]` accessors, and renamed colliding `#[doc(hidden)]` `ReadTransaction::describe`/`Transaction::describe` to `describe_for_ffi`.
  - Promoted `Interrupt`, `Notice`, `collect_notices`, and `Db::is_encrypted` to the documented public API; re-exported `BaseKind`, `EnumLabel`, `Hstore`, `Ltree`, `Lquery`, and `Ltxtquery` at the crate root; added `EnumLabel::label()`.
  - Changed `prune_archive` to take `Option<Password>` instead of `Option<&Password>`.
  - Added ergonomic traits and helpers: `Debug` on `Db`, `Session`, `ReadTransaction`, `Transaction`, `Rows`, `Iter`, and FFI handles; `Display` + `std::error::Error` + `Eq` on `SqlError` (wired into `Error::source()`); `FromStr` on `Xml`, `BitString`, `Money`, `Vector`, `HalfVec`, and `SparseVec`; `Default` on `Until` and `Money`; `PartialEq` (bit-exact) on `Point`/`Rect`/`Line`/`Circle` and `Display` on `Rect`/`Line`/`Circle`; `Hash` across key value/metadata types (manual `Hash` + `Eq` on `Reg`); `From<f32>`/`From<Record>`/`From<Reg>` and `pub fn data_type()` on `Value`; `#[must_use]` on `Transaction`, `Db::{read, session, iter, range, prefix}`, `Session::read`, and `ImportOptions::continue_on_error`; `Session::indexes()`, `Row::{len, is_empty}`, `Array::len`, `TimeTz::new`, and `Password::new`; expanded compile-time `Send`/`Sync` assertions.
  - Translated all public rustdoc to English (with zero warnings under `RUSTDOCFLAGS="-D warnings"`).
- **Documentation and 1.x stability guarantees (29e)**:
  - Added `## Compatibility and stability` to `site/docs/comparison.md` (covering 1.x backward compatibility for `.jdt` files from format `3` onward, Rust/Java SemVer guarantees, and explicit exclusions such as `jadeite-ffi`, internal protocol `29`, `#[doc(hidden)] pub mod __ffi`, package-private Java classes, error message prose, and `EXPLAIN` text).
  - Updated `README.md` and `site/docs/{index,getting-started,rust,features,limitations}.md` for `JadeiteDataSource`, `JadeiteServer.builder`, `importDump(InputStream)`, `JadeiteDriver.recover` / `JadeiteRecover`, Rust fluent builders, `Db::is_encrypted()`, `Interrupt`, `collect_notices`, and offline recovery limits.
- **Java public API stabilization (29a, pre-1.0)**:
  - Added `JadeiteDataSource` (`javax.sql.DataSource`) exposing all 15 `JadeiteDriver` URL/TCP properties, `JadeiteServer.builder(port, dir)` (replacing the 6-argument constructor), `JadeiteServer.{maxConnections(), isRunning()}`, `--help` in `JadeiteServer.main`, and the 1-argument `JadeiteConnection.importDump(InputStream)` overload.
  - Added `package-info.java` to all 7 public Java packages, translated all public Javadoc to English, fixed broken `{@link}` tags and stale comments, made `liquibase.JadeiteDatabase.PRODUCT_NAME` package-private, marked the 9 leaf Liquibase SPI classes `final`, and included `src/main/hibernate5` and `src/main/java22` sources in the release `sources.jar`.

### Fixed

- **Offline recovery hardening (29e)**:
  - Added read-only WAL `KEY_PAGE` pre-scan (`wal::scan_key_block`) so encrypted databases whose password changed without a checkpoint can still be unlocked even if both main-file key blocks are damaged; returns `Error::NotEncrypted` when a password is supplied for an unencrypted database and `Error::Corruption` when a WAL indicates an encrypted page size without a valid key block.
  - Replaced the fixed `<target>-partial` temp path with a unique non-aliasing temporary path (`<target>-recover-<pid>-<seq>.tmp`) so recovering `foo.jdt-partial` into `foo.jdt` never deletes the source; added a `16 MiB` batch byte budget and a raw-key pre-filter (`btree::leaf_keys_match`) in Stage 2 fallback scanning.
  - Hardened SQL catalog recovery (`sql/recover.rs`): structural Stage 2 table check for ENUM/custom-collation tables (`catalog::{HAS_DEFAULT, HAS_SEQUENCE, HAS_COLLATION}`), pre-scanning `NEXT_OID`/`NEXT_ID` before schema creation, validating functions before operators, per-range multirange checks and orphan cleanup, extension/index-opclass checks, inheritance sanitization, domain cycle/expression checks, per-entry view/policy/privilege/trigger validation (degrading query-less materialized views to regular tables to keep rows), read-only `run::Cx` for partitioned tables with SQL-function keys, per-index rebuild transactions with parent-index link pruning, and reloading tables/`join_family` before FK validation (treating `parent_exists` errors as `NOT VALID`).
  - Zeroized password `char[]` buffers in `finally` in `JadeiteRecover` and `JadeiteImport` and normalized empty `--password` handling.
- **Java API bugs (29a)**: `JadeiteImport.run` now rejects unknown `--flag` arguments with exit code `2` instead of creating a database named after the flag and handles `jdbc:jadeite:` case-insensitively; `RestoreTarget.toString()` no longer overflows `long` for far dates and `RestoreTarget` now implements `equals`/`hashCode`; `JadeiteConnection.copyOut` validates `out != null` before running SQL; `JadeiteServer` marks `serverSocket` `volatile`, validates port `0..65535`, and rejects empty passwords on non-loopback `bind`; `Engine.readNotifications` returns an unmodifiable list; `ImportResult.Skipped.isError()` is null-safe on `sqlState`; all 6 JDBC `Wrapper` implementations handle `null` without `NullPointerException`; `flyway.JadeiteDatabaseType.handlesJDBCUrl` is null-safe and case-insensitive.

## [0.16.0] – 2026-12-29

**Upgrading from 0.15.0:** open the database with 0.16.0; no conversion is needed. Creating new GIN indexes or running `REINDEX` / `VACUUM` upgrades the file to format 32, which 0.15.0 cannot open, so make a backup first. Older GIN indexes (format ≤ 31) keep working without conversion until `REINDEX` upgrades them to compressed posting lists. Protocol version is bumped to 28 for streaming BLOBs.

### Added

- **Disk spilling (`work_mem`, `maintenance_work_mem`)**: large `ORDER BY`, `GROUP BY` (including `ROLLUP`, `CUBE`, and `GROUPING SETS`), `DISTINCT`, `UNION`, `INTERSECT [ALL]`, `EXCEPT [ALL]`, hash joins (Grace Hash Join with recursive re-partitioning for skewed keys), non-equi nested loops, materialized `WITH` CTEs, cursors, write-transaction `SELECT`s, `RETURNING` results, and index builds (`CREATE INDEX`, `REINDEX`) now spill to temporary files once memory exceeds `work_mem` (default `4MB`, min `64kB`) or `maintenance_work_mem` (default `64MB`, min `1MB`). For encrypted databases, spill blocks are encrypted with an ephemeral per-session XAES-256-GCM key, and temporary files are always deleted on completion, error, or cancellation. No file format or protocol change.
- **Faster parallel HNSW index builds**: `CREATE INDEX ... USING hnsw`, `REINDEX`, and `VACUUM` rebuilds now construct the graph in parallel in memory within `maintenance_work_mem` using flat contiguous vector storage, sharded locks, a post-build layer-0 reachability check/repair, and single-pass sequential page writes (falling back seamlessly to on-disk insertion when exceeding the budget). Building `100,000 × vector(128)` (`m = 16`, `ef_construction = 64`) is ~8.8× faster than `0.15.0` (~17,700 vs ~2,000 rows/s, ~5.6 s) and ~17.4× faster than the on-disk fallback, with equal or better recall and unchanged query throughput. Also eliminates allocations in `sparsevec` distance and speeds up `bit` distances with 64-bit POPCNT. No file format or protocol change.
- **Compressed GIN posting lists (format 32)**: new GIN indexes pack sorted row keys per term into inline compressed chunks (zero-overhead singleton, delta-varint for 4/8-byte keys, front-coding for arbitrary keys) instead of repeating the term for every row. For `100,000 × 10`-word `tsvector` documents, the index drops to ~489 pages (1.91 MiB, ~11.4× smaller). Full `concurrentWrites=true` support is preserved via logical `GIN_ADD`/`GIN_DEL` entries in the write draft log, and `VACUUM` merges sparse adjacent chunks. Older GIN indexes (format ≤ 31) keep working without conversion; `REINDEX` upgrades them to compressed posting lists. No protocol change.
- **Streaming BLOBs (protocol 28)**: `BYTEA`/`Blob` values ≥ 256 KiB now stream in 256 KiB chunks over FFI and TCP (`InputStream`/`OutputStream`, `Blob.getBinaryStream`, `Blob.setBinaryStream`, `PreparedStatement.setBinaryStream`/`setBlob`, `ResultSet.getBinaryStream`/`getBlob`/`getObject(i, InputStream.class)`). Staged buffers above 2 MiB spill to temporary files (encrypted with per-block XAES-256-GCM nonces for encrypted databases) and are automatically cleaned up on `free()`, `close()`, or connection disconnect. Adds streaming overflow, LZ4 block codec, and B-tree primitives in `core`. No file format change.
- **Concurrent index creation and drop (`CREATE INDEX CONCURRENTLY`, `DROP INDEX CONCURRENTLY`)**: index builds run in three phases so concurrent writes keep progressing without waiting for the scan, sort, or parallel HNSW construction — brief validation and root-watch registration under the writer, heavy build on an MVCC snapshot off-lock (spilling to disk within `maintenance_work_mem`), and short catch-up/atomic attach under `writer_alone` (re-validating schema/permissions and falling back safely after concurrent `TRUNCATE`/DDL). `DROP INDEX CONCURRENTLY` pre-checks on a snapshot before dropping atomically while active readers continue safely. Both reject transaction blocks (`25001`) and partitioned tables (`0A000`), and `DROP INDEX CONCURRENTLY` accepts one index at a time (`0A000`). No file format or protocol change.

### Fixed

- **Disk spilling hardening (28f audit)**: preserved already-spilled results and encryption when declaring a cursor inside a write transaction (`Rows::into_ready`), enforced `0600` permissions on Unix temporary spill files, bound encrypted spill block AAD to the block offset with full bounds checking before allocation, capped decoder `Vec::with_capacity`, added missing cancellation checks inside spill/join/group loops, prevented redundant re-polling on empty-left `RIGHT`/`FULL` joins, and avoided redundant re-partition passes for single oversized rows/keys.
- **GIN and HNSW hardening (28f audit)**: validated compressed GIN posting counts against chunk byte length before reserving memory, rejected overlapping or out-of-order corrupted chunks in `compact`/`insert_posting_raw`, preserved compressed GIN posting lists on partitioned tables and `CREATE TABLE ... (LIKE ... INCLUDING INDEXES)`, fixed an off-by-one limit check in compact `fetch_term`, rejected empty raw `vector`/`halfvec` payloads in the parallel HNSW builder, and checked integer overflow in `sparse_parts`.
- **Streaming BLOB, FFI, TCP, and JDBC fixes (28f audit)**: retained `StreamBlob` handles captured as `CallableStatement` `OUT`/`RETURN` values, enforced copy-on-write on shared writable `StreamBlob`s, released handles on `makeScrollable`/`loadAll`/`runBatch` error and `maxRows` truncation, checked statement open state before reading streams, closed TCP server cursors on `CLOSE`, rejected `BLOB_WRITE` chunks > 4 MiB and negative `BLOB_READ` lengths (`22023`), capped open blob handles per connection (`53200`), prevented handle leaks across `jd_close` races and multi-row `fetch_rows` failures, ensured `jd_execute_batch` always resets batch mode on blob errors, and preserved in-memory data if `BlobBuffer::spill()` fails.
- **Concurrent index safety fixes (28f audit)**: took `writer_alone` in Phase 1 and fed draft-log keys into root watches on commit so pre-existing `concurrent_writes` drafts can never be missed, dropped `RootWatch` before Phase 3 and filtered watched roots to prevent excess memory cloning, enforced privilege checks in `DROP INDEX CONCURRENTLY` Phase 1 (`42501`), blocked cross-session `pg_temp_N` access (`0A000`), cleared `operator::forget_path()` TLS state on exit, and suppressed duplicate Phase 3 `USING gist` warnings.
- **Extension `pg_opclass` and nested partition `DROP COLUMN` fixes (28f `schema_changes`)**: registered `citext_ops` and searched extension operator classes when populating `pg_index.indclass` (and mapped `ltree`/`ltree[]` GIN indexes to `gist_ltree_ops`/`gist__ltree_ops` in `pg_opclass`), and validated/updated dependent views across the entire partition family before dropping a column on a nested partitioned table so mid-propagation `join_family` checks cannot report spurious corruption.

## [0.15.0] – 2026-12-29

**Upgrading from 0.14.0:** open the database with 0.15.0; no conversion is needed. Creating or altering schema objects upgrades the file to format 31, which 0.14.0 cannot open, so make a backup first. If an index, a `CHECK` or a generated column uses a regular expression on text with letters outside ASCII, run `REINDEX` and see the first point under Fixed.

### Added

- **Geometric types** `point`, `line`, `lseg`, `box`, `path`, `polygon` and `circle`, also as arrays, with the operators and functions of PostgreSQL: distance `<->`, containment `@>` and `<@`, overlap `&&`, intersection `#`, `?#`, moving and scaling with `+ - * /`, `area`, `center`, `diameter`, `height`, `length`, `npoints`, `pclose`, `popen` and the conversions between the types. `p[0]` and `p[1]` read and change the coordinates of a point: `UPDATE shop SET place[0] = 21.0`. In Java, `getString` and `getObject` return the text of PostgreSQL, such as `(1,2)`.
- **Indexes on geometric types**: `CREATE INDEX ON shop USING gist (place)` for `point`, `box`, `polygon` and `circle`.
  - Conditions with `<@`, `@>`, `&&`, `~=`, `<<`, `>>`, `&<`, `&>`, `<<|`, `|>>`, `&<|`, `|&>`, `<^` and `>^` read only the area they ask about.
  - `ORDER BY place <-> point '(2,3)' LIMIT 10` finds the nearest rows without reading the whole table, also for each row of another table with `LATERAL`.
  - `EXCLUDE USING gist (place WITH &&)` rejects overlapping shapes, `WITH ~=` rejects equal ones, also together with ordinary columns and ranges.
- **Table inheritance**: `CREATE TABLE car (doors int) INHERITS (vehicle)` creates a table with the columns, defaults, `NOT NULL` and `CHECK` constraints of its parent.
  - Queries, `UPDATE`, `DELETE`, `MERGE` and `TRUNCATE` on the parent include the rows of its children; `ONLY vehicle` leaves them out, and `tableoid::regclass` shows where a row lives.
  - A table can have several parents and its own children. `ALTER TABLE` on the parent changes the children too, `ALTER TABLE ... INHERIT` and `NO INHERIT` connect and disconnect existing tables, and `CHECK (...) NO INHERIT` stays on one table.
  - `pg_dump` files with `INHERITS` load, Flyway `clean` and Liquibase `dropAll` drop such tables.
- **Extensions**: `CREATE EXTENSION`, `ALTER EXTENSION ... UPDATE | SET SCHEMA`, `DROP EXTENSION` and `COMMENT ON EXTENSION`, with `pg_extension` and `pg_available_extensions`. The extensions are part of Jadeite, so there is nothing to install, but as in PostgreSQL their functions exist only after `CREATE EXTENSION`.
  - `uuid-ossp`: `uuid_generate_v1`, `v1mc`, `v3`, `v4`, `v5` and the namespace constants; also the built-in `uuid_send`. Version 1 uses a random node instead of the MAC address of the computer.
  - `fuzzystrmatch`: `levenshtein`, `levenshtein_less_equal`, `soundex`, `difference`, `metaphone`, `dmetaphone`, `dmetaphone_alt` and `daitch_mokotoff`.
  - `unaccent`: the function `unaccent('Zażółć')`, which gives `Zazolc`, and the dictionary `unaccent` for full-text search, so that searching for `Hotel` finds `Hôtel`. The rules are the same as in PostgreSQL 19. Your own rules can come from a file in `tsearch_data/` next to the database or be written in SQL with `RuleList`.
  - `tablefunc`: `crosstab`, `crosstab2`, `crosstab3` and `crosstab4` turn rows into columns, `connectby` reads a tree, `normal_rand` gives normally distributed random numbers.
  - `pgcrypto`: password hashes with `crypt` and `gen_salt` (`bf`, `sha256crypt`, `sha512crypt`, `md5`, `xdes`, `des`), `digest` and `hmac` (also SHA-3 and BLAKE2), `encrypt` and `decrypt` (AES, Triple DES, Blowfish, DES, CAST5), random bytes, and OpenPGP messages with a password or a public key (`pgp_sym_encrypt`, `pgp_pub_encrypt`...), which GnuPG can read and write.
  - `citext`: a text type that compares without regard to case, so `email citext UNIQUE` accepts only one of `Ala@example.com` and `ala@EXAMPLE.com`, and `WHERE email = 'ALA@example.com'` finds it through the index. It works in keys, indexes, partitions, `LIKE`, regular expressions, `citext[]` with GIN, and in `replace`, `split_part`, `strpos`, `translate` and `regexp_*`. In JDBC the values are `String`.
  - `pg_trgm`: finds similar text, so a search for `Kowalsky` also finds `Kowalski`: `similarity`, `word_similarity`, `strict_word_similarity`, `show_trgm`, the operators `%`, `<%`, `%>`, `<<%`, `%>>` and the distances `<->`, `<<->`, `<->>`, `<<<->`, `<->>>`, with the thresholds in `pg_trgm.similarity_threshold` and the two related settings. An index `USING gin (name gin_trgm_ops)` serves these operators, and also `LIKE '%text%'`, `ILIKE` and regular expressions, which no other index can help.
  - `hstore`: stores sets of text key/value pairs (`'a=>1, b=>NULL'::hstore`), with constructors (`hstore(text, text)`, `hstore(text[])`, `hstore(text[], text[])`, `hstore(record)`), `tconvert`, operators (`->`, `||`, `?`, `?|`, `?&`, `@>`, `<@`, `-`, `%%`, `%#`, `#=`), functions (`akeys`, `avals`, `skeys`, `svals`, `each`, `slice`, `defined`, `delete`, `populate_record`, `hstore_to_array`, `hstore_to_matrix`, `hstore_to_json*`), `h['key']` subscripting (queries, `UPDATE`, `INSERT`, PL/pgSQL), `json`/`jsonb` casts, `hstore[]`, B-tree (`btree_hstore_ops`), GIN (`gin_hstore_ops`), and GiST (`gist_hstore_ops`, built as GIN with a warning) indexes. In JDBC, values are `String` (and `createArrayOf("hstore", ...)` works).
  - `ltree`: hierarchical label paths (`ltree`), pattern queries (`lquery` with `*`, `@`, `%`, `%*`, `!`, `|`, `{n,m}`), and boolean label queries (`ltxtquery` with `&`, `|`, `!`), with `nlevel`, `subltree`, `subpath`, `index`, `lca` (2–8 arguments and `ltree[]`), `text2ltree`, `ltree2text`, all 25 operators (`@>`, `<@`, `~`, `?`, `@`, `||`, array variants, `?@>`, `?<@`, `?~`, `?@`), and `ltree_ops`, `gist_ltree_ops`, and `gist__ltree_ops` (built as GIN with a warning) indexes. In JDBC, values are `String` (and `createArrayOf("ltree", ...)`, `createArrayOf("lquery", ...)` work).
  - `pg_dump` files with these extensions load, and Flyway `clean` drops them.

### Changed

- `UPDATE` of a row in a GIN index changes only the entries that differ. Changing one word of a long indexed text is up to 20 times faster.
- The jOOQ code generator (`JadeiteDatabase`) now attaches `CastBinding` bindings automatically for types that jOOQ sends as text (`bit`/`varbit`, `vector`/`halfvec`/`sparsevec`, `tsvector`/`tsquery`, geometric, network/MAC, `money`, `jsonpath`, ranges/multiranges, and extension types `citext`/`hstore`/`ltree`/`lquery`/`ltxtquery`), so generated classes read and write them without manual casts.
- New user-defined types cannot be named `point`, `line`, `lseg`, `box`, `path`, `polygon` or `circle` (`0A000`). A database that already has such a type keeps working: there the name without a schema still means your type, and `pg_catalog.point` the built-in one.

### Fixed

- Regular expressions knew only the letters of ASCII. `'Żółw' ~* 'żółw'` was false, and `\w`, `\m`, `[[:alpha:]]`, `[[:upper:]]` and the other classes did not match letters such as `ż` or `ß`. Now they work as in PostgreSQL with the locale `C.UTF-8`, in `~`, `SIMILAR TO`, all `regexp_*` functions and `like_regex` in `jsonpath`. With `~*`, `[[:upper:]]` and `[[:lower:]]` match every letter.
- `ALTER TABLE ONLY ... DROP EXPRESSION` on a partitioned table now reports `0A000`, as PostgreSQL does (it was `42P16`).
- Renaming a type, or moving it to another schema, broke `CHECK`, `DEFAULT` and other stored expressions that use it in front of a literal (`mood 'ok'` instead of `'ok'::mood`): inserting into the table failed with `42704`. `DROP TYPE` did not notice such expressions either.
- String literals separated by a line break are one literal, as in standard SQL and PostgreSQL: `'abc'`, a new line and `'def'` mean `'abcdef'`. It was a syntax error.
- `x::regconfig` in a view failed with `42704` when `x` contained the name of your own text search configuration without its schema. It now uses the `search_path` of the session that reads the view.
- Inherited `VIRTUAL` generated columns evaluated through the parent table now use each child's own generation expression (and child-only virtual columns are not evaluated when reading through the parent).
- `LIKE` with a multi-character `ESCAPE` string on a `gin_trgm_ops`-indexed column now reports `22019` (`invalid escape string`) instead of returning zero rows.

## [0.14.0] – 2026-12-27

**Upgrading from 0.13.0:** open the database with 0.14.0; no conversion is needed. The first change of any data upgrades the file to format 30, which 0.13.0 cannot open, so make a backup first.

### Added

- **`tsvector_update_trigger`**, the built-in trigger function of PostgreSQL that keeps a `tsvector` column up to date: `CREATE TRIGGER t BEFORE INSERT OR UPDATE ON film FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(fulltext, 'pg_catalog.english', title, description)`. An unqualified call now means this function, also when the database has its own function with the same name; existing triggers keep the function they were created with.
- `CREATE INDEX ... USING gist` on a `tsvector` column. The index is built as GIN, which finds the same rows, and the statement gives a warning. Together with the trigger function, a `pg_dump` file of the Pagila sample database now loads completely.
- **`INSERT ... ON CONFLICT DO SELECT`** (new in PostgreSQL 19): returns the existing row instead of changing it, so "find or create" is one statement: `INSERT INTO tag (name) VALUES ('java') ON CONFLICT (name) DO SELECT RETURNING id`. Also with `FOR UPDATE` and `WHERE`.
- **`PREPARE`, `EXECUTE` and `DEALLOCATE`**, also in `CREATE TABLE ... AS EXECUTE` and `EXPLAIN EXECUTE`, and the view `pg_prepared_statements`.
- **`LOCK TABLE`** with all modes and `NOWAIT`, **`DISCARD ALL | PLANS | SEQUENCES | TEMP`**, `SHOW ALL`, and `ANALYZE`, which is accepted and does nothing.
- **`TABLESAMPLE BERNOULLI | SYSTEM (percent) [REPEATABLE (seed)]`** reads a random part of a table.
- Functions: `erf`, `erfc`, `gamma`, `lgamma`, `txid_current`, `pg_current_xact_id` (both also with `_if_assigned`), `pg_input_is_valid`, `pg_input_error_info`, `pg_column_size`, `pg_identify_object`, `pg_sequence_parameters`, `nameconcatoid` and the helpers of `information_schema` (`_pg_truetypid`, `_pg_numeric_precision`...).
- **`infinity` and `-infinity`** in `date`, `timestamp`, `timestamptz` and `interval`, also in ranges (`'[2026-01-01,infinity]'::daterange`), with the arithmetic of PostgreSQL. In JDBC they are the same values as in the PostgreSQL driver: `LocalDate.MAX`, `LocalDateTime.MAX`, `OffsetDateTime.MAX`, `Instant.MAX` and the matching `MIN`, in both directions, and the agreed constants of `java.sql.Date` and `Timestamp`.
- **`NaN`, `Infinity` and `-Infinity`** in `numeric`. In JDBC `getObject` and `getDouble` return them as `Double`; `getBigDecimal` throws, because `BigDecimal` has no such value.
- **Dates in other notations than ISO 8601**: `'January 8, 1999'`, `'8-Jan-1999'`, `'1/8/1999'` (month first, as with the default `DateStyle` of PostgreSQL), `'19990108'`, `'04:05 PM'`, `'epoch'`, and `'now'`, `'today'`, `'tomorrow'` and `'yesterday'`, which mean the start of the transaction.
- **Cursors in SQL**: `DECLARE name [SCROLL | NO SCROLL] CURSOR [WITH HOLD] FOR query`, `FETCH` and `MOVE` in every direction (`NEXT`, `PRIOR`, `ABSOLUTE 5`, `BACKWARD ALL`...), `CLOSE` and the view `pg_cursors`. A cursor lives until the end of its transaction; `WITH HOLD` keeps it after the commit.
- **`UPDATE` and `DELETE ... WHERE CURRENT OF cursor`** change the row on which the cursor stands, in SQL and in PL/pgSQL.
- **`refcursor`** for variables, arguments and results of functions, so a function can open a cursor and return it. In JDBC `getObject` on such a column or `OUT` parameter returns a `ResultSet` with the rows, and `registerOutParameter(1, Types.REF_CURSOR)` works. As with the PostgreSQL driver, turn autocommit off first.
- **Keys with a period of validity**: `PRIMARY KEY (item, valid WITHOUT OVERLAPS)`, also `UNIQUE`, allows many rows for one `item` as long as their ranges do not overlap (`23P01`). `FOREIGN KEY (item, PERIOD during) REFERENCES price (item, PERIOD valid)` requires that the referenced rows together cover the whole period.
- **Your own range types**: `CREATE TYPE span AS RANGE (subtype = time)` creates the range `span` and the multirange `span_multirange` over any type that can be sorted, also over `ENUM`, `DOMAIN` and composite types, with an optional `collation` and `multirange_type_name`. All operators and functions of ranges, `EXCLUDE`, GiST indexes and `WITHOUT OVERLAPS` work with them. `DatabaseMetaData.getUDTs` lists them, and Flyway `clean` drops them.
- **Your own operators**: `CREATE OPERATOR === (LEFTARG = int, RIGHTARG = int, FUNCTION = near, COMMUTATOR = ===)` gives a function a sign, also a prefix one, and also a sign that already exists (`+` for your own composite type). They work in queries, before `ANY` and `ALL`, in `CHECK`, `DEFAULT`, views, policies and indexes on expressions. `ALTER OPERATOR`, `DROP OPERATOR`, `COMMENT ON OPERATOR` and `OPERATOR(schema.===)` work as in PostgreSQL. A new operator never changes the meaning of existing views and constraints. Flyway `clean` drops operators.
- **Your own full-text search configurations and dictionaries**: `CREATE`, `ALTER` and `DROP TEXT SEARCH CONFIGURATION | DICTIONARY`, with the dictionary templates `simple` (stop words), `synonym`, `thesaurus` (whole phrases) and `snowball` (stemmers of all languages). The words come from a file in the directory `tsearch_data` next to the database, as in PostgreSQL (`StopWords = my_words` reads `my_words.stop`), or straight from SQL: `StopWordList = 'and, or, but'`, `SynonymList = 'pg postgresql'`, `ThesaurusList = 'big apple : nyc'`. The list is stored in the database, so the file is not needed later. Flyway `clean` drops these objects.
- **`ispell` dictionaries**: a list of base words (`.dict`) and inflection rules (`.affix`) turn every form of a word into its base form, so `skies` finds `sky`. Files of Ispell, MySpell and Hunspell work, including compound words, `FLAG long`, `FLAG num` and `AF` aliases, with the same results as in PostgreSQL. The content can also be given in SQL with `DictList` and `AffList`.
- **Columns of type `regconfig` and `regdictionary`**, so every row can have its own language: `to_tsvector(lang, body)`, also in an index. In JDBC they are text.
- **`tsvector_update_trigger_column`**, which takes the language from such a column.
- **The setting `default_text_search_config`**, used by `to_tsvector(text)` and the other functions called without a configuration.
- Full-text search functions `ts_debug`, `ts_lexize`, `ts_parse`, `ts_token_type`, `ts_stat`, `ts_rewrite`, `get_current_ts_config`, `unnest(tsvector)`, `json_to_tsvector`, `jsonb_to_tsvector`, and `to_tsvector` and `ts_headline` for `json` and `jsonb`.
- **`pg_operator`** lists the built-in operators with PostgreSQL's numbers, and your own.
- **`macaddr` and `macaddr8`**, addresses of network cards: `'08:00:2b:01:02:03'::macaddr`, also written with `-`, `.` or without separators, with `trunc`, `&`, `|`, `~` and `macaddr8_set7bit`. In JDBC they are text, as with the PostgreSQL driver.
- **Defaults of view columns**: `ALTER VIEW v ALTER COLUMN status SET DEFAULT 'new'` is used by `INSERT` through the view, before the default of the table.
- **`CREATE RECURSIVE VIEW nums (n) AS ...`**, a short form of a view with `WITH RECURSIVE`.
- **`ALTER TABLE ... ADD [CONSTRAINT name] PRIMARY KEY | UNIQUE USING INDEX an_index`** turns an existing unique index into a constraint, also `DEFERRABLE`.
- `ALTER SEQUENCE ... RENAME TO`. Defaults and views that use the sequence follow the new name.
- Column aliases for tables, views and `WITH` queries: `SELECT k.one FROM t AS k(one, two)`.
- A column that a view uses in `JOIN ... USING` can be renamed.
- `extract(week FROM interval)`.
- jOOQ's own code generator for PostgreSQL (`org.jooq.meta.postgres.PostgresDatabase`) now works. Jadeite's `JadeiteDatabase` is still there.

### Changed

- `information_schema.tables` and `information_schema.columns` also list the system tables of `pg_catalog` and `information_schema`, as in PostgreSQL. If you list all tables, add `WHERE table_schema NOT IN ('pg_catalog', 'information_schema')`. JDBC `getTables` and `getColumns` did not change.
- `specific_name` in `information_schema.routines`, `parameters` and `routine_privileges` is the name with the number of the function (`total_16412`), as in PostgreSQL. It was the name with argument types; use `oid::regprocedure` from `pg_proc` for that. JDBC metadata still returns the types in `SPECIFIC_NAME`.
- A cast from text to a date or time type (`s::date`) is no longer allowed in a new index or generated column (`42P17`), as in PostgreSQL, because the text can be `'today'`. Existing indexes and columns keep working. Use `to_date` in a function of your own, or store the date.
- `'NaN'::float8::numeric` and similar casts return `NaN` or infinity instead of an error.
- Rust: `DataType::RegConfig` was removed; `regconfig` is now `DataType::Reg(RegKind::Config)`, and its value is `Value::Reg`.
- Rust: `RangeKind::name()` and `multi_name()` return `String` instead of `&'static str`, because a range type can now be your own (`RangeKind::User`).
- In PL/pgSQL, `FOR r IN a_cursor` always creates its own `r`, visible only in the loop, as in PostgreSQL; `r` no longer has to be declared, and a declared variable of that name is not changed. After the loop the cursor variable is null again, so `CLOSE` gives `22004` instead of `34000`.

### Fixed

- Adding a column to a table could change or break existing views. A view with `NATURAL JOIN` returned other rows when both tables got a column with the same name, and a view with `USING`, or with column names written without a table, could fail with `42702`. Views now keep the columns they were created with, as in PostgreSQL, also views created with an older version.
- Dropping a primary key left behind views and policies that depend on it (`SELECT id, name FROM t GROUP BY id` reads `name` only thanks to the key), and they failed when used. `DROP CONSTRAINT` now returns `2BP01`, and with `CASCADE` it drops them too, as in PostgreSQL.
- `MOVE FORWARD 0` in PL/pgSQL set `FOUND` to false and `ROW_COUNT` to 0 when the cursor stood on a row; now true and 1, as in PostgreSQL.
- A `tsquery` built in a loop with `&&`, `||`, `!!` or `<->` could overflow the stack and stop the whole Java process. Reading and building it now needs a fraction of the stack, and a new query can have at most 500 levels (`54001`).
- `pg_range` had no column `rngcollation`.
- `min` and `max` of `regclass`, `regtype` and similar types return `oid`, as in PostgreSQL.
- `date_part('hour', a_date)` returned an error; it is now 0, as in PostgreSQL.
- The detail of the error about a foreign key with incompatible column types has the wording of PostgreSQL 19.
- `'json'::regtype` and `format_type` printed `"json"` in quotes.
- `'left(text,int)'::regprocedure` and other names that are SQL keywords gave a syntax error.

## [0.13.0] – 2026-12-26

**Upgrading from 0.12.0:** open the database with 0.13.0; no conversion is needed. Creating or altering schema objects upgrades the file to format 29, which 0.12.0 cannot open, so make a backup first.

### Added

- **Roles and membership**, with the rules of PostgreSQL 16 and later: `CREATE | ALTER | DROP ROLE` (also `USER` and `GROUP`), `GRANT role TO role WITH ADMIN | INHERIT | SET`, `REVOKE` and `COMMENT ON ROLE`.
  - `SET ROLE anna` and `SET SESSION AUTHORIZATION anna` change who runs the following statements, also with `LOCAL`. `RESET ROLE` returns to the previous user.
  - `current_user`, `session_user`, `current_role`, `user` and `pg_has_role(...)` work, for example `created_by text DEFAULT current_user`.
  - `"$user"` in `search_path` is the schema named after the current role. For the administrator it still means nothing.
  - Roles are stored in the database file; passwords only as Argon2id hashes. An embedded connection is the administrator, `jadeite`, until it runs `SET ROLE`.
- **Log in as a role** in server mode: with `user=anna;password=...` instead of `serverPassword` the connection has only the privileges of `anna`. The server password still gives full rights.
  - `LOGIN`, `VALID UNTIL`, `CONNECTION LIMIT`, `GRANT CONNECT ON DATABASE` and `ALTER ROLE ... SET` work as in PostgreSQL, with the same error codes. In Rust: `Db::login("anna", "secret")`.
  - The new key `databasePassword` is the encryption password when `password` belongs to a role. A role cannot create databases or change settings shared by all connections (`sync`, `cachePages`...).
  - On a server without a password everybody is still the administrator, except under the name of an existing role, which needs its password.
  - Passwords hashed by PostgreSQL (`SCRAM-SHA-256$...`) are accepted, so `importDump` can load the roles written by `pg_dumpall --globals-only`.
- **Owners and privileges**, checked in every statement as in PostgreSQL. The administrator may do everything; after `SET ROLE anna` only what `anna` may do is allowed, otherwise the error is `42501`.
  - `GRANT` and `REVOKE` on tables, columns (`GRANT SELECT (id, name) ON person TO anna`), sequences, functions, types, schemas, the database and `ALL TABLES IN SCHEMA`, with `WITH GRANT OPTION`, `GRANTED BY` (any role whose privileges you have, as in PostgreSQL 19), `CASCADE` and `PUBLIC`.
  - `OWNER TO` for tables, views, sequences, functions, types, domains, collations and schemas, and `CREATE SCHEMA ... AUTHORIZATION`. Whoever creates an object owns it, and only its owner may change or drop it.
  - A view reads its tables with the privileges of its owner, so a role can be given the view and not the table. A function runs with the privileges of its caller.
  - `COPY` and `BACKUP TO` with files on the database side, `RUNSCRIPT` and `pg_create_restore_point` need a superuser.
  - `has_table_privilege`, `has_column_privilege`, `has_any_column_privilege`, `has_schema_privilege`, `has_sequence_privilege`, `has_function_privilege`, `has_type_privilege` and `has_database_privilege`.
  - `information_schema.table_privileges`, `column_privileges`, `routine_privileges`, `usage_privileges`, `udt_privileges` and the `role_*_grants` views. The other views show a role only the objects it may use. JDBC `getTablePrivileges` and `getColumnPrivileges` return the grants.
  - As in PostgreSQL, everyone may use the schema `public` but only its owner may create tables there: `GRANT CREATE ON SCHEMA public TO anna`.
  - `ALTER DEFAULT PRIVILEGES [FOR ROLE ...] [IN SCHEMA ...] GRANT | REVOKE` sets the privileges of tables, sequences, functions, types and schemas created later.
  - `SECURITY DEFINER` functions and procedures run with the privileges of their owner. `information_schema.routines.security_type` shows which they are.
  - `CREATE VIEW ... WITH (security_invoker = true)`: the view reads its tables with the privileges of whoever asks.
  - `REASSIGN OWNED BY anna TO ben` and `DROP OWNED BY anna [CASCADE]` hand over or remove everything a role owns, so that the role itself can be dropped.
- **Row-level security**, with the rules of PostgreSQL 19: `CREATE | ALTER | DROP POLICY`, `ALTER TABLE ... ENABLE | DISABLE | FORCE | NO FORCE ROW LEVEL SECURITY` and `COMMENT ON POLICY`. After `CREATE POLICY own ON note USING (who = current_user)` every role sees and changes only its own notes.
  - `FOR SELECT | INSERT | UPDATE | DELETE | ALL`, `TO role`, `AS PERMISSIVE | RESTRICTIVE`, `USING` and `WITH CHECK`, also with subqueries on other tables. Policies that read each other in a circle give `42P17`.
  - Policies are checked by every statement, also `RETURNING`, `ON CONFLICT`, `MERGE`, `FOR UPDATE`, views (with the rights of the view's owner, or of the caller with `security_invoker`) and functions. They run before the conditions of the query, so a function in `WHERE` never sees a hidden row.
  - The administrator, roles with `BYPASSRLS` and, without `FORCE`, the owner of the table are not limited. `SET row_security = off` turns a silently shortened result into an error, and `row_security_active('note')` tells whether you are limited.
- **Partitioned tables**, with the rules of PostgreSQL 19: `PARTITION BY RANGE | LIST | HASH`, `CREATE TABLE ... PARTITION OF`, `DEFAULT` partitions, partitions of partitions, `ATTACH PARTITION`, `DETACH PARTITION` and `ALTER INDEX ... ATTACH PARTITION`.
  - A query reads only the partitions that can hold matching rows, also with parameters; `EXPLAIN` shows which. Dropping an old month is one `DROP TABLE` instead of a long `DELETE`.
  - The partition key can use columns, expressions, your own types, collations and `IMMUTABLE` functions: `PARTITION BY LIST (region(code))`.
  - Rows go to the right partition by themselves, and an `UPDATE` of the partition key moves them. A row without a partition gives `23514`.
  - Primary keys, unique constraints, indexes, foreign keys in both directions, triggers, identity columns, `MERGE`, `ON CONFLICT`, `COPY` and row-level security work on the whole table.
  - Columns, indexes, constraints and triggers added to the partitioned table appear in its partitions. `ONLY` limits a statement to the table itself.
  - `importDump` loads partitioned tables from `pg_dump`. JDBC `getTables` lists them with the type `PARTITIONED TABLE`, like pgjdbc. Flyway `clean` and Liquibase `dropAll` remove them.
- **`pg_catalog`**, read-only, as in PostgreSQL 19: `pg_class`, `pg_attribute`, `pg_index`, `pg_constraint`, `pg_type`, `pg_proc` and the rest, about 150 tables and views. Tools and queries written for PostgreSQL can read the schema the same way.
  - Descriptions of objects: `pg_get_indexdef`, `pg_get_constraintdef`, `pg_get_viewdef`, `pg_get_functiondef`, `pg_get_triggerdef`, `pg_get_expr`, `format_type`, `obj_description`, `col_description`, `pg_get_serial_sequence`, `pg_partition_tree` and others.
  - Sizes: `pg_relation_size`, `pg_total_relation_size`, `pg_database_size`, `pg_size_pretty`. Settings and time zones: `pg_settings`, `pg_timezone_names`.
  - The type `oid`, also in columns and arrays (a `Long` in Java), and `regclass`, `regtype`, `regproc`, `regprocedure`, `regnamespace`, `regrole` and `regcollation` in queries: `'person'::regclass`.
  - `tableoid` tells which table, or partition, a row comes from: `SELECT tableoid::regclass, * FROM sales`. `TG_RELID` is that number too.
  - Objects keep their number (`oid`) when they are renamed, moved to another schema or replaced. Objects in files from earlier versions get theirs when the file is opened, without a conversion.
- **Several writing transactions at once**, with `;concurrentWrites=true` in the JDBC URL (off by default). A transaction that has changed something and then waits, for example for another service, no longer stops the others: 16 threads that write, wait 1 ms and write again went from 628 to 9,279 transactions per second.
  - Transactions wait for each other only over the same row, the same unique value or an exclusion constraint, as in PostgreSQL. Two transactions that wait for each other give `40P01`.
  - It applies to READ COMMITTED. SERIALIZABLE, schema changes, `TRUNCATE`, `VACUUM` and changes of vector indexes still have the database to themselves.
  - It costs something, so measure first: updates of many rows are 30 to 40% slower, and with `sync=full` many threads that change one row are three times slower.
  - In Rust: `Options::concurrent_writes` and `Session::begin_concurrent()`. The file format does not change.
- **`xml`**, with the functions of PostgreSQL: `XMLELEMENT`, `XMLATTRIBUTES`, `XMLFOREST`, `XMLCONCAT`, `XMLAGG`, `XMLPI`, `XMLROOT`, `XMLPARSE`, `XMLSERIALIZE` (also `INDENT`), `IS DOCUMENT`, `xmlcomment` and `xmltext` build and print documents.
  - `xpath`, `xpath_exists`, `XMLEXISTS` and `XMLTABLE` read them with XPath 1.0: `SELECT t.* FROM doc, XMLTABLE('//item' PASSING body COLUMNS id int PATH '@id', name text PATH 'name') t`.
  - `table_to_xml`, `query_to_xml`, `schema_to_xml` and `database_to_xml` turn tables and query results into XML; the `..._to_xmlschema` and `..._to_xml_and_xmlschema` variants describe them as XML Schema. The output has the same shape as in PostgreSQL.
  - In JDBC the column is a `java.sql.SQLXML`, with DOM, SAX, StAX and stream sources and results. External entities are never loaded.
- **`money`**, exact to the cent, printed as `$1,234.56`. It works in keys, indexes, arrays, `sum`, `min` and `max`. In JDBC use `getBigDecimal` and `setBigDecimal`; `getObject` returns a `Double`, like pgjdbc.
- **Other currencies for `money`**: `SET lc_monetary = 'pl_PL'` prints and reads amounts as `1 234,56 zł`, `'de_DE'` as `1.234,56 €`; over 30 countries. As in PostgreSQL, only the text changes: amounts are not converted, and the default is the dollar.
- `UNIQUE (email) INCLUDE (name)`: extra columns in the index of a unique constraint, for queries that need nothing else from the table.
- `ALTER FUNCTION | PROCEDURE | ROUTINE` changes `IMMUTABLE | STABLE | VOLATILE`, `STRICT` and `SECURITY` without repeating the body. Indexes that use the function are rebuilt when its results may change.
- `ALTER VIEW ... SET (...)` and `RESET (...)` for `check_option` and `security_invoker`.
- `information_schema.enabled_roles`, `applicable_roles` and `administrable_role_authorizations`.

### Changed

- `pg_typeof` returns `regtype`, as in PostgreSQL, instead of text. It prints the same, but a comparison needs a cast: `pg_typeof(x)::text = 'integer'` or `pg_typeof(x) = 'integer'::regtype`.
- A new column cannot be named `tableoid`, `ctid`, `xmin`, `xmax`, `cmin` or `cmax` (`42701`), as in PostgreSQL.
- A name such as `pg_class` without a schema means the system catalog, even when your schema has a table of that name; write `public.pg_class` for yours.
- `OWNER TO` takes effect. While the database has no roles it stays what it was in 0.12.0, a warning, so migrations and dumps with `OWNER TO postgres` still run. Once there is a role, an unknown name is an error (`42704`).
- `importDump` and `RUNSCRIPT` execute `GRANT` and `REVOKE` when the role exists in the database; the others are still skipped and listed.
- JDBC `getUserName()` returns the user of the connection, `jadeite` for the administrator, instead of an empty text. Flyway writes it to `installed_by`.
- `backupTo`, `changePassword`, `checkpoint` and `stopKeepAlive` need the administrator, like `BACKUP TO`; after `SET ROLE anna` they give `42501`.
- `security_invoker` and `SECURITY DEFINER` take effect; until 0.12.0 they were accepted and ignored.
- Compressed values are read 5 to 12% and written 3 to 7% faster (LZ4 library 1.0). The file format is the same.
- `importDump` executes `ALTER DEFAULT PRIVILEGES` when the roles exist in the database, and creates row-level security policies. A policy for a role that does not exist is skipped and listed; the table stays protected.

### Fixed

- `CREATE PROCEDURE ... STRICT` or `IMMUTABLE` gave the error code `42601` instead of `42P13`.
- `DROP TABLE a, b` could fail (`42P01`) when a column of one table took its numbers from a sequence owned by the other.
- `DROP SCHEMA ... CASCADE` could fail when a composite type was used by another one or by a table in a different schema.
- `ALTER AGGREGATE ... SET SCHEMA` for one of several aggregates with the same name could leave it unable to find its own functions.

## [0.12.0] – 2026-12-25

**Upgrading from 0.11.0:** open the database with 0.12.0; no conversion is needed. Format 27 and older files remain readable, and creating or altering schema objects upgrades the file to format 28 (0.11.0 cannot open format 28, so make a backup first). In server mode, upgrade the server and the clients together (wire protocol is now 26).

### Added

- **`VIRTUAL` generated columns**: `GENERATED ALWAYS AS (price * quantity) VIRTUAL`, or without the last word, as in PostgreSQL 18.
  - The value takes no space in the file and is computed when a query reads it, so adding such a column or changing its expression does not rewrite the table.
  - `NOT NULL`, `CHECK`, views (also when writing through them), `RETURNING`, `MERGE` and `LIKE ... INCLUDING GENERATED` work. A condition on the column can use an index created on the same expression.
  - PostgreSQL's restrictions apply (`0A000`): no user-defined types or functions in the expression, and no index, key or foreign key on the column. Triggers see `NULL` in it.
- **Composite types in columns**: `CREATE TYPE address AS (street text, city text, number int)`.
  - Columns, arrays, domains, function parameters and results, PL/pgSQL variables and attributes of other composite types can use them. `(home).city` reads an attribute and `UPDATE person SET home.city = 'Oslo'` changes one. In PL/pgSQL, `NEW.home.city := 'Oslo'` does the same.
  - `INSERT INTO person (id, home.city, home.number) VALUES (...)` fills in single attributes; the others are `NULL`. It works for array elements too: `INSERT INTO t (id, scores[1])`.
  - `ALTER TYPE ... ADD | DROP | ALTER | RENAME ATTRIBUTE`, `RENAME TO` and `SET SCHEMA`. Adding or dropping an attribute does not rewrite the tables. Renaming one also corrects views, `CHECK` constraints and indexes that read it.
  - They can be keys and parts of indexes, and an index on one attribute (`CREATE INDEX ON person (((home).city))`) works too. Domains inside a composite value are checked on every write.
  - JSON: `to_jsonb`, `jsonb_populate_record(NULL::address, ...)`, `jsonb_to_record`.
  - JDBC: `getString` and `getObject` return PostgreSQL's text, as pgjdbc does. In addition, `getObject(i, Struct.class)`, `Connection.createStruct` and `setObject` work with `java.sql.Struct`, and `DatabaseMetaData.getUDTs` and `getAttributes` describe the types.
- **Range and multirange types**: `int4range`, `int8range`, `numrange`, `tsrange`, `tstzrange`, `daterange` and their multiranges (`datemultirange`...).
  - All of PostgreSQL's operators (`@>`, `<@`, `&&`, `<<`, `>>`, `&<`, `&>`, `-|-`, `+`, `*`, `-`) and functions (`lower`, `upper`, `isempty`, `lower_inc`, `range_merge`, `unnest`, `range_agg`, `range_intersect_agg`...), with the same text form and errors.
  - Columns, arrays, domains, keys and ordinary indexes can use them.
  - JDBC: values are PostgreSQL's text, as in pgjdbc. Bind them with `setObject(i, "[2026-01-01,2026-02-01)", Types.OTHER)` or `createArrayOf("daterange", ...)`.
- **`EXCLUDE` constraints**: `EXCLUDE USING gist (room WITH =, during WITH &&)` lets the database itself reject overlapping bookings (`23P01`, in JDBC an `SQLIntegrityConstraintViolationException`).
  - In `CREATE TABLE` and `ALTER TABLE ... ADD CONSTRAINT`, with the operators `=`, `<>`, `&&` and `-|-`, expressions, `WHERE (...)` and `DEFERRABLE`. `ON CONFLICT DO NOTHING` skips conflicting rows.
  - `CREATE EXTENSION btree_gist` is accepted; its operator classes are built in.
- **GiST indexes on ranges**: `CREATE INDEX ON booking USING gist (during)` speeds up `&&`, `@>`, `<@`, `<<`, `>>`, `&<`, `&>`, `-|-` and `=` on ranges and multiranges, also together with ordinary columns compared with `=`.
- **`LISTEN` / `NOTIFY`**: one connection tells others that something happened, for example that a job is waiting.
  - `LISTEN`, `UNLISTEN`, `NOTIFY`, `pg_notify()` and `pg_listening_channels()` follow PostgreSQL's transaction rules: notifications are sent at commit, in commit order, and a rollback discards them. They also work in functions, procedures and triggers.
  - JDBC: `JadeiteConnection.getNotifications()` and `getNotifications(timeoutMillis)`, as in pgjdbc, embedded and over a server connection. Rust: `Session::notifications`.
- **Network addresses**: the types `inet` (an address, optionally with a mask) and `cidr` (a network), for IPv4 and IPv6.
  - Operators `<<`, `<<=`, `>>`, `>>=`, `&&`, `~`, `&`, `|`, `+` and `-`: `ip << '10.0.0.0/8'` tells whether an address belongs to a network. Functions `host`, `network`, `masklen`, `set_masklen`, `broadcast`, `netmask`, `hostmask`, `family`, `abbrev`, `inet_merge` and `inet_same_family`.
  - JDBC: values are PostgreSQL's text, as in pgjdbc. In addition, `setObject` and `getObject(i, InetAddress.class)` work with `java.net.InetAddress`, also through Hibernate with `@JdbcTypeCode(SqlTypes.INET)`.
- **`time with time zone`** (`timetz`), with `CURRENT_TIME`, `AT TIME ZONE`, `extract`, `OVERLAPS`, arithmetic with `interval` and `date + timetz`.
  - JDBC: `java.time.OffsetTime` in `setObject` and `getObject(i, OffsetTime.class)`; `getObject(i)` gives a `java.sql.Time`, as in pgjdbc.
- **`CREATE AGGREGATE`**: your own aggregate functions, built from a function that adds one row to a state and an optional final function.
  - Works everywhere a built-in aggregate does: `GROUP BY`, `DISTINCT`, `ORDER BY` inside the call, `FILTER`, `OVER (...)`, views and materialized views. Several arguments, `(*)`, `VARIADIC`, `INITCOND` and `FINALFUNC_EXTRA` are supported.
  - The state function can be written in SQL or PL/pgSQL, or be one of PostgreSQL's own (`int4pl`, `array_append`, `textcat`...). Also `CREATE OR REPLACE`, `DROP AGGREGATE`, `ALTER AGGREGATE ... SET SCHEMA` and `RENAME TO`, and `COMMENT ON AGGREGATE`.
- **GIN indexes on several columns**, and on ordinary types: `CREATE INDEX ON product USING gin (shop_id, tags, body jsonb_path_ops)`.
  - A condition on any of the columns can use the index, whatever their order. `OR` between conditions uses it too, also across columns.
  - Ordinary types (numbers, text, dates, `uuid`, enums...) support `=`, `<`, `<=`, `>`, `>=`, `BETWEEN`, `IN` and `LIKE 'abc%'`. `CREATE EXTENSION btree_gin` is accepted; its operator classes are built in.
- **Any operator before `ANY`, `SOME` and `ALL`**, not only comparisons: `name LIKE ANY (ARRAY['a%', 'b%'])`, `NOT LIKE ALL`, `ILIKE`, `~`, `@>`, `&&`, `ip << ANY (networks)`..., with an array or a subquery.
- `ALTER FUNCTION | PROCEDURE | ROUTINE ... RENAME TO`. Defaults, `CHECK` constraints, indexes, generated columns, triggers and views that use the function are corrected, and views keep their column names.
- The operators `~~`, `!~~`, `~~*` and `!~~*`, which `pg_dump` writes instead of `LIKE` and `ILIKE`.
- A literal can follow a type with a precision: `timetz(0) '10:00:00.5+02'`, `numeric(5, 2) '1.555'`. `time` and `timetz` literals can start with `T`, and `timetz` and `time` can be added and subtracted, as in PostgreSQL.
- `CAST('2026-07-01 10:00' AS time)` reads the time from a text with a date, and a time zone offset in a literal can have seconds (`+01:24:00`), as in PostgreSQL.
- A correlated subquery can read the common column of a `FULL JOIN ... USING` in the outer query.
- A foreign key can connect a domain over an array, range or composite type with a column of the base type.

### Fixed

- `string_agg`, `json_agg` and `jsonb_agg` with `DISTINCT` and no `ORDER BY` return the values sorted, as PostgreSQL does. The order used to be that of the rows.
- `ALTER FUNCTION ... SET SCHEMA` and `RENAME` no longer damage a view that calls another function whose parameter default calls the renamed one.
- A time zone offset of 16 hours or more in a date or time literal gives `22009` instead of `22008`, as in PostgreSQL.
- In PL/pgSQL, `e.x` no longer means the variable `e` when `e` has an enum type. It is now the column `x` of a table called `e`, or an error (assigning to it used to change `e`).
- Building an index or checking a constraint on a table with damaged pages could run forever or panic. It now reports the corruption.
- Error messages name your own types (`operator does not exist: mood + integer`) instead of saying `enum`, `domain` or `composite`.
- `ALTER TYPE ... RENAME VALUE` now also corrects the label inside array and composite literals of any nesting that are stored in defaults, views, `CHECK` constraints and indexes.

## [0.11.0] – 2026-12-24

**Upgrading from 0.10.0:** open the database with 0.11.0; no conversion is needed. Format 26 and older files remain readable, and creating or altering schema objects upgrades the file to format 27 (0.10.0 cannot open format 27, so make a backup first). In server mode, upgrade the server and the clients together (wire protocol is now 25).

### Added

- **About 90 PostgreSQL functions** that were missing, with PostgreSQL's result types, errors and argument names (`make_date(year => 2026, ...)`):
  - Numbers: `gcd`, `lcm`, `div`, `factorial`, `scale`, `min_scale`, `trim_scale`, `to_hex`, `to_bin`, `to_oct`, `to_number`, `random(min, max)`, `random_normal`, `setseed`, hyperbolic functions, `cot`, and trigonometry in degrees (`sind`, `cosd`...).
  - Text: `translate`, `quote_ident`, `quote_literal`, `quote_nullable`, `unistr`, `normalize`, `IS [NOT] NORMALIZED`, `casefold`, `parse_ident`, `string_to_table`, the operator `^@` and `format(..., VARIADIC array)`.
  - Bytes: `length`, `substring`, `position`, `overlay`, `trim`, `reverse` and `bit_count` on `bytea`; `get_byte`, `set_byte`, `get_bit`, `set_bit`, `sha224`, `sha256`, `sha384`, `sha512`, `crc32`, `crc32c`, `convert_to`, `convert_from`.
  - Dates: `make_date`, `make_time`, `make_timestamp`, `make_timestamptz`, `date_bin`, `clock_timestamp`, `statement_timestamp`, `timeofday`, `isfinite`, `OVERLAPS`, `extract(julian ...)`.
  - Aggregates: `bit_and`, `bit_or`, `bit_xor`, `any_value`, `corr`, `covar_pop`, `covar_samp` and `regr_*`, also as window functions.
  - Other: `pg_typeof`, `num_nulls`, `num_nonnulls`, `pg_sleep`, `pg_sleep_for`, `pg_sleep_until`, `uuid_extract_version`, `uuid_extract_timestamp`, `pg_client_encoding`, and casts written as calls (`date(x)`, `int4(x)`, `text(x)`).
  - Your own functions with these names keep working: the variant that fits the arguments better is called, as in PostgreSQL. The new aggregate names are reserved.
- **Advisory locks:** `pg_advisory_lock`, `pg_try_advisory_lock`, `pg_advisory_unlock`, `pg_advisory_unlock_all` and the `_shared` and `_xact_` variants, with deadlock detection (`40P01`).
- **Reports:**
  - `GROUP BY` with `ROLLUP`, `CUBE`, `GROUPING SETS`, `()` and `GROUP BY DISTINCT`, and `GROUPING(...)`. All grouping sets are computed in one pass over the rows.
  - `WITHIN GROUP (ORDER BY ...)`: `percentile_cont` and `percentile_disc` (also with an array of fractions), `mode`, and the hypothetical `rank`, `dense_rank`, `percent_rank` and `cume_dist`.
  - `FETCH FIRST n ROWS WITH TIES`.
  - Window frames with `EXCLUDE CURRENT ROW`, `EXCLUDE GROUP`, `EXCLUDE TIES` and `EXCLUDE NO OTHERS`, and windows based on another window (`OVER (w ORDER BY id)`, `WINDOW b AS (a ...)`).
  - These also work through Hibernate (`group by rollup(...)`, `percentile_cont(0.5) within group (order by ...)`, `fetch first 3 rows with ties`).
- **Data changes:**
  - `RETURNING old.*, new.*` in `INSERT`, `UPDATE`, `DELETE` and `MERGE`, also `old.price` or `new.price - old.price`, and other names for them with `RETURNING WITH (OLD AS o, NEW AS n)`. `old` is `NULL` for an inserted row and `new` for a deleted one,
    so `INSERT ... ON CONFLICT DO UPDATE ... RETURNING old.id IS NULL` tells whether the row is new.
  - `UPDATE ... SET (a, b) = (SELECT ...)`, `= ROW(...)` and `= (1, DEFAULT)`, also in `ON CONFLICT DO UPDATE` and `MERGE`.
- **Tables:**
  - `CREATE TABLE copy (LIKE source INCLUDING ALL)`, with every `INCLUDING` / `EXCLUDING` option of PostgreSQL. The source can also be a view. Foreign keys and triggers are not copied, as in PostgreSQL.
  - `NULLS NOT DISTINCT` for `UNIQUE` constraints and unique indexes: at most one row may have `NULL` there. `information_schema.table_constraints` has the column `nulls_distinct`.
- **Rows as values:**
  - `SELECT t FROM t`, `ROW(1, 'a')` and `(a, b)` give a value of type `record`, written as in PostgreSQL: `(1,"a b",)`. Rows can be compared, sorted, grouped, aggregated, put in arrays and used in window functions. `(row).column` and `(row).*` read the columns back.
  - `row_to_json(t)`, `to_jsonb(t)`, `json_agg(t)`, `jsonb_build_object('t', t)` and `array_to_json(...)` turn whole rows into JSON objects with the column names.
  - Functions with several result columns also work in the select list: `SELECT jsonb_each(j)`, `SELECT (my_function(id)).*`.
  - `ROWS FROM (f(...), g(...))` joins the results of functions side by side, also `WITH ORDINALITY`.
  - `RETURNING old, new` returns whole rows, for example `row_to_json(new)`.
  - PL/pgSQL: `RETURN (1, 'x')`, `RETURN NEXT row`, `r := ROW(...)`, `row_to_json(r)`, `NEW.* IS DISTINCT FROM OLD.*`, `INSERT INTO log VALUES (OLD.*)`, `to_jsonb(NEW)`, and a default value for a record variable.
  - A row cannot be stored in a column or passed as a parameter. In JDBC it has type `record` (`Types.OTHER`) and is read as text.
- **SQL/JSON from the SQL standard:**
  - `JSON_VALUE`, `JSON_QUERY` and `JSON_EXISTS` with `PASSING`, `RETURNING`, `WITH WRAPPER`, `OMIT QUOTES` and `DEFAULT ... ON EMPTY` / `ON ERROR`. They can be used in indexes, `CHECK` constraints and generated columns.
  - `JSON_TABLE` turns a document into rows and columns, also with `NESTED PATH`, `FOR ORDINALITY` and `EXISTS` columns.
  - `IS JSON [OBJECT | ARRAY | SCALAR] [WITH UNIQUE KEYS]`.
  - `JSON_OBJECT('a': 1)`, `JSON_ARRAY(...)`, `JSON_OBJECTAGG`, `JSON_ARRAYAGG`, `JSON(...)`, `JSON_SCALAR` and `JSON_SERIALIZE`.
- **JSON documents as rows:**
  - `json_to_record`, `json_to_recordset`, `json_populate_record`, `json_populate_recordset`, their `jsonb_` variants, and `jsonb_populate_record_valid`. For example, `INSERT INTO t SELECT * FROM jsonb_populate_recordset(NULL::t, $1)` loads an array of objects into a table.
  - A row can be cast to the row type of a table or view: `ROW(1, 'a')::my_table`, `'(1,a)'::my_table`.
  - `json_object(text[])`, `json_strip_nulls`, the optional second argument of `jsonb_strip_nulls`, and the aggregates `json_agg_strict`, `json_object_agg_strict`, `json_object_agg_unique`, `json_object_agg_unique_strict` with their `jsonb_` variants.
- **`COPY`** loads and saves whole tables or query results as text, CSV or JSON (JSON only for saving), with PostgreSQL 19's options, also in the older form `COPY t FROM 'file' CSV HEADER`:
  - `COPY t TO 'file'` and `COPY t FROM 'file'` work with files. The file is read as a stream, so its size does not matter. In server mode only files in the server directory can be used, and an existing file is never replaced there.
  - New methods in `JadeiteConnection`: `copyIn(sql, InputStream | Reader)` for `COPY ... FROM STDIN` and `copyOut(sql, OutputStream | Writer)` for `COPY ... TO STDOUT`, also over a server connection.
  - Rows go through triggers, constraints, generated columns and foreign keys as with `INSERT`. An error names the line, the column and the value, and nothing is loaded. `ON_ERROR ignore` skips rows with invalid values, and `WHERE` loads only some rows.
- **Loading `pg_dump` files and other SQL scripts**, so a PostgreSQL database can be moved into Jadeite with one command (plain SQL format, UTF-8):
  - `JadeiteConnection.importDump(file)` reads the file in the driver, so it also works over a server connection. `RUNSCRIPT FROM 'file.sql'` does the same in SQL (in server mode only for files in the server directory), and
    `java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteImport app.jdt dump.sql` from a terminal. In Rust: `Db::import_dump`, `Session::import_dump` and `Transaction::import_dump`.
  - The whole file is one transaction. An error undoes everything and names the line of the file. With `continueOnError` (`RUNSCRIPT ... (CONTINUE_ON_ERROR)`, `--continue-on-error`) a failing statement is skipped, and the result lists the skipped statements with their lines and reasons.
  - `COPY ... FROM stdin` data inside the file is loaded in pieces, so a large table does not have to fit in memory. A file that ends in the middle of a statement or of the data is an error.
  - `GRANT`, `REVOKE`, row-level security, publications and planner statistics in the file are skipped and listed. `SET` commands in the file do not change your session.
- **Syntax written by `pg_dump`**, also useful in migrations:
  - Session settings: `SET statement_timeout = 0`, `client_encoding`, `standard_conforming_strings`, `row_security`, `default_table_access_method`, `work_mem` and similar are accepted. A value that would change nothing is accepted silently, a value that Jadeite does not follow leaves
    a warning (`SQLWarning` in JDBC), and a value that would change results (`client_encoding = 'LATIN1'`) is an error.
  - `set_config(...)`, `current_setting(...)`, and your own session parameters (`SET app.user = 'anna'`). Triggers can read them, for example to record who changed a row. They follow transactions, `SET LOCAL` and savepoints.
  - Clauses that do not change data are accepted with a warning: `OWNER TO`, `TABLESPACE`, `WITH (fillfactor = ...)`, `UNLOGGED`, `CLUSTER ON`, `REPLICA IDENTITY`, `SET STATISTICS`, `SET STORAGE`, `CREATE STATISTICS`. The names in them are still checked.
    `GRANT`, `REVOKE` and row-level security remain errors outside `importDump` and `RUNSCRIPT`, because ignoring them could hide a missing protection.
  - `ALTER SEQUENCE ... OWNED BY table.column | NONE`, also in `CREATE SEQUENCE`, `ADD GENERATED ... AS IDENTITY (SEQUENCE NAME ...)`, and changing or dropping the default of a `SERIAL` column.
  - `CHECK` and foreign keys with `NOT VALID`, and `ALTER TABLE ... VALIDATE CONSTRAINT`: a constraint can be added without checking the rows that are already there.
  - Function bodies without quotes: `RETURN x + 1` and `BEGIN ATOMIC ...; END`, also in scripts run by JDBC and Flyway. `SET check_function_bodies = off` creates functions before the tables they use.
  - B-tree operator classes (`text_pattern_ops`, `int4_ops`...), `USING hash` (creates a B-tree index, with a warning), `OPERATOR(pg_catalog.+)`, and pgvector types with a schema (`public.vector(3)`).
- **Smaller syntax:** `BETWEEN SYMMETRIC`, `TABLE name` as a short form of `SELECT * FROM name`, and integers written as `0x1F`, `0o17`, `0b101` or `1_000_000`.

### Changed

- **More durable commits from several threads** (`sync=full`): 1.6 to 3.8 times as many in our tests with short transactions on macOS; one thread is unchanged, and so are Linux and Windows, where the test machines flush to disk much faster. The write-ahead log now keeps reserved space, so a commit no longer waits for
  the fsync of the previous one, and an fsync waits up to 0.4 ms for commits of other threads. While the database is open, the `.jdt-wal` file can be 4 to 32 MiB larger than its content.
- **Fairer waiting for the writer:** a transaction that has waited for more than 2 ms gets its turn before newer ones. With 16 threads and 1 ms of work in each transaction, the slowest 1% waited about 25–45 ms instead of 500–600 ms on macOS, and with 32 threads 35–60 ms instead of 2 seconds on Linux and Windows.
- **Server passwords from environment variables:** `JadeiteServer` reads `JADEITE_SERVER_PASSWORD` and `JADEITE_TLS_PASSWORD`, so the passwords are not visible in the list of processes. `--password` and `--tls-password` still work and take precedence.
- The native libraries in the JAR are built with link-time optimization: 2–11% faster in our measurements.
- **Faster `UPDATE ... FROM` and `DELETE ... USING`:** matching rows are found by value instead of comparing every target row with every source row, and through the primary key or an index when the source is small.
  Updating a table of 200,000 rows from 2,000 rows takes about 2 ms instead of 8 seconds. Conditions on the source alone now narrow its query and can use its indexes. `EXPLAIN` shows the key that is used.
- **`LIKE 'abc%'` uses an index** when the pattern starts with fixed text. Finding 111 of 500,000 rows takes about 0.1 ms instead of 67 ms. It works with the primary key and any B-tree index in byte order: a column without `COLLATE`, or an index with `text_pattern_ops` or `COLLATE "C"`.
- **Faster `INSERT`** into tables with `IDENTITY`, sequences or other defaults, and with `RETURNING` (so also with JDBC generated keys): about 65% more rows per second within one transaction.

### Fixed

- **An index could stop matching its table** when a function with the same name was created later. It happened if the index was created while `search_path` did not contain `public` and called a function from `public` by its bare name, or if the new function was another
  variant in the table's schema. Queries could then miss rows. Function, type and sequence names now get their schema when the expression is stored. Present since 0.10.0. If this may apply to you, run `REINDEX` on the table after upgrading.
- `ALTER TABLE` and `ALTER VIEW ... SET SCHEMA` into a schema that has a type with the same name is now an error (`42710`), as in PostgreSQL. Before, views that used the row type of the table could not be read afterwards.
- `INSERT ... SELECT` checked the constraints of a domain only after `BEFORE` triggers had run, so a trigger could replace a value that PostgreSQL rejects. Now it is checked first, as in `INSERT ... VALUES`.
- `trunc(x, n)` with a very large `n` used gigabytes of memory and then failed. The number of digits is now limited to what `numeric` can hold.
- `number @? number` was calculated as a remainder. It is now an error (`42883`), and `'[1]' @? '$[0]'` works without casts.
- **JDBC `prepareCall`** accepts several statements in one text, like `prepareStatement`. Output parameters need a text with a single call (`0A000` otherwise).
- **`LocalDateTime` in `createArrayOf("timestamptz", ...)`** is read in the session time zone, as in a single parameter and in pgjdbc, not in UTC. This only matters after `SET TIME ZONE`. `LocalDate` and text without a time zone are also accepted.
- **Several statements in one JDBC call:** when the connection breaks, the exception is the original error, not the failed rollback after it (that one is in `getSuppressed()`).
- **jOOQ code generator:** `CHECK` constraints with the same name in two tables are both generated; before, both were left out.
- `CREATE FUNCTION ... RETURNS void LANGUAGE sql AS ''` is accepted, as in PostgreSQL.
- After `ALTER TYPE ... RENAME VALUE`, indexes on expressions are rebuilt. An index on `(label::text)` kept the old label, so a query could miss rows. Present since 0.10.0.
- A view that casts to a domain whose `CHECK` calls a function can now be created (it failed with a syntax error), and `ALTER FUNCTION ... SET SCHEMA` no longer fails because of such a view. Present since 0.10.0.
- `CREATE FUNCTION` that makes a call inside an index ambiguous now reports `42725` instead of a corrupted database.
- A column name that occurs twice in a subquery or function result (`SELECT a FROM (SELECT 1 AS a, 2 AS a) x`) is now reported as ambiguous (`42702`), as in PostgreSQL. Before, the first column was used silently.
- `MERGE` did not match equal values of different types, such as an `int` key and a `numeric` source column (`ON t.id = s.n`), and treated such rows as not matched. Present since 0.6.0.
- `UPDATE ... FROM`, `DELETE ... USING` and `MERGE` can now be cancelled, and stopped by `setQueryTimeout`, while they compare rows.

## [0.10.0] – 2026-12-23

**Upgrading from 0.9.0:** open the database with 0.10.0; no conversion is needed. Format 25 and older files remain readable, and creating or altering schema objects upgrades the file to format 26 (0.9.0 cannot open format 26, so make a backup first). In server mode, upgrade the server and the clients together (wire protocol is now 24).

### Added

- **More Java stacks**, each tried with an application that uses schemas, an enum, a domain, triggers and functions:
  - **Spring Data JDBC** 3.5 and newer (Spring Boot 3.5 and 4) finds its dialect in the driver JAR. Before, the application did not start (`Cannot determine a dialect`).
  - **Quarkus** 3.40 and 4.0, the latter with Hibernate 8.0 (a release candidate), whose changed packages kept the Jadeite dialect from loading. **Micronaut Data JDBC** 5.2, **Jdbi** 3 and **jOOQ** 3.21 with `SQLDialect.POSTGRES` work too.
  - **jOOQ code generator:** `io.github.ashkanpotasu.jadeite.jooq.JadeiteDatabase` in the driver JAR generates classes for tables, views, keys, indexes, enums, domains, arrays, sequences, functions and procedures (jOOQ 3.19 and newer).
- **Several statements in one JDBC call**, as in pgjdbc: `execute("INSERT ...; SELECT ...")` returns each result through `getMoreResults()`, also with `?` parameters. In auto-commit mode they share one transaction, so an error undoes all of them.
- `uuidv7()` (UUIDs ordered by time, good primary keys) and `uuidv4()`, as in PostgreSQL 18. `nextval`, `setval` and `currval` accept `'name'::regclass`, which `pg_dump` writes.
- **Smaller SQL features (format 26 and protocol 24 unchanged):**
  - `CREATE [TEMP] TABLE [IF NOT EXISTS] name [(columns)] [ON COMMIT ...] AS query [WITH [NO] DATA]`; the update count is the number of rows.
  - `SELECT DISTINCT ON (...)`, with PostgreSQL's rule that `ORDER BY` must start with the same expressions (`42P10`).
  - `PRIMARY KEY ... DEFERRABLE [INITIALLY DEFERRED]`, in `CREATE TABLE` and `ALTER TABLE ... ADD`. As in PostgreSQL, a foreign key and `ON CONFLICT` cannot use such a key (`55000`).
  - `ALTER TABLE ... ALTER COLUMN ... ADD GENERATED { ALWAYS | BY DEFAULT } AS IDENTITY [(options)]`.
  - Aggregates `stddev`, `stddev_samp`, `stddev_pop`, `variance`, `var_samp` and `var_pop`, also as window functions; functions `md5`, `jsonb_set_lax`, `currval`, `lastval` and `version()` (returns `Jadeite 0.10.0`); and adding or subtracting a `time` from a date or timestamp (`date + time`).
  - `CREATE EXTENSION [IF NOT EXISTS] vector` (and `plpgsql`) is accepted and does nothing, because both are built in. Other extensions give `0A000`.
- **JDBC:**
  - `CallableStatement` accepts parameter names: `setInt("amount", 5)`, `registerOutParameter("total", Types.INTEGER)` and all other setters. Names come from the routine's definition, or from the call itself (`{call p(amount => ?)}`).
  - Scrollable results: `TYPE_SCROLL_INSENSITIVE` with `absolute`, `relative`, `previous`, `first`, `last` and the rest. All rows of such a result are kept in memory, as in pgjdbc.
- **Liquibase** `createProcedure` and `dropProcedure` are tested with procedures and trigger functions.
- **`EXPLAIN` for every query and data change, and `EXPLAIN ANALYZE`:**
  - `EXPLAIN` now also describes `INSERT`, `UPDATE`, `DELETE` and `MERGE`, including `WITH` lists. It only plans the statement: it changes nothing, does not wait for the writer and works in read-only transactions.
  - `EXPLAIN ANALYZE` runs the statement and shows, for each plan node, the time, the rows and the number of loops, the rows removed by filters, and the number of inserted, updated and deleted rows. Data changes really happen, as in PostgreSQL; use `ROLLBACK` to undo them.
  - Options in parentheses: `ANALYZE`, `COSTS`, `TIMING`, `SUMMARY` and `FORMAT TEXT`. Other PostgreSQL options and formats give `0A000`.
- **Comments (`COMMENT ON`, format 26 and protocol 24 unchanged):**
  - `COMMENT ON { TABLE | COLUMN | VIEW | MATERIALIZED VIEW | INDEX | SEQUENCE | CONSTRAINT ... ON [DOMAIN] | TRIGGER ... ON | FUNCTION | PROCEDURE | ROUTINE | SCHEMA | TYPE | DOMAIN | COLLATION } ... IS 'text'`, with the rules and error codes of
    PostgreSQL; `NULL` or an empty text removes the comment. It is transactional, works in PL/pgSQL, and the comment stays with its object after `RENAME`, `SET SCHEMA`, `CREATE OR REPLACE` and `REFRESH`.
  - `DatabaseMetaData` returns comments in `REMARKS`: `getTables`, `getColumns`, `getFunctions`, `getProcedures` and `getUDTs`. Tools such as DBeaver read them from there.
  - Hibernate's `@Comment` and Liquibase `remarks`, `setTableRemarks` and `setColumnRemarks` work, and `generateChangelog` writes table and column comments.
- **Generated columns (format 26 and protocol 24 unchanged):**
  - `column type GENERATED ALWAYS AS (expression) STORED` in `CREATE TABLE` and `ALTER TABLE ... ADD COLUMN`. The database computes the value on every write, and it can be used in `PRIMARY KEY`, `UNIQUE`, `CHECK`,
    foreign keys, all index types and `information_schema`. Your own `IMMUTABLE` functions are allowed in the expression.
  - `ALTER TABLE ... ALTER COLUMN ... SET EXPRESSION AS (...)`, `DROP EXPRESSION [IF EXISTS]`, and `TYPE`. Dropping a column, function, type or collation that the expression uses needs `CASCADE`, which drops the generated column.
  - Rules and error codes follow PostgreSQL: only `DEFAULT` can be written to the column (`428C9`), `BEFORE` triggers see it as `NULL`, and `UPDATE OF` triggers fire when a source column changes. `VIRTUAL` columns are not supported, and because PostgreSQL 18
    makes them the default, leaving out `STORED` gives `0A000` with a hint.
  - `information_schema.columns` reports `is_generated` and `generation_expression`, `information_schema.column_column_usage` lists the dependencies, and `DatabaseMetaData.getColumns` reports `IS_GENERATEDCOLUMN`. Hibernate's `@GeneratedColumn` works.
- **Temporary tables, views and sequences (format 26 and protocol 24 unchanged):**
  - `CREATE [LOCAL | GLOBAL] TEMP | TEMPORARY TABLE ... [ON COMMIT PRESERVE ROWS | DELETE ROWS | DROP]`, `CREATE [OR REPLACE] TEMP VIEW` and `CREATE TEMP SEQUENCE`. They belong to one session
    (one JDBC connection, or one `Db::session()` in Rust), hide permanent objects with the same name, and disappear when the session ends. Indexes, constraints, `SERIAL`, triggers, savepoints and rollback work as for permanent tables.
  - The schema alias `pg_temp` works in names and in `search_path`. A view that reads a temporary table becomes temporary itself, with a notice.
  - Rules and error codes follow PostgreSQL: no foreign keys between temporary and permanent tables (`42P16`), no materialized views over temporary tables, no `SET SCHEMA` into or out of a temporary schema, and no access to temporary tables of other sessions (`0A000`).
  - `information_schema.tables` reports `LOCAL TEMPORARY`; `DatabaseMetaData.getTables` and `getTableTypes` report `TEMPORARY TABLE` and `TEMPORARY VIEW`, like pgjdbc.
- **User-defined domains (`CREATE DOMAIN`, format 26, protocol 24 unchanged):**
  - `CREATE DOMAIN [schema.]name [AS] base_type [COLLATE ...] [DEFAULT ...] [CONSTRAINT name] [NOT NULL | NULL | CHECK (VALUE ...)]`, `ALTER DOMAIN ... SET/DROP DEFAULT | SET/DROP NOT NULL | ADD [CONSTRAINT name] CHECK (...) [NOT VALID] | VALIDATE CONSTRAINT | DROP CONSTRAINT [IF EXISTS] [CASCADE | RESTRICT] | RENAME CONSTRAINT | RENAME TO | SET SCHEMA`, `DROP DOMAIN [IF EXISTS] ... [CASCADE | RESTRICT]`, and `ALTER TYPE`/`DROP TYPE` on domains (including `DROP SCHEMA` and `ALTER SCHEMA ... RENAME TO`).
  - Supports nested domains (inheriting `DEFAULT`, `COLLATE`, `NOT NULL`, and `CHECK`), domains over `ENUM` (`enum_first`/`enum_last`/`enum_range` require an explicit cast to the base enum, matching PostgreSQL 19) and arrays (including GIN `array_ops`), arrays of domains (`posint[]`, rejecting arrays of domains over arrays with `0A000`), typmods, PK/UNIQUE/B-tree/HNSW indexes, views, SQL/PL/pgSQL functions (including overload resolution and block-entry `DEFAULT`/`NOT NULL` enforcement), UDFs inside domain `CHECK` constraints, triggers, and FK `SET NULL`/`SET DEFAULT` actions.
  - Stored under `TYPE_TAG` (`[10]`, kind `2`) and type code `30` within the existing format 26 (backwards-compatible with existing format 26 files); runtime values and wire protocol 24 reuse the underlying base type.
  - `information_schema` adds `domains`, `domain_constraints`, and `column_domain_usage`; `columns` adds `domain_catalog`, `domain_schema`, and `domain_name` (unwrapping one level via `d.base_type` in `data_type`/`udt_*`, like PostgreSQL 19; `domains` reports `integer[]`-style `data_type` for `pg_catalog` array domains); `check_constraints` includes domain `CHECK` constraints.
  - **JDBC & Flyway:** `DatabaseMetaData.getUDTs` reports domains as `Types.DISTINCT` with `BASE_TYPE`, `getColumns` keeps `DATA_TYPE` as the base JDBC type with `TYPE_NAME` = domain name and `SOURCE_DATA_TYPE` = base JDBC type, `Connection.createArrayOf` accepts domain names, and Flyway `doEmpty`/`clean` include domains (dropped before enums).
- **User-defined `ENUM` types (format 26, wire protocol 24):**
  - `CREATE TYPE [schema.]name AS ENUM (...)` (including empty enums), `ALTER TYPE ... ADD VALUE [IF NOT EXISTS] ... [BEFORE | AFTER ...]`, `RENAME VALUE ... TO ...`, `RENAME TO ...`, `SET SCHEMA ...`, and `DROP TYPE [IF EXISTS] ... [CASCADE | RESTRICT]` (also with `DROP SCHEMA` and `ALTER SCHEMA ... RENAME TO`). Labels are limited to 63 bytes and stored by immutable `label_id` in rows and memcomparable `f32` `sort_order` in B-tree keys, so renames and normal additions do not rewrite tables; midpoint exhaustion automatically renumbers and rebuilds affected PK/B-tree indexes while GIN `array_ops` hashes `label_id`.
  - Supported in columns, `enum[]` arrays and GIN `array_ops`, PK/UNIQUE/B-tree indexes, views/materialized views, SQL/PL/pgSQL functions and overloads, casts (`enum <-> text/varchar`, cross-enum rejected), typed literals (`mood 'happy'`, `s.mood 'happy'`), `enum_first`, `enum_last`, and `enum_range`.
  - `information_schema` reports `USER-DEFINED` / `udt_schema` / `udt_name` for enums (and `ARRAY` / `_name` for enum arrays) in `columns`, `routines` and `parameters`. `user_defined_types` is exposed only in JDBC catalog scope (matching PostgreSQL 19).
  - **JDBC, Hibernate, Flyway & Liquibase:** protocol 24 transfers enum values (tag `27`), type names (tag `28`, plus `elemTypeName` for arrays), and enum array parameters (tag `30`). `ResultSetMetaData` reports `Types.OTHER` and the enum type name (`_type` for arrays); `Connection.createArrayOf` performs a read-only catalog check (throwing `42704` without aborting open transactions); `DatabaseMetaData.getUDTs` lists enum types, `getColumns` checks `data_type = 'ARRAY'`, and `getFunctions`/`getFunctionColumns` distinguish enum returns from table-row returns. `JadeiteDialect` overrides `getCreateEnumTypeCommand` to skip unsupported `CREATE CAST ... WITH INOUT AS IMPLICIT`, and Flyway `clean` drops enum types after tables and sequences.
- **Multiple schemas (format 25, wire protocol 23):**
  - `CREATE SCHEMA [IF NOT EXISTS] name`, `ALTER SCHEMA old RENAME TO new`, and `DROP SCHEMA [IF EXISTS] name [, ...] [CASCADE | RESTRICT]` (including dropping and recreating `public`). Names starting with `pg_` (`42939`) and `information_schema` (`42501`) are reserved.
  - `ALTER TABLE` / `VIEW` / `MATERIALIZED VIEW` / `SEQUENCE` / `FUNCTION` / `PROCEDURE` / `ROUTINE` / `COLLATION ... SET SCHEMA new_schema` with collision checks and dependency/view updates.
  - `SET [LOCAL] search_path`, `SHOW search_path`, `RESET search_path`, `SET SCHEMA 'x'`, `current_schema()`, and `current_schemas(include_implicit)` (returning `NULL` for `NULL`). Plan, `describe`, and PL/pgSQL caches are isolated per `search_path`.
  - Qualified `schema.object` names across tables, views, materialized views, indexes, sequences, functions, procedures, triggers (`TG_TABLE_SCHEMA`), collations, foreign keys, `REINDEX SCHEMA`, and `information_schema`. View and materialized view definitions pin resolved schemas at creation time; table and view namespaces shadow each other according to `search_path`.
  - Stored expressions (`CHECK`, `DEFAULT`, generated columns, indexes, trigger `WHEN`, domains, function parameter defaults) do not depend on the session's `search_path`: names are resolved when the object is created, and follow later renames and `SET SCHEMA`. Moving a function gives `0A000` when that would change which variant an existing object calls.
  - Row-level locks are keyed by `(table_id, key)` so identically named tables with the same primary keys in different schemas do not block each other.
  - **JDBC, Flyway & Liquibase:** `Connection.setSchema`/`getSchema`, schema-qualified `DatabaseMetaData` (`getIndexInfo` carries `TABLE_SCHEM` over protocol 23, `getPrimaryKeys`/`getImportedKeys`/`getExportedKeys`/`getCrossReference`, `getProcedures`/`getProcedureColumns`/`getFunctionColumns`), `supportsSchemasInProcedureCalls()` and `supportsSchemasInIndexDefinitions()` now return `true`, and multi-schema support in the Flyway and Liquibase plugins.

### Changed

- `PREPARE`, `EXECUTE`, `DEALLOCATE`, `DECLARE`, `FETCH`, `MOVE`, `CLOSE`, `LISTEN`, `UNLISTEN`, `NOTIFY`, `DISCARD` and `ROWS FROM (...)` now give `0A000` (not supported) instead of a syntax error (`42601`).
- **Faster `MERGE`:** when the source is small, `MERGE` finds the target rows through the primary key or an index instead of reading the whole table. Merging one row into a table of 200,000 rows went from 41 ms to 0.02 ms. A `MERGE` with `WHEN NOT MATCHED BY SOURCE` still reads the whole target.
- **Partial indexes** are also used when the query has a stronger condition than the index: `WHERE x > 10`, `x = 7` or `x IN (6, 7)` can use an index `WHERE x > 5`.
- **Missing WAL archive directory:** opening a database file with `walArchive` (Rust: `Options::wal_archive`) set to a path that does not exist or is not a
  directory now fails at once (`58030`) and creates no database file. Before, the database opened, commits succeeded, and nothing was archived; only an
  explicit `checkpoint()` reported it. Create the directory before connecting. In server mode the server still creates it.
- **Error code:** writing to a view that is not automatically updatable gives `55000`, as in PostgreSQL, instead of `0A000`.
- **Dependencies are checked more strictly, as in PostgreSQL:** dropping a function or type gives `2BP01` when the default value of a function parameter uses it, and dropping a sequence, or the table that owns it, when another column's or domain's default uses it. `CASCADE` drops that function, only the default of a column, but a whole domain with the columns that use it. `nextval` in an index gives `42P17`.
- **Stricter domain rules and indexes:** `ALTER DOMAIN ... SET NOT NULL` and `ADD CHECK` also fail (`23502`, `23514`) when an index expression casts to the domain and an existing row no longer passes.
- **Error codes:** `jsonb_build_object` with a `NULL` key gives `22023` instead of `22004`. `LIKE` with a lone escape character at the end of the pattern gives `22025` only when the match gets that far, so `'abc' LIKE 'abc\'` is false.
- **JDBC metadata:** `getBestRowIdentifier` returns the primary key columns. `supportsSelectForUpdate`, `supportsStoredProcedures`, `supportsStoredFunctionsUsingCallSyntax`, `supportsMultipleResultSets` and `supportsSubqueriesInQuantifieds` now return `true`. An empty schema or table name means "no filter", as in pgjdbc.

### Fixed

- `CREATE INDEX ... (schema.function(column))` and `ON CONFLICT (schema.function(column))` no longer need extra parentheses, and an operator class can have its schema (`public.vector_l2_ops`), as `pg_dump` writes them. Both gave `42601`.
- `PreparedStatement.executeBatch` with generated keys returned only the keys of the last row; `getGeneratedKeys` now has the keys of the whole batch. Among others, `saveAll` in Micronaut Data failed because of this.
- With several threads writing in the default `sync=full` mode, a commit could return a moment before its changes were visible, so the next query on the same connection could miss them. Two readers could also briefly see two commits in a different order. Durability was not affected. Found by the new deterministic concurrency tests.
- A damaged WAL file or archive segment with valid checksums and an absurd page number could make the database file grow to petabytes (as a sparse file) while opening or restoring. Such pages are now rejected or ignored, and transaction numbers and header counters out of range are reported as corruption.
- **Found by a full audit of the software before this release:**
  - `to_char` of numbers now matches PostgreSQL for all patterns (`S`, `SG`, `PL`, `MI`, `PR`, `TH`, `V`, `EEEE`, `RN`, `B`, group separators and text between digits), and `format()` handles widths and argument positions the same way.
  - Renaming a table to a name that a view uses for something else could break that view.
  - An error inside the engine (`XX000`) in the middle of a statement left a JDBC transaction that could still be committed with half of the statement done. The transaction is now aborted and can only be rolled back.
  - A label before a PL/pgSQL block or loop can have the name of a keyword (`<<outer>>`).
  - Moving, renaming or dropping collations, schemas, domains and functions that index expressions, domains or parameter defaults use could make a table, or the whole database, impossible to open (features new in 0.10.0).
  - **JDBC:** `getImportedKeys`, `getExportedKeys` and `getCrossReference` mixed the columns of two foreign keys with the same name in different tables. `getIndexInfo` failed in databases with enums or domains.
  - **JDBC:** `isValid(timeout)` and `setNetworkTimeout` had no effect in server mode, so a silent server could block a connection pool forever.
  - **JDBC:** `findColumn` prefers the exact name when columns differ only in case (`a` and `A`). Generated key columns are quoted, so names such as `user` or `userId` work. `setObject` accepts `NaN` and infinities given as text or for another numeric type, and `getInt` of a text such as `1e999999999` fails at once instead of using all memory.
  - **JDBC:** a `PreparedStatement` batch works with several statements in one text. Intervals inside arrays have the same signs as in PostgreSQL (`-1 days +02:00:00`), and an array of enum values keeps its lower bounds when written back.
  - **Server:** a temporary error while accepting a connection (such as too many open files) no longer stops the server from accepting new ones, and the start-up message shows the real address.

## [0.9.0] – 2026-12-21

Focus: SQL and PL/pgSQL functions, triggers, procedures and `CallableStatement`, `BACKUP TO`, Spring Boot driver auto-detection, and faster bulk inserts and updates.

**Upgrading from 0.8.0:** open the database with 0.9.0; no conversion is needed. The first schema change or creating a function or trigger upgrades the file
to format 24, and 0.8.0 can no longer open it, so make a backup first. In server mode, upgrade the server and the clients together (wire protocol is now 22).
Spring Boot applications using `spring.datasource.url` can remove `spring.datasource.driver-class-name`.

### Added

- **`BACKUP TO 'file'`:** an online backup from SQL, so it also works from `JdbcTemplate`, scripts and DBeaver. It does the same as
  `JadeiteConnection.backupTo`: a consistent copy with the same encryption and password, while others keep reading and writing. The file name can
  be a parameter (`BACKUP TO ?`). The result is a ready-to-open Jadeite database, not a ZIP as in H2. An existing file is never overwritten, and inside
  a transaction the statement is rejected (`25001`). `Statement.cancel` and `setQueryTimeout` stop it and leave no file. In server mode the file must
  stay inside the server directory (`42501` otherwise).
- **Spring Boot without `driver-class-name`:** when `spring.datasource.url` starts with `jdbc:jadeite:`, the driver JAR fills in the driver class itself
  (Spring Boot 2.7, 3 and 4). A class you set yourself still wins. Additional data sources with their own property prefix still need it.

- **SQL functions:** `CREATE [OR REPLACE] FUNCTION ... LANGUAGE sql` with one or more SQL statements (including `INSERT`, `UPDATE`, `DELETE`, `MERGE`, modifying CTEs and `nextval`/`setval` in `VOLATILE` functions), returning one value or `void`, and `DROP FUNCTION`.
  They can be called wherever an expression is allowed in queries, views and data changes, may call themselves, read and modify tables (they see your own uncommitted changes)
  and be overloaded by argument types. Arguments are used by name or as `$1`. `IMMUTABLE`/`STABLE`/`VOLATILE` and `STRICT` work as in PostgreSQL (writing in non-`VOLATILE` functions fails with `0A000`). `SELECT` statements that call writing functions (directly, through wrappers, or through views) are detected automatically and run with a writer (or fail with `25006` in read-only transactions). New views `information_schema.routines` and `information_schema.parameters`.
- **PL/pgSQL functions:** `LANGUAGE plpgsql` with variables (`%TYPE`, `%ROWTYPE`, `record`, `CONSTANT`, `NOT NULL`), `IF`, `CASE`, `LOOP`, `WHILE`,
  `FOR` over numbers, queries and DML (`RETURNING`), `FOREACH`, `EXIT`/`CONTINUE`, `SELECT INTO [STRICT]`, `PERFORM`, `FOUND`, `GET DIAGNOSTICS ... ROW_COUNT`, `RAISE`, `ASSERT`, `RETURN`, data-modifying statements (`INSERT`, `UPDATE`, `DELETE`, `MERGE`, modifying CTEs, `RETURNING ... INTO [STRICT]`), and sequences (`nextval`/`setval` in `VOLATILE` functions). Syntax is checked by `CREATE FUNCTION`; tables and columns
  when the function runs, as in PostgreSQL. `RAISE NOTICE`, `INFO` and `WARNING` messages are delivered to JDBC as `SQLWarning` (`Statement`, `ResultSet` and `Connection.getWarnings()`), and errors from functions and triggers include `Where:` context with line numbers (also exposed via `PG_EXCEPTION_CONTEXT` in `GET STACKED DIAGNOSTICS`).
  `IF [NOT] EXISTS (SELECT ...)` plans are cached across loop iterations.
- **Function and PL/pgSQL recursion scales with the thread stack:** Jadeite measures the real remaining OS thread stack (macOS, Linux glibc/musl, Windows; falling back to the fixed limit if the OS cannot be queried) and fails with `54001` before running out of stack. Raising the Java thread stack (`-Xss`) allows deeper recursion.
- **Routine metadata in JDBC:** `DatabaseMetaData.getFunctions`, `getFunctionColumns`, `getProcedures` and `getProcedureColumns`.
- **Error handling, dynamic SQL and cursors in PL/pgSQL:** `EXCEPTION WHEN` blocks (by condition name, `SQLSTATE` or `OTHERS`) that undo the changes of the failed block, `SQLSTATE` and `SQLERRM`,
  `GET STACKED DIAGNOSTICS`, `RAISE` without arguments; `EXECUTE ... [INTO [STRICT]] [USING]`, also in `FOR` loops; cursors with `OPEN`, `FETCH`, `MOVE`, `CLOSE`, arguments and `SCROLL`; and schema changes
  (`CREATE`, `ALTER`, `DROP`, `TRUNCATE`, `REFRESH`, `REINDEX`) directly in the body. Changing a table that the running statement is using fails with `55006`.
- **`DO` blocks and procedures:** `DO $$ ... $$`, `CREATE [OR REPLACE] PROCEDURE`, `DROP PROCEDURE` and `CALL`. Outside an explicit transaction, a procedure or `DO` block may use `COMMIT` and `ROLLBACK` (`2D000` otherwise).
  From JDBC, use `prepareCall("{call p(?, ?)}")`, `prepareCall("{? = call f(?, ?)}")` (with `registerOutParameter`, `IN`/`OUT`/`INOUT`, `getXxx(int)` and `getXxx(String)`), or `prepareStatement("CALL p(?, ?)")`.
- **Triggers:** `CREATE [OR REPLACE] FUNCTION ... RETURNS trigger`, `CREATE [OR REPLACE] TRIGGER ... BEFORE|AFTER INSERT|UPDATE [OF cols]|DELETE [OR ...] ON table [FOR [EACH] ROW|STATEMENT] [WHEN (...)] EXECUTE FUNCTION|PROCEDURE func(args...)` (omitted `FOR` defaults to `FOR EACH STATEMENT`), `DROP TRIGGER [IF EXISTS] name ON table [CASCADE | RESTRICT]`, `ALTER TRIGGER ... RENAME TO`, and `ALTER TABLE [IF EXISTS] table ENABLE | DISABLE TRIGGER { name | ALL | USER }`. Supports `NEW`, `OLD`, `TG_*` (including 0-based `TG_ARGV`), modifying `NEW` before constraints/indexes/returning, `RETURN NULL` to skip a row, alphabetical firing order, row-by-row visibility across the same statement (including `INSERT ... ON CONFLICT`, `UPDATE`, `UPDATE ... FROM`, `DELETE`, `DELETE` without `WHERE`, `DELETE ... USING`, `MERGE`, updatable views with `CHECK OPTION`, and modifying CTEs), foreign-key cascades (`ON DELETE`/`ON UPDATE CASCADE`, `SET NULL`, `SET DEFAULT`) firing the row and statement triggers of the child table (`RETURN NULL` in a child `BEFORE` trigger re-checks the FK and fails with `23503`), a trigger recursion depth limit of 32 (`54001`), and `information_schema.triggers` / `triggered_update_columns`.
- **`INSTEAD OF` triggers on views:** make any view writable, for example one with a join. They work with `INSERT`, `UPDATE`, `DELETE`, `MERGE` and `RETURNING`, and also through a simple view on top of such a view.
  Views can have statement-level triggers too. `information_schema.views` reports `is_trigger_updatable`, `is_trigger_deletable` and `is_trigger_insertable_into`.
- **Constraint triggers:** `CREATE CONSTRAINT TRIGGER ... AFTER ... [DEFERRABLE [INITIALLY DEFERRED]]` can wait until the end of the transaction, so a rule may be broken between two statements. `SET CONSTRAINTS` controls them together with deferrable keys.
- **`TRUNCATE` triggers** and **transition tables:** `BEFORE` / `AFTER TRUNCATE`, and `REFERENCING OLD TABLE AS ... NEW TABLE AS ...`, which lets one trigger call read all rows changed by the statement.
- `RETURNS void` for SQL and PL/pgSQL functions.
- **Functions that return rows:** `RETURNS SETOF type`, `RETURNS TABLE (...)`, `RETURNS [SETOF] table_name` and several `OUT` parameters, in SQL and PL/pgSQL (`RETURN NEXT`, `RETURN QUERY`,
  `RETURN QUERY EXECUTE ... USING`). Use them in `FROM` (also `LATERAL` and `WITH ORDINALITY`); functions with one result column also in the select list.
- **Function parameters:** `OUT`, `INOUT`, `VARIADIC`, default values and named arguments (`f(a => 1)`) for your own functions and procedures.
  `CALL` of a procedure with `OUT` parameters returns one row with their values; in PL/pgSQL the values go into the variables passed as arguments.
- A table name as the type of a PL/pgSQL variable (`r item`), the same as `item%ROWTYPE`.
- **Your own functions in table definitions:** in `DEFAULT`, `CHECK`, index expressions and predicates (including GIN and HNSW), `ALTER COLUMN ... USING` and the `WHEN` condition of a trigger.
  Functions in indexes must be `IMMUTABLE` (`42P17`); functions in `DEFAULT` may change data, for example take the next number from a counter table. `DROP FUNCTION` reports what still uses the function (`2BP01`),
  and `CASCADE` removes those defaults, constraints, indexes and triggers. `CREATE OR REPLACE FUNCTION` rebuilds the indexes that use the function, so queries never read outdated index entries.
- If a trigger or function changes a row that the running statement is about to update or delete, the statement fails with `27000`, as in PostgreSQL.
- **Dollar-quoted strings:** `$$...$$` and `$tag$...$tag$`, also in Flyway scripts (a semicolon inside them does not end the statement).
- **`SIMILAR TO ... ESCAPE` and full `regexp_instr`:** custom escape characters (including `ESCAPE ''` and `for ''`) in `SIMILAR TO` / `NOT SIMILAR TO` and `substring(... for ...)`, matching PostgreSQL error codes (`22025` for invalid or trailing escape strings); unclosed `(?#...` regex comments run to end of pattern like PostgreSQL; and `regexp_instr` now supports all 7 PostgreSQL parameters (`endoption`, `flags`, `subexpr`).
- **Faster cached writes:** simple `INSERT ... VALUES (...)` now caches plans via `ChangeKind::Insert` with zero-copy `direct_row` and buffer-reusing index encoding (792,000/s vs SQLite 567,000/s in `jdbc/benchmark` — about 40% faster than SQLite, up from 523,000/s after allowing `VALUES` in reusable insert plans), single-row PK `UPDATE` reuses `BTree::get_with` leaf memoization and `ParamsOnly` without building `Cx` (1,034,000/s vs SQLite 903,000/s), and batches reuse `Prepared` handles and `Params` buffers.
- Function calls can be qualified with the schema: `public.f(1)`.

### Changed

- **File format 24** (stores functions and triggers). Older files open without conversion, but a file changed by 0.9.0 cannot be opened by 0.8.0 or earlier.
- **Wire protocol 22** (delivers `SQLWarning` notices and error `Where:` context across FFI, TCP server and JDBC). Upgrade server and clients together in server mode.
- Flyway `clean` also drops functions and procedures.

### Fixed

- Two simultaneous backups to the same file could write into each other's temporary file. The second one now fails.
- An error while creating the backup file now names the file.
- Deeply nested expressions need about half the stack per level while being parsed.
- A set-returning function with a volatile argument, such as `generate_series(1, (random() * 5)::int)`, used both in the select list and in `GROUP BY` or `ORDER BY` was evaluated twice.
- **Pre-release 0.9.0 audit fixes:** enforced parameter validation in cached/batch `Transaction::execute_prepared`, bypassed cached `describe` metadata in read-only autocommit connections when a function can become a writer, fixed `CallableStatement` `closeOnCompletion`, metadata (`getFunctions`/`getFunctionColumns`/`getParameterMetaData`), comment stripping and `commit`/`setAutoCommit(true)` warning chaining, hardened server backup path confinement against trailing-dot escapes, prevented Flyway from treating `$1`/`${var}` as dollar-quoted strings, and fixed trigger, deferred FK cascade, `MERGE`, regex `(?#...)` comment, and PL/pgSQL edge cases (including `MAX_TRIGGER_DEPTH` cap on deferred cascades, `InUse` guards, `EXECUTE ... USING` parameter types, and `COMMIT`/`ROLLBACK` cursor/clock resets).

## [0.8.0] – 2026-12-19

Focus: everyday SQL (collations, deferred constraints, more aggregates, set-returning functions in the select list), shrinking the database file, and speed.

**Upgrading from 0.7.0:** open the database with 0.8.0; no conversion is needed. The first schema change gives the file format 23, and 0.7.0 can no longer
open it, so make a backup first. Run `REINDEX` on HNSW indexes to benefit from the fix below; other indexes need nothing. `VACUUM` is optional and shrinks
the file. In server mode, upgrade the server and the clients together.

### Added

- **`VACUUM`:** compacts fragmented B+tree and HNSW pages and shrinks the database file on disk after deletes (`TRUNCATE false` skips shrinking); waits safely when an older MVCC reader still holds a snapshot, and is rejected inside explicit transaction blocks (`25001`).
- **`COLLATE`:** language-aware and case-insensitive text, as in PostgreSQL. `CREATE COLLATION` (provider `icu`, also
  `deterministic = false`), `DROP COLLATION [CASCADE]`, the built-in `"<language>-x-icu"`, `"unicode"` and `"C"` collations, and
  `COLLATE` on columns, expressions, index keys, `ORDER BY`, `ON CONFLICT` targets and `ALTER COLUMN ... TYPE`. A case-insensitive column
  works in primary keys, `UNIQUE`, foreign keys, joins, `GROUP BY`, `DISTINCT`, `LIKE` and arrays. `information_schema` lists collations.
- **`ALTER INDEX [IF EXISTS] ... RENAME TO`**, also for the index of a primary key or `UNIQUE` constraint (the constraint is renamed with it).
- **`DEFERRABLE` foreign keys and `UNIQUE` constraints**, as in PostgreSQL: `INITIALLY DEFERRED` or `SET CONSTRAINTS ... DEFERRED` moves the check
  to the end of the transaction, so rows can be inserted in any order and positions in a list can be swapped. A violation then comes from
  `commit` (`23503`, `23505`) and the transaction is rolled back. Also `ALTER TABLE ... ALTER CONSTRAINT`, the `DEFERRABILITY` column in JDBC metadata and the
  `deferrable` and `initiallyDeferred` attributes of `addForeignKeyConstraint` and `addUniqueConstraint` in Liquibase. A deferrable `PRIMARY KEY` is not supported (`0A000`).
- **`encode` and `decode`** with the formats `hex`, `base64`, `base64url`, `base32hex` and `escape`.
- **Named arguments:** `make_interval(days => 3)`, `jsonb_set(..., create_if_missing => false)` and other built-in functions whose parameters have
  names in PostgreSQL; the older `:=` works too.
- **Set-returning functions in the select list**, as in PostgreSQL: `SELECT id, unnest(tags) FROM posts`, also in `GROUP BY` and `ORDER BY`
  (`SELECT unnest(tags) AS tag, count(*) ... GROUP BY tag`), inside expressions, nested, and in a single-row `INSERT ... VALUES`. Functions
  with several result columns, such as `jsonb_each`, still work only in `FROM`.
- **Aggregates:** `string_agg` (on `text` and `bytea`), `json_agg`, `json_object_agg`, `FILTER (WHERE ...)` on aggregates
  (including aggregate window functions), and `ORDER BY` inside aggregates (enforcing `42P10` when `DISTINCT` and `ORDER BY`
  conflict; aggregate `ORDER BY` in window functions gives `0A000`).
- **Flyway 8.0** (Spring Boot 2.6): the Flyway plugin now also implements the identifier quoting that Flyway 8.0 requires
  (8.5 and later quote identifiers themselves). Verified with the RealWorld example app (Spring Boot 2.6, MyBatis) and JPetStore
  (MyBatis, Spring 5.3) on Java 17 and 25.

### Changed

- The file format is now 23. Files written by 0.7.0 and earlier open without conversion; the first schema change upgrades the file, and older
  versions can no longer open it.
- The native library is about 1.6 MB larger per platform (0.6 MB compressed), because it contains the ICU collation data.
- **Faster bulk inserts:** JDBC `executeBatch` sends a batch to the native library in one call (per 16 MiB of parameters) instead of one call per row, and the engine
  appends sequentially increasing keys to the rightmost leaf without walking down from the root. Inserting a million rows with two indexes is
  about 20% faster and closes most of the gap to SQLite.
- **Faster updates:** a write reuses the position of the cell that was just read (no second search in the leaf), a statement
  whose `SET` does not touch the primary key no longer recomputes the row key, and row encoding reuses one buffer across the statement.
  Updating by primary key is about 7% faster.
- **Faster updates and lookups by integer keys:** the position of an integer, date or timestamp primary key within a page is estimated from the first and last key
  instead of found by halving, and an update that no index, `CHECK` or foreign key depends on replaces the changed columns in the stored row
  without decoding the others. Updating by primary key is about 9% faster again, reading by primary key about 7%.
- **Faster short ranges with a join:** `... JOIN ... WHERE i.category_id = ? ORDER BY i.id LIMIT 20` is about 25% faster and now on par with SQLite.
  Rows found through an index are read without walking down from the root each time, a join no longer copies the left row when it has only one match,
  and the search for a better join order is skipped when the index already gives the requested order. Joins over many rows are up to 10% faster.
- **Less per-call overhead in JDBC:** the native library reuses per-thread reply buffers, a connection remembers the description of the last
  statement, and consecutive statements share one interrupt handle (an open result still gets its own, so `Statement.cancel()` targets
  the right statement).
- The JDBC protocol version is now 21 (batch execution as a single native call). The driver and the native library ship together; in server
  mode, upgrade the server and the clients together.
- **HNSW maintenance is slower**, the price of the fix below: building an index takes about 15% longer on clustered vectors and up to 2.4 times as long on
  uniformly random ones, where inserts are also up to 2.4 times slower and searches about 15% slower. Deletes are 2.5 to 11 times slower.

### Fixed

- **HNSW:** a small group of identical or nearly identical vectors far from all others could become unreachable after `CREATE INDEX`, `REINDEX` or
  deletes, so a search near them returned other rows. An edge of the graph is now removed only when another path remains. Recall on clustered data
  also improved (from 0.86 to 0.99 with the default `hnsw.ef_search` in our test). Run `REINDEX` on existing HNSW indexes to benefit.
- Writing to a damaged HNSW index whose tree number is zero could crash with an internal error (`XX000`) instead of reporting the corruption.

## [0.7.0] – 2026-12-18

Focus: Java 17 and Spring Boot 2.7 and 3, row-level locks, the complete `jsonpath` language, smaller indexes and faster commits.

**Upgrading from 0.6.0:** open the database with 0.7.0; no conversion is needed. The first change gives the file format 22, and 0.6.0 can no longer
open it, so make a backup first. `REINDEX DATABASE` is optional and shrinks the existing indexes. In server mode, upgrade the server and the clients
together.

### Added

- **Java 17 and 21**: the JDBC driver and its Hibernate, Flyway and Liquibase integrations now run on Java 17 and later; before, they needed
  Java 22. The same JAR uses JNI on Java 17 to 21 and, as before, the Foreign Function & Memory API on Java 22 and later. A JNI call costs about
  0.07 µs more, so a read by primary key takes about 15% longer; large results are equally fast.
- **Spring Boot 2.7** on Java 17 and later: Hibernate 5.6 (a separate dialect, `JadeiteHibernate5Dialect`, chosen automatically), Flyway 8.5, 9 and
  10, and Liquibase 4.9. A bulk HQL `update` or `delete` of entities with joined inheritance also works there.
- **`WITH` before `INSERT`, `UPDATE`, `DELETE` and `MERGE`**, for example
  `WITH old AS (DELETE FROM orders WHERE ... RETURNING *) INSERT INTO archive SELECT * FROM old`. `WITH RECURSIVE` works too.
  As in PostgreSQL, every part reads the state before the statement, the reported row count is that of the main statement, and
  a data-modifying CTE that the main statement does not read runs after it.
- **`MERGE` inside `WITH`**: `WITH m AS (MERGE ... RETURNING merge_action(), ...) ...`. A row that another part of the statement
  has already changed gives `21000`.
- `WITH RECURSIVE` lists may contain data-modifying statements that do not refer to themselves.
- JDBC: generated keys also work for `INSERT`, `UPDATE` and `DELETE` after a `WITH` list.
- **The complete PostgreSQL 19 `jsonpath` language:**
    - level bounds for recursive descent: `.**{2}`, `.**{1 to 3}`, `.**{last}`;
    - item methods `.bigint()`, `.integer()`, `.decimal(precision, scale)`, `.lower()`, `.upper()`, `.initcap()`, `.ltrim()`, `.rtrim()`,
      `.btrim()`, `.replace()` and `.split_part()`; `.boolean()` also accepts numbers and all spellings of a boolean;
    - subscript lists (`$[0, 2 to last]`), the `like_regex` flags `s`, `m` and `q`, hexadecimal, octal and binary numbers, `1_000`, `.5`,
      keys with non-ASCII letters (`$.żółć`), comments, and the escapes `\v` and `\xHH`.
- **Row comparisons**: `(a, b) = (1, 2)`, `(a, b) IN ((1, 2), (3, 4))`, `(a, b) IN (SELECT x, y ...)`, `(a, b) > ($1, $2)` for keyset
  pagination, `ROW(...)`, `IS [NOT] NULL`, `IS [NOT] DISTINCT FROM`, `ANY` and `ALL`, with the NULL rules of PostgreSQL. They use the primary
  key and indexes. Hibernate sends them for entities with a composite key.
- Conditions such as `id = 1 OR id = 2`, where every part names a complete primary key, now read those rows directly.
- **Liquibase 4** (Spring Boot 3): the plugin now works with Liquibase 4.31 and later as well as Liquibase 5.
- `DROP SEQUENCE ... CASCADE`, which also removes the column defaults that use the sequence.
- **Row-level locks for `SELECT ... FOR UPDATE`** in JDBC transactions (READ COMMITTED, the default): `FOR UPDATE`, `FOR NO KEY UPDATE`,
  `FOR SHARE` and `FOR KEY SHARE` lock the selected rows until commit or rollback, with the conflict rules of PostgreSQL, instead of the whole
  database. Other connections keep writing other rows, `SKIP LOCKED` skips locked rows (so several workers can share a job queue), `NOWAIT`
  fails only on a locked row, `ROLLBACK TO SAVEPOINT` releases the locks taken after the savepoint, and transactions waiting for each other get
  `40P01` (deadlock detected). An application that holds a lock on one connection and writes through another, as Keycloak does during its
  migrations, no longer waits for itself. Writes, foreign-key checks, `TRUNCATE` and `ALTER TABLE` wait for the locks they conflict with.
  Rows of a table without a primary key, of a view or of a subquery, and more than 10,000 rows in one transaction, still lock the whole database.
- **`SET synchronous_commit`**: with `off`, commits of the session (or, with `SET LOCAL`, of one transaction) do not wait for the disk. After a
  power failure the latest of them may be missing, but the database is never corrupt. A later commit that waits also makes the earlier ones
  durable. `on`, `local`, `remote_write` and `remote_apply` all wait, even in a database opened with `sync=normal`. The default follows `sync`.
- **A row compared with a subquery**: `(a, b) = (SELECT x, y ...)`, also with `<>`, `<`, `<=`, `>`, `>=` and `BETWEEN`. No row gives NULL, and more than one
  row gives `21000`.
- JDBC: `Connection.prepareCall` runs plain SQL like `prepareStatement`. `{call ...}`, output parameters and named parameters remain
  unsupported (`0A000`).
- JDBC: `setObject(i, value, Types.OTHER)` leaves the choice of the SQL type to the statement, like pgjdbc. Libraries such as
  hypersistence-utils write `jsonb` this way; text also works for `uuid`, `interval`, arrays and other types.
- **`REINDEX`** for an index, a table, the schema or the whole database (`REINDEX INDEX | TABLE | SCHEMA | DATABASE`, also with `CONCURRENTLY`). It
  rebuilds the indexes from the table rows, which gives indexes from older versions the new short keys, including those of `UNIQUE` constraints.
- `ALTER TABLE ... ALTER COLUMN` for identity columns: `RESTART [WITH n]`, `SET GENERATED ALWAYS | BY DEFAULT` and `SET INCREMENT BY n`.
- Regular expressions: the newline modes `p`, `m` and `s`, both as flags of the `regexp_*` functions and inside the pattern (`(?p)`).

### Changed

- A transaction that starts writing while another transaction has held row locks for less than a second waits up to that second for it to
  finish. This keeps the common "lock a row, then change it" pattern free of deadlocks while only one transaction writes at a time.
- `SELECT ... FOR UPDATE NOWAIT` in autocommit mode reports `could not obtain lock on row in relation "t"` when the row is locked.
- The native library uses the `mimalloc` allocator on macOS and Alpine Linux (musl), where the system allocator slows down with many
  threads. On macOS, primary-key reads from 8 threads are about 1.9 times faster and bulk inserts 16% faster; on Alpine the reads are 3.5 to
  4 times faster and bulk inserts 25% faster. Other platforms keep the system allocator.
- `jsonpath` filters run 25–30% faster.
- **Faster small commits** with `sync=normal` or `synchronous_commit = off`: about 2.4 times for one `INSERT` per commit into a 200 MiB database. Updates of many random
  rows are about 20% faster. The write-ahead log is now moved into the database file when it has grown to the size of the database (at least 16 MiB
  as before, at most 128 MiB), so the `-wal` file of a large database can be larger than before. In-memory databases and databases with a WAL
  archive still use 16 MiB.
- **Faster key lookups**: searching a page skips the bytes that the neighboring keys share. Lookups in a text index are about 10% faster, other
  operations 2–5%.
- **Smaller indexes**: whole numbers, dates and times in a B-tree index take 1 to 9 bytes instead of 9, and an index no longer repeats primary-key columns
  it already contains. An index on `(category_id, id)` with one million rows shrinks from 60 to 22 MiB, and an index on a short text from 52 to 33 MiB.
  Deletes by primary key are about 35% faster, lookups in a text index 10%, and bulk inserts 5%. This needs the new **file format 22**. Databases from older versions open without conversion, and their indexes keep working as they are. New indexes use the
  short form, and so do all indexes of a table that `ALTER TABLE` rewrites; to shrink the old ones, run `REINDEX DATABASE`. The first change written by
  0.7.0 gives the file the new format number, and Jadeite 0.6.0 and earlier can no longer open it.
- Joins with `ORDER BY ... LIMIT` are planned faster; a short range with a join runs about 10% faster.

### Fixed

- **`java.sql.Timestamp` and `java.sql.Date` in `timestamptz` columns**: the driver sent the local time of the JVM, so outside UTC the stored
  instant was shifted by the offset of the JVM's zone, and comparisons with such a parameter used the shifted value. Now the instant is kept, as in
  pgjdbc. `timestamp` columns still get the local time. **Upgrading:** values stored this way by earlier versions stay shifted and
  must be corrected by the application. `OffsetDateTime`, `Instant` and JVMs running in UTC were not affected, nor was Hibernate 6 and later, which
  does not use `Timestamp` for these columns.
- **Spring Boot 3 works**: the Hibernate dialect failed to load with Hibernate 6 (`NoClassDefFoundError: H2DurationIntervalSecondJdbcType`).
  Hibernate 6.6 and 7, Flyway 11 and later, and Liquibase 4 and 5 are now tested.
- Inserting into a damaged HNSW index page could crash with an internal error (`XX000`) instead of reporting the corruption.
- Liquibase 4 no longer fails to start, for any database, when the driver JAR is on the class path.
- `DatabaseMetaData.getColumns` reports a `numeric` column without a precision with `COLUMN_SIZE` 0, like pgjdbc. It used to report 1000, so
  Liquibase `generateChangelog` described the column as `numeric(1000)`, which has no decimal places.
- The list of allowed values in the error for a wrong `hnsw.iterative_scan` is now a hint, not a detail, as in PostgreSQL.
- `jsonpath` results that differed from PostgreSQL:
    - with `silent`, the result keeps everything found before the error, and `jsonb_path_exists` and `@?` stop at the first item in `lax` mode;
    - `lax` mode unwraps arrays by one level only, so `$.a` no longer finds keys in arrays inside arrays;
    - in `strict` mode, one item that cannot be compared makes the whole condition unknown, but missing keys after `.**` are not errors;
    - in `like_regex`, `.` no longer matches a newline unless the `s` flag is given;
    - `null <= null` and `null >= null` are true;
    - `.double()` keeps all digits of a number, and `.double()`, `.number()`, `.boolean()` and `.string()` report `22036` for a wrong type;
    - `@` outside a filter, `last` outside a subscript, a condition used as a value and an invalid `like_regex` pattern are errors as soon as
      the path is read.
    - An expression index on a `jsonb_path_*` function whose results change because of these fixes must be recreated (`DROP INDEX`, `CREATE INDEX`).

## [0.6.0] – 2026-12-18

Focus: PostgreSQL features that applications ask for (upsert, `MERGE`, time zones), a more complete JDBC driver, and speed.

### Added

- **`INSERT ... ON CONFLICT` (upsert)** with PostgreSQL semantics:
    - `ON CONFLICT DO NOTHING` (with or without a conflict target), `ON CONFLICT (column | (expression), ...) [WHERE predicate]`,
      and `ON CONFLICT ON CONSTRAINT name` (matching primary key and `UNIQUE` constraints, rejecting plain unique indexes with `42704`).
    - `DO UPDATE SET ... [WHERE condition]` with `EXCLUDED.*`, table aliases (`INSERT INTO t AS x`), array element assignments,
      `DEFAULT`, subqueries, `RETURNING`, updatable views (including `WHERE` and `WITH CHECK OPTION`), and foreign-key cascades/checks.
    - Matches PostgreSQL error codes: `42P10` (no matching unique constraint), `21000` (cannot affect row a second time in the same command),
      `42702` (ambiguous column reference between target and `EXCLUDED`), `42601` (`DO UPDATE` without target), `23502`/`23514` checked before conflict detection.
- **`MERGE` (PostgreSQL 17+ semantics)**:
    - `MERGE INTO target [AS alias] USING source ON condition` with `WHEN MATCHED`, `WHEN NOT MATCHED [BY TARGET]`,
      and `WHEN NOT MATCHED BY SOURCE`, supporting `UPDATE SET ...` (including array element assignments and `DEFAULT`),
      `DELETE`, `INSERT [ (cols) ] [ OVERRIDING SYSTEM VALUE ] { VALUES (...) | DEFAULT VALUES }`, and `DO NOTHING`.
    - `RETURNING` with target/source columns and `merge_action()` (`'INSERT'`, `'UPDATE'`, `'DELETE'`; `42601` outside `MERGE ... RETURNING`);
      `RETURNING *` lists the source columns first, as in PostgreSQL.
    - Enforces `21000` when more than one source row modifies the same target row, supports updatable views (`WHERE` and `WITH CHECK OPTION`)
      and foreign-key checks/cascades, and hash-indexes simple equality `ON` joins.
- **Data-modifying `WITH` (common table expressions)** with PostgreSQL semantics:
    - `WITH d AS (INSERT / UPDATE / DELETE ... RETURNING ...) SELECT ...` — the modifying statements run once, in declaration
      order, and their `RETURNING` rows become the CTE's rows. All parts of the statement (the CTEs and the main query) read the
      pre-statement snapshot, so the modifications are invisible to reads within the statement but are committed with it.
    - A modifying statement can read the CTEs listed before it, for example
      `WITH moved AS (DELETE ... RETURNING *), saved AS (INSERT INTO archive SELECT * FROM moved) SELECT count(*) FROM moved`.
    - When several of them change the same row, only the first change takes effect and the others skip the row. Foreign keys are
      checked after all of them, so their order does not matter (`DELETE` of a parent before its children works).
    - A modifying CTE without `RETURNING` still executes but cannot be referenced (`0A000`); referencing it is the only error.
    - `WITH RECURSIVE` containing a data-modifying statement is rejected (`42P19`); data-modifying CTEs are allowed only at the
      top level (`0A000`) and require a writing transaction (`25006` in a read-only one).
    - Not supported yet: `MERGE` inside `WITH`, and `WITH ... INSERT/UPDATE/DELETE` as the main (non-`SELECT`) statement.
- **`NATURAL JOIN`** (`NATURAL [INNER | LEFT [OUTER] | RIGHT [OUTER] | FULL [OUTER]] JOIN`): joins on all columns the two
  sides have in common, merging them in the output like `USING` (common columns first); with no common columns it is a
  cross join. Specifying `ON` or `USING` with `NATURAL` is a syntax error (`42601`), and an ambiguous common column gives `42702`.
- **Window frames `RANGE` and `GROUPS`** (in addition to `ROWS`): `RANGE BETWEEN offset PRECEDING/FOLLOWING` selects rows by
  ORDER BY value (a number for numeric columns, an interval for date and time columns, other types give `0A000`; requires exactly
  one ORDER BY column, `42P20` otherwise), and `GROUPS` counts peer groups of equal ORDER BY values. Both support `UNBOUNDED`/`CURRENT ROW`/offset edges,
  ascending and descending order, and NULL peer groups; negative offsets give `22013`.
- **Exact math on `numeric`**: `sqrt`, `exp`, `ln`, `log` / `log10`, `power` / `pow` and the two-argument `log(base, x)` now
  accept `numeric` and return `numeric`, with PostgreSQL's result scale (at least 16 significant digits, at most 1000 decimal
  places) and error codes (`2201E`, `2201F`, `22003`, `22012`). Mixed `numeric` and floating-point arguments of `power` are
  computed in `double precision`. Previously these calls gave `0A000`.
- **Operators `^` (power), `|/` (square root) and `||/` (cube root)** with PostgreSQL's precedence (`^` is left-associative and
  binds tighter than `*`, but weaker than unary minus: `-2 ^ 2` is `4`).
- **`width_bucket`**: with bounds and a bucket count (on `double precision` or exactly on `numeric`) and with an array of
  thresholds of any sortable type.
- **`to_char(interval, text)`** with PostgreSQL's rules: hours are not limited to 24, negative fields keep their sign, and
  patterns tied to a calendar date (`Day`, `Month`, `AD`, `TZ`, ...) give `22007`.
- `to_char` of datetimes: the patterns `FF1`–`FF6`, `SSSSS`, `IYY`, `AD`/`BC`, `TZH`, `TZM`, the `TM` prefix and the (ignored, as in
  PostgreSQL) `SP` suffix.
- `to_timestamp` and `to_date`: the patterns `FF1`–`FF6` (the result is rounded to that precision), `SSSSS`, `IYY`, `AD`/`BC`, `TZH`,
  `TZM`, `WW`, `W`, the `TM` prefix and the `SP` suffix.
- **Time zones:** `AT TIME ZONE` (and `AT LOCAL`, `timezone()`) with IANA names (`Europe/Warsaw`), abbreviations, POSIX specifications and
  intervals; a zone argument in `date_trunc` and `generate_series`; and `date_add` / `date_subtract`. The IANA data (2026f) is built into
  the library through the new dependency `jiff-tzdb`, so it does not depend on the operating system.
- **Time zones on input:** names and abbreviations in `timestamptz` literals (`'2024-07-01 12:00 Europe/Warsaw'`), and all 195 abbreviations
  from PostgreSQL's default list in `to_timestamp` (pattern `TZ`), including those whose offset depends on the date, such as `MSK`.
- **Session time zone:** `SET [SESSION | LOCAL] TIME ZONE` (or `SET timezone TO ...`), `SHOW` and `RESET`. The zone applies to `timestamptz`
  text and literals without an offset, casts and comparisons between `timestamptz` and `timestamp` / `date`, date arithmetic, `extract`,
  `date_trunc`, `to_char`, `to_timestamp` and JSON, as in PostgreSQL. The default is UTC on every machine; the driver does not send the JVM's
  time zone, unlike pgjdbc. Offsets are limited to 18 hours.
    - In JDBC, `getString` and `LocalDateTime` follow the session zone. `OffsetDateTime`, `Instant` and `Timestamp` are the same in every zone.
    - A view, `CHECK`, `DEFAULT` or index expression that contains a literal depending on the session zone
      (`timestamptz '2024-07-01 12:00'`) is rejected with `0A000` outside UTC; write the offset in the literal.
- **Dates and times in SQL/JSON path:** the item methods `.datetime()`, `.datetime("template")`, `.date()`, `.time()`, `.time_tz()`,
  `.timestamp()` and `.timestamp_tz()` (the last four with an optional precision), and comparisons between their results, for example
  `$.events[*] ? (@.at.datetime() >= "2026-01-01".datetime())`.
    - Conversions and comparisons that need the session time zone work only in the new functions `jsonb_path_exists_tz`,
      `jsonb_path_match_tz`, `jsonb_path_query_tz`, `jsonb_path_query_first_tz` and `jsonb_path_query_array_tz`. Elsewhere they give
      `0A000`, even with `silent`, as in PostgreSQL.
    - The `_tz` functions cannot be used in an index (`42P17`). An index on one of the other functions whose path uses these methods is
      allowed, but only sessions in UTC use it.
- **JDBC: `Statement.cancel()` and `Statement.setQueryTimeout()`**, embedded and over TCP. A stopped statement gives `57014`, as in
  PostgreSQL; a timeout throws `SQLTimeoutException`. The statement has no effect, and a transaction needs a `rollback()` (or
  `ROLLBACK TO SAVEPOINT`) afterwards.
    - The timeout covers the time the engine works on the statement: waiting for another writer, execution and reading the result, but
      not the time the application spends between rows. In a batch it applies to each statement; `cancel()` stops the whole batch.
    - `cancel()` also stops a statement whose result has not been read to the end. Over TCP it uses a short separate connection,
      which the server accepts even at its connection limit.
- **JDBC: `PreparedStatement.getParameterMetaData()`**, embedded and over TCP. Parameter types are derived from the statement without
  running it, following PostgreSQL's rules (`INSERT` and `UPDATE` values take the column type, comparisons the type of the other side). A
  parameter that already has a value reports the type of that value; one without any context is `text`. Describing a statement never
  waits for a writing transaction.
- **JDBC: `PreparedStatement.getMetaData()`** describes the result columns before the statement is executed (it used to return `null`). It
  is still `null` for statements that return no rows.
- **JDBC: `Blob` and `Clob`**: `getBlob` on `bytea` columns, `getClob` / `getNClob` on text, `createBlob` / `createClob` / `createNClob`,
  and `getObject` / `setObject` with these types. They are in-memory copies: changing one does not change the row until it is passed to
  `setBlob` / `setClob` in an `UPDATE`. `getBlob` on a column other than `bytea`, and `getClob` on `bytea`, give `22003`.
- **JDBC: `JadeiteConnection.stopKeepAlive()`** ends `keepAlive=true` of a named in-memory database, embedded and over TCP. Open
  connections keep working, and the database is removed when the last one closes. A new connection with `keepAlive=true` turns it on again.
- **Faster `ORDER BY ... LIMIT` over joins**: when the `ORDER BY` columns come from one table and an index gives their order, rows are read in that
  order and the query stops after `LIMIT` rows instead of joining and sorting all of them (35 times faster for 20 of 1,000 matching rows).
- **Faster joins and aggregates**: queries read only the columns they use, joins remember the rows found for repeated keys, and the planner
  estimates how many rows share a key when the other side of the join is unique. A join of 1,000,000 rows with 1,000 categories and
  `GROUP BY` is 3.6 times faster, `GROUP BY` alone 1.7 times.

### Changed

- `Statement.setQueryTimeout()` used to be accepted and ignored. Timeouts already set in an application or framework now take effect.
- `Connection.abort()` and stopping the server no longer wait for running statements; they stop them.
- **Faster `UPDATE` by key**: about 1.4 times through JDBC. Simple `UPDATE` and `DELETE` statements on a table now reuse their plan like
  `SELECT` does, a changed row is written straight to the page it was read from, and indexes that do not use the changed columns are skipped.
- **Faster reads from many threads**: about 2.2 times for a primary key lookup on 8 threads through JDBC, and about 1.3 times on one
  thread. Threads no longer share locks and counters that changed with every query, results need fewer memory allocations, and plain
  columns are moved into the result instead of copied, which also makes full scans faster.
- **Faster large transactions that change random rows**: `DELETE` by key is about 1.3 times faster through JDBC, and inserting keys in random order
  about 1.2 times in the engine. When a transaction outgrows the page cache, the writer moves a quarter of its pages to the WAL instead
  of all of them, and keeps them in the shared cache instead of reading them back from the file.
- `CREATE INDEX` on an expression that depends on the session time zone, such as `(ts::date)` on a `timestamptz` column, now gives `42P17`, as in
  PostgreSQL. Use `((ts AT TIME ZONE 'UTC')::date)`. Existing indexes of this kind keep working, but only sessions in UTC use them.
- The Rust↔Java protocol is version 18. In server mode, upgrade the client and the server together.

### Fixed

- `trunc(x, n)` on a column with a declared precision, such as `numeric(10,2)`, failed with `42883`.
- `to_char` of datetimes: `FM` now affects only the pattern that follows it (`FMDD MM` gives `5 03`, not `5 3`), `TH` only the one before
  it, patterns in mixed case such as `Hh24` are literal text, `\"` is a literal quote, and an empty pattern gives NULL.
  If an index uses `to_char(timestamp, ...)` with such a pattern, drop and recreate it after upgrading from 0.5.0.
- `to_timestamp` and `to_date` now read their input by PostgreSQL's rules. Some results were silently wrong:
    - fractions: `.5` with `MS` or `US` is half a second (it was read as 5 ms or 5 µs);
    - a year longer than its pattern is read whole (`12345-01-02` with `YYYY-MM-DD` gave the year 1234);
    - `WW` and `W` were ignored; `Y`, `YYY` and `I` now pick the year nearest to 2020 (`5` with `Y` is 2005);
    - input shorter than the pattern is accepted, the missing fields keep their defaults (it gave `22007`);
    - mixing ISO week and Gregorian fields, conflicting values and hours outside 1–12 with `HH12` give `22007`.
- `to_char(time, ...)` accepts date patterns, treating the time as an interval, as PostgreSQL does; it used to give `0A000`.
- A result column of the unary `~` operator without an alias is now named `?column?`, as in PostgreSQL.
- A damaged table catalog could cause a panic instead of a corruption error when all tables are listed.
- Subqueries in the `WHERE` of a view with `CHECK OPTION` saw rows already written by the same statement. They now read the state
  before the statement, as in PostgreSQL.

## [0.5.0] – 2026-12-15

Focus: server hardening, SQL gaps, performance (in that order).

### Added

- **Server hardening.**
    - Connection limit: `--max-connections` / `setMaxConnections` (default 100); excess clients get `53300` asynchronously
      without stalling the accept loop.
    - Frames are read incrementally on both sides (with a 16 KiB pre-auth handshake frame cap and wall-clock deadline) —
      a declared length no longer allocates memory before the bytes arrive, and wire/result-set decoders bounds-check
      lengths before allocating.
    - Per-connection handle and cursor ownership checks prevent one TCP client from using or closing another client's
      database connections or cursors (`08003` / `24000`).
    - TCP keepalive on both sides; client `socketTimeout` URL key (milliseconds, 0 = no limit, as in pgjdbc;
      expiry gives `08006` and closes the connection; connect/TLS/protocol handshakes use a bounded timeout).
    - Failed server passwords delay subsequent handshakes from the same address (250 ms exponential backoff, 5 s cap,
      reset on success or 60 s of quiet, bounded table size).
    - Path confinement resolves the real path of the deepest existing ancestor (including `-wal` sidecars), so a symlink
      inside the server directory cannot point database, backup or WAL-archive paths outside it.
- **`UPDATE ... FROM` and `DELETE ... USING`**, with PostgreSQL semantics: the target joins the sources, each target
  row changes at most once (with several matching rows the choice is arbitrary), `RETURNING` can read source columns,
  updatable views work, and a non-`LATERAL` reference to the target inside a source gives PostgreSQL's
  `invalid reference to FROM-clause entry` error with its hint.
- **Formatting functions**: `to_char` (timestamps, dates, times and numbers), `to_date`, `to_timestamp` (text pattern
  and epoch seconds) and `format` (`%s`, `%I`, `%L`, positional `%n$`, width and `%%`).
    - Datetime patterns: `YYYY`, `Y,YYY`, `YYY`, `YY`, `Y`, ISO (`IYYY`, `IY`, `IW`, `ID`, `IDDD`), `MM`, `MON`/`Mon`/`mon`,
      `MONTH`/`Month`/`month`, `RM`/`rm`, `DD`, `DDD`, `DY`, `DAY`, `D`, `W`, `WW`, `Q`, `CC`, `J`, `HH`/`HH12`/`HH24`,
      `MI`, `SS`, `MS`, `US`, `SSSS`, `AM`/`PM` (also with dots), `TZ`, `OF`, fill mode `FM`, ordinals `TH`,
      quoted literals and backslash escapes; input parsing also `FX` (exact literals). `YY`/`Y` in input patterns
      use the current year (pivot 00–69 → 2000–2069, 70–99 → 1970–1999), as in PostgreSQL.
    - Number patterns: `9`, `0`, `B`, `S`, `MI`, `PR`, `V`, `RN`/`rn`, `EEEE`, `.`/`D`, `,`/`G`, `FM`, quoted literals.
    - Not supported yet (clear `0A000`): `to_char(interval, ...)` and the `SP` suffix. Without a year in the pattern
      PostgreSQL yields a BC date; Jadeite has no BC years and gives `22008` (recorded in `format.differences`).
    - Checked against a real PostgreSQL: ~160 expressions in `tests/data/postgres/format.sql` (CI job `postgres`).
- **`LATERAL` before a subquery in FROM**: the subquery sees the tables to its left and is re-evaluated for each left
  row (as set-returning functions already were). Works with comma joins and `LEFT JOIN ... ON true`; a referencing
  `RIGHT`/`FULL JOIN` gives PostgreSQL's `42P10` with its hint. A `LATERAL` subquery referring to an outer query
  beyond its own FROM gives a clear `0A000` for now.
- **Index `ASC`/`DESC` and `NULLS FIRST`/`NULLS LAST` per key column** (file format 20), with PostgreSQL defaults
  (`ASC` → `NULLS LAST`, `DESC` → `NULLS FIRST`). The planner matches `ORDER BY` to the index direction, forward or
  backward, including mixed `ASC`/`DESC` indexes; equality and range probes use the encoded direction. Unique
  indexes and foreign keys work with `DESC` key columns. GIN and HNSW give a clear `0A000` for these options.
- **Index `INCLUDE` columns** (btree only): stored in the index entry, not in the key — uniqueness applies to the
  key columns only. `DatabaseMetaData.getIndexInfo` reports `ASC_OR_DESC` (`A`/`D`) per key column; `INCLUDE`
  columns are not key columns and are not listed (as in pgjdbc). The Rust↔Java protocol is version 13.
- **Regular expression operators `~`, `~*`, `!~`, `!~*`** on text, with a from-scratch ARE engine matching
  PostgreSQL semantics: leftmost-longest match, greedy/lazy quantifiers, character classes with POSIX
  `[:alpha:]` classes, anchors, word boundaries (`\m`, `\M`, `\y`, `\Y`), escapes (`\d`, `\s`, `\w`, ...),
  backreferences `\1`–`\9`, lookahead `(?=...)`/`(?!...)`, embedded options `(?i)`, `(?n)`, `(?q)`, `(?x)`, `(?w)`
  and the `***:` literal prefix. Invalid patterns give `2201B`. Lookbehind `(?<=...)`/`(?<!...)` and `(?#comments)`
  are supported (PostgreSQL 19). The matcher is backtracking with step/recursion limits (`54000` on pathological
  patterns); results match PostgreSQL.
- **Regular expression functions**: `regexp_replace` (with `\1`–`\9`, `\&`, `\\` in the replacement and the `g`
  flag), `regexp_match`, `regexp_matches` and `regexp_split_to_table` (set-returning, in `FROM`, with
  `WITH ORDINALITY` and lateral references), `regexp_split_to_array`, plus the PostgreSQL 15 additions
  `regexp_count`, `regexp_instr`, `regexp_like`, `regexp_substr`. Flags `i`, `g`, `c`, `n`, `x`, `w`, `q`
  (invalid flag → `22023`; `g` only for `regexp_replace`/`regexp_matches`). `substring(x FROM pattern)` and
  `substring(x, pattern)` extract the first match (or first capture); `substring(... FOR escape)` and
  `SIMILAR TO` work via SQL:2003 regular expressions translated to AREs.
  Verified against PostgreSQL 19 in CI: lookbehind `(?<=...)`/`(?<!...)` and `(?#comments)` are supported,
  replacement escapes behave as in PostgreSQL (unknown escapes stay literal, missing groups expand to empty).
- **SQL/JSON path (`jsonpath` type, file format 21)** with the `@?` and `@@` operators and the functions
  `jsonb_path_exists`, `jsonb_path_match`, `jsonb_path_query_first`, `jsonb_path_query_array` and
  `jsonb_path_query` (set-returning, in `FROM`). Paths support `lax`/`strict` modes, `$`/`@`, member and wildcard
  accessors (`.key`, `.*`), array subscripts and ranges (`[0]`, `[1 to last]`, `[*]`), recursive descent `.**`,
  filters `? (...)`, variables `$name`, `last`, arithmetic, comparisons, `&&`/`||`/`!`, `exists(...)`,
  `is unknown`, `starts with`, `like_regex ... flag "i"` and the methods `.type()`, `.size()`, `.double()`,
  `.floor()`, `.ceiling()`, `.abs()`, `.boolean()`, `.string()`, `.number()`, `.keyvalue()`. Predicates use
  PostgreSQL's existence semantics with three-valued logic; `jsonb_path_match` expects a single boolean result
  (`22038` otherwise, or `NULL` with `silent = true`), while `@@` always runs with `silent = true` as in PostgreSQL.
  `!` and `is unknown` apply to a parenthesized predicate, as in
  PostgreSQL. `jsonpath` values are stored and printed in canonical form (member keys and variable names always
  double-quoted, filters as `?(...)`, arithmetic wrapped in parentheses). Syntax errors give `42601` (empty input
  `22P02`); a missing variable is a hard `42704` even in `silent` mode. The Rust↔Java protocol is version 13.
  Checked against PostgreSQL 19 in CI (`tests/data/postgres/jsonpath.sql`). Not supported yet: `.**{n}` level bounds
  and the datetime methods (`.datetime()`, `.date()`, ...).

### Changed

- **Faster reads (overflow chains, point lookups and joins).**
    - Large-value overflow chains and online backups now read directly into a stack buffer bypassing the shared page
      cache (and commits no longer insert overflow pages into the cache): ~65% faster 64 KiB reads, ~26–33% faster
      uncached 64 KiB reads, and hot B-tree pages are no longer evicted by large values.
    - Point lookups (`BTree::get`) descend without allocating a path vector, avoid re-reading the leaf, skip
      `Arc::clone`/`Arc::drop` on cache hits (`PageCache::with_page`), and register/unregister current snapshots
      without `BTreeMap` allocations: ~12% faster single-threaded and ~21% faster 8-thread random reads.
    - Long-lived read and write views lazily enable a small 256-slot direct-mapped cache for internal B-tree nodes,
      speeding up primary-key joins by ~7%.
- **Zero-copy B-tree scans and SQL cursors.**
    - Range iterators (`Scan`) now read individual cells directly from leaf and internal pages instead of decoding whole
      nodes into heap vectors, and pass inline key/value slices directly to SQL row decoders, index target extraction
      (with a stack buffer for row keys up to 64 B) and GIN lookups: ~174% faster expression-index lookups, ~161% faster
      multi-term GIN `AND` queries, ~45–52% faster short index range / `ORDER BY ... LIMIT 20` scans, ~25% faster filtered
      full table scans, ~17% faster `GROUP BY`, ~14% faster brute-force vector KNN scans, and ~3–5% faster raw KV scans.
- **Faster bulk writes, batched checkpoint I/O and higher auto-checkpoint threshold.**
    - Large transactions without WAL archiving (`wal_archive = None`) and without prior spilling now write newly
      allocated pages (≥ 256 pages) once directly to the database file + `fsync` before committing the header and
      modified older pages through the WAL, avoiding writing bulk data twice.
    - Checkpoints and crash recovery now coalesce contiguous database writes and sequential WAL reads into ~1 MiB
      batches (`DbWriter`/`WalReader`, without read amplification on random WAL offsets), incrementally prune
      checkpointed MVCC version entries even when an older reader delays WAL reset, and promote cached WAL pages to
      base `(id, 0)` entries (`PageCache::replace`) so the page cache stays warm after checkpoints.
    - Transaction spilling (`spill_some`) keeps hot internal B-tree nodes in memory (and spills write-once overflow
      pages first), and the auto-checkpoint threshold increased from 1,000 (~4 MiB) to 4,096 frames (~16 MiB):
      ~143% faster `SyncMode::Normal` autocommit, ~105–110% faster large-value bulk inserts (up to ~1.6 GiB/s),
      ~18–30% faster sequential bulk inserts (plain and encrypted), ~11% faster random bulk inserts, ~14–19% faster
      SQL bulk inserts (`INSERT` / `vector(128)`), and ~20% faster post-update `GROUP BY`.

## [0.4.0] – 2026-12-13

Focus: server mode, as in H2.

### Added

- **Server mode.** `JadeiteServer`, a class with `main()` in the driver JAR, accepts TCP connections from the JDBC
  driver. The application only changes its URL: `jdbc:jadeite:tcp://host:port/path`.
    - Start it with `java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteServer --dir ./data --port 9137`.
    - The protocol is Jadeite's own (the embedded FFI format framed over TCP), not PostgreSQL's: psql and pgAdmin do
      not connect. JDBC tools such as DBeaver or DataGrip work with the driver JAR added manually.
    - One server serves many databases. Paths are relative to `--dir` and cannot escape it; backup targets and the
      WAL archive directory are confined the same way (the server creates the archive directory).
    - `jdbc:jadeite:tcp://host:port/mem:name` is an in-memory database in the server process, shared by connections
      that use the same name.
    - Transactions, MVCC, savepoints, streaming, arrays and all SQL work exactly as embedded. When a client
      disconnects, its open transaction is rolled back and its cursors are closed.
    - Driver methods work over TCP: `backupTo`, `checkpoint`, `changePassword`, `lastCommit`, `getIndexInfo`.
      `restore` and `pruneArchive` are local file operations — run them on the server host (`0A000` remotely).
    - Tested with the same Spring Boot acceptance scenarios over TCP: Flyway, Liquibase and Hibernate DDL.
- **Server security**: password authentication and TLS.
    - `--password` on the server, `serverPassword` in the URL; constant-time comparison, `28000` on mismatch.
      `password` remains the database encryption password.
    - `--tls-keystore` (PKCS12/JKS) with `--tls-password` on the server; `tls=true`, `sslTrustStore` and
      `sslTrustStorePassword` in the URL. The client verifies the certificate chain (without a truststore: the JVM's
      trusted CAs) and the hostname, so the certificate needs a SAN for the address.
    - The server listens on loopback by default, where the password and TLS are optional. `--bind` on another
      interface requires both.

## [0.3.0] – 2026-12-13

Focus: arrays, as in PostgreSQL.

### Added

- **Array types**, with the same behaviour as PostgreSQL. Any type Jadeite has can be an element type.
    - Columns: `int[]`, `text[]`, `uuid[][]`, `INTEGER ARRAY`. Sizes like `int[3]` are accepted and ignored, as in PostgreSQL.
    - Multi-dimensional arrays (up to 6 dimensions), lower bounds other than 1 (`'[0:2]={a,b,c}'`) and `NULL` elements.
    - Input and output text exactly as in PostgreSQL: `'{1,2,NULL}'`, `'{{1,2},{3,4}}'`, quoting rules.
    - `ARRAY[...]` (also nested: `ARRAY[[1,2],[3,4]]`) and `ARRAY(SELECT ...)`.
    - Subscripts and slices: `a[1]`, `a[2][1]`, `a[2:3]`, `a[:2]`, `a[2:]`. Out of range gives `NULL` or an empty array.
    - Assigning elements and slices: `UPDATE t SET a[2] = 5, a[5:6] = '{7,8}'`. A one-dimensional array grows and
      the gap is filled with `NULL`.
    - Comparison and ordering as `array_cmp`. Arrays work in `ORDER BY`, `GROUP BY`, `DISTINCT`, primary keys,
      `UNIQUE` and B-tree indexes.
    - `x = ANY(array)` and `x <> ALL(array)`.
    - Casts between array types (`'{1.5}'::numeric[]::int[]`) and from numeric arrays to vectors.
    - `unnest` accepts any array expression, including columns (`FROM t, unnest(t.tags) tag`) and multiple arrays.
    - Array operators (`||`, `@>`, `<@`, `&&`), functions (`array_append`, `array_prepend`, `array_cat`, `array_ndims`,
      `array_dims`, `array_lower`, `array_upper`, `array_length`, `cardinality`, `array_position`, `array_positions`,
      `array_remove`, `array_replace`, `array_to_string`, `string_to_array`, `array_fill`, `trim_array`,
      `array_reverse`, `array_sort`, `array_shuffle`, `array_sample`, `generate_subscripts`), aggregate `array_agg`
      (including arrays and window frames), and `VARIADIC` for `concat`, `concat_ws`, `json(b)_build_array/object` and
      `json(b)_extract_path(_text)`.
    - Array integration with JSON, full-text search and vectors: `to_jsonb(array)` / `to_json(array)`, JSON paths and
      key lists from any `text[]` expression (`#>`, `#>>`, `?|`, `?&`, `#-`, `jsonb - text[]`, `jsonb_set`,
      `jsonb_insert`, including GIN index support for `?|`/`?&` with parameters), `tsvector_to_array`,
      `array_to_tsvector`, `ts_delete(tsvector, text[])`, `setweight`/`ts_filter`/`ts_rank`/`ts_rank_cd` with array
      expressions, and casts `vector::real[]` / `halfvec::real[]` and numeric arrays to vectors on assignment.
    - `information_schema.columns` reports `ARRAY` and `udt_name` like `_int4`.
    - In the Rust API, `Value::Array` holds an `Array` (element type, dimensions, elements).
    - **JDBC arrays**, matching pgjdbc (wire protocol 11): `Connection.createArrayOf`, `PreparedStatement.setArray`,
      `PreparedStatement.setObject` with Java arrays (1-D and multi-dimensional; `float[]` remains `vector` unless
      passed with `Types.ARRAY`), `ResultSet.getArray`, `ResultSet.getObject` returning `java.sql.Array`,
      `ResultSet.getObject(col, T[].class)`, `Array.getArray` (with slices) and `Array.getResultSet`,
      `ResultSetMetaData` (`Types.ARRAY`, `_int4`, `_text`, …) and `DatabaseMetaData.getColumns`/`getTypeInfo`.
    - Hibernate array columns (`String[]`, `List<String>`, `int[]`…) and HQL array functions (`array_length`,
      `array_position`, `array_contains`) work out of the box with Flyway, Liquibase and Hibernate DDL.
    - **GIN indexes on arrays** (`USING gin (col)` / `array_ops`, including expression and partial indexes) accelerating
      `@>`, `<@`, `&&` and `=`, for any array whose element type supports equality.
- The file format is now version 19. Files from versions 3–18 open without conversion.

## [0.2.0] – 2026-12-11

Focus: the gaps you hit first when you move tests from H2 to Jadeite.

### Added

- **In-memory databases.** `jdbc:jadeite:mem:name` is shared by every connection in the process that uses the
  same name. `jdbc:jadeite:mem:` with no name is private to one connection.
    - The database disappears when its last connection closes, unless `;keepAlive=true` keeps it for the life
      of the process (like `DB_CLOSE_DELAY=-1` in H2).
    - Transactions, MVCC and SQL work exactly as with a file. `backupTo` writes the database to a file.
    - In Rust, use `Db::memory()` or `Db::memory_with(options)`.
- **Savepoints**, with the same semantics as PostgreSQL:
    - SQL: `SAVEPOINT`, `ROLLBACK TO [SAVEPOINT]`, `RELEASE [SAVEPOINT]`.
    - Rolling back to a savepoint also undoes DDL and `SET` / `SET LOCAL`.
    - After an error, the transaction can continue from a savepoint. Without one, it is aborted (`25P02`).
    - Rust: `Transaction::savepoint`, `rollback_to` and `release`.
    - JDBC: `Connection.setSavepoint`, `rollback(Savepoint)` and `releaseSavepoint`; `supportsSavepoints()` is now `true`.
    - Spring `PROPAGATION_NESTED` works with `JdbcTransactionManager`. `JpaTransactionManager` does not support
      nested transactions with any database.

- **`TRUNCATE`**, as in PostgreSQL: several tables at once, `RESTART IDENTITY` / `CONTINUE IDENTITY`,
  `CASCADE` / `RESTRICT`, `ONLY`.
    - The tables are emptied without reading their rows, and indexes are cleared along with them.
    - It is transactional: a rollback restores the rows and the identity sequences.
    - A table that is referenced by a foreign key from a table outside the list gives `0A000`, unless `CASCADE` is used.
- **Views**: `CREATE [OR REPLACE] VIEW`, `DROP VIEW [IF EXISTS] ... [CASCADE]`, `ALTER VIEW ... RENAME`, with
  dependencies tracked as in PostgreSQL.
    - The view is checked when it is created: `SELECT *` is expanded to a fixed list of columns, and the names
      and types of the columns are stored.
    - Dropping a table, view or column that a view uses gives `2BP01`; with `CASCADE` the dependent views are
      dropped too. Changing the type of a column that a view uses gives `0A000`.
    - Renaming a table or column updates the views that use it. The view keeps its column names: as in PostgreSQL,
      a renamed column appears in the view text as `new AS old`. A column that a view uses in `JOIN ... USING`
      cannot be renamed yet (`0A000`).
    - `CREATE OR REPLACE VIEW` follows the PostgreSQL rules: columns can only be added at the end (`42P16`).
    - `information_schema`: views in `tables` (type `VIEW`) and `columns`, and new tables `views`,
      `view_table_usage` and `view_column_usage`.
    - JDBC: `getTables` and `getTableTypes` report views. Flyway `clean` and Liquibase `createView`, `dropView`
      and `dropAll` work with views.
    - **Writing through views**: `INSERT`, `UPDATE` and `DELETE` (with `RETURNING`) on simple views change the
      underlying table, as in PostgreSQL. A simple view reads from a single table or view, without `DISTINCT`,
      `GROUP BY`, `HAVING`, `LIMIT`, `UNION`, `WITH`, aggregates or window functions.
        - `UPDATE` and `DELETE` see only the rows of the view. Columns that are not plain columns of the table
          (for example `price * 2`) can be read but not written.
        - Other views give `0A000` with the same message and detail as PostgreSQL, for example
          `Views containing DISTINCT are not automatically updatable.`
        - `WITH [LOCAL | CASCADED] CHECK OPTION` (also `WITH (check_option = ...)`): a row that is inserted or
          updated through the view must be visible in it, otherwise `44000`.
        - `information_schema` reports `is_updatable`, `is_insertable_into` and `check_option` for views.
    - **Materialized views**: `CREATE MATERIALIZED VIEW [IF NOT EXISTS] ... [WITH [NO] DATA]`,
      `REFRESH MATERIALIZED VIEW [CONCURRENTLY] ... [WITH [NO] DATA]`, `DROP MATERIALIZED VIEW` and
      `ALTER MATERIALIZED VIEW ... RENAME`.
        - The rows are stored like a table and can have indexes (`CREATE INDEX`, also unique, GIN and HNSW).
          `REFRESH` runs the query again and replaces all rows in one transaction.
        - Reading a materialized view created `WITH NO DATA` gives `55000` until the first `REFRESH`.
        - `CONCURRENTLY` checks the PostgreSQL rules: the view must be populated and have a unique index on plain
          columns without `WHERE`. Readers never wait for a refresh anyway, because they read a snapshot.
        - Dependencies work as for views: dropping a table that a materialized view reads gives `2BP01`, or drops
          the view with `CASCADE`. `INSERT`, `UPDATE`, `DELETE` and `TRUNCATE` on a materialized view are errors.
        - As in PostgreSQL, materialized views are not in `information_schema`. The JDBC driver reports them in
          `getTables` (type `MATERIALIZED VIEW`), `getTableTypes` and `getColumns`, like pgjdbc. Flyway `clean`
          removes them. Liquibase `dropAll` does not (it skips them with PostgreSQL too), except through
          `CASCADE` from a table they read.
    - The database file format is now version 18. Older files open without conversion.

- **Error hints**, as in PostgreSQL (`HINT`): `SqlError::hint` in Rust, and `Hint:` in the JDBC exception message
  (after `Detail:`, like pgjdbc). For now: unknown functions and operators (`42883`), dropping objects that others
  depend on (`2BP01`), `DROP TABLE` on a view and `DROP VIEW` on a table, and views that cannot be written to.

### Changed

- The JDBC driver reports its version (`Driver.getMajorVersion`, `DatabaseMetaData.getDriverVersion`) from the
  artifact version instead of constants in the code.
- Rust API: `StatementInfo` (from `Db::describe`) has a new `savepoint` field and is no longer `Copy`.
- Rust API: `SqlError` has a new `hint` field and is `#[non_exhaustive]`. Outside the crate, create one with
  `SqlError::new`.
- JDBC: `RestoreTarget.time` throws `IllegalArgumentException` for a moment that does not fit in microseconds since
  1970 (about ±292,000 years), like `RestoreTarget.commit` for a negative number. Before, it threw
  `ArithmeticException`.

### Fixed

- **Deeply nested JSON could crash the application.** Parsing a `json` or `jsonb` value nested close to the limit
  of 1000 levels needed about 700 KiB of the calling thread's stack. A Java thread has 1 MiB or less, and a stack
  overflow in native code ends the whole JVM. The parser now keeps the nesting on the heap. The deepest documents
  allowed now need less than 400 KiB in every operation, and a test checks this on a 512 KiB stack.
- JDBC: `getGeneratedKeys()` was empty, without an error, when the statement ended with a comment
  (`INSERT ... -- note`). The driver now adds `RETURNING` before trailing comments and semicolons.
- JDBC: a `--` comment ended only at a line feed. After a comment that ended with a lone carriage return (`\r`),
  the next `?` was not counted as a parameter. Now `\r` ends the comment too, as in PostgreSQL and in the database
  itself.
- Point-in-time recovery: a target time outside the range that the operating system supports for file times
  (on Windows, before the year 1601 or after 30828) gave an internal error (`XX000`). It now gives `22008`.
- JDBC: when one thread closed a connection while another thread was still using it (for example, during
  `backupTo`), opening the same file right after that could fail with "database is locked". The file is now always
  closed before a new connection can open it.

## [0.1.0] – 2026-12-11

First public release.

### Storage engine

- **Single-file database** (`.jdt`) with 4 KiB pages. Every page has a CRC32C checksum that also covers the page
  number, so a page written to the wrong place is detected.
- **Write-ahead log**: ACID transactions, crash recovery, two durability modes:
    - `full` (default): fsync on every commit.
    - `normal`: faster; recent commits can be lost on power failure, but the database never becomes corrupt.
- **Crash tests**: a simulated disk crashes at every write operation, including during recovery, and loses or
  tears unsynced writes.
- **MVCC**: readers work on consistent snapshots and never block the writer, or each other. There is one writer at
  a time. Group commit shares one fsync between commits from many threads.
- **Large values** up to 1 GiB, stored in overflow pages.
- **LZ4 compression** of large values, on by default and used only when it saves space.
- **Optional encryption** of the database and the WAL: XAES-256-GCM per page, with the data key protected by a
  password through Argon2id. Changing the password takes a fraction of a second.
- **Online backup** from a snapshot while the application keeps working. A backup can also encrypt, decrypt or
  re-key the database.
- **Point-in-time recovery**: a WAL archive, then restore from a backup to the end of the archive, a moment, a
  transaction number, or a named point created with `pg_create_restore_point`.
- **Corruption never causes a crash.** Damaged data produces an error, and `check_integrity()` verifies the
  whole file.

### SQL (PostgreSQL dialect)

- **Statements:** tables, `INSERT`, `SELECT`, `UPDATE`, `DELETE` and `RETURNING`.
- **Joins and subqueries:** all join types, subqueries (`IN`, `EXISTS`, `ANY`/`ALL`, correlated), `CASE`.
- **Queries:** `GROUP BY` and aggregates, `WITH` (also `RECURSIVE`), `UNION` / `INTERSECT` / `EXCEPT`, `VALUES`,
  window functions, `EXPLAIN`.
- **Constraints:** primary keys, `UNIQUE`, `CHECK`, `NOT NULL`, `DEFAULT`, foreign keys with `CASCADE` /
  `SET NULL` / `SET DEFAULT` / `RESTRICT`.
- **Generated values:** `IDENTITY` columns and sequences.
- **Indexes:** B-tree indexes, including expression indexes and partial indexes.
- **Schema changes:** `ALTER TABLE`, `ALTER SEQUENCE`.
- **Row locking:** `SELECT ... FOR UPDATE` / `FOR SHARE` with `NOWAIT`, `SKIP LOCKED` and `OF`.
- **Metadata:** `information_schema`, as Hibernate, Flyway and Liquibase need it.
- **Planner:** a cost-based planner chooses keys, ranges and indexes, picks the join order, and reads `ORDER BY ... LIMIT`
  straight from an index without sorting.
- **Types:** `smallint`, `integer`, `bigint`, `numeric(p,s)`, `real`, `double precision`, `boolean`, `text`,
  `varchar(n)`, `char(n)`, `bytea`, `uuid`, `date`, `time`, `timestamp`, `timestamptz`, `interval`, `json`,
  `jsonb`, `tsvector`, `tsquery`, `vector`, `halfvec`, `sparsevec`, `bit(n)`, `bit varying(n)`.
- **PostgreSQL functions** for text, numbers, dates and intervals, with PostgreSQL result types and error codes.
- **Set-returning functions in `FROM`:** `generate_series`, `unnest`, `jsonb_array_elements`, `jsonb_each`,
  `jsonb_object_keys`. They are implicitly lateral, as in PostgreSQL.
- **JSON:** `jsonb` and `json` with PostgreSQL operators and functions, plus GIN indexes (`jsonb_ops`,
  `jsonb_path_ops`).
- **Full-text search:**
    - `to_tsvector`, `to_tsquery`, `websearch_to_tsquery` and the other query constructors.
    - The `@@` operator, phrases, prefixes and weights.
    - Ranking with `ts_rank` and `ts_rank_cd`, and `ts_headline`.
    - Configurations: `simple` plus 31 languages, as in PostgreSQL 19 (Snowball 3.2 stemmers). Polish has its own
      stop-word list.
    - GIN indexes.
- **Vectors, as in pgvector:**
    - Types `vector`, `halfvec`, `sparsevec` and `bit`.
    - Distance operators `<->`, `<#>`, `<=>`, `<+>`, `<~>`, `<%>`, plus functions and aggregates.
    - HNSW indexes with all of pgvector's operator classes, `hnsw.ef_search` and `hnsw.iterative_scan`. Deleted rows are
      removed from the graph immediately, so no `VACUUM` is needed.
- **Sessions:** `SET`, `SET LOCAL`, `RESET` and `SHOW` for the `hnsw.*` parameters.
- **Compatibility tests:** full-text search, vectors and SQLSTATE error codes are checked against a real
  PostgreSQL 19 server, with pgvector for the vector tests.

### Java

- **JDBC 4.3 driver** for Java 22+. It uses the Foreign Function & Memory API, with no JNI.
- **One JAR for 8 platforms:** Linux glibc and musl, macOS and Windows, each on x64 and arm64.
- **URL:** `jdbc:jadeite:<path>;key=value`. The keys are `password`, `sync`, `busyTimeout`, `cachePages`,
  `compression` and `walArchive`.
- **Transactions** as in PostgreSQL: READ COMMITTED by default, SERIALIZABLE, read-only.
- **Streaming results:** rows arrive in batches, like a cursor.
- **Driver-specific API:** `JadeiteConnection.backupTo`, password change, checkpoint, `lastCommit`.
  `JadeiteDriver.restore` and `pruneArchive` handle point-in-time recovery.
- **Frameworks:** `DatabaseMetaData`, a Hibernate 7 dialect (`JadeiteDialect`, detected automatically), and
  Flyway 12+ and Liquibase 5+ plugins, all inside the driver JAR.
- **Tested** with a Spring Boot application using Hibernate with Flyway, and the same application with Liquibase.

[0.17.3]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.17.3
[0.17.2]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.17.2
[0.17.1]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.17.1
[0.17.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.17.0
[0.16.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.16.0
[0.15.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.15.0
[0.14.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.14.0
[0.13.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.13.0
[0.12.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.12.0
[0.11.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.11.0
[0.10.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.10.0
[0.9.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.9.0
[0.8.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.8.0
[0.7.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.7.0
[0.6.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.6.0
[0.5.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.5.0
[0.4.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.4.0
[0.3.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.3.0
[0.2.0]: https://github.com/Ashkanpotasu/jadeite/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/Ashkanpotasu/jadeite/releases/tag/v0.1.0
