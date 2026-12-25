# Rust

The crate is not on crates.io yet; use it from Git:

```toml
[dependencies]
jadeite = { git = "https://github.com/Ashkanpotasu/jadeite", tag = "v0.12.0" }
```

`Db` is `Send + Sync` and all its methods take `&self`, so threads can share one database through `Arc<Db>`.

## SQL

```rust
use jadeite::Db;

let db = Db::open("app.jdt")?;               // or Db::memory() (0.2.0)
db.execute("CREATE TABLE users (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name TEXT NOT NULL UNIQUE)", &[])?;
for row in db.query("INSERT INTO users (name) VALUES ($1) RETURNING id", &["Alice".into()])? {
    println!("new id: {}", row?[0]);
}

let mut tx = db.begin()?;                    // one writer at a time; readers never wait
tx.execute("UPDATE users SET name = 'Bob' WHERE id = 1", &[])?;
tx.commit()?;                                // dropping tx without commit rolls back
```

`db.execute` and `db.query` commit on their own. A second writer waits up to `Options::busy_timeout` (10 seconds by default) and then gets
`Error::Busy`.

With `Options { concurrent_writes: true, .. }` transactions started by `Session::begin_concurrent()` can write at the same time (0.13.0). They wait for each other only over the same rows and unique values;
`db.begin()` still has the database to itself.

### Sessions

`SET` needs a session, which remembers settings like a PostgreSQL connection. Every JDBC connection has its own.

```rust
let s = db.session();
s.execute("SET hnsw.ef_search = 100", &[])?; // until the session ends; SET LOCAL: until the transaction ends
let mut tx = s.begin()?;                     // a rollback also undoes SET from this transaction
tx.execute("SET LOCAL hnsw.ef_search = 200", &[])?;
tx.commit()?;
```

### JSON values

```rust
use jadeite::{Jsonb, Value};

db.execute("CREATE TABLE doc (id INT PRIMARY KEY, body JSONB)", &[])?;
let body = Jsonb::parse(r#"{"name": "Alice", "tags": ["a"]}"#)?;
db.execute("INSERT INTO doc VALUES (1, $1)", &[Value::Jsonb(body)])?;
let rows = db.query(r#"SELECT body->>'name' FROM doc WHERE body @> '{"tags": ["a"]}'"#, &[])?;
```

## Key–value API

Keys and values are bytes. They live in their own tree in the same file, next to the SQL tables.

```rust
db.put(b"user:1", b"Alice")?;                // commits on its own

let mut tx = db.begin()?;                    // several changes: all or nothing
tx.put(b"account:1", b"90")?;
tx.put(b"account:2", b"110")?;
tx.commit()?;

let r = db.read();                           // a consistent snapshot
for item in r.prefix(b"user:") {
    let (key, value) = item?;
}
```

There are also `get`, `delete`, `range` and `iter`.

## Loading a pg_dump file <small>0.11.0</small>

```rust
use jadeite::{Db, ImportOptions};

let db = Db::open("app.jdt")?;
let file = std::fs::File::open("dump.sql")?;
let report = db.import_dump(file, ImportOptions::default().continue_on_error(true))?;
for s in &report.skipped {
    println!("line {}: {}: {}", s.line, s.statement, s.reason);
}
```

Without `continue_on_error` the first error undoes the whole file. `Session` and `Transaction` have the same method; a `pg_dump` file contains `SET`, so the transaction must come from `Session::begin`, not `Db::begin`.

## Encryption

```rust
use jadeite::{Db, Options};

let options = Options { password: Some("secret".into()), ..Options::default() };
let db = Db::open_with("app.jdt", options)?; // a new database with a password is encrypted, with its log
db.change_password("new secret")?;           // takes a moment, whatever the size of the database
```

A lost password cannot be recovered.

## Backup

```rust
use jadeite::{BackupOptions, Encryption};

db.backup_to("backup.jdt")?;                 // one consistent moment; others keep reading and writing
// a copy encrypted with a new key; also the way to encrypt an existing database
db.backup_with("encrypted.jdt", BackupOptions { encryption: Encryption::Password("secret".into()) })?;
```

## Point-in-time recovery

A backup and an archive of the write-ahead log can restore any moment after the backup, for example just before a mistaken `DELETE`.

```rust
use jadeite::{Db, Options, RestoreOptions, Until};

std::fs::create_dir_all("archive")?;         // the directory must exist
let db = Db::open_with("app.jdt", Options { wal_archive: Some("archive".into()), ..Options::default() })?;
db.backup_to("start.jdt")?;                  // recovery starts from this backup
db.query("SELECT pg_create_restore_point('before-migration')", &[])?;
let number = db.last_commit();               // number of the last transaction
// ... changes ...
db.checkpoint()?;                            // writes committed transactions to the archive (also happens automatically)

jadeite::restore("restored.jdt", RestoreOptions {
    backup: "start.jdt".into(),
    archive: "archive".into(),
    until: Until::Point("before-migration".into()), // or Until::Time(t), Until::Commit(number), Until::Latest
    password: None,
})?;

db.backup_to("newer.jdt")?;
jadeite::prune_archive("archive", "newer.jdt", None)?; // removes segments older than the newer backup
```

A gap in the archive, a damaged segment or a target that was not reached is an error, never a silently incomplete database. See also the
[limitations](limitations.md#encryption-backup-and-recovery).
