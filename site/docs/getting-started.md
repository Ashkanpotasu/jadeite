# Getting started

## Java (JDBC)

Jadeite needs **Java 17 or newer** (versions before 0.7.0 need Java 22). Add the driver:

=== "Maven"

    ```xml
    <dependency>
        <groupId>io.github.ashkanpotasu</groupId>
        <artifactId>jadeite</artifactId>
        <version>0.17.1</version>
    </dependency>
    ```

=== "Gradle"

    ```kotlin
    implementation("io.github.ashkanpotasu:jadeite:0.17.1")
    ```

The JAR contains the native library for Linux (glibc 2.28+ and Alpine/musl), macOS 11+ and Windows, each on x64
and arm64. The library for the current system is unpacked on the first connection. Run the JVM with
`--enable-native-access=ALL-UNNAMED`; without it, Java 22 and later only print a warning.

On Java 22 and later the driver calls the native library through the Foreign Function & Memory API, on Java 17 to 21 through JNI.
The same JAR contains both, and the right one is chosen automatically. If you repackage the driver into a single "fat" JAR, keep
`Multi-Release: true` in its manifest; without it the driver still works, but always uses the slightly slower JNI.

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
| `concurrentWrites` | `true`: several transactions can write at once and wait only for the same rows ([details](limitations.md#concurrency); 0.13.0) | `false` |
| `cachePages` | Page cache size (4 KiB pages) | `4096` (16 MiB) |
| `compression` | LZ4 compression of large values | `true` |
| `walArchive` | Existing directory for the WAL archive, for point-in-time recovery; a missing directory is an error when connecting | none |
| `keepAlive` | Keep a named in-memory database until the process ends or `stopKeepAlive()` is called | `false` |
| `socketTimeout` | TCP read timeout for server connections (`jdbc:jadeite:tcp://...`), in milliseconds (`0` = no limit; 0.5.0) | `0` |

Connections to the same file in one process share one open database. Transactions behave as in PostgreSQL: READ
COMMITTED by default, and a transaction that only reads never blocks writers.

For pools or dependency injection, configure a `JadeiteDataSource` (`javax.sql.DataSource`, 0.17.0) with either `setUrl(...)` or `setPath(...)` and any of its 15 JavaBean properties (`user`, `password`, `databasePassword`, `sync`, `busyTimeout`, `cachePages`, `compression`, `walArchive`, `concurrentWrites`, `keepAlive`, `serverPassword`, `tls`, `sslTrustStore`, `sslTrustStorePassword`, `socketTimeout`). Settings encoded directly in `url` take precedence over bean properties:

```java
JadeiteDataSource ds = new JadeiteDataSource();
ds.setPath("./data/app.jdt");
ds.setSync("normal");
try (Connection c = ds.getConnection()) {
    // ...
}
```

### In-memory databases <small>0.2.0</small>

| URL | Database |
|---|---|
| `jdbc:jadeite:mem:testdb` | Shared by all connections in the process that use the name `testdb`. Removed when the last connection closes |
| `jdbc:jadeite:mem:testdb;keepAlive=true` | Same, but kept until the process ends (like `DB_CLOSE_DELAY=-1` in H2) |
| `jdbc:jadeite:mem:` | Private to one connection |

Everything works as with a file except `password` and `walArchive`. `backupTo` writes the database to a file.

To remove a `keepAlive=true` database earlier (0.6.0), turn it off on any connection to it. The database goes away when the last
connection closes:

```java
connection.unwrap(JadeiteConnection.class).stopKeepAlive();
```

A new connection with `keepAlive=true` turns it on again, so if a connection pool has it in its URL, close the pool afterwards.

## Spring Boot, Hibernate, Flyway and Liquibase

```properties
spring.datasource.url=jdbc:jadeite:./data/app.jdt
```

That is all:

- **Spring Boot 4, 3.5 and 2.7** are tested with every change (3.5 and 2.7 since 0.7.0), all on Java 17 or newer.
- **Hibernate 6.6+** and **5.6** (0.7.0) pick the Jadeite dialect automatically. `ddl-auto=validate` and `create-drop` work.
- **Flyway 8.0+** finds Jadeite support in the driver JAR (8.0 since 0.8.0). Write migrations as you would for PostgreSQL.
- **Liquibase 4.9+ and 5** also find it (use `dbms: jadeite` in changelogs). Portable types work (`BLOB` → `bytea`,
  `CLOB` → `text`, `autoIncrement` → identity). Liquibase 5 is licensed under FSL, so the driver does not bundle it;
  add `spring-boot-starter-liquibase` yourself.
- **The driver class** is filled in from `spring.datasource.url` since 0.9.0. Set `driver-class-name` yourself in 0.8.0 and older, because Spring Boot
  guesses it only for databases on its own list, and for additional data sources with their own property prefix. A class you set always wins.
- For tests, replace `jdbc:h2:mem:testdb` with `jdbc:jadeite:mem:testdb`.

!!! note "Differences from PostgreSQL that Hibernate users may notice"

    - `@Lob` maps to `text` / `bytea` (Jadeite has no `oid` type).
    - Hibernate 7 stores `Duration` as `numeric(21)` by default, for PostgreSQL too. For an `interval` column use
      `@JdbcTypeCode(SqlTypes.INTERVAL_SECOND)` or `hibernate.type.preferred_duration_jdbc_type=INTERVAL_SECOND`.
    - `@Struct(name = "address")` on an embeddable or a record works with a composite type (0.12.0). List `attributes` in the
      order of `CREATE TYPE`.
    - `PROPAGATION_NESTED` (savepoints, 0.2.0) works with `JdbcTransactionManager`; Spring's `JpaTransactionManager`
      does not support it with any database.

## Other Java frameworks

Tried since 0.10.0 with an application that uses schemas, an enum, a domain, triggers and functions:

- **Spring Data JDBC** (Spring Boot 3.5 and 4) works without configuration.
- **Quarkus** 3.40 and 4.0 need the driver and dialect in `application.properties`, because Quarkus knows only the databases on its own list:

    ```properties
    quarkus.datasource.db-kind=other
    quarkus.datasource.jdbc.driver=io.github.ashkanpotasu.jadeite.JadeiteDriver
    quarkus.datasource.jdbc.url=jdbc:jadeite:./data/app.jdt
    quarkus.hibernate-orm.dialect=io.github.ashkanpotasu.jadeite.hibernate.JadeiteDialect
    quarkus.hibernate-orm.database.version-check.enabled=false
    ```

- **Micronaut Data JDBC** 5.2: set `datasources.default.dialect=POSTGRES` and `@JdbcRepository(dialect = Dialect.POSTGRES)`.
- **jOOQ** 3.19 and newer: use `SQLDialect.POSTGRES` in the application, and Jadeite's own class in the code generator. Put the driver on the generator's class path:

    ```xml
    <configuration>
      <jdbc>
        <driver>io.github.ashkanpotasu.jadeite.JadeiteDriver</driver>
        <url>jdbc:jadeite:./data/app.jdt</url>
      </jdbc>
      <generator>
        <database>
          <name>io.github.ashkanpotasu.jadeite.jooq.JadeiteDatabase</name>
          <excludes>information_schema.*</excludes>
        </database>
      </generator>
    </configuration>
    ```

    The database must already have its schema, so run Flyway or Liquibase first. The generator warns about the database version ("Database version is older"); ignore it.
    Since 0.14.0 jOOQ's own `org.jooq.meta.postgres.PostgresDatabase` works too; exclude `pg_catalog.*` as well then.
- **Jdbi** 3 and **MyBatis** work as with any JDBC driver.

## Time zone

A session starts in UTC, not in the JVM's time zone. `SET TIME ZONE` changes it for one connection, so with a connection pool
set it when the pool opens a connection:

```properties
spring.datasource.hikari.connection-init-sql=SET TIME ZONE 'Europe/Warsaw'
```

The zone affects SQL (`now()::date`, `date_trunc`, literals without an offset), `getString` and `LocalDateTime`. `OffsetDateTime`, `Instant` and
`Timestamp` always represent the same instant, so most applications can leave the session in UTC. Before 0.7.0, `Timestamp` written to a
`timestamptz` column was shifted when the JVM did not run in UTC.

## Driver-specific features

```java
JadeiteConnection jc = connection.unwrap(JadeiteConnection.class);
jc.backupTo(Path.of("./backup/app.jdt"));   // consistent online backup
long n = jc.lastCommit();                   // number of the last committed transaction

// point-in-time recovery (URL with ;walArchive=archive)
JadeiteDriver.restore(Path.of("restored.jdt"), Path.of("./backup/app.jdt"), Path.of("archive"),
        RestoreTarget.time(Instant.parse("2026-12-24T18:00:00Z")), null);
JadeiteDriver.pruneArchive(Path.of("archive"), Path.of("./backup/newer.jdt"), null);  // drop segments older than a newer backup
```

The backup is also a SQL statement (0.9.0), so no `unwrap` is needed:

```java
jdbcTemplate.update("BACKUP TO ?", "./backup/app.jdt");
```

- The result is a complete Jadeite database with the same encryption and password — open it or copy it back as it is (H2 writes a ZIP instead).
- An existing file is an error, so put a date in the name. Run it outside a transaction (`25001` otherwise).
- A relative path starts from the application's working directory; in server mode, from the server directory, which the file cannot leave (`42501`).

### Loading and saving data with COPY

`copyIn` and `copyOut` (0.11.0) run `COPY` with a Java stream, embedded and over a server connection:

```java
JadeiteConnection jc = connection.unwrap(JadeiteConnection.class);
try (InputStream in = Files.newInputStream(Path.of("customers.csv"))) {
    long loaded = jc.copyIn("COPY customer FROM STDIN (FORMAT csv, HEADER)", in);
}
try (OutputStream out = Files.newOutputStream(Path.of("report.csv"))) {
    jc.copyOut("COPY (SELECT * FROM sales) TO STDOUT (FORMAT csv, HEADER)", out);
}
```

- The data is UTF-8. `copyOut` writes it in pieces; `copyIn` keeps the whole input in memory.
- For a very large file use `COPY customer FROM '/path/file.csv'`, which the engine reads as a stream.
- An existing file is replaced by `COPY ... TO 'file'`, as in PostgreSQL, but Jadeite's own database files are refused.
- In server mode the path is on the server. It must stay inside the server directory (`42501`), and existing files are not replaced (`58P02`).

### Notifications

With `LISTEN` and `NOTIFY` (0.12.0) one connection tells others that something happened, so nobody has to poll a table. A sender uses plain SQL, for example a trigger:

```sql
CREATE FUNCTION order_added() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('orders', NEW.id::text);
    RETURN NEW;
END $$;
CREATE TRIGGER order_added AFTER INSERT ON orders FOR EACH ROW EXECUTE FUNCTION order_added();
```

The receiver keeps its own connection and waits in its own thread. No polling of the database happens in between:

```java
try (Connection connection = DriverManager.getConnection("jdbc:jadeite:app.jdt"); Statement st = connection.createStatement()) {
    st.execute("LISTEN orders");
    JadeiteConnection jc = connection.unwrap(JadeiteConnection.class);
    while (!Thread.currentThread().isInterrupted()) {
        for (JadeiteNotification n : jc.getNotifications(10_000)) { // waits up to 10 seconds
            System.out.println(n.channel() + ": " + n.payload());
        }
    }
}
```

- As in PostgreSQL, notifications are sent when the transaction commits, and a rollback discards them. A repeated notification in one transaction arrives once.
- With auto-commit off, `LISTEN` also needs a `commit()`, and nothing arrives while the listening connection is inside a transaction.
- Embedded, sender and receiver must be in the same process. In server mode they can be on different machines.

### Recovering a damaged database <small>0.17.0</small>

If a `.jdt` file (or its header, WAL tail, or secondary indexes) is damaged, recover surviving key–value entries, SQL schema, and table rows into a brand-new verified file. The source file and its WAL are never modified, and an existing target file is never overwritten:

```bash
java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteRecover [--password] damaged.jdt recovered.jdt
```

- Supply the password for an encrypted file with `JADEITE_PASSWORD` or `--password` (interactive prompt). Pass `--help` or `-h` to print usage.
- Exit codes: `0` = clean recovery, `1` = error (nothing recovered), `2` = invalid arguments, `3` = recovered with data loss or warnings.
- From Java:

```java
RecoverResult r = JadeiteDriver.recover(Path.of("damaged.jdt"), Path.of("recovered.jdt"), password);
System.out.println(r.tables() + " tables, " + r.rows() + " rows, " + r.warnings().size() + " warnings");
```

`restore`, `pruneArchive`, and `recover` are local static operations on `.jdt` files; they cannot run over TCP.

### Moving a PostgreSQL database into Jadeite

Create a plain SQL dump and load it (0.11.0). The database file is created if it does not exist:

```bash
pg_dump --no-owner --encoding=UTF8 -f dump.sql mydb
java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteImport app.jdt dump.sql
```

The same from Java, embedded and over a server connection:

```java
JadeiteConnection jc = connection.unwrap(JadeiteConnection.class);
ImportResult result = jc.importDump(Path.of("dump.sql"));
System.out.println(result.rows() + " rows, " + result.skippedCount() + " statements skipped");
```

- By default it is all or nothing: the first error undoes the whole file, and the message names the line. If the dump uses something Jadeite does not have (an extension such as `postgis`, for example), add `--continue-on-error`, or `true` as the second argument of `importDump`.
  The statements that failed are skipped and listed with their lines and reasons (at most the first 1,000; `skippedCount` counts all of them).
- `GRANT` and `REVOKE` are executed for roles that exist in the database (0.13.0) and skipped for the others. `pg_dump` does not write the roles themselves. To keep the privileges, first load the roles with their passwords: `pg_dumpall --globals-only > roles.sql`. Row-level security policies are created too.
- Only the plain format works. Convert an archive (`pg_dump -Fc`) first: `pg_restore -f dump.sql archive`. Dump without `--create`.
- `-` instead of the file name reads standard input: `pg_dump mydb | java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteImport app.jdt -`.
- Instead of the database file you can give a full URL (`jdbc:jadeite:tcp://...`). Passwords come from the variables `JADEITE_PASSWORD` (database) and `JADEITE_SERVER_PASSWORD` (server), or `--password` asks for the database password.
- The command returns 0 when everything was loaded, 1 when nothing was, 2 for wrong arguments, and 3 when some statements failed and were skipped.
- With auto-commit off, `importDump` belongs to the current transaction. `importDump(InputStream)` (0.17.0) and `importDump(InputStream, boolean)` read any stream without closing it, for example a `GZIPInputStream`.
- In SQL: `RUNSCRIPT FROM 'dump.sql'`. In server mode the file must be in the server directory (`42501` otherwise).

## Server mode <small>0.4.0</small>

Like H2, Jadeite can run as a server that applications connect to over TCP. The server is a class in the driver JAR:

```bash
java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteServer --dir ./data --port 9137
```

Only the URL changes — Hibernate, Flyway, Liquibase and transactions work as embedded:

```properties
spring.datasource.url=jdbc:jadeite:tcp://localhost:9137/app.jdt
```

- Paths are relative to `--dir` and cannot escape it (including through symlinks); one server serves many databases.
- `--max-connections` limits concurrent client connections (default 100; excess clients receive `53300`; 0.5.0). TCP keepalive is enabled on both sides, and clients can set `socketTimeout` in the URL.
- `jdbc:jadeite:tcp://host:port/mem:name` is an in-memory database in the server process, shared by connections
  that use the same name.
- Transactions, MVCC and streaming work as embedded; when a client disconnects, its open transaction is rolled back.
- `backupTo` and `BACKUP TO` (the target stays inside the server directory), `checkpoint`, `changePassword` and `lastCommit` work
  over TCP, and so does `importDump`, which reads the file on the client. `restore`, `pruneArchive` and `recover` are local file operations — run them on the server host.
- When embedding the TCP server in Java, use `JadeiteServer.builder(port, dir)` (0.17.0):

    ```java
    try (JadeiteServer server = JadeiteServer.builder(0, Path.of("./data"))
            .password("secret")
            .maxConnections(50)
            .start()) {
        // ...
    }
    ```

- The protocol is Jadeite's own, not PostgreSQL's: psql and pgAdmin do not connect. JDBC tools such as DBeaver or
  DataGrip work after adding the driver JAR manually.

### Security

By default the server listens on loopback only, where a password and TLS are optional. Listening on another
interface (`--bind`) requires both:

```bash
# self-signed certificate for localhost (the SAN must match the address clients use)
keytool -genkeypair -alias jadeite -keyalg RSA -keysize 2048 -validity 365 \
    -dname "CN=localhost" -ext "SAN=dns:localhost,ip:127.0.0.1" \
    -keystore server.p12 -storetype PKCS12 -storepass changeit
keytool -exportcert -alias jadeite -keystore server.p12 -storepass changeit -file server.cer
keytool -importcert -alias jadeite -file server.cer -keystore trust.p12 -storetype PKCS12 -storepass changeit -noprompt

export JADEITE_SERVER_PASSWORD=secret JADEITE_TLS_PASSWORD=changeit
java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteServer --dir ./data --tls-keystore server.p12
```

The variables work since 0.11.0. The arguments `--password` and `--tls-password` do the same, but other users of the computer can see them in the list of processes.

```properties
spring.datasource.url=jdbc:jadeite:tcp://localhost:9137/app.jdt;serverPassword=secret;tls=true;sslTrustStore=trust.p12;sslTrustStorePassword=changeit
```

The client verifies the certificate chain against the truststore (without `sslTrustStore`: the JVM's trusted CAs)
and the hostname, so the certificate needs a SAN for the address. A wrong server password gives `28000` and triggers
exponential backoff for subsequent attempts from the same address (0.5.0).
`password` in the URL remains the database encryption password, separate from `serverPassword`.

### Log in as a role

The server password gives full rights. Since 0.13.0 an application can have less: create a role once, as the administrator,

```sql
CREATE ROLE shop LOGIN PASSWORD 'shop secret';
GRANT SELECT, INSERT, UPDATE ON ALL TABLES IN SCHEMA public TO shop;
```

and give the application its name and password instead of `serverPassword`:

```properties
spring.datasource.url=jdbc:jadeite:tcp://localhost:9137/app.jdt;tls=true;sslTrustStore=trust.p12;sslTrustStorePassword=changeit
spring.datasource.username=shop
spring.datasource.password=shop secret
```

- `password` is then the password of the role. For an encrypted database add `databasePassword`, the encryption password.
- The database must already exist, and `sync`, `concurrentWrites`, `cachePages`, `busyTimeout`, `compression`, `walArchive` and `keepAlive` are errors here: they apply to all connections, so only the administrator sets them. The first connection decides, so open the database as the administrator first if you need them.
- To migrate with Flyway or Liquibase as an ordinary role, let it create objects: `GRANT CREATE ON SCHEMA public TO migrator`. `ALTER DEFAULT PRIVILEGES` run by that role gives the application access to new tables.
- A wrong name or password gives `28P01`. Checking a password takes about 0.1 s on purpose, so use a connection pool.
- A server without a password treats everybody as the administrator, except under the name of an existing role.
- Without a server (`jdbc:jadeite:app.jdt`) the `user` is ignored: whoever can open the file can read all of it.

## Rust

The crate is not on crates.io yet; use it from Git:

```toml
[dependencies]
jadeite = { git = "https://github.com/Ashkanpotasu/jadeite", tag = "v0.17.1" }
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

The [Rust guide](rust.md) covers sessions, the key–value API, encryption, backups and point-in-time recovery.
