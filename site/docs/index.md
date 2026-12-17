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
    <version>0.5.0</version>
</dependency>
```

```properties
spring.datasource.url=jdbc:jadeite:./data/app.jdt
spring.datasource.driver-class-name=io.github.ashkanpotasu.jadeite.JadeiteDriver
```

[Get started](getting-started.md){ .md-button .md-button--primary } [See the features](features.md){ .md-button }

<div class="grid cards" markdown>

-   :material-elephant: **PostgreSQL dialect, not an imitation of one**

    ---

    Where Jadeite supports PostgreSQL behaviour, it matches it exactly: syntax, types, `NULL` handling and
    SQLSTATE codes. Where it does not, you get a clear error (`0A000`), never a silent "almost".

-   :material-language-java: **Made for Java applications**

    ---

    A JDBC driver for Java 22+ (Foreign Function & Memory API, no JNI) with a Hibernate dialect and Flyway and
    Liquibase plugins in the same JAR. One JAR runs on Linux, macOS and Windows, x64 and arm64. Run embedded, or
    connect to a server started from the same JAR (0.4.0).

-   :material-shield-check: **Durable by design**

    ---

    Write-ahead log, crash recovery tested by crashing a simulated disk at every write, checksums on every page,
    and corrupted data that produces an error instead of a crash.

-   :material-lock: **Encryption, backup and point-in-time recovery**

    ---

    Optional per-page encryption (XAES-256-GCM, password via Argon2id), online backups while the application keeps
    working, and restore to any moment covered by the WAL archive.

-   :material-magnify: **Arrays, JSON, full-text search and vectors**

    ---

    Multi-dimensional PostgreSQL arrays and `jsonb` with GIN indexes, PostgreSQL full-text search in 31 languages
    including Polish, and pgvector-compatible vectors with HNSW indexes.

-   :material-flash: **Fast for OLTP**

    ---

    MVCC readers that never block the writer, group commit, a cost-based planner and LZ4 compression of large
    values. About a million SQL primary-key lookups per second (Rust API; ~740,000 through JDBC).

</div>

!!! info "Project status"

    Version **0.5.0** is the latest in Maven Central.

    Version **0.6.0** is finished, but its publication is **delayed** by the monthly size limit of Maven Central. It will be
    published in January 2027 at the latest. It adds `INSERT ... ON CONFLICT`, `MERGE`, data-modifying `WITH`, `NATURAL JOIN`,
    `RANGE` and `GROUPS` window frames, time zones, exact `numeric` math, JDBC `cancel()`, query timeouts, `Blob` and `Clob`, and
    faster joins, updates and multi-threaded reads. Features marked 0.6.0 on this site are not in 0.5.0.
    See the [changelog](changelog.md).

Jadeite is open source under the [Apache License 2.0](https://github.com/Ashkanpotasu/jadeite/blob/main/LICENSE).
