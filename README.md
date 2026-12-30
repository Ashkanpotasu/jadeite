# Jadeite

[![Maven Central](https://img.shields.io/maven-central/v/io.github.ashkanpotasu/jadeite)](https://central.sonatype.com/artifact/io.github.ashkanpotasu/jadeite)
[![CI](https://github.com/Ashkanpotasu/jadeite/actions/workflows/ci.yml/badge.svg)](https://github.com/Ashkanpotasu/jadeite/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

**An embedded SQL database for Java and Rust, with the PostgreSQL dialect.**

Jadeite runs inside your application, like H2 or SQLite, and stores everything in a single file or in memory. It is
written in Rust and comes with a JDBC driver, a Hibernate dialect, and Flyway and Liquibase support in one JAR.

It is meant for applications that use PostgreSQL in production and want the same SQL in tests, and for applications that
want PostgreSQL's SQL without running a server. What Jadeite supports is meant to match PostgreSQL: syntax, types, `NULL`
handling and error codes. What it does not support gives a clear error.

**[Documentation](https://ashkanpotasu.github.io/jadeite/)** ·
[Getting started](https://ashkanpotasu.github.io/jadeite/getting-started/) ·
[Features](https://ashkanpotasu.github.io/jadeite/features/) ·
[Limitations](https://ashkanpotasu.github.io/jadeite/limitations/) ·
[Changelog](CHANGELOG.md)

> Jadeite is young (0.x). Files written by older versions open without conversion, and see
> [compatibility and stability](https://ashkanpotasu.github.io/jadeite/comparison/#compatibility-and-stability)
> for what `1.x` guarantees. Before 1.0 a minor version may still change public APIs.

## Quick start

### Java

Java 17 or newer, on Linux, macOS or Windows (x64 and arm64):

```xml
<dependency>
    <groupId>io.github.ashkanpotasu</groupId>
    <artifactId>jadeite</artifactId>
    <version>0.17.1</version>
</dependency>
```

With Spring Boot (2.7, 3.5 or 4), the URL is all you need. Hibernate, Flyway and Liquibase find Jadeite on their own:

```properties
spring.datasource.url=jdbc:jadeite:./data/app.jdt
```

For tests, replace `jdbc:h2:mem:testdb` with `jdbc:jadeite:mem:testdb`.

With plain JDBC:

```java
try (Connection c = DriverManager.getConnection("jdbc:jadeite:./data/app.jdt");
     Statement s = c.createStatement()) {
    s.execute("CREATE TABLE doc (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, body JSONB)");
    s.execute("""
            INSERT INTO doc (body) VALUES ('{"name": "Alice", "tags": ["admin"]}')""");
    try (ResultSet rs = s.executeQuery("""
            SELECT body->>'name' FROM doc WHERE body @> '{"tags": ["admin"]}'""")) {
        while (rs.next()) {
            System.out.println(rs.getString(1));
        }
    }
}
```

### Rust

The crate is not on crates.io yet:

```toml
[dependencies]
jadeite = { git = "https://github.com/Ashkanpotasu/jadeite", tag = "v0.17.1" }
```

```rust
let db = jadeite::Db::open("app.jdt")?;
db.execute("CREATE TABLE users (id INT PRIMARY KEY, name TEXT NOT NULL)", &[])?;
db.execute("INSERT INTO users VALUES ($1, $2)", &[1.into(), "Alice".into()])?;
for row in db.query("SELECT name FROM users WHERE id = $1", &[1.into()])? {
    println!("{}", row?[0]);
}
```

See the [Rust guide](https://ashkanpotasu.github.io/jadeite/rust/) for transactions, the key–value API, encryption and backups.

## Features

- **PostgreSQL SQL:** joins, window functions, recursive and data-modifying `WITH`, `MERGE`, `ON CONFLICT`, views, foreign keys,
  schemas, enums, domains, composite and range types, generated columns, partitioned and temporary tables, partial and expression indexes, `EXPLAIN ANALYZE`, `information_schema`, `pg_catalog`.
- **Roles and privileges:** `GRANT`, row-level security, and logging in as a role in server mode.
- **Functions, procedures and triggers** in SQL and PL/pgSQL.
- **PostgreSQL types:** arrays, `jsonb` with GIN indexes and SQL/JSON path, ranges with `EXCLUDE` constraints, network addresses, `xml`, `money`, intervals, time zones, ICU collations, and your own range types and operators.
- **Full-text search** in 31 languages, also with your own dictionaries, and **vector search** compatible with pgvector, including HNSW indexes.
- **ACID transactions:** write-ahead log, MVCC readers that never wait, savepoints, row locks.
- **Encryption** of the database and its log (XAES-256-GCM, password through Argon2id).
- **Online backup**, **point-in-time recovery** from a log archive, and **offline recovery** of damaged `.jdt` files (`JadeiteRecover`, `JadeiteDriver.recover`, `jadeite::recover`).
- **Server mode:** the same JAR can serve databases over TCP, with a password and TLS.
- **Tested against the real thing:** CI compares SQL results with PostgreSQL 19 and pgvector, and the crash tests stop a simulated disk
  at every write.

The [full list](https://ashkanpotasu.github.io/jadeite/features/) has the details and the version that added each feature.

## Main limitations

- One transaction writes at a time, unless you set `concurrentWrites=true`; any number can read.
- `pg_catalog` is read-only. Nine built-in extensions work via `CREATE EXTENSION` (`uuid-ossp`, `fuzzystrmatch`, `unaccent`, `tablefunc`, `pgcrypto`, `citext`, `pg_trgm`, `hstore`, `ltree`); external or C extensions cannot be loaded.
- The server speaks its own protocol, so psql and pgAdmin do not connect. DBeaver and DataGrip work with the driver JAR.
- A key is at most 512 bytes. A value is at most 1 GiB; `BYTEA`/`Blob` values ≥ 256 KiB stream in chunks over FFI/TCP and spill to temporary files above 2 MiB.
- A database is encrypted when it is created; an existing one can be encrypted only through a backup.

See [all limitations](https://ashkanpotasu.github.io/jadeite/limitations/).

## Performance

The same JDBC code on 1 million rows, development version of Jadeite 1.0.0 on a MacBook Air (Apple M5), operations per second:

| Operation | Jadeite | H2 | SQLite |
|---|---|---|---|
| Bulk insert, 2 indexes | **806,000** | 135,000 | 596,000 |
| Select by primary key | **757,000** | 432,000 | 508,000 |
| Update by primary key | **995,000** | 161,000 | 937,000 |
| Join and group by, rows | **6,070,000** | 4,850,000 | 2,710,000 |
| Insert, commit per row, not waiting for the disk | 93,100 | **111,000** | 22,700 |

This is one machine and a synthetic workload written by the author of Jadeite. The
[full comparison](https://ashkanpotasu.github.io/jadeite/comparison/#benchmark) has all results, the settings and how to run it.

## Building from source

You need stable Rust, and JDK 22 or newer for the driver (it still runs on Java 17).

```bash
cargo test --release           # engine and native library
cd jdbc && ./mvnw test         # builds the native library, then tests the driver and Spring Boot applications
```

| Directory | Contents |
|---|---|
| `core/` | The database engine (crate `jadeite`) |
| `ffi/` | Native library with a C API, used by the driver |
| `jdbc/driver/` | JDBC driver, Hibernate dialect, Flyway and Liquibase plugins |
| `jdbc/spring-test/`, `jdbc/spring2-test/` | Acceptance tests: Spring Boot applications running on Jadeite |
| `jdbc/benchmark/` | Benchmark against H2 and SQLite |
| `site/` | The documentation site |
| `docs/` | Development notes and history |

Code comments and the notes in `docs/` are in Polish. Releases are described in [RELEASING.md](RELEASING.md).

## License

[Apache License 2.0](LICENSE). Third-party material: [NOTICE](NOTICE) (Snowball stemmers and stop-word lists) and
[THIRD-PARTY-NOTICES](THIRD-PARTY-NOTICES) (Rust libraries in the native library).
