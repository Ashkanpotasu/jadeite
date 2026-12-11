# Getting started

## Java (JDBC)

Jadeite needs **Java 22 or newer**. Add the driver:

=== "Maven"

    ```xml
    <dependency>
        <groupId>io.github.ashkanpotasu</groupId>
        <artifactId>jadeite</artifactId>
        <version>0.1.0</version>
    </dependency>
    ```

=== "Gradle"

    ```kotlin
    implementation("io.github.ashkanpotasu:jadeite:0.1.0")
    ```

The JAR contains the native library for Linux (glibc 2.28+ and Alpine/musl), macOS 11+ and Windows, each on x64
and arm64. The library for the current system is unpacked on the first connection. Run the JVM with
`--enable-native-access=ALL-UNNAMED`; without it, Java only prints a warning.

```java
try (Connection c = DriverManager.getConnection("jdbc:jadeite:./data/app.jdt")) {
    c.createStatement().execute("""
        CREATE TABLE users (
            id   BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            name TEXT NOT NULL
        )""");
    try (PreparedStatement p = c.prepareStatement(
            "INSERT INTO users (name) VALUES (?)", Statement.RETURN_GENERATED_KEYS)) {
        p.setString(1, "Alice");
        p.executeUpdate();
        try (ResultSet keys = p.getGeneratedKeys()) {
            keys.next();
            long id = keys.getLong(1);
        }
    }
}
```

### Connection URL

`jdbc:jadeite:<path>[;key=value...]`. The keys are not case-sensitive and can also be passed as `Properties`.

| Key | Meaning | Default |
|---|---|---|
| `password` | Encrypts a new database, or opens an encrypted one | none (not encrypted) |
| `sync` | `full`: fsync on every commit. `normal`: faster; the latest commits may be lost on power failure, but the database never becomes corrupt | `full` |
| `busyTimeout` | How long a writer waits for another writer, in milliseconds | `10000` |
| `cachePages` | Page cache size (4 KiB pages) | `4096` (16 MiB) |
| `compression` | LZ4 compression of large values | `true` |
| `walArchive` | Directory of the WAL archive for point-in-time recovery | none |
| `keepAlive` | Keep a named in-memory database until the process ends | `false` |

Connections to the same file in one process share one open database. Transactions behave as in PostgreSQL: READ
COMMITTED by default, and a transaction that only reads never blocks writers.

### In-memory databases <small>0.2.0</small>

| URL | Database |
|---|---|
| `jdbc:jadeite:mem:testdb` | Shared by all connections in the process that use the name `testdb`. Removed when the last connection closes |
| `jdbc:jadeite:mem:testdb;keepAlive=true` | Same, but kept until the process ends (like `DB_CLOSE_DELAY=-1` in H2) |
| `jdbc:jadeite:mem:` | Private to one connection |

Everything works as with a file except `password` and `walArchive`. `backupTo` writes the database to a file.

## Spring Boot, Hibernate, Flyway and Liquibase

```properties
spring.datasource.url=jdbc:jadeite:./data/app.jdt
spring.datasource.driver-class-name=io.github.ashkanpotasu.jadeite.JadeiteDriver
```

That is all:

- **Hibernate 7+** picks `JadeiteDialect` automatically. `ddl-auto=validate` and `create-drop` work.
- **Flyway 12+** finds Jadeite support in the driver JAR. Write migrations as you would for PostgreSQL.
- **Liquibase 5+** also finds it (use `dbms: jadeite` in changelogs). Portable types work (`BLOB` → `bytea`,
  `CLOB` → `text`, `autoIncrement` → identity). Liquibase 5 is licensed under FSL, so the driver does not bundle it;
  add `spring-boot-starter-liquibase` yourself.
- Spring Boot needs `driver-class-name`, because it guesses the driver only for databases on its own list.
- For tests, replace `jdbc:h2:mem:testdb` with `jdbc:jadeite:mem:testdb`.

!!! note "Differences from PostgreSQL that Hibernate users may notice"

    - `@Lob` maps to `text` / `bytea` (Jadeite has no `oid` type).
    - Hibernate 7 stores `Duration` as `numeric(21)` by default, for PostgreSQL too. For an `interval` column use
      `@JdbcTypeCode(SqlTypes.INTERVAL_SECOND)` or `hibernate.type.preferred_duration_jdbc_type=INTERVAL_SECOND`.
    - `PROPAGATION_NESTED` (savepoints, 0.2.0) works with `JdbcTransactionManager`; Spring's `JpaTransactionManager`
      does not support it with any database.

## Driver-specific features

```java
JadeiteConnection jc = connection.unwrap(JadeiteConnection.class);
jc.backupTo(Path.of("./backup/app.jdt"));   // consistent online backup
long n = jc.lastCommit();                   // number of the last committed transaction

// point-in-time recovery (URL with ;walArchive=archive)
JadeiteDriver.restore(Path.of("restored.jdt"), Path.of("./backup/app.jdt"), Path.of("archive"),
        RestoreTarget.time(Instant.parse("2026-12-24T18:00:00Z")), null);
```

## Rust

The crate is not on crates.io yet; use it from Git:

```toml
[dependencies]
jadeite = { git = "https://github.com/Ashkanpotasu/jadeite", tag = "v0.1.0" }
```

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

`Db` is `Send + Sync`; share it between threads with `Arc<Db>`. There is also a key–value API
(`put`, `get`, `range`, `prefix`) with its own tree in the same file.
