# Jadeite

Wbudowana, plikowa baza danych w Ruście, projektowana jako szybki silnik OLTP
z dostępem z Javy (JDBC). Stan: **wersja 0.9.0 w Maven Central** (`io.github.ashkanpotasu:jadeite`);
fazy 1–9 gotowe – tabele, indeksy, klucze obce, tablice, funkcje SQL i PL/pgSQL, wyzwalacze, procedury i SQL
w dialekcie PostgreSQL na transakcyjnym, wielowątkowym silniku z WAL i MVCC; sterownik JDBC dla Javy 17+ z obsługą
Hibernate, Flyway i Liquibase (aplikacja Spring Boot działa po zmianie samego adresu bazy);
tryb serwerowy jak w H2 (`JadeiteServer`, URL `jdbc:jadeite:tcp://...`).

Strona projektu (po angielsku): **<https://ashkanpotasu.github.io/jadeite/>** – start, funkcje, porównanie z H2/SQLite
([z benchmarkiem](https://ashkanpotasu.github.io/jadeite/comparison/#benchmark)), ograniczenia.
Zmiany w kolejnych wersjach: [CHANGELOG.md](CHANGELOG.md).

```bash
cargo test --release                      # ok. 370 testów (w tym setki symulowanych awarii)
cargo run --release --example bench       # benchmark na 1 mln kluczy
cd jdbc && mvn test                       # sterownik JDBC: buduje bibliotekę natywną (cargo), testy JUnit i test Spring Boot
```

| Katalog | Zawartość |
|---|---|
| `core/` | silnik bazy w Ruście (crate `jadeite`) |
| `ffi/` | biblioteka natywna z API w C dla sterownika (crate `jadeite-ffi`, plik `libjadeite_native`) |
| `jdbc/driver/` | sterownik JDBC w Javie (Maven; Java 22+ przez Foreign Function & Memory API, Java 17–21 przez JNI) z dialektem Hibernate i wtyczkami Flyway i Liquibase |
| `site/` | strona projektu (MkDocs Material, po angielsku) publikowana na GitHub Pages; historia zmian to `CHANGELOG.md` |
| `jdbc/spring-test/` | test akceptacyjny: aplikacja Spring Boot + Hibernate + Flyway (oraz ta sama na Liquibase) na Jadeite (nie jest publikowany) |
| `jdbc/spring2-test/` | to samo dla starszych projektów: Spring Boot 2.7 z Hibernate 5.6, Flyway 8.5 i Liquibase 4.9 |

## Przykład: Java (JDBC)

```xml
<dependency>
    <groupId>io.github.ashkanpotasu</groupId>
    <artifactId>jadeite</artifactId>
    <version>0.9.0</version>
</dependency>
```

```java
// Java 17+ (do 0.6.0: 22+); JVM z flagą --enable-native-access=ALL-UNNAMED (bez niej tylko ostrzeżenie)
try (Connection c = DriverManager.getConnection("jdbc:jadeite:./data/app.jdt;sync=normal")) {
    c.createStatement().execute("CREATE TABLE users (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name TEXT)");
    try (PreparedStatement p = c.prepareStatement("INSERT INTO users (name) VALUES (?)", Statement.RETURN_GENERATED_KEYS)) {
        p.setString(1, "Ala");
        p.executeUpdate();
        ResultSet keys = p.getGeneratedKeys(); // RETURNING dopisany przez sterownik, jak w PostgreSQL
    }
    c.unwrap(JadeiteConnection.class).backupTo(Path.of("./data/kopia.jdt")); // kopia online; od 0.9.0 także SQL: BACKUP TO 'plik'
}
```

Ustawienia w adresie po średnikach (jak w H2), wielkość liter w kluczach bez znaczenia: `password`, `sync` (`full`/`normal`),
`busyTimeout` (ms), `cachePages`, `compression`, `walArchive`, `keepAlive`, a dla trybu serwerowego dodatkowo `socketTimeout` (ms, `0` = bez limitu; 0.5.0). Te same klucze można podać w `Properties`. Połączenia do
jednego pliku w procesie dzielą jedną otwartą bazę; transakcje jak w PostgreSQL (READ COMMITTED – transakcja, która tylko czyta,
nie blokuje piszących).

**Baza w pamięci** (testy, dane tymczasowe), jak w H2: `jdbc:jadeite:mem:nazwa` – połączenia z tą samą nazwą w jednym procesie widzą
tę samą bazę, która znika po zamknięciu ostatniego połączenia (pula połączeń, np. HikariCP, trzyma ją przy życiu); z `;keepAlive=true`
żyje do końca procesu (jak `DB_CLOSE_DELAY=-1` w H2) albo do `connection.unwrap(JadeiteConnection.class).stopKeepAlive()` (0.6.0):
od tego wywołania znika, jak zwykle, z ostatnim połączeniem. `jdbc:jadeite:mem:` bez nazwy to prywatna baza jednego połączenia. Działa
wszystko poza hasłem i archiwum WAL; `backupTo` zapisuje bazę z pamięci do pliku. W Ruście: `Db::memory()`.

Jeden JAR działa na Linuksie (glibc 2.28+ i Alpine/musl), macOS 11+ i Windowsie, każdy na x64 i arm64 – biblioteka natywna dla
bieżącego systemu jest wypakowywana z JAR-a przy pierwszym połączeniu. Wydania opisuje [RELEASING.md](RELEASING.md).

## Spring Boot, Hibernate, Flyway, Liquibase

```properties
spring.datasource.url=jdbc:jadeite:./data/app.jdt
```

Nic więcej: Hibernate (5.6, 6.6+) sam wybiera dialekt Jadeite, a Flyway (8.5+) – obsługę Jadeite; oba znajdują je w JAR-ze sterownika.
Dla `spring.datasource.url` JAR sam podpowiada klasę sterownika (0.9.0); wersje 0.8.0 i starsze oraz drugie źródło danych z własnym przedrostkiem ustawień nadal wymagają `driver-class-name`. Migracje pisze się jak dla
PostgreSQL; `ddl-auto=validate` i `create-drop` działają. W testach zamiast `jdbc:h2:mem:testdb` wystarczy `jdbc:jadeite:mem:testdb`. Jedyna różnica w schemacie tworzonym przez Hibernate: `@Lob` to `text`/`bytea`
(Jadeite nie ma typu `oid`). `Duration` Hibernate zapisuje domyślnie jako `numeric(21)` (tak samo dla PostgreSQL); kolumna `interval`
wymaga `@JdbcTypeCode(SqlTypes.INTERVAL_SECOND)` albo `hibernate.type.preferred_duration_jdbc_type=INTERVAL_SECOND`. W JDBC interwał
to tekst jak w PostgreSQL (`getString`/`getObject`) albo `getObject(i, Duration.class)` / `getObject(i, Period.class)`
i `setObject(i, duration)` / `setObject(i, period)`.

Działa to ze Spring Boot 4, 3.5 i – od 0.7.0 – 2.7 (Hibernate 5.6, Flyway 8.5, Liquibase 4.9), za każdym razem na Javie 17 lub nowszej.

Liquibase (4.9+ i 5) też znajduje obsługę Jadeite w JAR-ze sterownika (w changelogu `dbms: jadeite`). Typy przenośne działają
(`BLOB` → `bytea`, `CLOB` → `text`, `DATETIME` → `timestamp`, `autoIncrement` → `GENERATED ... AS IDENTITY`), podobnie
`update`, `rollback`, `validate`, `dropAll` (`spring.liquibase.drop-first`) i warunki (`tableExists`, `columnExists`, `indexExists`,
`sequenceExists`, `foreignKeyConstraintExists`, `sqlCheck`...). Liquibase od wersji 5 ma licencję FSL (nie Apache) – sterownik
jej nie dołącza, aplikacja dodaje Liquibase sama (np. `spring-boot-starter-liquibase`).

## Tryb serwerowy (0.4.0)

Jak w H2: serwer to klasa z `main()` w JAR-ze sterownika, a aplikacja zmienia tylko adres JDBC.

```bash
java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteServer --dir ./data --port 9137
```
```properties
spring.datasource.url=jdbc:jadeite:tcp://localhost:9137/app.jdt
```

- Ścieżki są względem `--dir` i nie mogą z niego wychodzić (także przez dowiązania symboliczne, dla baz, kopii zapasowej i katalogu `walArchive`);
  jeden serwer obsługuje wiele baz. `jdbc:jadeite:tcp://host:port/mem:nazwa` to baza w pamięci procesu serwera.
- Limit połączeń `--max-connections` (domyślnie 100; nadmiarowi klienci dostają `53300`), przyrostowe czytanie ramek,
  TCP keepalive po obu stronach i `socketTimeout` po stronie klienta (0.5.0).
- Transakcje, MVCC, savepointy, streaming, tablice i cały SQL działają jak w trybie wbudowanym; rozłączenie klienta
  wycofuje jego otwartą transakcję. Metody sterownika (`backupTo`, `checkpoint`, `changePassword`, `lastCommit`)
  działają po TCP; `restore`/`pruneArchive` to operacje lokalne – uruchamiaj je na hoście serwera.
- Protokół jest **własny, nie PostgreSQL**: psql i pgAdmin się nie połączą; DBeaver/DataGrip działają po ręcznym
  dodaniu sterownika.
- Bezpieczeństwo: domyślnie nasłuch tylko na 127.0.0.1 (hasło i TLS opcjonalne); `--bind` na inny interfejs wymaga
  hasła (`--password`, w adresie `serverPassword`) **i** TLS (`--tls-keystore` PKCS12/JKS + `--tls-password`;
  w adresie `tls=true`, `sslTrustStore`, `sslTrustStorePassword`). Klient sprawdza łańcuch certyfikatu i nazwę hosta
  (certyfikat musi mieć SAN dla adresu). Złe hasło → `28000` z wykładniczym opóźnieniem kolejnych prób z tego adresu (0.5.0).

```bash
# certyfikat self-signed dla localhost (SAN musi pasować do adresu, którego używa klient)
keytool -genkeypair -alias jadeite -keyalg RSA -keysize 2048 -validity 365 \
    -dname "CN=localhost" -ext "SAN=dns:localhost,ip:127.0.0.1" \
    -keystore serwer.p12 -storetype PKCS12 -storepass changeit
keytool -exportcert -alias jadeite -keystore serwer.p12 -storepass changeit -file serwer.cer
keytool -importcert -alias jadeite -file serwer.cer -keystore trust.p12 -storetype PKCS12 -storepass changeit -noprompt

java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteServer --dir ./data \
    --password *** --tls-keystore serwer.p12 --tls-password changeit
```
```properties
spring.datasource.url=jdbc:jadeite:tcp://localhost:9137/app.jdt;serverPassword=secret;tls=true;sslTrustStore=trust.p12;sslTrustStorePassword=changeit
```

## Przykład: SQL

```rust
use jadeite::Db;

let db = Db::open("app.jdt")?;
db.execute("CREATE TABLE users (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name TEXT NOT NULL UNIQUE)", &[])?;
for row in db.query("INSERT INTO users (name) VALUES ($1) RETURNING id", &["Ala".into()])? {
    println!("nowe id: {}", row?[0]);
}

for row in db.query("SELECT name FROM users WHERE id = $1", &[1.into()])? {
    println!("{}", row?[0]);
}

let mut tx = db.begin()?;                // kilka instrukcji: wszystko albo nic
tx.execute("UPDATE users SET name = 'Ola' WHERE id = 1", &[])?;
tx.commit()?;

// sesja: jak połączenie z PostgreSQL – pamięta ustawienia `SET` (każde połączenie JDBC ma własną)
let s = db.session();
s.execute("SET hnsw.ef_search = 100", &[])?;  // do końca sesji; `SET LOCAL` – do końca transakcji
let mut tx = s.begin()?;                       // rollback cofa też `SET` z tej transakcji
```

## Przykład: klucz–wartość

```rust
use std::sync::Arc;
use jadeite::Db;

let db = Arc::new(Db::open("app.jdt")?); // obok powstaje app.jdt-wal (dziennik); Db: Send + Sync
db.put(b"user:1", b"Ala")?;              // autocommit

let mut tx = db.begin()?;                // transakcja pisząca: wszystko albo nic
tx.put(b"konto:1", b"90")?;              // (naraz jedna; inne czekają do busy_timeout → Error::Busy)
tx.put(b"konto:2", b"110")?;
tx.commit()?;                            // bez commit = rollback

let r = db.read();                       // snapshot: dowolnie wiele naraz, nigdy nie czeka
for item in r.prefix(b"user:") {
    let (key, value) = item?;
}
```

## Przykład: zaszyfrowana baza

```rust
use jadeite::{Db, Options};

let options = Options { password: Some("tajne".into()), ..Options::default() };
let db = Db::open_with("app.jdt", options)?; // nowa baza z hasłem = zaszyfrowany plik i WAL
db.change_password("nowe")?;                 // ułamek sekundy, niezależnie od rozmiaru bazy
```

Zgubionego hasła nie da się odzyskać.

## Przykład: kopia zapasowa w trakcie pracy

```rust
use jadeite::{BackupOptions, Encryption};

db.backup_to("app-kopia.jdt")?; // spójny stan z jednej chwili; inni dalej czytają i piszą
// kopia zaszyfrowana nowym kluczem (też sposób na zaszyfrowanie zwykłej bazy):
db.backup_with("app-tajna.jdt", BackupOptions { encryption: Encryption::Password("tajne".into()) })?;
```

To samo w SQL (0.9.0), np. z `JdbcTemplate`, skryptu albo DBeavera: `BACKUP TO 'app-kopia.jdt'` (nazwa może być parametrem: `BACKUP TO ?`).
Wynik to gotowa baza z tym samym szyfrowaniem, a nie ZIP jak w H2. Istniejący plik nie jest nadpisywany, w transakcji jest błąd `25001`,
a w trybie serwerowym plik musi leżeć w katalogu serwera (`42501`). Ścieżka względna liczy się od katalogu aplikacji (na serwerze: od `--dir`).

## Przykład: odtwarzanie do chwili (PITR)

Kopia zapasowa + archiwum WAL pozwalają odtworzyć bazę z dowolnej chwili po kopii – np. sprzed omyłkowego `DELETE`.

```rust
use jadeite::{Options, RestoreOptions, Until};

let db = Db::open_with("app.jdt", Options { wal_archive: Some("archiwum".into()), ..Options::default() })?;
db.backup_to("kopia.jdt")?;                    // punkt startowy odtwarzania
// ... praca; przy każdym checkpoincie zatwierdzone transakcje trafiają do archiwum
db.query("SELECT pg_create_restore_point('przed-migracja')", &[])?;  // nazwany punkt, jak w PostgreSQL
let n = db.last_commit();                      // numer ostatniej transakcji

let r = jadeite::restore("odtworzona.jdt", RestoreOptions {
    backup: "kopia.jdt".into(),
    archive: "archiwum".into(),
    until: Until::Point("przed-migracja".into()), // albo Until::Time(chwila), Until::Commit(n), Until::Latest
    password: None,
})?;
jadeite::prune_archive("archiwum", "nowsza-kopia.jdt", None)?; // segmenty sprzed nowszej kopii są zbędne
```

W Javie: `;walArchive=archiwum` w adresie, `JadeiteDriver.restore(cel, kopia, archiwum, RestoreTarget.time(chwila), hasło)`,
`JadeiteDriver.pruneArchive(...)`, `connection.unwrap(JadeiteConnection.class).lastCommit()`.

## Przykład: JSON

```rust
use jadeite::{Jsonb, Value};

db.execute("CREATE TABLE doc (id INT PRIMARY KEY, body JSONB)", &[])?;
db.execute("INSERT INTO doc VALUES (1, $1)", &[Value::Jsonb(Jsonb::parse(r#"{"name": "Ala", "tags": ["a"]}"#)?)])?;
let rows = db.query(r#"SELECT body->>'name' FROM doc WHERE body @> '{"tags": ["a"]}'"#, &[])?;
```

## Przykład: wyszukiwanie pełnotekstowe

```sql
CREATE TABLE doc (id INT PRIMARY KEY, title TEXT, body TEXT, v TSVECTOR);
UPDATE doc SET v = setweight(to_tsvector('polish', title), 'A') || to_tsvector('polish', body);
-- „laptopy” znajdzie też „laptop”, „laptopów”…; bez ogłoszeń ze słowem „używany”
SELECT id, ts_headline('polish', body, q) FROM doc, websearch_to_tsquery('polish', 'tanie laptopy -używany') q
WHERE v @@ q ORDER BY ts_rank(v, q) DESC LIMIT 10;
```

Podział tekstu na słowa (liczby, e-maile, adresy URL, słowa z łącznikiem) daje te same wyniki co PostgreSQL – sprawdza to test
zgodności z wynikami prawdziwego serwera. Różnice w rzadkich przypadkach opisuje `core/tests/data/postgres/fts.differences`.

## Przykład: wektory (jak pgvector)

```sql
CREATE TABLE item (id INT PRIMARY KEY, title TEXT, embedding VECTOR(3));
INSERT INTO item VALUES (1, 'kot', '[1,0.5,0]'), (2, 'pies', '[0.9,0.6,0.1]'), (3, 'samochód', '[0,0.1,1]');
-- pięć najbliższych (odległość cosinusowa; `<->` = euklidesowa, `<#>` = ujemny iloczyn skalarny, `<+>` = L1)
SELECT id, title FROM item ORDER BY embedding <=> '[1,0.5,0.05]' LIMIT 5;

-- indeks HNSW (wynik przybliżony, jak w pgvector): klasa operatorów wybiera odległość
CREATE INDEX ON item USING hnsw (embedding vector_cosine_ops) WITH (m = 16, ef_construction = 64);
SET hnsw.ef_search = 100;                    -- więcej kandydatów: wolniej, ale dokładniej (domyślnie 40)
SET hnsw.iterative_scan = relaxed_order;     -- z WHERE szukaj dalej, aż zbierze się LIMIT wierszy
SELECT id, title FROM item WHERE id > 1 ORDER BY embedding <=> '[1,0.5,0.05]' LIMIT 5;
```

Z Javy wektor to `float[]`: `ps.setObject(1, new float[] {1, 0.5f, 0})`, `rs.getObject(1, float[].class)`. Te same wyniki, komunikaty
i kody błędów co pgvector – sprawdza to test zgodności z prawdziwym PostgreSQL z pgvector. Indeks HNSW działa jak w pgvector:
planer używa go dla `ORDER BY kolumna <operator> wartość LIMIT n`, gdy operator pasuje do klasy indeksu; `SET` działa w sesji
(`db.session()` w Ruście, każde połączenie JDBC ma własną). Bez indeksu wyszukiwanie najbliższych czyta całą tabelę.

## Co już działa

| Obszar | Szczegóły |
|---|---|
| Format pliku | strony 4 KiB, nagłówek z magic/wersją, lista wolnych stron; węzły jako strony slotowe (wyszukiwanie binarne, zmiany w miejscu) |
| Integralność | CRC32C (sprzętowe) na każdej stronie, zasiane numerem strony – wykrywa też zapis pod zły adres |
| SQL | `CREATE/ALTER/DROP SCHEMA` (0.10.0), `SET search_path`, `current_schema()`, `CREATE/DROP TABLE`, `INSERT` (także `ON CONFLICT DO NOTHING / DO UPDATE`, 0.6.0), `SELECT` (`WHERE`, `ORDER BY`, `LIMIT`, `OFFSET`, `FETCH`), `UPDATE` (także `... FROM`, 0.5.0), `DELETE` (także `... USING`, 0.5.0), `MERGE` (`WHEN [NOT] MATCHED [BY TARGET/SOURCE]`, `RETURNING` + `merge_action()`, 0.6.0), `RETURNING`, `TRUNCATE` (`RESTART IDENTITY`, `CASCADE`); widoki (`CREATE [OR REPLACE] VIEW`, `DROP VIEW ... CASCADE`, `ALTER VIEW ... RENAME / SET SCHEMA`, zależności jak w PostgreSQL, zapis przez proste widoki z `WITH CHECK OPTION`); widoki zmaterializowane (`CREATE MATERIALIZED VIEW`, `REFRESH [CONCURRENTLY]`, indeksy); `GROUP BY`, `HAVING`, `DISTINCT`, agregaty (`string_agg`, `json_agg`, `json_object_agg`, `FILTER (WHERE ...)`, `ORDER BY` w agregacie – 0.8.0); `JOIN` (`INNER`, `LEFT`, `RIGHT`, `FULL`, `CROSS`, `NATURAL` – 0.6.0, `USING`); podzapytania (`IN`, `EXISTS`, `ANY`/`ALL`, w `FROM`, zależne od wiersza, `LATERAL` przed podzapytaniem – 0.5.0); `CASE`; `INSERT ... SELECT`; `WITH` (także `RECURSIVE` oraz modyfikujące `WITH d AS (INSERT/UPDATE/DELETE ... RETURNING)` z izolacją snapshotu jak w PostgreSQL – 0.6.0; także przed `INSERT`/`UPDATE`/`DELETE`/`MERGE` i z `MERGE` w środku – 0.7.0); `UNION`, `INTERSECT`, `EXCEPT`, `VALUES`; funkcje okna (`row_number`, `rank`, `lag`, `sum(...) OVER` itd., ramki `ROWS`/`RANGE`/`GROUPS` – 0.6.0); `EXPLAIN SELECT`; funkcje formatujące `to_char`/`to_date`/`to_timestamp`/`format` (0.5.0); `PRIMARY KEY`, `UNIQUE`, `CHECK`, `NOT NULL`, `DEFAULT`; `IDENTITY`, sekwencje; `CREATE [UNIQUE] INDEX` (z `ASC`/`DESC`, `NULLS FIRST/LAST` i `INCLUDE` – 0.5.0), także na wyrażeniach (`lower(email)`, `(body->>'email')`) i częściowe (`WHERE deleted_at IS NULL`); indeksy GIN (`USING gin`) dla `tsvector`, `jsonb` i tablic; klucze obce (`CASCADE`, `SET NULL`, `SET DEFAULT`, `RESTRICT`); `ALTER TABLE`, `ALTER SEQUENCE`, `ALTER ... SET SCHEMA` (0.10.0), `ALTER INDEX ... RENAME TO` (0.8.0); `REINDEX` (także `REINDEX SCHEMA`, 0.10.0; 0.7.0); `VACUUM` (0.8.0); `SELECT ... FOR UPDATE` (`NOWAIT`, `SKIP LOCKED`, `OF`; blokady wierszy – 0.7.0); `information_schema`; parametry `$1`; kody błędów SQLState jak w PostgreSQL |
| Sesja | `db.session()` (w JDBC: każde połączenie) pamięta ustawienia: `SET` (do końca sesji, rollback cofa), `SET LOCAL` (do końca transakcji), `RESET`, `RESET ALL`, `SHOW`; parametry wyszukiwania wektorowego jak w pgvector: `hnsw.ef_search`, `hnsw.iterative_scan`, `hnsw.max_scan_tuples`, `hnsw.scan_mem_multiplier` (zakresy i komunikaty błędów jak w PostgreSQL); strefa czasowa `SET TIME ZONE 'Europe/Warsaw'` (0.6.0; domyślnie UTC, niezależnie od strefy komputera i JVM); `SET` przez `Db::execute` bez sesji → `0A000` |
| Typy SQL | `SMALLINT`, `INTEGER`, `BIGINT`, `NUMERIC(p,s)`, `REAL`, `DOUBLE PRECISION`, `CHAR(n)`, `DATE`, `TIME`, `TIMESTAMP`, `TIMESTAMPTZ`, `INTERVAL` (z polami i precyzją, np. `INTERVAL DAY TO SECOND(3)`), `UUID`, `BOOLEAN`, `TEXT`, `VARCHAR(n)`, `BYTEA`, `JSON`, `JSONB`, `JSONPATH`, `TSVECTOR`, `TSQUERY`, `VECTOR(n)`, `HALFVEC(n)`, `SPARSEVEC(n)`, `BIT(n)`, `BIT VARYING(n)` oraz tablice dowolnego z nich (`typ[]`, `typ ARRAY`) |
| Funkcje, procedury i wyzwalacze | jak w PostgreSQL (0.9.0): `LANGUAGE sql` (wiele instrukcji, DML i sekwencje) i `LANGUAGE plpgsql` (zmienne, `%TYPE`/`%ROWTYPE`, `IF`/`CASE`/`LOOP`/`WHILE`/`FOR`/`FOREACH`, DML, `RETURNING INTO [STRICT]`, `EXCEPTION`, `EXECUTE`, kursory, zmiany schematu, `RAISE`/`SQLWarning`, numer linii w `Where:`), `RETURNS SETOF`/`TABLE`/tabela, parametry `IN`/`OUT`/`INOUT`/`VARIADIC`/`DEFAULT`, argumenty z nazwą, własne funkcje w `DEFAULT`/`CHECK`/indeksach/`USING`/`WHEN`; `DO $$ ... $$`, `CREATE PROCEDURE`/`CALL` (z `COMMIT`/`ROLLBACK` poza transakcją), JDBC `CallableStatement` (`{call ...}`, `{? = call ...}`); wyzwalacze `BEFORE`/`AFTER` `ROW`/`STATEMENT`, `INSTEAD OF` na widokach, `CONSTRAINT TRIGGER` (`DEFERRABLE`), `TRUNCATE`, `REFERENCING`, `ENABLE`/`DISABLE TRIGGER`, kaskady FK i limit głębokości 32; `information_schema.routines`/`parameters`/`triggers` oraz `DatabaseMetaData.getFunctions`/`getProcedures` |
| Sortowania | jak w PostgreSQL (0.8.0): `CREATE COLLATION` (ICU, także bez rozróżniania wielkości liter: `locale = 'und-u-ks-level2', deterministic = false`), wbudowane `"pl-x-icu"`, `"unicode"`, `"C"`; `COLLATE` na kolumnie, wyrażeniu i części indeksu – działa też w kluczach, `UNIQUE`, kluczach obcych, JOIN-ach, `GROUP BY` i `LIKE` |
| JSON | jak w PostgreSQL: `jsonb` (postać binarna, klucze posortowane, kolejność i równość – także w kluczu głównym, `UNIQUE` i indeksie) i `json` (sprawdzony tekst); operatory `->`, `->>`, `#>`, `#>>`, `@>`, `<@`, `?`, `?\|`, `?&`, `\|\|`, `-`, `#-`; funkcje `to_jsonb`, `jsonb_build_object/array`, `jsonb_set`, `jsonb_insert`, `jsonb_typeof`, `jsonb_array_length`, `jsonb_strip_nulls`, `jsonb_pretty`, `jsonb_extract_path(_text)` (i odpowiedniki `json_*`), agregaty `json_agg`, `json_object_agg` (0.8.0), `jsonb_agg`, `jsonb_object_agg`; indeks GIN (`jsonb_ops` dla `@>`, `?`, `?\|`, `?&`; `jsonb_path_ops` – mniejszy, tylko `@>`); ścieżki SQL/JSON (`jsonpath`, operatory `@?`/`@@`, `jsonb_path_exists/match/query_first/query_array/query`, tryby `lax`/`strict`, filtry, zmienne, metody `.size()`/`.type()`/`.double()`/... – 0.5.0; daty i czas `.datetime()`/`.date()`/`.time()`/`.timestamp()`/... i funkcje `jsonb_path_*_tz` – 0.6.0); te same komunikaty i kody błędów co PostgreSQL |
| Funkcje skalarne | jak w PostgreSQL (te same typy wyników i kody błędów): tekst – `substring`/`substr` (także `FROM wzorzec` i `FOR escape`), `position`/`strpos`, `trim` (`BOTH`/`LEADING`/`TRAILING`), `btrim`/`ltrim`/`rtrim`, `left`, `right`, `lpad`, `rpad`, `repeat`, `reverse`, `replace`, `initcap`, `concat`, `concat_ws`, `split_part`, `starts_with`, `overlay`, `chr`, `ascii`, `octet_length`, `bit_length`, `encode`/`decode` (0.8.0; oraz wcześniejsze `upper`, `lower`, `length`, `coalesce`, `nullif`...); wyrażenia regularne (0.5.0) – operatory `~`/`~*`/`!~`/`!~*`, `SIMILAR TO`, `regexp_replace`, `regexp_match`, `regexp_split_to_array`, `regexp_count`, `regexp_instr`, `regexp_like`, `regexp_substr`; liczby – `ceil`, `floor`, `trunc`, `round`, `sign`, `mod`, `power`, `sqrt`, `cbrt`, `exp`, `ln`, `log`, `pi`, funkcje trygonometryczne, `random`, `greatest`, `least`; daty – `extract`, `date_part`, `date_trunc`, `localtime`, `age`, `justify_days`/`justify_hours`/`justify_interval`, `make_interval`; argumenty z nazwą, np. `make_interval(days => 3)` (0.8.0); działania na datach jak w PostgreSQL (`now() - interval '1 day'`, `timestamp - timestamp`, `interval * 2`, `sum`/`avg` interwałów) |
| Pełny tekst | jak w PostgreSQL: typy `tsvector` i `tsquery`, `to_tsvector`, `to_tsquery`, `plainto_tsquery`, `phraseto_tsquery`, `websearch_to_tsquery` (składnia wyszukiwarki: `"fraza"`, `or`, `-słowo`), operator `@@` (też `tekst @@ tekst`), frazy (`<->`, `<N>`), prefiksy (`kot:*`), wagi (`setweight`, `kot:A`); ranking `ts_rank`, `ts_rank_cd` (z wagami i normalizacją); `ts_headline` (fragmenty z zaznaczeniem, opcje `MaxWords`, `MinWords`, `MaxFragments`, `StartSel`...); `length`, `strip`, `numnode`, `querytree`, `ts_delete`, `ts_filter`, `array_to_tsvector`, `tsvector_to_array`, operatory `\|\|`, `&&`, `!!`; konfiguracje `simple` i 31 języków jak w PostgreSQL 19 (`polish`, `english`, `german`, `french`, `russian`...; stemmery z najnowszego Snowball 3.2), listy stop-słów jak w PostgreSQL – a `polish` ma własną (PostgreSQL 19 nie ma listy dla polskiego); indeks GIN (`CREATE INDEX ... USING gin (v)` albo na `to_tsvector('polish', body)`) dla `@@` |
| Wektory | jak w pgvector: `vector` (`float4`, do 16 000 wymiarów), `halfvec` (`float2`), `sparsevec` (rzadki, do 16 000 niezerowych elementów) i `bit`; odległości `<->` (L2), `<#>` (ujemny iloczyn skalarny), `<=>` (cosinusowa), `<+>` (L1), `<~>` (Hamminga), `<%>` (Jaccarda) i funkcje `l2_distance`, `inner_product`, `cosine_distance`, `l1_distance`, `hamming_distance`, `jaccard_distance`; `vector_dims`, `vector_norm`, `l2_norm`, `l2_normalize`, `binary_quantize`, `subvector`, `+`, `-`, `*`, `\|\|`; agregaty `avg`, `sum`; rzutowania między rodzajami wektorów i z tablic (`ARRAY[1,2,3]::vector`); porównania, klucz główny, `UNIQUE` i indeks B-drzewa na wektorze; indeks **HNSW** jak w pgvector (`USING hnsw`, klasy `vector_l2_ops`, `vector_ip_ops`, `vector_cosine_ops`, `vector_l1_ops`, te same dla `halfvec` i `sparsevec`, `bit_hamming_ops`, `bit_jaccard_ops`; `WITH (m, ef_construction)`; częściowy i na wyrażeniu, np. `(binary_quantize(v)::bit(1536))`; `hnsw.ef_search`, `hnsw.iterative_scan` = `strict_order`/`relaxed_order`, `hnsw.max_scan_tuples`, `hnsw.scan_mem_multiplier`; usunięcie wiersza od razu naprawia graf, bez `VACUUM`) |
| Ciągi bitów | jak w PostgreSQL: `bit(n)`, `bit varying(n)`, literały `B'1010'` i `X'A5'`, `&`, `\|`, `#`, `~`, `<<`, `>>`, `\|\|`, `length`, `bit_count`, `get_bit`, `set_bit`, rzutowania na liczby i z liczb |
| Tablice | jak w PostgreSQL (0.3.0): kolumny `int[]`, `text[]`, `INTEGER ARRAY`… z elementami każdego typu, do 6 wymiarów, własne dolne indeksy (`'[0:2]={a,b,c}'`), `NULL` w środku; tekst wejścia i wyjścia jak w PostgreSQL; `ARRAY[...]` (też `ARRAY[[1,2],[3,4]]`), `ARRAY(SELECT ...)`; `a[i]`, `a[i][j]`, wycinki `a[2:3]`, `a[:2]`; przypisanie `UPDATE ... SET a[2] = 5` (tablica rośnie, luki to `NULL`); porównania i sortowanie jak `array_cmp` (też klucz główny, `UNIQUE`, indeks B-drzewa); `= ANY(tablica)`, `<> ALL(tablica)`; operatory `\|\|`, `@>`, `<@`, `&&`; funkcje `array_append/prepend/cat`, `array_length/lower/upper/ndims/dims`, `cardinality`, `array_position(s)`, `array_remove/replace`, `array_to_string`, `string_to_array`, `array_fill`, `trim_array`, `array_reverse`, `array_sort`, `array_shuffle`, `array_sample`, `generate_subscripts`; agregat `array_agg` (też na tablicach i w oknach); `VARIADIC`; rzutowania między tablicami i na/z wektorów (`vector::real[]`); `unnest(kolumna)`; integracja z JSON (`to_jsonb`, `jsonb - text[]`, ścieżki z `text[]`) i pełnym tekstem (`tsvector_to_array`, `ts_delete`, `setweight`, `ts_filter`, `ts_rank`); pełne JDBC (`java.sql.Array`, Hibernate `List<String>`/`String[]`/`int[]`, Flyway, Liquibase); indeks **GIN** (`USING gin` / `array_ops`) dla `@>`, `<@`, `&&`, `=` |
| Funkcje w FROM | `generate_series` (liczby całkowite, `numeric` i daty z krokiem `interval`), `generate_subscripts`, `unnest`, `jsonb_array_elements(_text)`, `jsonb_each(_text)`, `jsonb_object_keys` (i odpowiedniki `json_*`), `jsonb_path_query`, `regexp_matches`, `regexp_split_to_table`; `WITH ORDINALITY`, aliasy kolumn; argumenty mogą czytać tabele stojące wcześniej w FROM (jak `LATERAL` w PostgreSQL), np. `FROM doc, jsonb_array_elements(doc.body->'tags') t`; wiersze powstają na bieżąco (`LIMIT` przerywa liczenie); zwykła funkcja w FROM daje jeden wiersz (`FROM doc, to_tsquery('kot') q`); od 0.8.0 także w liście SELECT, `GROUP BY` i `ORDER BY` (`SELECT unnest(tagi) AS tag, count(*) ... GROUP BY tag`) |
| Cache | współdzielony, 16 części (blokady odczytu), algorytm CLOCK, rozmiar konfigurowalny |
| B+drzewo | insert/get/delete, zakresy, prefiksy, iterator |
| Duże wartości | do 1 GiB: gdy klucz + wartość > 1000 B, wartość trafia do łańcucha stron przepełnienia, liść trzyma tylko odwołanie |
| Kompresja | domyślnie włączona dla wartości > ~1 KB (LZ4), tylko gdy faktycznie oszczędza miejsce; po kompresji wartość często mieści się w liściu; `Options::compression = false` wyłącza |
| Wydajność | zero-copy przy schodzeniu po drzewie, wyszukiwanie binarne, insert/usuwanie w miejscu bez przebudowy strony, suffix truncation separatorów, podział 100/0 dla rosnących kluczy (99% wypełnienia) |
| Miejsce na dysku | puste strony wracają na listę wolnych i są używane ponownie (zwolnione strony są zerowane); `VACUUM` (0.8.0) łączy pofragmentowane strony i zmniejsza plik na dysku |
| Transakcje | ACID: `begin()/commit()/rollback()`, autocommit; WAL z odtwarzaniem po awarii; tryby trwałości `Full` (fsync przy commicie) i `Normal` |
| Savepointy | `SAVEPOINT`, `ROLLBACK TO SAVEPOINT`, `RELEASE SAVEPOINT` jak w PostgreSQL (także cofanie DDL i `SET`; po błędzie w transakcji wolno wrócić do savepointu), w Ruście `tx.savepoint/rollback_to/release`, w JDBC `Connection.setSavepoint` – działa `PROPAGATION_NESTED` w Springu (z `JdbcTransactionManager`) |
| Baza w pamięci | `Db::memory()`, w JDBC `jdbc:jadeite:mem:nazwa` (wspólna dla połączeń w procesie, `keepAlive`) i `jdbc:jadeite:mem:` (prywatna); te same transakcje, MVCC i SQL co w pliku, bez dysku – autocommit ~510 tys. INSERT/s (plik: ~260/s z `Full`, ~59 tys./s z `Normal`); zapis do pliku przez `backup_to` |
| Tryb serwerowy | jak w H2 (0.4.0): `JadeiteServer` z `main()` w JAR-ze sterownika, URL `jdbc:jadeite:tcp://host:port/ścieżka`; własny protokół (nie PostgreSQL – psql/pgAdmin się nie połączą, DBeaver/DataGrip po dodaniu sterownika); wiele baz na serwerze, ścieżki ograniczone do katalogu; hasło + TLS (poza loopback wymagane); transakcje, MVCC, streaming i metody sterownika jak wbudowane; rozłączenie klienta = rollback |
| Współbieżność | MVCC: czytelnicy widzą spójny snapshot i nie blokują pisarza (ani on ich); jeden pisarz naraz; group commit (wspólny fsync dla commitów z wielu wątków) |
| Kopia zapasowa | `backup_to`, w JDBC `backupTo`, w SQL `BACKUP TO 'plik'` (0.9.0); online ze snapshotu (bez blokowania pracy), atomowa (plik pojawia się dopiero gotowy), każda strona sprawdzona; przy okazji zaszyfrowanie, odszyfrowanie lub wymiana klucza |
| Odtwarzanie do chwili (PITR) | archiwum WAL (`Options::wal_archive`, w JDBC `walArchive`): przy checkpoincie zatwierdzone transakcje trafiają do segmentu (zapis atomowy, w zaszyfrowanej bazie zaszyfrowany); każda transakcja ma numer i czas commitu; `restore` z kopii zapasowej do końca archiwum, do chwili, do numeru transakcji albo do punktu z `pg_create_restore_point`; dziura w archiwum, uszkodzony segment albo nieosiągnięty cel to błąd, nie cichy, niepełny wynik; `prune_archive` usuwa segmenty sprzed kopii |
| Szyfrowanie | opcjonalne, plik i WAL: XAES-256-GCM (AES-256-GCM z 24-bajtowym nonce) na każdej stronie, wykrywa zmienione i zamienione strony; klucz chroniony hasłem przez Argon2id |
| Testy awarii | symulowany dysk, awaria przy każdej operacji zapisu (także w trakcie odtwarzania), rozdarte i zgubione zapisy |
| Bezpieczeństwo | blokada pliku na wyłączność, dekodowanie stron odporne na uszkodzenia (błąd, nigdy panika), `check_integrity()` |

## Wyniki (1 mln kluczy 8 B, wartości 100 B, cache 128 MiB, MacBook Air / Apple Silicon)

| Operacja | op/s |
|---|---|
| insert sekwencyjny (1 transakcja) | ~3 170 000 |
| insert losowy (1 transakcja) | ~1 370 000 |
| get losowy, 1 wątek | ~1 410 000 |
| get losowy, 8 wątków | ~3 660 000 |
| pełny skan | ~18 100 000 |
| autocommit, `SyncMode::Full` (fsync przy każdym commicie) | ~250 |
| autocommit, `SyncMode::Full`, 8 wątków (group commit) | ~1 000 |
| autocommit, `SyncMode::Normal` | ~118 000 |
| odczyt strony spoza cache: zwykła / zaszyfrowana baza | ~660 000 / ~330 000 |
| kopia zapasowa online: zwykła / zaszyfrowana baza | ~3 200 / ~1 300 MiB/s |
| dokumenty JSON 2 KB: zapis bez / z kompresją | ~908 / ~804 MiB/s (plik 393 → 79 MiB) |
| dokumenty JSON 64 KiB: odczyt spoza cache bez / z kompresją | ~90 000 / ~65 000 (plik 133 → 39 MiB) |
| SQL: INSERT (1 transakcja) | ~1 680 000 |
| SQL: INSERT z `IDENTITY` i losowym `UNIQUE` (1 transakcja) | ~990 000 |
| SQL: SELECT po kluczu głównym | ~1 240 000 |
| SQL: SELECT po kolumnie `UNIQUE` | ~940 000 |
| SQL: SELECT zakresu 20 wierszy przez indeks | ~88 000 |
| SQL: `ORDER BY k DESC LIMIT 20` przez indeks | ~120 000 |
| SQL: UPDATE po kluczu głównym (1 transakcja) | ~890 000 |
| SQL: GROUP BY, 100 grup | ~10 400 000 wierszy/s |
| SQL: JOIN 1 mln × 1 mln wierszy (po kluczu / tablica skrótów) | ~1 250 000 / ~1 070 000 wierszy/s |
| SQL: UNION 2 × 1 mln wierszy | ~3 930 000 wierszy/s |
| SQL: `row_number()` w 100 grupach | ~1 960 000 wierszy/s |
| SQL: `generate_series` | ~30 100 000 wierszy/s |
| SQL: LATERAL `jsonb_array_elements_text` | ~14 100 000 elementów/s |
| SQL: SELECT przez indeks na wyrażeniu `(body->>'email')` | ~605 000 |
| SQL: `CREATE INDEX ... USING gin` na `tsvector` (100 tys. dokumentów po 10 słów) | ~262 000 dokumentów/s |
| SQL: `v @@ 'słowo'` przez indeks GIN (~100 trafień na zapytanie) | ~12 500 zapytań/s |
| SQL: INSERT `vector(128)` (1 transakcja) | ~585 000 |
| SQL: `ORDER BY v <-> $1 LIMIT 10` bez indeksu, 128 wymiarów | ~2 990 000 wierszy/s |
| SQL: `CREATE INDEX ... USING hnsw` (100 tys. × `vector(128)`, `m = 16`, `ef_construction = 64`) | ~2 000 wierszy/s (~50 s) |
| SQL: `ORDER BY v <-> $1 LIMIT 10` przez HNSW, `ef_search` 40 / 200 | ~4 000 / ~1 060 zapytań/s |
| SQL: INSERT / DELETE `vector(128)` z indeksem HNSW | ~1 200 / ~500 |
| SQL autocommit INSERT: baza w pamięci / plik `Normal` / plik `Full` | ~510 000 / ~59 000 / ~260 |
| JDBC (Java 25): INSERT w 1 transakcji / SELECT po kluczu głównym | ~980 000 / ~850 000 |

## Ograniczenia obecnej wersji

- Funkcje użytkownika i wyzwalacze (0.9.0): `LANGUAGE sql` (w tym wiele instrukcji, DML i sekwencje), `LANGUAGE plpgsql` (zmiany danych, `RETURNING INTO`, `FOR ... IN DML`, sekwencje, bloki `EXCEPTION`, `EXECUTE`, kursory, zmiany schematu, pamięć planów `IF [NOT] EXISTS`), bloki `DO`, procedury i `CALL` (z `COMMIT`/`ROLLBACK` poza transakcją) oraz wyzwalacze `BEFORE`/`AFTER` `FOR EACH ROW`/`STATEMENT` (`CREATE [OR REPLACE] TRIGGER`, `DROP TRIGGER`, `ALTER TRIGGER ... RENAME TO`, `ALTER TABLE ... ENABLE|DISABLE TRIGGER { name | ALL | USER }`, `NEW`/`OLD`/`TG_*`, `WHEN`, `UPDATE OF`, kaskady FK, limit głębokości 32). Także funkcje zwracające wiersze, parametry `OUT`/`VARIADIC`/`DEFAULT` oraz własne funkcje w `DEFAULT`, `CHECK`, indeksach, `USING` i `WHEN`. Także `INSTEAD OF` na widokach, `CONSTRAINT TRIGGER` odkładane do końca transakcji, `TRUNCATE` i tabele przejściowe (`REFERENCING`). Komunikaty `RAISE NOTICE`/`INFO`/`WARNING` trafiają do JDBC jako `SQLWarning`, błędy podają numer linii (`Where:`, `PG_EXCEPTION_CONTEXT`), a `DatabaseMetaData` zwraca metadane funkcji i procedur. Głębokość rekurencji zależy od rozmiaru stosu wątku (w Javie `-Xss`). Brak `ENABLE REPLICA`/`ALWAYS TRIGGER`.
- SQL: ramki okien `ROWS`/`RANGE`/`GROUPS`, `NATURAL JOIN` i `WITH` ze zmianą danych działają (0.6.0), ale bez `EXPLAIN` dla zmian danych; `DEFERRABLE` działa dla kluczy obcych i `UNIQUE` (0.8.0), ale nie dla klucza głównego; klucz indeksu ≤ 512 B.
- Widoki: bez `TEMP`/`RECURSIVE`, `ALTER VIEW` tylko z `RENAME`, zapis przez proste widoki albo wyzwalacze `INSTEAD OF` (0.9.0); zmiana nazwy
  kolumny, której widok używa w `JOIN ... USING`, daje `0A000`. `REFRESH MATERIALIZED VIEW CONCURRENTLY` podmienia wszystkie wiersze jak zwykły `REFRESH`.
- Indeksy: `DESC`, `NULLS FIRST/LAST` i `INCLUDE` na części klucza działają (0.5.0); bez `CONCURRENTLY`. Indeks częściowy jest używany, gdy warunek zapytania zawiera warunek indeksu wprost (albo `x IS NOT NULL` wynika z porównania `x`); PostgreSQL dowodzi też np. `x > 10` z `x > 5`. Tylko indeks na samych kolumnach (bez `WHERE`) może być celem klucza obcego i ograniczeniem `UNIQUE`.
- Indeksy GIN: na jednej kolumnie lub wyrażeniu (wielokolumnowe → `0A000`), bez `fastupdate` i parametrów klas operatorów; planer łączy
  warunki `AND` (`v @@ 'a' AND j ? 'k'` – oba z jednego indeksu), ale nie `OR` między osobnymi warunkami WHERE (`v @@ 'a' OR v @@ 'b'` czyta
  całą tabelę; `v @@ 'a | b'` używa indeksu). Każda para (słowo, wiersz) to osobny wpis w B+drzewie, więc indeks jest większy niż w
  PostgreSQL (tam listy wierszy są kompresowane). Napisy w `jsonb_ops` dłuższe niż 200 B są w indeksie obcinane (wiersz i tak jest sprawdzany).
- Wektory: bez IVFFlat; `avg`/`sum` wektorów w ruchomym oknie liczone od nowa dla każdej ramki. Ciągi bitów bez `substring`, `overlay` i `position`.
- HNSW: wynik przybliżony, jak w pgvector (test zgodności go nie obejmuje). Budowa indeksu jest jednowątkowa i idzie wiersz po wierszu przez
  zwykłe strony (pgvector buduje graf w pamięci, równolegle). Strony usuniętych węzłów są używane ponownie, ale do pliku wracają dopiero po
  `DROP INDEX` (albo przepisaniu tabeli). Limit pamięci `iterative_scan` jest liczony w przybliżeniu. Przy
  bardzo małym `m` (2–4) po wielu usunięciach pojedyncze wiersze mogą przestać być znajdowane, a indeks zbudowany przed 0.8.0 może pomijać małą grupę
  prawie jednakowych wektorów daleko od reszty; w obu przypadkach pomaga `REINDEX`.
- JSON i agregaty: `string_agg`, `json_agg`, `json_object_agg`, `FILTER (WHERE ...)` i `ORDER BY` w agregacie działają (0.8.0; `ORDER BY` w oknie z `OVER` daje `0A000`); brak `jsonb_set_lax`; `jsonpath` ma pełną składnię i metody z PostgreSQL 19, tylko `id` z `.keyvalue()`
  to zwykły numer obiektu.
- JDBC: składnia `{call ...}`, `{? = call ...}` oraz parametry `IN`/`OUT`/`INOUT` (odczyt po indeksie i po nazwie) działają od 0.9.0; brak nazwanych parametrów wejściowych i rejestracji `OUT` po nazwie, wyników
  przewijanych i modyfikowalnych, sekwencji `{fn ...}`.
- JDBC `Blob` i `Clob` (0.6.0) to kopie całej wartości w pamięci (`bytea` i `text`), a nie strumień z pliku; zmiana trafia do bazy dopiero przez `setBlob`/`setClob`.
- `Statement.cancel` i `setQueryTimeout` działają (0.6.0, też po sieci), ale nie przerywają samego sortowania w pamięci (instrukcja kończy się
  zaraz po nim), checkpointu ani kopii robionej metodą `backupTo` (`BACKUP TO` w SQL przerywają).
- Tryb serwerowy: własny protokół (psql/pgAdmin się nie połączą); `restore`/`pruneArchive` tylko lokalnie na hoście serwera
  (`0A000` zdalnie); jeden pisarz na bazę jak w trybie wbudowanym.
- Liquibase: brak zmian `createProcedure` i `createTrigger` (procedury i wyzwalacze twórz w `<sql>` ze `splitStatements="false"`); `diff` nie jest testowane, a `generateChangelog` tylko w podstawowym zakresie.
- `SET`: tylko `TIME ZONE`, `synchronous_commit` (0.7.0) i parametry `hnsw.*`; inne (`search_path`, `TRANSACTION`...) i `SHOW ALL` dają `0A000`.
- `SELECT ... FOR UPDATE` (także `FOR SHARE`, `OF`, `NOWAIT`, `SKIP LOCKED`) w transakcji JDBC blokuje pojedyncze wiersze (0.7.0), ale naraz
  nadal pisze jedna transakcja: zapis obok blokady młodszej niż sekunda czeka do tej sekundy. Wiersze tabeli bez klucza głównego, widoku
  i podzapytania, więcej niż 10 000 wierszy w transakcji oraz `FOR UPDATE` w transakcji SERIALIZABLE i w `db.begin()` w Ruście blokują całą bazę.
- Funkcje skalarne: regex działa (0.5.0, własny silnik ARE; matcher backtrackujący – patologiczne wzorce mogą być wolne):
  operatory `~`/`~*`/`!~`/`!~*`, `regexp_replace/match/matches/split_to_array/split_to_table/count/instr/like/substr`,
  `substring(x FROM wzorzec)` i `FOR escape`, `SIMILAR TO` (SQL:2003 → ARE), lookbehind i `(?#komentarze)` jak w PostgreSQL 19. `sqrt`/`exp`/`ln`/`log`/`power`
  liczą dokładnie na `numeric` (0.6.0). Brak roku we wzorcu `to_date` daje `22008` (PostgreSQL zwraca datę BC, której Jadeite nie ma).
- Funkcje zwracające wiersze działają w FROM i w liście SELECT (0.8.0), ale te z kilkoma kolumnami wyniku (`jsonb_each`) tylko w FROM; `LATERAL` przed podzapytaniem działa (0.5.0), ale podzapytanie nie może czytać zapytania zewnętrznego dalej niż tabele po lewej (`0A000`).
- Strefa sesji (`SET TIME ZONE`, 0.6.0): przesunięcie najwyżej 18 godzin; w widoku, `CHECK`, `DEFAULT` i indeksie literał zależny od strefy sesji (`timestamptz '2024-07-01 12:00'`) jest poza UTC odrzucany (`0A000`) – trzeba dopisać przesunięcie. W Ruście `Value` wypisane poza zapytaniem jest zawsze w UTC (tekst w strefie sesji: `ts::text`). Brak typu `timetz`; daty tylko w formacie ISO; `INTERVAL` bez nieskończoności i bez stylów wyjścia innych niż domyślny PostgreSQL; `NUMERIC` bez `NaN` i nieskończoności. Nieobsługiwana składnia PostgreSQL daje błąd `0A000`.
- PITR: do odtwarzania nadaje się kopia z `backup_to` (z tym samym szyfrowaniem) – kopia z nowym kluczem lub odszyfrowana zaczyna
  nową „linię” i segmenty starej bazy do niej nie pasują. Segment powstaje przy checkpoincie, więc transakcje od ostatniego
  checkpointu są tylko w WAL bazy (`Until::Latest` ich nie zobaczy, cel za nimi to błąd); `db.checkpoint()` wymusza segment. Gdy
  zapis do archiwum się nie uda, commit i tak przechodzi, a WAL rośnie do skutecznego zapisu (jawny `checkpoint()` zgłasza błąd).
  Długo otwarty czytelnik opóźnia segment (jak reset WAL). Punkt przywracania zostaje także po wycofaniu transakcji, która go
  utworzyła (jak w PostgreSQL). `pg_create_restore_point` działa tylko w liście zwykłego `SELECT`.
- Szyfrowanie wybiera się przy tworzeniu bazy; istniejącą można zaszyfrować tylko przez kopię (`backup_with`) i podmianę pliku. Podpis stron nie wykrywa podłożenia starszej wersji tej samej strony.
- Kompresja razem z szyfrowaniem zdradza, jak dobrze dane się kompresują (rozmiar zajętego miejsca); kto przechowuje sekrety obok danych podawanych przez atakującego, może ją wyłączyć.
- Kompresowane są tylko duże wartości (> ~1 KB), każda osobno; strony drzewa nie są kompresowane.
- Jedna transakcja pisząca naraz (czytelników dowolnie wielu); współbieżni pisarze – później.
- `SyncMode::Full` na macOS: ~250 commitów/s z jednego wątku (koszt prawdziwego fsync); wiele wątków dzieli fsync.
- Klucz ≤ 512 B, wartość ≤ 1 GiB i w całości w pamięci (brak strumieniowania BLOB-ów).
- Liście nie są scalane po usunięciach (puste są zwalniane, niedopełnione zostają).

## Plan

1. ✅ Pager, strony, sumy kontrolne, buffer pool
2. ✅ B+drzewo
3. ✅ WAL, odtwarzanie po awarii, transakcje ACID
4. ✅ MVCC i współbieżność
5. ✅ Parser SQL, katalog, executor, klucze obce, `ALTER TABLE`, `information_schema`
6. ✅ JOIN-y, podzapytania, planer, `EXPLAIN`, `WITH`, `UNION`, funkcje okna
7. ✅ Szyfrowanie, kompresja dużych wartości
8. Backup online (✅), JSON (typy, operatory i funkcje ✅, funkcje w FROM ✅, indeksy na wyrażeniach i częściowe ✅), wyszukiwanie pełnotekstowe (typy, funkcje, ranking ✅; indeks GIN ✅), wektorowe (typy, operatory, funkcje ✅; sesja i `SET` ✅; indeks HNSW ✅), PITR ✅
9. Sterownik JDBC (Java FFM API, od 0.7.0 także JNI dla Javy 17–21; podstawa ✅, `DatabaseMetaData` + Hibernate/Flyway ✅, Liquibase ✅, `INTERVAL` ✅, biblioteki dla 8 platform i wydanie do Maven Central przez GitHub Actions ✅ – 0.1.0–0.9.0; tryb serwerowy ✅ – 0.4.0)

## Licencja

[Apache License 2.0](LICENSE). Listy stop-słów w `core/src/sql/stop/` (poza naszą `polish.stop`) pochodzą z projektu Snowball (licencja BSD) – patrz [NOTICE](NOTICE).
