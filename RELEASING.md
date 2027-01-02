# Wydanie do Maven Central

Wydanie robi CI (`.github/workflows/ci.yml`, zadanie `release`) po wypchnięciu tagu `v<wersja>`:
buduje bibliotekę natywną dla 8 platform, testuje sterownik na każdym systemie, składa jeden JAR z kompletem
bibliotek, podpisuje go (GPG) i wysyła do portalu Central. Wysłane wydanie czeka w portalu jako **validated** –
publikuje się je ręcznie, bo z Maven Central niczego nie da się usunąć ani poprawić.

Publikowane są `io.github.ashkanpotasu:jadeite-parent` (pom) i `io.github.ashkanpotasu:jadeite` (sterownik)
(JAR + `-sources` + `-javadoc`); `jadeite-spring-test`, `jadeite-spring2-test` i `jadeite-benchmark` nie.

JAR zawiera w `META-INF/` pliki `LICENSE`, `NOTICE` (Snowball – licencja BSD wymaga informacji przy dystrybucji binarnej)
i `THIRD-PARTY-NOTICES` (licencje bibliotek Rusta wkompilowanych w bibliotekę natywną). Ten ostatni generuje
`python3 scripts/third-party.py` – po każdej zmianie zależności Rusta (`cargo update`, `cargo add`) trzeba go uruchomić
i zatwierdzić wynik; CI (`rust`, Linux x64) sprawdza, że plik jest aktualny.

## Przygotowanie (raz)

1. **Konto i przestrzeń nazw.** Zaloguj się na <https://central.sonatype.com> przez GitHub (konto `Ashkanpotasu`).
   Przestrzeń `io.github.ashkanpotasu` jest wtedy zweryfikowana automatycznie (*Namespaces*).
2. **Token.** *Account → Generate User Token*. Do sekretów repozytorium (*Settings → Secrets and variables → Actions*,
   najlepiej w środowisku `maven-central`, patrz punkt 4):
   - `CENTRAL_USERNAME` – nazwa z tokenu,
   - `CENTRAL_TOKEN` – hasło z tokenu.
3. **Klucz GPG** (Central wymaga podpisów):
   ```sh
   gpg --quick-gen-key "Jadeite <adres>" ed25519 sign 3y
   gpg --list-secret-keys --keyid-format long           # identyfikator klucza
   gpg --keyserver keys.openpgp.org --send-keys <ID>    # Central sprawdza podpis kluczem publicznym z serwera
   gpg --armor --export-secret-keys <ID>                # całość (z BEGIN/END) do sekretu GPG_PRIVATE_KEY
   ```
   Sekrety: `GPG_PRIVATE_KEY` i `GPG_PASSPHRASE` (hasło klucza). Na keys.openpgp.org potwierdź adres z maila –
   bez tego serwer nie pokazuje identyfikatora, choć sam klucz do weryfikacji wystarcza.
4. **Środowisko** `maven-central` (*Settings → Environments*): sekrety z punktów 2–3 i najlepiej
   *Required reviewers* – wtedy każde wydanie czeka na kliknięcie.

## Wydanie

0. **Historia zmian i strona.** W `CHANGELOG.md` zmień nagłówek `## [X.Y.Z] – unreleased` na datę wydania i popraw link
   na dole (`compare/vA...vB`, nowa wersja → `releases/tag/vX.Y.Z`); na stronie (`site/docs/index.md`, `getting-started.md`, `rust.md`) i w `README.md`
   wpisz nową wersję w przykładach zależności. Po pushu na `main` workflow `site` sam publikuje stronę.
