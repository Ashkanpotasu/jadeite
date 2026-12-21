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
    <version>0.9.0</version>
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
    SQLSTATE codes. Where it does not, you get a clear error (`0A000`), never a silent "almost".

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
    working, and restore to any moment covered by the WAL archive.

-   :material-magnify: **Arrays, JSON, full-text search and vectors**

    ---

    Multi-dimensional PostgreSQL arrays and `jsonb` with GIN indexes, PostgreSQL full-text search in 31 languages
    including Polish, and pgvector-compatible vectors with HNSW indexes.

-   :material-flash: **Fast for OLTP**

    ---

    MVCC readers that never block the writer, group commit, a cost-based planner and LZ4 compression of large
    values. About a million SQL primary-key lookups per second (Rust API; ~850,000 through JDBC).

</div>

!!! info "Project status"

    Version **0.9.0** is the latest in Maven Central. It adds SQL and PL/pgSQL functions (including set-returning functions, `OUT`/`VARIADIC`/`DEFAULT` parameters, DML, `EXCEPTION`, `EXECUTE`, cursors, `SQLWarning` notices and error line context), `DO` blocks, procedures and JDBC `CallableStatement`, triggers (`BEFORE`/`AFTER`, `ROW`/`STATEMENT`, `INSTEAD OF`, `CONSTRAINT TRIGGER`, `TRUNCATE`, `REFERENCING`, `ENABLE`/`DISABLE TRIGGER`), `BACKUP TO 'file'`, Spring Boot driver auto-detection, and faster bulk inserts and primary-key updates.
    See the [changelog](changelog.md).

Jadeite is open source under the [Apache License 2.0](https://github.com/Ashkanpotasu/jadeite/blob/main/LICENSE).
