# Why Jadeite

Jadeite is an embedded database, like **H2** and **SQLite**. It runs inside your process, with no server to install.
Like H2, it can also run as a server when you want one (0.4.0).
It is not a copy of either. The goal is a better embedded database for Java applications whose production database
is PostgreSQL, or which want PostgreSQL's SQL without running a server.

## Design choices

**PostgreSQL behaviour, exactly, or a clear error.** H2 offers compatibility modes (`MODE=PostgreSQL`) that imitate
parts of other databases. Tests can pass on H2 and fail on the real database, or the other way round. Jadeite has one
dialect, close to PostgreSQL. Where it supports something, it matches PostgreSQL in syntax, types, `NULL` semantics
and SQLSTATE codes. Where it does not, it fails with an error instead of doing something almost the same. Types,
functions, collations, full-text search, vectors, PL/pgSQL and triggers are checked automatically against a real PostgreSQL 19 server with pgvector.

**Compatible on the outside, our own on the inside.** Compatibility covers what applications, Hibernate, Flyway and
Liquibase can see. The storage engine, WAL, MVCC and encryption are Jadeite's own. For example, `SELECT ... FOR
UPDATE` locks rows with PostgreSQL's conflict rules, although writing statements take turns.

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
| Access from Java | JDBC over the FFM API (Java 22+) or JNI (Java 17–21, 0.7.0) | JDBC (pure Java) | JDBC through `sqlite-jdbc` (JNI) |
| SQL dialect | PostgreSQL | Own dialect plus compatibility modes | Own dialect, flexible typing |
| Hibernate / Flyway / Liquibase | Built into the driver JAR | Supported by each project | Community Hibernate dialect; Flyway and Liquibase supported |
| Concurrency | MVCC, one writer (several with `concurrentWrites=true`), many readers | MVCC, concurrent writers | WAL mode: one writer, many readers |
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

| Operation | Jadeite 0.13.0 | H2 2.6.260 | SQLite (sqlite-jdbc 3.55.0.0) |
|---|---|---|---|
| Bulk insert in one transaction, 2 indexes | **765,000/s** | 131,000/s | 559,000/s |
| Select by primary key | **696,000/s** | 452,000/s | 480,000/s |
| Select by primary key, 8 threads | **2,960,000/s** | 1,500,000/s | 878,000/s |
| Select by unique text index | **440,000/s** | 253,000/s | 346,000/s |
| First 20 rows of an index range, with a join | **79,300/s** | 1,220/s | 74,100/s |
| Read all rows | **4,880,000/s** | 2,160,000/s | 2,380,000/s |
| Group by, 1000 groups | **7,590,000/s** | 4,120,000/s | 2,390,000/s |
| Join and group by | **5,850,000/s** | 4,460,000/s | 2,370,000/s |
| Update by primary key, one transaction | **968,000/s** | 156,000/s | 890,000/s |
| Delete by primary key, one transaction | **258,000/s** | 53,400/s | 219,000/s |
| Insert, commit per row | 89,800/s | **109,000/s** | 22,800/s |
| Insert, commit per row, waiting for the disk | 249/s | not available | 255/s |
| File size after the load | 151 MiB | 1,799 MiB | **136 MiB** |

How to read it:

- **Jadeite is not the fastest at everything.** H2 leads non-durable single-row commits, and SQLite produces a slightly smaller file. The short index range is about 7% faster than in SQLite, updates 9%,
  and durable single-row commits are tied within 2% (fsync limit of the disk). Jadeite leads bulk inserts, key lookups, full reads, grouping, updates and deletes.
- **The weakest results** are one non-durable commit per row (1.21 times slower than H2, see the next point) and file size (15 MiB larger than SQLite).
- **0.13.0 is about as fast as 0.12.0**, measured side by side: most rows are within 1.5%, and lookups from 8 threads are 3% slower, because every statement now checks roles and privileges. All three databases were slower on the day of this run than in the table published for 0.12.0, so do not compare the two tables with each other.
- **H2's key lookups depend on the run.** Across rounds in this run they varied by 37% (and in 12 separate earlier processes between 370,000/s and 700,000/s), apparently depending on how Java compiled the code.
- **"Commit per row" includes few checkpoints.** Jadeite moves the log into the database file when the log has grown to the size of the database
  (16 to 128 MiB). A separate test with three times as many commits measured 68,000/s.
- **A commit means different things.** In "commit per row", a power failure can lose the last commits in all three databases. By default
  H2 also delays flushing its log by up to 500 ms, so a crash of the process can lose them too. Jadeite and SQLite have already handed the
  data to the operating system. Jadeite waits for the disk by default (`sync=full`), which is the next row of the table.
- **The H2 file** is measured after a normal close. In a separate test, `SHUTDOWN COMPACT` reduced it to 85 MiB.

??? note "Settings and how to run it"

    MacBook Air (Apple M5, 24 GB), macOS, Java 25. Every database runs in its own JVM with a 4 GB heap and a 128 MiB page cache, after a warm-up.
    The numbers are medians of 5 interleaved rounds. The difference between the best and the worst
    round was at most 11% of the median for Jadeite, 10% for SQLite and 37% for H2. Results also change from day to day. The benchmark checks that all databases return the same results.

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
- **You need many concurrent writers.** Jadeite allows one writing transaction at a time unless you set
  `concurrentWrites=true`, and even then single statements take turns. Reads never wait, but write-heavy workloads from many threads queue up.
- **You need PostgreSQL wire-protocol tools.** Jadeite's server speaks its own protocol: psql and pgAdmin do not
  connect. JDBC tools such as DBeaver work with the driver JAR.
- **You run Java older than 17** (before 0.7.0: older than 22).
- **You need features from the [limitations](limitations.md) list**, such as extensions.