1. Wersja w tagu, bez `-SNAPSHOT` (CI ustawia ją w pom-ach na czas budowania; w repozytorium zostaje `-SNAPSHOT`).
   Przed tagiem ustaw tę samą wersję w `core/Cargo.toml` i `ffi/Cargo.toml` (CI jej nie zmienia, a pokazuje ją `SELECT version()`; przy niezgodnej wersji zadanie `rust` od razu pada).
   Sterownik czyta wersję z pom-a (`version.properties` filtrowany przez Mavena), więc `DatabaseMetaData` sam pokaże wersję z taga.
   Po wydaniu podbij w repozytorium następną wersję: pięć pom-ów w `jdbc/` (`X.Y.0-SNAPSHOT`) i `core/Cargo.toml`, `ffi/Cargo.toml`. Tag:
   ```sh
   git tag -a v0.1.0 -m "Jadeite 0.1.0"
   git push origin v0.1.0
   ```
2. Poczekaj na zielone CI (zadania `rust`, `low-memory`, `java`, `java-alpine`, potem `release`). Zadanie anulowane z braku maszyny
   (macOS arm64, „not acquired by Runner”) albo inny chwilowy błąd GitHuba: **Re-run failed jobs** w tym samym przebiegu –
   bez nowego taga. Zmiana w kodzie lub workflow wymaga przesunięcia taga (przebieg buduje commit, na który tag wskazuje):
   ```sh
   git tag -d v0.1.0 && git push origin :refs/tags/v0.1.0
   git tag -a v0.1.0 -m "Jadeite 0.1.0" && git push origin v0.1.0
   ```
   Wolno to tylko przed kliknięciem **Publish**. Krok „sekrety wydania” zgłasza pusty sekret, a „klucz GPG i hasło” pokazuje
   identyfikator klucza, długość hasła i robi próbny podpis – tam szukaj przyczyny błędów podpisu.
