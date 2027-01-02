---
hide:
  - navigation
---

# Jadeite

**An embedded SQL database for Java and Rust, with the PostgreSQL dialect.**

Jadeite runs inside your application, like H2 or SQLite, and stores everything in a single file (or in memory).
It speaks PostgreSQL's SQL, so the queries, types and error codes your application uses in production behave the
same way in tests and in embedded deployments.

```xml
<dependency>
    <groupId>io.github.ashkanpotasu</groupId>
    <artifactId>jadeite</artifactId>
    <version>0.17.3</version>
</dependency>
```

```properties
spring.datasource.url=jdbc:jadeite:./data/app.jdt
```

[Get started](getting-started.md){ .md-button .md-button--primary } [See the features](features.md){ .md-button }

<div class="grid cards" markdown>

-   :material-elephant: **PostgreSQL dialect, not an imitation of one**

    ---

    Where Jadeite supports PostgreSQL behaviour, it matches it exactly: syntax, types, `NULL` handling and
    SQLSTATE codes. Where it does not, you get a clear error, never a silent "almost".

-   :material-language-java: **Made for Java applications**

    ---

    A JDBC driver for Java 17+ (0.7.0; earlier versions need Java 22) with a Hibernate dialect and Flyway and
    Liquibase plugins in the same JAR. One JAR runs on Linux, macOS and Windows, x64 and arm64. Run embedded, or
    connect to a server started from the same JAR (0.4.0).

-   :material-shield-check: **Durable by design**

    ---

    Write-ahead log, crash recovery tested by crashing a simulated disk at every write, checksums on every page,
    and corrupted data that produces an error instead of a crash.

-   :material-lock: **Encryption, backup and point-in-time recovery**

    ---

    Optional per-page encryption (XAES-256-GCM, password via Argon2id), online backups while the application keeps
    working, restore to any moment covered by the WAL archive, and offline recovery of damaged `.jdt` files.

-   :material-magnify: **Arrays, JSON, full-text search and vectors**

    ---

    Multi-dimensional PostgreSQL arrays and `jsonb` with GIN indexes, PostgreSQL full-text search in 31 languages
    including Polish, and pgvector-compatible vectors with HNSW indexes.

-   :material-flash: **Fast for OLTP**

    ---

    MVCC readers that never block the writer, group commit, a cost-based planner and LZ4 compression of large
    values. About a million SQL primary-key lookups per second (Rust API; ~750,000 through JDBC).

</div>

!!! info "Project status"

    Version **0.17.3** is the latest in Maven Central. It reads large results faster, fixes `ADD COLUMN` on a partitioned table that a view reads together with its partition, and cleans up empty temporary files left by killed processes. Version 0.17.2 keeps owners and privileges when a damaged database is recovered (0.17.0 and 0.17.1 lost them) and makes reads through JDBC faster. Version 0.17.1 fixed wrong `ORDER BY` results for joins larger than `work_mem` (0.16.0 and 0.17.0), so upgrading is recommended. Version 0.17.0 stabilized the Rust and Java public APIs before 1.0 (`#[non_exhaustive]` builders, `JadeiteDataSource`, `JadeiteServer.builder`, `importDump(InputStream)`), added offline recovery of damaged `.jdt` files (`jadeite::recover`, `JadeiteDriver.recover`, `JadeiteRecover`; protocol 29), expanded fuzzing and resilience tests, and documented `1.x` compatibility guarantees.
    See the [changelog](changelog.md) and the [1.x compatibility guarantees](comparison.md#compatibility-and-stability).

Jadeite is open source under the [Apache License 2.0](https://github.com/Ashkanpotasu/jadeite/blob/main/LICENSE).
