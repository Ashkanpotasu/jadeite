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

## Benchmark

The same JDBC code and the same random data on all three databases: 1 million rows with a primary key and two secondary indexes.
Higher is better, the best result in each row is bold.

| Operation | Jadeite 0.6.0 | H2 2.5.252 | SQLite (sqlite-jdbc 3.55.0.0) |
|---|---|---|---|
| Bulk insert in one transaction, 2 indexes | 348,000/s | 118,000/s | **588,000/s** |
| Select by primary key | 511,000/s | **561,000/s** | 509,000/s |
| Select by primary key, 8 threads | 812,000/s | **1,605,000/s** | 895,000/s |
| Select by unique text index | 335,000/s | 273,000/s | **368,000/s** |
| First 20 rows of an index range, with a join | 950/s | 1,380/s | **75,500/s** |
| Read all rows | **2,690,000/s** | 2,290,000/s | 2,380,000/s |
| Group by, 1000 groups | **4,940,000/s** | 4,720,000/s | 2,780,000/s |
| Join and group by | 1,460,000/s | **5,070,000/s** | 2,730,000/s |
| Update by primary key, one transaction | 409,000/s | 164,000/s | **956,000/s** |
| Delete by primary key, one transaction | 140,000/s | 57,000/s | **233,000/s** |
| Insert, commit per row | 29,000/s | **107,000/s** | 24,000/s |
| Insert, commit per row, waiting for the disk | 250/s | not available | 254/s |
| File size after the load | 208 MiB | 1,860 MiB | **136 MiB** |

How to read it:

- **Jadeite is not the fastest overall.** SQLite leads most writes and the short index range, H2 leads multi-threaded reads and the join.
- **The weakest result is the index range with a join.** Jadeite joins and sorts all matching rows (about 1,000) before it takes 20. Without the
  join it reads only 20 rows from the index.
- **A commit means different things.** In "commit per row", a power failure can lose the last commits in all three databases. By default
  H2 also delays flushing its log by up to 500 ms, so a crash of the process can lose them too. Jadeite and SQLite have already handed the
  data to the operating system. Jadeite waits for the disk by default (`sync=full`), which is the next row of the table.
- **The H2 file** is measured after a normal close. In a separate test, `SHUTDOWN COMPACT` reduced it to 85 MiB.

??? note "Settings and how to run it"

    MacBook Air (Apple M5, 24 GB), macOS, Java 25. Every database runs in its own JVM with a 4 GB heap and a 128 MiB page cache, after a warm-up.
    The numbers are medians of 5 interleaved rounds. Results mostly vary by less than 15% between rounds, but H2 varied by 57% in "select by
    primary key" and 23% in the update. The benchmark checks that all databases return the same results.

    - Jadeite: `sync=normal` (`sync=full` in the durable row)
    - SQLite: WAL mode, `synchronous=NORMAL` (`synchronous=FULL` and `fullfsync=1` in the durable row)
    - H2: default settings apart from the cache size. It has no setting that makes every commit wait for the disk, only the separate
      `CHECKPOINT SYNC` command

    The bulk insert includes closing the database. The code is in
    [`jdbc/benchmark`](https://github.com/Ashkanpotasu/jadeite/tree/main/jdbc/benchmark):

    ```
    cd jdbc
    ./mvnw -q package -pl benchmark -am -DskipTests -Dbenchmark.skip=false
    ```

This is one machine and one synthetic workload, written by the author of Jadeite. Measure your own application before you decide.

## When to choose something else

- **You need a battle-tested database today.** SQLite and H2 have been used in production for many years. Jadeite is
  at version 0.x.
- **You need many concurrent writers.** Jadeite allows one writing transaction at a time. Reads never wait, but
  write-heavy workloads from many threads queue up.
- **You need PostgreSQL wire-protocol tools.** Jadeite's server speaks its own protocol: psql and pgAdmin do not
  connect. JDBC tools such as DBeaver work with the driver JAR.
- **You run Java older than 22.** The driver uses the Foreign Function & Memory API.
- **You need features from the [limitations](limitations.md) list**, such as stored procedures, triggers, or data-modifying CTEs.