3. Na <https://central.sonatype.com/publishing/deployments> sprawdź zawartość (JAR ma katalogi
   `io/github/ashkanpotasu/jadeite/native/<platforma>/` dla wszystkich 8 platform) i kliknij **Publish**.
   Publikacja wymaga akceptacji warunków Sonatype (raz). **Opublikowanej wersji nie da się zmienić ani usunąć** – coś nie tak:
   **Drop** zamiast Publish i nowy tag. Po kilkunastu minutach do godziny artefakt jest w Maven Central
   (<https://repo1.maven.org/maven2/io/github/ashkanpotasu/jadeite/>); wyszukiwarki (mvnrepository.com) pokazują go później.

## Historia wydań

Co zawiera każda wersja: [CHANGELOG.md](CHANGELOG.md) (także na stronie <https://ashkanpotasu.github.io/jadeite/changelog/>).

| Wersja | Data | Uwagi |
|---|---|---|
| 0.17.3 | 2 stycznia 2027 | szybszy odczyt dużych wyników (o 7% wobec 0.17.2, jak w 0.14.0), poprawka `ADD COLUMN` na tabeli partycjonowanej, którą widok czyta razem z jej partycją (błąd od 0.14.0), sprzątanie pustych plików tymczasowych po zabitych procesach (format 32, protokół 29) |
| 0.17.2 | 31 grudnia 2026 | `recover` zachowuje właścicieli i uprawnienia (gubiły je 0.17.0 i 0.17.1), szybsze czytanie wyników przez JDBC (wolniejsze od 0.16.0) (format 32, protokół 29) |
| 0.17.1 | 30 grudnia 2026 | poprawka kolejności `ORDER BY` przy JOIN-ie przelanym na dysk (błąd w 0.16.0 i 0.17.0), `recover` ratuje strony pod uszkodzonym węzłem, pliki tymczasowe znikają po zabiciu procesu (format 32, protokół 29) |
| 0.17.0 | 30 grudnia 2026 | stabilizacja publicznego API Rusta i Javy przed 1.0 (`#[non_exhaustive]` i buildery, `JadeiteDataSource`, `JadeiteServer.builder`, `importDump(InputStream)`), `concurrentWrites=false` domyślnie w `1.0.0`, długi fuzzing, odzyskiwanie uszkodzonych plików `.jdt` (`jadeite::recover`, `JadeiteDriver.recover`, `JadeiteRecover`), gwarancje stabilności `1.x` (format 32, protokół 29) |
| 0.16.0 | 29 grudnia 2026 | przelewanie na dysk (`work_mem`, `maintenance_work_mem`), równoległa budowa HNSW w pamięci, skompresowane listy kluczy GIN, strumieniowe BLOB-y, `CREATE/DROP INDEX CONCURRENTLY` (format 32, protokół 28) |
| 0.15.0 | 29 grudnia 2026 | geometria i indeksy GiST/KNN/`EXCLUDE`, dziedziczenie tabel (`INHERITS`, `ONLY`), rozszerzenia `uuid-ossp`, `fuzzystrmatch`, `unaccent`, `tablefunc`, `pgcrypto`, `citext`, `pg_trgm`, `hstore`, `ltree`, wyrażenia regularne Unicode, automatyczne `CastBinding` w generatorze jOOQ (format 31) |
| 0.14.0 | 27 grudnia 2026 | kursory (`DECLARE`, `FETCH`, `WHERE CURRENT OF`), `PREPARE`/`EXECUTE`, `ON CONFLICT DO SELECT`, klucze z okresem (`WITHOUT OVERLAPS`, `PERIOD`), własne typy zakresów i operatory, własne konfiguracje i słowniki pełnego tekstu (też `ispell`), `infinity` i `NaN`, `macaddr` (format 30) |
| 0.13.0 | 26 grudnia 2026 | role, uprawnienia (`GRANT`) i polityki wierszy (RLS), logowanie rolą po TCP, partycje, `pg_catalog`, `oid` i `regclass`, kilku piszących naraz (`concurrentWrites=true`), `money` i `xml` (format 29) |
| 0.12.0 | 25 grudnia 2026 | typy złożone, zakresy i wielozakresy, `EXCLUDE` i indeksy `gist`, `inet`/`cidr`, `timetz`, `LISTEN`/`NOTIFY` (`getNotifications`), `CREATE AGGREGATE`, kolumny `VIRTUAL`, GIN na kilku kolumnach, dowolny operator z `ANY`/`ALL`, zmiana nazwy funkcji (format 28) |
| 0.11.0 | 24 grudnia 2026 | ok. 90 funkcji PostgreSQL, `GROUPING SETS`/`ROLLUP`/`CUBE`, `WITHIN GROUP`, `RETURNING old/new`, `LIKE ... INCLUDING ALL`, `NULLS NOT DISTINCT`, wiersz jako wartość, SQL/JSON (`JSON_TABLE`), `COPY`, wczytywanie plików `pg_dump`, blokady doradcze, szybsze trwałe commity z wielu wątków (format 27, protokół 25) |
| 0.10.0 | 23 grudnia 2026 | wiele schematów, typy `ENUM` i domeny, tabele tymczasowe, kolumny generowane, `COMMENT ON`, `EXPLAIN ANALYZE`, `CREATE TABLE AS`, `DISTINCT ON`, `PRIMARY KEY DEFERRABLE`, kilka instrukcji w jednym wywołaniu JDBC, przewijany wynik, Spring Data JDBC, Quarkus, Micronaut i jOOQ (z generatorem klas) (format 26, protokół 24) |
| 0.9.0 | 21 grudnia 2026 | funkcje SQL i PL/pgSQL (też `SETOF`/`TABLE`, DML, `EXCEPTION`, `EXECUTE`, kursory, `SQLWarning`, `Where:`), procedury i `DO`, JDBC `CallableStatement`, wyzwalacze (`BEFORE`/`AFTER`, `ROW`/`STATEMENT`, `INSTEAD OF`, `CONSTRAINT TRIGGER`, `TRUNCATE`, `REFERENCING`, `ENABLE`/`DISABLE`), `BACKUP TO`, Spring Boot bez `driver-class-name`, `SIMILAR TO ... ESCAPE` i pełne `regexp_instr`, szybszy zapis masowy i UPDATE po kluczu (format 24, protokół 22) |
| 0.8.0 | 19 grudnia 2026 | `COLLATE` (sortowania ICU, bez wielkości liter), `VACUUM`, `DEFERRABLE`, `string_agg`/`json_agg`/`FILTER`, funkcje zwracające wiersze w liście SELECT, argumenty z nazwą, `encode`/`decode`, Flyway 8.0 (format 23), poprawiony HNSW, szybszy zapis masowy, UPDATE i krótki zakres z JOIN-em |
| 0.7.0 | 18 grudnia 2026 | Java 17 i 21 (JNI), Spring Boot 2.7 i 3, Liquibase 4, blokady wierszy, `WITH` przed zmianą danych, pełny `jsonpath`, krotki, `REINDEX`, krótkie klucze indeksów (format 22), szybsze commity |
| 0.6.0 | 18 grudnia 2026 | `INSERT ... ON CONFLICT`, `MERGE`, `WITH` ze zmianą danych, `NATURAL JOIN`, ramki `RANGE`/`GROUPS`, strefy czasowe, matematyka `numeric`, daty w `jsonpath`; JDBC: `cancel`, limit czasu, opis parametrów i wyniku, `Blob`/`Clob`; szybsze JOIN-y, UPDATE, DELETE i odczyty z wielu wątków |
| 0.5.0 | 15 grudnia 2026 | utwardzenie serwera, `UPDATE ... FROM` / `DELETE ... USING`, `to_char`/`to_date`/`to_timestamp`/`format`, `LATERAL`, indeksy `DESC`/`NULLS`/`INCLUDE`, własny silnik regex (ARE + `SIMILAR TO`), `jsonpath`, przyspieszenie odczytów/skanów/zapisów |
| 0.4.0 | 13 grudnia 2026 | tryb serwerowy jak w H2: `JadeiteServer` w JAR-ze sterownika, URL `jdbc:jadeite:tcp://...`, własny protokół, hasło + TLS |
| 0.3.0 | 13 grudnia 2026 | tablice jak w PostgreSQL (wielowymiarowe, elementy każdego typu), JDBC `java.sql.Array`, tablice w Hibernate, indeksy GIN `array_ops` |
| 0.2.0 | 11 grudnia 2026 | baza w pamięci, savepointy, `TRUNCATE`, widoki (zapis przez widoki, widoki zmaterializowane), podpowiedzi w błędach |
| 0.1.0 | 11 grudnia 2026 | pierwsze wydanie: fazy 1–8, sterownik JDBC z Hibernate, Flyway i Liquibase |

Limit Maven Central dla `io.github.ashkanpotasu` (od 31 grudnia 2026, wyjątek dla projektów open source; wcześniej 16 wydań): **22 wydania, 700 MB i 1000 plików miesięcznie**; jedno wydanie ma ok. 60 MB (0.17.0; 0.1.0 miało 14 MB, 0.9.0 31 MB, 0.13.0 46 MB), limit liczy się
od nowa co miesiąc. W grudniu 2026 osiemnaście wydań (0.1.0–0.17.1) zajęło 617 MB (zsumowane z `repo1.maven.org`), a 0.17.2 (ok. 60 MB) było dziewiętnastym i ostatnim, które się zmieściło. Zmiana limitu: `central-support@sonatype.com`. Tag `v0.6.0` leży na osobnej gałęzi, nie na `main`, bo `main` miał już wtedy nowe funkcje.

## Platformy

| Katalog w JAR-ze | System | Uwagi |
|---|---|---|
| `linux-x86_64`, `linux-aarch64` | Linux z glibc ≥ 2.28 | RHEL 8+, Debian 10+, Ubuntu 20.04+ (budowane w `manylinux_2_28`) |
| `linux-musl-x86_64`, `linux-musl-aarch64` | Alpine (musl) | wykrywane przez `/lib/ld-musl-*` |
| `macos-x86_64`, `macos-aarch64` | macOS 11+ | |
| `windows-x86_64`, `windows-aarch64` | Windows 10/11 | |

Inny system: własna kompilacja (`cargo build --release -p jadeite-ffi`) i `-Djadeite.native.path=<plik>`.
