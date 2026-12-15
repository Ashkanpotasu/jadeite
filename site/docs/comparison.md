# Why Jadeite

Jadeite is an embedded database, like **H2** and **SQLite**. It runs inside your process, with no server to install.
Like H2, it can also run as a server when you want one (0.4.0).
It is not a copy of either. The goal is a better embedded database for Java applications whose production database
is PostgreSQL, or which want PostgreSQL's SQL without running a server.

## Design choices

**PostgreSQL behaviour, exactly, or a clear error.** H2 offers compatibility modes (`MODE=PostgreSQL`) that imitate
parts of other databases. Tests can pass on H2 and fail on the real database, or the other way round. Jadeite has one
dialect, close to PostgreSQL. Where it supports something, it matches PostgreSQL in syntax, types, `NULL` semantics
and SQLSTATE codes. Where it does not, it fails with `0A000` instead of doing something almost the same. Arrays, full-text
search and vectors are checked automatically against a real PostgreSQL server, with pgvector for the vector tests.

**Compatible on the outside, our own on the inside.** Compatibility covers what applications, Hibernate, Flyway and
Liquibase can see. The storage engine, WAL, MVCC and encryption are Jadeite's own. For example, `SELECT ... FOR
UPDATE` gives the same guarantees as in PostgreSQL, but works through a single writer rather than row locks.

**Durability is tested, not assumed.** The test suite crashes a simulated disk at every single write operation,
including during recovery, and loses or tears unsynced writes. Every page carries a checksum, and damaged data gives
an error instead of a crash.

**A stable file format.** Files written by older versions open without conversion. The tests keep a file from every format version since version 4. Moving from H2 1.4 to 2.x
required exporting and re-importing data. Jadeite aims to avoid that: new versions read old files, and convert
them automatically if ever needed.

**Modern features built in.** Encryption, online backup, point-in-time recovery, PostgreSQL arrays, JSON with indexes, full-text search
and vector search are part of the database. They are not extensions you build or license separately.

## Compared with H2 and SQLite

A short overview of the main differences, to the best of our knowledge. All three projects change over time, so check
their documentation for details.

| | Jadeite | H2 | SQLite |
|---|---|---|---|
| Written in | Rust | Java | C |
| Access from Java | JDBC over the FFM API (Java 22+) | JDBC (pure Java) | JDBC through `sqlite-jdbc` (JNI) |
| SQL dialect | PostgreSQL | Own dialect plus compatibility modes | Own dialect, flexible typing |
| Hibernate / Flyway / Liquibase | Built into the driver JAR | Supported by each project | Community Hibernate dialect; Flyway and Liquibase supported |
| Concurrency | MVCC, one writer, many readers | MVCC, concurrent writers | WAL mode: one writer, many readers |
| Encryption | Built in (XAES-256-GCM per page) | Built in (AES file encryption) | Not in the public build (SEE, SQLCipher) |
| Point-in-time recovery | Built in (WAL archive) | No | No |
| JSON | `jsonb` and `json` with PostgreSQL operators and GIN indexes | `JSON` type with basic functions | JSON functions, JSONB storage |
| Full-text search | PostgreSQL `tsvector` / `tsquery`, 31 languages, GIN | Built-in or Lucene-based | FTS5 extension |
| Vector search | pgvector-compatible, HNSW | No | Through extensions |
| Server mode | Yes (0.4.0), own protocol | Yes | No |
| Maturity | Young (0.x) | Mature | Extremely mature, very widely deployed |

## When to choose something else

- **You need a battle-tested database today.** SQLite and H2 have been used in production for many years. Jadeite is
  at version 0.x.
- **You need many concurrent writers.** Jadeite allows one writing transaction at a time. Reads never wait, but
  write-heavy workloads from many threads queue up.
- **You need PostgreSQL wire-protocol tools.** Jadeite's server speaks its own protocol: psql and pgAdmin do not
  connect. JDBC tools such as DBeaver work with the driver JAR.
- **You run Java older than 22.** The driver uses the Foreign Function & Memory API.
- **You need features from the [limitations](limitations.md) list**, such as stored procedures, triggers, or data-modifying CTEs.
