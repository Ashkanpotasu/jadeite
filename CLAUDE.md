# Jadeite – kontekst projektu dla Claude

Ten plik opisuje ustalenia, stan i zasady pracy nad projektem. Czytaj go przed każdą zmianą
i aktualizuj, gdy zapadnie nowa decyzja albo zakończy się faza.

## Właściciel i sposób współpracy

- Właściciel pisze po polsku – odpowiadaj po polsku. Kod, nazwy, identyfikatory oraz **publiczna dokumentacja API (rustdoc i Javadoc)** po angielsku (decyzja właściciela z 29 grudnia 2026, krok `29a`); komentarze wewnętrzne (`//`, `///` na elementach prywatnych/`pub(crate)`), `CLAUDE.md`, `docs/history.md` i `docs/benchmarks.md` po polsku.
- Właściciel na co dzień programuje w **Javie**, Rusta się uczy. Projekt jest też projektem do nauki.
  Tłumacz decyzje prosto, bez zakładania znajomości wnętrza baz danych; używaj analogii.
- Przy decyzjach, których trudno się wycofać (format pliku, publiczne API), najpierw zapytaj.
- **Commity robi zawsze właściciel** – nigdy nie rób `git commit` ani `git push` sam; po zakończeniu kroku zaproponuj gotowy opis commita.

## Przekazanie pracy

Projekt rozwijają na zmianę **Claude Code** (VS Code), **Antigravity** i **Qwen Code** (czytają `AGENTS.md`, który odsyła tutaj) – od grudnia 2026,
bo jeden limit tygodniowy nie wystarcza. Ten plik jest wspólną pamięcią wszystkich trzech. Gdy praca zostaje przerwana w połowie kroku (koniec limitu,
ucięty czat), zapisz tu: co zrobione, co zostało, co niezatwierdzone, stan testów. Po zakończeniu kroku – wyczyść (opis kroku do `docs/history.md`). Na starcie sprawdź tę
sekcję oraz `git status`/`git log`.

Stan (2 stycznia 2027): kod 0.17.3 gotowy do tagu (crate-y `0.17.3`, pom-y `1.0.0-SNAPSHOT`), format `32`, protokół `29`. Po publikacji: crate-y z powrotem na `1.0.0` i sekcja `## [1.0.0] – unreleased` w changelogu. Powtórka prób 30d–30h (krok 31c) przeszła bez błędów bazy. Krok 31d powstał po pierwszym wypchnięciu tagu `v0.17.3`, przed publikacją: tag trzeba przesunąć (najpierw nowe `regexp.expected` z CI). Następny etap: wydanie `1.0.0`, gdy zleci je właściciel.
**Decyzje z kroku `29a`** (właściciel, 29 grudnia 2026):
- `A1`: `Options`, `BackupOptions`, `RestoreOptions` (i pozostałe typy wyników/błędów/opcji) mają `#[non_exhaustive]` + płynne metody buildera (`new()` i settery), pola pozostają `pub`.
- `A2`: dodane `JadeiteDataSource` (`javax.sql.DataSource`), `JadeiteServer.builder(port, dir)` (w miejsce konstruktora 6-argumentowego; `JadeiteServer(int, Path)` zostaje) oraz 1-argumentowe `JadeiteConnection.importDump(InputStream)`.
- `A3`: publiczny Javadoc i publiczny rustdoc po angielsku; komentarze wewnętrzne, `CLAUDE.md`, `docs/history.md` i `docs/benchmarks.md` po polsku.
- `A4`: `Interrupt`, `Notice`, `collect_notices` i `Db::is_encrypted` awansowane do publicznego API Rusta; reeksporty tylko dla FFI przeniesione do `#[doc(hidden)] pub mod __ffi`; pola routingowe `StatementInfo` ukryte za `#[doc(hidden)]` getterami; `ReadTransaction::describe`/`Transaction::describe` przemianowane na `describe_for_ffi`.
**Zmiany po przeglądzie kroków 25** (decyzje właściciela, 26 grudnia 2026; commity znowu robi właściciel), wszystkie ✅: numery obiektów (`oid`) w pliku, klucze partycji z własnych typów, sortowań i funkcji, `table_to_xml` i podobne (encje z DTD nadal nie), `lc_monetary` dla `money`
(domyślnie dolar).
**Decyzje z kroków 25** (Claude wybrał je sam, właściciel przegląda; punkty zmienione są wyżej):
- 25b: partycja musi mieć kolumny w tej samej kolejności co tabela główna (`ATTACH` z inną → 0A000; PostgreSQL pozwala); zmiana funkcji albo typu, po której wiersze należałyby do innych partycji, jest odrzucana (55000, a atrybuty typu z klucza 0A000; PostgreSQL pozwala i gubi wiersze); `ON CONFLICT DO UPDATE`, który przeniósłby wiersz do innej partycji, → 0A000 (jak PostgreSQL);
  wiersz wstawiony wprost do partycji może podać własną wartość `GENERATED ALWAYS AS IDENTITY`; JDBC pokazuje tabelę główną jako `PARTITIONED TABLE` (jak pgjdbc), a Flyway `clean` i Liquibase `dropAll` usuwają ją razem z partycjami.
- 25c: zapisane wyrażenia (CHECK, DEFAULT, indeksy...) nie mogą czytać katalogu (0A000); kolumna nie może mieć typu `regclass`; `server_version_num` nie ma, bo nie udajemy wersji PostgreSQL;
  `pg_amop` i `pg_amproc` są puste; teksty wyrażeń są nasze (tak, jak zapisał je użytkownik); `pg_typeof` daje teraz `regtype`, więc `pg_typeof(x) = 'integer'` wymaga rzutowania, jak w PostgreSQL.
- 25d: transakcja oddaje długopis po każdej instrukcji (nie dopiero bierze go przy commicie, jak w propozycji); opcję wybiera pierwsze połączenie dla całej bazy; blokady trzymają się do fsync, więc jeden gorący wiersz w trybie trwałym jest 3 razy wolniejszy niż bez opcji.
- 25e: `money` domyślnie w dolarach (`en_US`), inne waluty przez `lc_monetary` (tylko z dwoma miejscami po przecinku, minus zawsze na początku); w JDBC `getObject` daje `Double` (jak pgjdbc), a dokładną wartość `getBigDecimal`; `xml` ma własny parser i własny XPath 1.0, bez encji zdefiniowanych w DTD, najwyżej 256 poziomów;
  treść szczegółów błędów XML jest nasza (kody jak w PostgreSQL); `cursor_to_xml` → 0A000; elementy `money[]` i `xml[]` są w Javie tekstem.
**Decyzje z nocy** (Claude wybrał je sam, właściciel przejrzał i zatwierdził 25 grudnia 2026; kazał dorobić tylko trzy braki: `INSERT` do części kolumny, dowolny operator z `ANY`/`ALL`, `RENAME` funkcji i agregatów; zrobione tego samego dnia. Zgoda na samodzielne commity wygasła):
- 24b: typy złożone można zagnieżdżać do 24 poziomów i 10 000 atrybutów razem (PostgreSQL nie ma takiego limitu); `ADD`/`DROP ATTRIBUTE` jest odrzucane (2BP01), gdy przestałby działać widok albo zapisane wyrażenie.
- 24d: indeks `gist` tylko dla zakresów, zwykłych typów i (od 0.15.0) figur (`tsvector` od 0.14.0 jako GIN); klasy z `btree_gist` są wbudowane, więc nie trzeba rozszerzenia (w PostgreSQL trzeba).
- 24e: powiadomienia tylko w obrębie procesu (albo serwera), w pamięci; ponad 64 MiB nieodebranych dla jednej sesji → `NOTIFY` daje 54000; bez numeru nadawcy.
- 24f: `<<`, `<<=` itd. na adresach nie używają indeksu (brak klasy `gist` dla `inet`); `getColumnType` dla `timetz` to `TIME_WITH_TIMEZONE`, jak u nas przy `timestamptz` (pgjdbc: `TIME`).
- 24g: typy znane PostgreSQL, a u nas nie (`anyelement`, `internal`...), dają 0A000 zamiast 42704; klasy z `btree_gin` są wbudowane (jak `btree_gist`); agregaty z `ORDER BY` w argumentach, `HYPOTHETICAL` i z `anyelement` → 0A000, nazwy wbudowanej funkcji nie można przeciążyć; opcje dla równoległości i ruchomych okien przyjmowane bez skutku.
- 24h: klucz obcy domena–`ENUM` → 42804 (tak robi PostgreSQL), domena–zakres i domena–tablica działają.
**Wydania** (właściciel): nie proponuj wydania po każdym kroku, zbieraj zmiany; o wydaniu decyduje właściciel (0.12.0 zlecił 25 grudnia 2026, mimo wcześniejszego planu na styczeń). Limit Maven Central: `RELEASING.md`.

Gdzie co zapisywać, żeby ten plik (czytany w całości na starcie przez każdy model) nie rósł:
- tutaj: stan, obowiązujące decyzje, format pliku, ważne cechy działania, ograniczenia;
- [`docs/history.md`](docs/history.md): opis zakończonego kroku (w planie zostaje jedna linia z ✅);
- [`docs/benchmarks.md`](docs/benchmarks.md): pomiary wydajności.
- Gdy krok usuwa ograniczenie albo zmienia działanie, popraw też istniejące opisy w tym pliku, nie tylko dopisuj nowe.

## Cel

Wbudowana, plikowa baza danych w stylu H2/SQLite: **szybka, wydajna, bezpieczna**, z funkcjami
nowoczesnej bazy plikowej. Główne zastosowanie: **aplikacje Java**.

### Docelowe użycie (ważne dla faz 5 i 9)
- Właściciel używa dziś **H2 z Flyway i Hibernate** (lekka, wbudowana, bez osobnego serwera).
  Jadeite **nie ma być kopią H2**, tylko „lepszą H2”. Decyzja (grudzień 2026):
  - **Dialekt SQL bliski PostgreSQL**, bez trybów zgodności (`MODE=...` jak w H2). Zasada: tam, gdzie
    zachowujemy się jak PostgreSQL – dokładnie tak samo (składnia, typy, semantyka NULL, kody
    SQLState); czego nie wspieramy – czytelny błąd, nie ciche „prawie”. Powód: H2 w testach
    najczęściej udaje PostgreSQL z produkcji, a jej tryby zgodności są niedokładne.
  - **Nie klon PostgreSQL ani H2** (przypomnienie właściciela, grudzień 2026). Zasada: zgodność z PostgreSQL tylko tam, gdzie
    potrzebuje jej klient (składnia, typy, semantyka i kody błędów widoczne dla aplikacji, Hibernate, Flyway, Liquibase,
    `information_schema`); wnętrze i rozwiązania, których nikt z zewnątrz nie widzi, są nasze (np. `FOR UPDATE` daje wyniki
    jak w PostgreSQL, ale działa przez jednego pisarza). Nie kopiujemy czegoś z PostgreSQL tylko dlatego, że tam jest.
    Rozmowa z właścicielem (grudzień 2026, przy 8c): kopiujemy **zachowanie** widoczne dla aplikacji, nie **kod** ani przypadkowe cechy
    budowy PostgreSQL (np. kolejność `tsvector` liczona z rozmiaru struktury w pamięci, `tsquery` porównywane po CRC – tego nie
    odtwarzamy). Kod piszemy sami; gdyby kiedyś trzeba było przenieść kod PostgreSQL, to tylko z jego informacją o prawach
    autorskich (licencja PostgreSQL) w pliku i w `NOTICE` – i najpierw pytamy właściciela.
  - Hibernate i Flyway to **klienci przez JDBC**, nie coś, co steruje projektem: zgodność to cienka
    warstwa na górze (faza 5: SQL + `information_schema`; faza 9: JDBC z `DatabaseMetaData`,
    `JadeiteDialect` dla Hibernate 6+, wtyczka bazy dla Flyway). Rdzeń (format, WAL, MVCC,
    szyfrowanie) jest własny. Test akceptacyjny: aplikacja Spring Boot + Hibernate + Flyway
    działa na Jadeite po zmianie URL-a JDBC. Na start sprawdzić, ile da `PostgreSQLDialect`.
  - Przewagi nad H2, w które celujemy: odporność na awarie (testy przy każdym zapisie), stabilny
    format z automatyczną migracją między wersjami (H2 1.4 → 2.x wymagało eksportu/importu),
    szyfrowanie per strona, wektory/pełny tekst/JSON.
- Gotowy produkt trafi do **Maven Central** (użytek publiczny): potrzebne będą groupId (np.
  `io.github.<login>`), licencja open source, podpisane artefakty (GPG), javadoc i sources JAR.
  Decyzje właściciela (grudzień 2026): licencja **Apache 2.0**, groupId **`io.github.ashkanpotasu`** (z konta GitHub
  `Ashkanpotasu`; od wydania 0.1.0 – 11 grudnia 2026 – już na stałe), artefakt sterownika **`jadeite`** (rodzic `jadeite-parent`), budowanie **Maven**, **Java 17+** (od 0.7.0; wcześniej 22+).

## Podjęte decyzje

| Temat              | Decyzja                                                                                                                                                                                                                                                                                                                                                                   |
|--------------------|---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| Nazwa              | **Jadeite** (crate `jadeite`; marka opcjonalnie „JadeiteDB”). Nie „Jade” – koliduje z frameworkiem JADE w Javie i zajętym crate `jade`.                                                                                                                                                                                                                                   |
| Język rdzenia      | **Rust** (wydajność C + bezpieczeństwo pamięci), edition 2024                                                                                                                                                                                                                                                                                                             |
| Dostęp z Javy      | Sterownik **JDBC** w Javie wywołujący rdzeń przez **Foreign Function & Memory API** (Java 22+) albo **JNI** (Java 17–21; decyzja właściciela, 18 grudnia 2026, 0.7.0). Natywne biblioteki dla Linux/macOS/Windows (x64, arm64) spakowane w jednym JAR (model `sqlite-jdbc`).                                                                                                                      |
| URL JDBC           | `jdbc:jadeite:<ścieżka>`                                                                                                                                                                                                                                                                                                                                                  |
| Typ obciążenia     | **OLTP** (aplikacje: dużo małych odczytów/zapisów), docelowo hybryda z naciskiem na OLTP                                                                                                                                                                                                                                                                                  |
| Rozszerzenie pliku | `.jdt`                                                                                                                                                                                                                                                                                                                                                                    |
| Sygnatura pliku    | `b"JADEITE\0"` (8 bajtów, offset 8 w nagłówku)                                                                                                                                                                                                                                                                                                                            |
| Zależności         | Minimalne. Obecnie `crc32c`, `getrandom` (losowość z systemu: `gen_random_uuid()`, klucze i nonce) oraz `aes-gcm`, `argon2`, `zeroize` (szyfrowanie; kryptografii nie piszemy sami; czysty Rust, więc łatwa kompilacja na wszystkie systemy) i `lz4_flex` (kompresja LZ4, czysty Rust, tryb bezpieczny bez `unsafe`) oraz `snowball_stemmers_rs` (stemmery Snowball dla pełnego tekstu, wygenerowane oficjalnym kompilatorem Snowball, MIT; algorytmy najnowszego Snowball – 1.1.0 = Snowball 3.2.1, sprawdzone porównaniem plików `.sbl` z repozytorium Snowball; z polskim – decyzja właściciela, grudzień 2026, zamiast `rust-stemmers` ze starym Snowball bez polskiego; ciągnie `serde` i `serde_derive`, bez wyłączenia) i `jiff-tzdb` (0.6.0: same dane stref IANA, 207 KB, bez zależności; aktualizować przed każdym wydaniem). `icu_collator` i `icu_locale_core` (0.8.0: sortowania językowe i bez wielkości liter, ICU4X, czysty Rust, licencja Unicode-3.0; +1,6 MB na bibliotekę, +0,6 MB po spakowaniu; wersja przypięta, bo klucze w indeksach zależą od danych ICU). `icu_normalizer` (0.11.0: `normalize`, `IS NORMALIZED`; był już pośrednio przez `icu_collator`, też przypięty) i `sha2` (0.11.0: `sha256` i podobne; ta sama rodzina RustCrypto co `argon2`) i `sha1` (0.15.0: `uuid_generate_v5`) i dla `pgcrypto` (0.15.0): `sha3`, `blake2`, `ripemd` (skróty), `aes`, `des`, `blowfish`, `cast5` (szyfry blokowe), `crypto-bigint` (potęgowanie RSA i ElGamal w stałym czasie), wszystkie z rodziny RustCrypto, oraz `miniz_oxide` (ZIP w wiadomościach OpenPGP) i `libm` (0.14.0: `erf`, `gamma`; ten sam wynik na każdym systemie). W `ffi/`: `self_cell` (transakcja i wynik pożyczają |

`&Db`, a uchwyt dla Javy musi trzymać bazę razem z nimi – bezpieczna „samo-referencyjna” struktura bez własnego `unsafe`)
i `zeroize` (hasło w rejestrze otwartych baz), a na macOS i musl `mimalloc` **z cechą `v2`** (alokator, kod w C; wersja 3 wywraca proces Javy, `LibraryThreadsTest` – nie zmieniać bez tego testu na macOS i Alpine; w crate `mimalloc` 3.7.3 cecha `v2` jest pusta i daje wersję 3, więc zostaje 0.1.52; decyzja właściciela, grudzień 2026, po pomiarze: na glibc nic nie daje, Windows niemierzony). Java: tylko JUnit w testach. Każdą nową zależność uzasadnij. **Zawsze najnowsza wersja** (sprawdź `cargo search <nazwa>`; przy dodawaniu `cargo add`, przy okazji `cargo update`). Dotyczy też Javy (faza 9). |
| IDE | Rust: VS Code + rust-analyzer lub RustRover. Część Java (faza 9): IntelliJ IDEA. |

Układ repozytorium (od fazy 9a; workspace Cargo w katalogu głównym, `cargo test` stamtąd testuje `core` i `ffi`):
```
jadeite/
├── core/   ← silnik w Ruście (crate `jadeite`)
├── ffi/    ← biblioteka natywna z API w C (crate `jadeite-ffi`, plik `libjadeite_native`)
├── jdbc/   ← Maven (rodzic `jadeite-parent`; `./mvnw test` sam woła `cargo build --release -p jadeite-ffi`)
│   ├── driver/       ← sterownik JDBC (artefakt `jadeite`) + dialekt Hibernate + wtyczki Flyway i Liquibase
│   ├── spring-test/  ← test akceptacyjny Spring Boot + Hibernate + Flyway/Liquibase (niepublikowany)
│   ├── spring2-test/ ← to samo na Spring Boot 2.7 (`javax.persistence`; niepublikowany)
│   └── benchmark/    ← porównanie z H2 i SQLite przez JDBC (niepublikowany; CI tylko kompiluje)
├── site/   ← strona projektu (MkDocs Material, po angielsku) → GitHub Pages; włącza `CHANGELOG.md` z katalogu głównego
└── .github/  ← CI (9c): testy na wszystkich systemach, biblioteki 8 platform, wydanie do Maven Central (RELEASING.md)
```

## Plan

Fazy 1–9 (pager, B+drzewo, WAL, MVCC, SQL, planer, szyfrowanie i kompresja, JSON/pełny tekst/wektory/PITR, JDBC i serwer) są gotowe.
Szczegółowe opisy zakończonych kroków: [`docs/history.md`](docs/history.md) (numery kroków jak `8d2b`, `16e1`, `17c` odsyłają tam).

| Wersja | Zakres |
|---|---|
| 0.1.0 (11 grudnia 2026) | fazy 1–9 bez serwera |
| 0.2.0 (11 grudnia 2026) | baza w pamięci, savepointy, `TRUNCATE`, widoki (zwykłe, z zapisem, zmaterializowane) |
| 0.3.0 (13 grudnia 2026) | tablice jak w PostgreSQL, GIN `array_ops` |
| 0.4.0 (13 grudnia 2026) | tryb serwerowy (TCP, hasło, TLS) |
| 0.5.0 (15 grudnia 2026) | utwardzenie serwera, `UPDATE FROM`/`DELETE USING`, formatowanie, `LATERAL`, indeksy `DESC`/`INCLUDE`, regex, `jsonpath`, wydajność |
| 0.6.0 (18 grudnia 2026) | `ON CONFLICT`, `MERGE`, `WITH` ze zmianą danych, strefy czasowe, JDBC (`cancel`, metadane, `Blob`/`Clob`), wydajność |
| 0.7.0 (18 grudnia 2026) | Java 17 i 21, Spring Boot 2.7 i 3, Liquibase 4, blokady wierszy, `WITH` przed zmianą danych, pełny `jsonpath`, krotki, `REINDEX`, krótkie klucze indeksów (format 22), wydajność |
| 0.8.0 (19 grudnia 2026) | `COLLATE`, `VACUUM`, `DEFERRABLE`, agregaty (`string_agg`, `json_agg`, `FILTER`), funkcje zwracające wiersze w liście SELECT, argumenty z nazwą, Flyway 8.0, poprawiony HNSW, wydajność (format 23) |
| 0.9.0 (21 grudnia 2026) | `BACKUP TO`, Spring Boot bez `driver-class-name`, funkcje SQL i PL/pgSQL, procedury i `DO`, JDBC `CallableStatement`, wyzwalacze (`BEFORE`/`AFTER`/`INSTEAD OF`/`CONSTRAINT`/`TRUNCATE`/`ENABLE`/`DISABLE`), `SIMILAR TO ... ESCAPE`, pełne `regexp_instr`, szybszy zapis masowy i UPDATE po kluczu (format 24, protokół 22) |
| 0.10.0 (23 grudnia 2026) | wiele schematów, `ENUM` i domeny, tabele tymczasowe, kolumny generowane, `COMMENT ON`, `EXPLAIN ANALYZE`, `CREATE TABLE AS`, `DISTINCT ON`, `PRIMARY KEY DEFERRABLE`, kilka instrukcji w wywołaniu JDBC, przewijany wynik, Spring Data JDBC, Quarkus, Micronaut, jOOQ z generatorem, fuzzing i testy deterministyczne (format 26, protokół 24) |
| 0.11.0 (24 grudnia 2026) | ok. 90 funkcji, blokady doradcze, zestawy grupowania i `WITHIN GROUP`, `RETURNING old/new`, `CREATE TABLE (LIKE)`, `NULLS NOT DISTINCT`, wiersz jako wartość, SQL/JSON, `COPY`, wczytywanie `pg_dump`, szybsze trwałe commity i sprawiedliwsza kolejka przy zapisie z wielu wątków (format 27, protokół 25) |
| 0.12.0 (25 grudnia 2026) | typy złożone, zakresy, `EXCLUDE` i `gist`, `inet`/`cidr`/`timetz`, `LISTEN`/`NOTIFY`, `CREATE AGGREGATE`, kolumny `VIRTUAL`, GIN na kilku kolumnach, dowolny operator z `ANY`/`ALL`, `RENAME` funkcji (format 28, protokół 26) |
| 0.13.0 (26 grudnia 2026) | role, uprawnienia i RLS, logowanie rolą, partycje, `pg_catalog`, `oid`/`reg*`, `concurrentWrites=true`, `money` i `xml`, `lz4_flex` 1.0 (format 29, protokół 27) |
| 0.14.0 (27 grudnia 2026) | kursory, `PREPARE`/`EXECUTE`, `LOCK TABLE`, `infinity` i `NaN`, `WITHOUT OVERLAPS` i `PERIOD`, własne typy zakresów, operatory i pełny tekst (też `ispell`), `macaddr`, `USING INDEX` (format 30, protokół 27) |
| 0.15.0 (29 grudnia 2026) | geometria i indeksy GiST/KNN/`EXCLUDE`, dziedziczenie tabel (`INHERITS`, `ONLY`), rozszerzenia `uuid-ossp`, `fuzzystrmatch`, `unaccent`, `tablefunc`, `pgcrypto`, `citext`, `pg_trgm`, `hstore`, `ltree`, wyrażenia regularne Unicode, automatyczne `CastBinding` w generatorze jOOQ (format 31, protokół 27) |
| 0.16.0 (29 grudnia 2026) | przelewanie na dysk (`work_mem`, `maintenance_work_mem`), równoległa budowa HNSW w pamięci, skompresowane listy kluczy GIN, strumieniowe BLOB-y, `CREATE/DROP INDEX CONCURRENTLY` (format 32, protokół 28) |
| 0.17.0 (30 grudnia 2026) | stabilizacja publicznego API Rusta i Javy przed 1.0 (`#[non_exhaustive]` i buildery, `JadeiteDataSource`, `JadeiteServer.builder`, `importDump(InputStream)`), `concurrentWrites=false` domyślnie w `1.0.0`, długi fuzzing, odzyskiwanie uszkodzonych plików `.jdt` (`recover`, `JadeiteRecover`), gwarancje stabilności `1.x` (format 32, protokół 29) |
| 0.17.1 (30 grudnia 2026) | poprawka kolejności `ORDER BY` przy JOIN-ie przelanym na dysk, `recover` ratuje strony pod uszkodzonym węzłem, pliki tymczasowe znikają po zabiciu procesu (format 32, protokół 29) |
| 0.17.2 (31 grudnia 2026) | `recover` zachowuje właścicieli i uprawnienia, szybsze czytanie wyników przez JDBC (format 32, protokół 29) |
| 0.17.3 (2 stycznia 2027) | szybszy odczyt dużych wyników, poprawka `ADD COLUMN` na tabeli partycjonowanej z widokiem, sprzątanie pustych plików tymczasowych (format 32, protokół 29) |

### Kroki wersji 0.6.0 i 0.7.0

Zrobione w 0.6.0: ✅ 18a `INSERT ... ON CONFLICT`, ✅ 18b `MERGE`, ✅ 18c `WITH` ze zmianą danych, ✅ 18d `NATURAL JOIN`, ✅ 18e ramki `RANGE`/`GROUPS`,
✅ 18f matematyka `numeric`, ✅ 18g operatory `^`, `|/`, `||/` i `width_bucket`, ✅ 18h `to_char(interval, ...)`, ✅ 18i czytanie w `to_date`/`to_timestamp`, ✅ 18j skróty stref, ✅ 18k pełne strefy czasowe, ✅ 18l strefa sesji (`SET TIME ZONE`),
✅ 18m daty i czas w `jsonpath`, ✅ 18n `Statement.cancel()` i `setQueryTimeout`, ✅ 18o `ParameterMetaData` i `PreparedStatement.getMetaData`, ✅ 18p `Blob` i `Clob` w JDBC, ✅ 18q `stopKeepAlive` dla baz `mem:`, ✅ 18r benchmark porównawczy (`jdbc/benchmark`), ✅ 18s `ORDER BY ... LIMIT` z indeksu przy JOIN-ie, ✅ 18t szybszy JOIN i GROUP BY, ✅ 18u szybszy UPDATE po kluczu, ✅ 18v szybsze odczyty z wielu wątków, ✅ 18w szybszy DELETE i duże transakcje, ✅ 18x przegląd przed wydaniem, ✅ 18y kilka zmian tego samego wiersza w `WITH`.

Zrobione w 0.7.0: ✅ 19a `WITH` przed `INSERT`/`UPDATE`/`DELETE`/`MERGE` i `MERGE` w `WITH`, ✅ 19b `mimalloc` na macOS i Alpine, ✅ 19c pełny `jsonpath` z PostgreSQL 19, ✅ 19d próba z PetClinic i Keycloakiem: porównania krotek, Spring Boot 3 (Hibernate 6.6), ✅ 19e Liquibase 4, ✅ 19f blokady wierszy (`FOR UPDATE` w JDBC, wariant B z `docs/row-locks.md`), ✅ 19g `SET synchronous_commit`, krotka równa podzapytaniu, `prepareCall` dla zwykłego SQL, ✅ 19h Java 17 i 21 (JNI), ✅ 19i Spring Boot 2.7 (Hibernate 5.6, Flyway 8.5 i 9, Liquibase 4.9), ✅ 19j szybsze commity, wyszukiwanie klucza i planowanie JOIN-ów, ✅ 19k krótkie klucze w nowych indeksach (format 22), ✅ 19l `REINDEX` i `ALTER COLUMN ... RESTART` (z próby aplikacji właściciela), ✅ 19m próba przejścia z 0.6.0 i dokumenty do wydania.

Przed każdym wydaniem: wersja w `core/Cargo.toml` i `ffi/Cargo.toml` równa tagowi (pokazuje ją `SELECT version()`; CI ustawia z tagu tylko wersję Javy), zielone zadanie CI `low-memory` (wszystkie testy z `work_mem` = 64 kB; 30c), próba przejścia ze wszystkich wydanych wersji (`scripts/compat/run.sh`, od 30f; wcześniejsze przebiegi w `docs/history.md`, 19m, 20l, 21k, 22j, 23j, 24h, 25f i 26h), `cargo update`,
nowe dane stref (`jiff-tzdb`), `cargo audit`.

### Plan 0.8.0 (decyzja właściciela, 18 grudnia 2026): codzienny SQL i porządek w pliku

1. ✅ **20a** Agregaty: `string_agg` (`text` i `bytea`), `json_agg`/`json_object_agg`, `FILTER (WHERE ...)` (też w oknach) i `ORDER BY` wewnątrz agregatu (18 grudnia 2026).
2. ✅ **20b** Zmniejszanie pliku (`VACUUM`): pakowanie pofragmentowanych B+drzew i grafów HNSW oraz fizyczne skracanie pliku po usunięciu danych (18 grudnia 2026).
3. ✅ **20c** `COLLATE`: sortowania językowe (ICU) i porównania bez wielkości liter (18 grudnia 2026).
4. ✅ Braki ważne dla migracji: ✅ **20d** `ALTER INDEX ... RENAME`, `encode`/`decode`, argumenty z nazwą, ✅ **20e** funkcje zwracające wiersze w liście SELECT, ✅ **20f** `DEFERRABLE` (18 grudnia 2026).
5. ✅ **20g** Próby z kolejnymi prawdziwymi aplikacjami: RealWorld (Spring Boot 2.6, MyBatis, Flyway 8.0), JPetStore (MyBatis, Spring 5.3, Tomcat 9) i ponownie aplikacja właściciela KZ-Stargard (392/392 testów, zero luk) (18 grudnia 2026).
6. Wydajność wobec SQLite: ✅ **20h** zapis masowy, ✅ **20i** krótki zakres z JOIN-em (oba na równi), ✅ **20k** UPDATE (było 1,16×, jest 1,07× wolniej; dalej profil jest płaski).
7. ✅ **20j** HNSW: mała grupa prawie jednakowych wektorów, daleka od reszty, nie ginie już z grafu (19 grudnia 2026).
8. ✅ **20l** Próba przejścia z 0.7.0 i dokumenty do wydania (19 grudnia 2026).

### Plan 0.9.0 (zbierany)

1. ✅ **21a** `BACKUP TO 'plik'` w SQL (decyzja właściciela, 19 grudnia 2026): kopia online jak `backup_to`, żeby dało się ją zrobić z DBeavera, skryptu i `JdbcTemplate` bez `unwrap`. Wynik to plik `.jdt` (nie ZIP jak w H2),
   istniejący plik = błąd, w otwartej transakcji 25001 (jak `VACUUM`), w trybie serwerowym ścieżka ograniczona do katalogu serwera.
2. ✅ **21b** Spring Boot bez `driver-class-name` (decyzja właściciela, 19 grudnia 2026): jedna klasa w JAR-ze sterownika wystarczyła dla Boota 2.7, 3 i 4. Rozszerzenia `.jdt` nie dopisujemy do ścieżki sami
   (istniejąca baza w pliku `baza` wyglądałaby po aktualizacji na pustą).
3. Funkcje, wyzwalacze i procedury, cały PL/pgSQL (decyzja właściciela, 19 grudnia 2026; kroki 21c–21i w `docs/triggers.md`): ✅ **21c** funkcje w języku SQL, ✅ **21d** PL/pgSQL, który liczy i czyta, ✅ **21e** wyzwalacze `BEFORE ... FOR EACH ROW`, ✅ **21f** zmiany danych w funkcjach, wyzwalacze `AFTER` i `STATEMENT`, kaskady, limit głębokości, ✅ **21g** `EXCEPTION`, `EXECUTE`, kursory, `DO`, procedury i `CALL`, ✅ **21h1** `SETOF`/`TABLE`, `OUT`, `DEFAULT`, `VARIADIC`, argumenty z nazwą, ✅ **21h2** funkcje w `DEFAULT`, `CHECK`, indeksach, `USING` i `WHEN`, ✅ **21h3** wyzwalacze `INSTEAD OF`, `CONSTRAINT TRIGGER`, `TRUNCATE` i `REFERENCING`, ✅ **21i** mierzenie stosu wątku, kontekst błędów z numerem linii, `SQLWarning`, cache `IF [NOT] EXISTS`, metadane JDBC, test losowy wyzwalaczy, sondy PG i pomiary wydajności.

4. ✅ **21j** `ALTER TABLE ... ENABLE | DISABLE TRIGGER { name | ALL | USER }`, JDBC `CallableStatement` (`{call ...}`, `{? = call ...}`, `OUT`/`INOUT` po indeksie i po nazwie), `SIMILAR TO ... ESCAPE`, pełne `regexp_instr` (do 7 arg.: `endoption`, `flags`, `subexpr`) i poprawki zgodności regex/regexp/triggers (3 513/3 513 z prawdziwym PostgreSQL 19: `regex.expected`, `regexp.expected`, `triggers.expected` zatwierdzone), oraz optymalizacja `UPDATE` po PK (`BTree::get_with` + `ParamsOnly` + `Prepared` w `Conn::described`: 824 tys. → **1,04 mln/s**, szybciej niż SQLite) i prostego `INSERT` (`ChangeKind::Insert` + `direct_row` + `index_entry_into` + reuse `Params` we wsadzie: 511 → 523 tys./s) (20 grudnia 2026).

5. ✅ **21k** Optymalizacja zapisu masowego (`"values"` usunięte z `NOT_REUSABLE`), audyt zmian 0.9.0 i poprawki z testami regresji, próba przejścia z 0.8.0, aktualizacja zależności (`libc 0.2.192`, `cargo audit` bez uwag) i dokumenty do wydania (21 grudnia 2026).

### Plan 0.10.0 (decyzja właściciela, 21 grudnia 2026): zgodność migracji PostgreSQL, diagnostyka i walidacja

Pierwszy krok podbija wersje w repozytorium na `0.10.0-SNAPSHOT` (pom-y) i `0.10.0` (`Cargo.toml`) oraz otwiera sekcję `## [0.10.0] – unreleased` w `CHANGELOG.md`.

1. ✅ **22a** Wiele schematów: `CREATE` / `ALTER` / `DROP SCHEMA [IF EXISTS] [CASCADE | RESTRICT]` (w tym `DROP SCHEMA public`), `ALTER ... SET SCHEMA`, `SET [LOCAL] search_path` / `SHOW` / `RESET` / `SET SCHEMA`, `current_schema()`/`current_schemas()`, `REINDEX SCHEMA`, kwalifikowane nazwy `schema.obiekt`, `information_schema`, JDBC `setSchema`/`getSchema` + metadane, Flyway i Liquibase (format 25, protokół 23; 21 grudnia 2026).
2. **22b** Typy użytkownika:
   - ✅ **22b1** `CREATE TYPE ... AS ENUM` (`ALTER TYPE ... ADD VALUE [IF NOT EXISTS] [BEFORE|AFTER] / RENAME VALUE / RENAME TO / SET SCHEMA`, `DROP TYPE [IF EXISTS] [CASCADE|RESTRICT]`, `enum[]` + GIN `array_ops`, PK/B-tree z automatycznym przeindeksowaniem `f32`, `enum_first`/`enum_last`/`enum_range`, rzutowania z/na `text`, `information_schema`, JDBC/Hibernate/Flyway/Liquibase; format 26, protokół 24; 22 grudnia 2026).
   - ✅ **22b2** `CREATE DOMAIN` (`DEFAULT`, `COLLATE`, `NOT NULL`, `CHECK (VALUE ...)`, zagnieżdżone domeny, domeny nad `ENUM`/tablicą, tablice domen, `ALTER/DROP DOMAIN`, `information_schema.{domains,domain_constraints,column_domain_usage}`, JDBC/Flyway/Liquibase; współdzielony format 26 i protokół 24; 22 grudnia 2026).
3. ✅ **22c** Tabele, widoki i sekwencje tymczasowe: `CREATE TEMP TABLE` (`ON COMMIT PRESERVE ROWS | DELETE ROWS | DROP`), widoczne tylko w sesji, zasłaniające `public`, czyszczone przy zamknięciu sesji lub commicie (22 grudnia 2026).
4. ✅ **22d** Kolumny generowane: `GENERATED ALWAYS AS (expr) STORED` (też `ALTER TABLE` i indeksy / `CHECK` / klucze obce na kolumnach generowanych; 22 grudnia 2026).
5. ✅ **22e** `COMMENT ON` dla wszystkich naszych rodzajów obiektów, `REMARKS` w metadanych JDBC, Hibernate `@Comment` i Liquibase `remarks` (22 grudnia 2026).
6. ✅ **22f** Diagnostyka i planer: `EXPLAIN ANALYZE`, `EXPLAIN` dla `INSERT`/`UPDATE`/`DELETE`/`MERGE`, `MERGE` po kluczu głównym albo indeksie, implikacje dla indeksów częściowych (`x > 10` ⇒ `x > 5`; 22 grudnia 2026).
7. ✅ **22g** Drobne braki SQL i JDBC: `CREATE TABLE ... AS`, `DISTINCT ON`, `PRIMARY KEY DEFERRABLE`, `ADD GENERATED`, `stddev`/`variance`, `md5`, `version()`, `currval`/`lastval`, `jsonb_set_lax`, `date + time`, `CREATE EXTENSION vector` (nic nie robi),
   `0A000` zamiast 42601 dla `PREPARE`/`DECLARE`/`LISTEN`/`ROWS FROM`; JDBC: nazwy parametrów w `CallableStatement` i przewijany `ResultSet`; Liquibase `createProcedure` (23 grudnia 2026).
8. ✅ **22h** Próby z kolejnymi stosami Java: jOOQ, Spring Data JDBC, Quarkus 3 i 4, Micronaut, Jdbi i schemat Pagila; poprawione wyłapane luki (23 grudnia 2026).
9. ✅ **22i** Fuzzing tekstu SQL i PL/pgSQL, plików (WAL, nagłówek, archiwum) oraz deterministyczne testy współbieżności i awarii; poprawione znalezione błędy (23 grudnia 2026).
10. ✅ **22j** Audyt zmian 0.10.0, próba przejścia z 0.9.0, aktualizacja zależności, odzyskana szybkość prostych instrukcji i dokumenty do wydania (23 grudnia 2026).

### Plan 0.11.0 (decyzja właściciela, 23 grudnia 2026): brakujące funkcje PostgreSQL i szybkość

**Kierunek (właściciel, 23 grudnia 2026):** docelowo Jadeite ma mieć wszystkie funkcje PostgreSQL, których może użyć aplikacja; braki z `site/docs/limitations.md` zamykamy wersja po wersji. Zasada „kopiujemy zachowanie, nie wnętrze” zostaje.

1. ✅ **23a** Szybkość: `UPDATE ... FROM` i `DELETE ... USING` łączą się po wartości, zapamiętany plan `INSERT` z `DEFAULT`, `IDENTITY` i `RETURNING` (23 grudnia 2026).
2. ✅ **23b** Ok. 90 brakujących funkcji (liczby, tekst, `bytea`, daty, agregaty `bit_*`, `any_value`, `corr`, `regr_*`), `OVERLAPS`, `IS NORMALIZED`, blokady doradcze; LTO dla bibliotek w CI (23 grudnia 2026).
3. ✅ **23c** Raporty: `GROUPING SETS`/`ROLLUP`/`CUBE`, `WITHIN GROUP` (`percentile_cont`...), `FETCH ... WITH TIES`, `EXCLUDE` i dziedziczenie okien (24 grudnia 2026).
4. ✅ **23d** Zmiany danych i tabele: `RETURNING old.*/new.*`, `UPDATE ... SET (a, b) = (SELECT ...)`, `CREATE TABLE (LIKE ...)`, `NULLS NOT DISTINCT` (format 27), `BETWEEN SYMMETRIC`, `TABLE nazwa`, `0x1F` (24 grudnia 2026).
5. ✅ **23e** Wiersz jako wartość (rekord) w zapytaniach i funkcjach, bez zapisu w kolumnach: `SELECT (a, b)`, `SELECT t FROM t`, `row_to_json`, `RETURN (1, 2)`, funkcje z kilkoma kolumnami w liście SELECT, `ROWS FROM`, `RETURNING old, new` (24 grudnia 2026).
6. ✅ **23f** JSON ze standardu SQL (`JSON_VALUE`, `JSON_QUERY`, `JSON_EXISTS`, `JSON_TABLE`, `IS JSON`, `JSON_OBJECT`...), `jsonb_to_recordset`, `jsonb_populate_record`, rzutowanie wiersza na typ tabeli (24 grudnia 2026).
7. ✅ **23g** `COPY` i wczytywanie plików `pg_dump`. Decyzje właściciela (24 grudnia 2026): plik wczytuje i metoda Javy z poleceniem w terminalu (`importDump`), i instrukcja SQL `RUNSCRIPT FROM 'plik'`; domyślnie wszystko albo nic (błąd z numerem linii), a opcja „dalej mimo błędów” zwraca listę pominiętych;
   to, co nie zmienia danych (`OWNER TO`, `SET statement_timeout`, `fillfactor`), zwykły SQL przyjmuje z ostrzeżeniem, a `GRANT`/`REVOKE`/polityki dalej są błędem (pomija je tylko wczytywanie zrzutu, z informacją w raporcie). Kroki:
   - ✅ **23g1** `COPY` (pliki, `STDIN`/`STDOUT`, `copyIn`/`copyOut` w JDBC; 24 grudnia 2026).
   - ✅ **23g2** składnia z `pg_dump`: ustawienia i `OWNER TO` z ostrzeżeniem, `set_config`/`current_setting` i własne parametry, `OWNED BY`, `SEQUENCE NAME`, `NOT VALID`, treść funkcji `RETURN` i `BEGIN ATOMIC`, `text_pattern_ops`, `USING hash`, `LIKE 'abc%'` z indeksu (24 grudnia 2026).
   - ✅ **23g3** wczytywanie całych plików: `RUNSCRIPT`, `importDump`, polecenie `JadeiteImport` w terminalu (24 grudnia 2026).
8. ✅ **23h** Drobne błędy JDBC i serwera z audytu 0.10.0: `prepareCall` z kilkoma instrukcjami, hasła serwera ze zmiennych środowiskowych, `LocalDateTime` w tablicach `timestamptz`, generator jOOQ przy dwóch `CHECK` o tej samej nazwie, `endImplicit` zasłaniający pierwotny wyjątek (24 grudnia 2026).
9. ✅ **23i** Kilku piszących naraz: pomiary i warianty w [`docs/writers.md`](docs/writers.md); decyzja właściciela: na razie A (jeden piszący bez strat przy fsync, sprawiedliwsza kolejka), a B (prywatny brudnopis) i C (wnętrze jak w PostgreSQL) bez decyzji (24 grudnia 2026).
10. ✅ **23j** Audyt (poprawiony m.in. indeks niepasujący do tabeli po dodaniu funkcji o tej samej nazwie), próba przejścia z 0.10.0, zależności i dokumenty do wydania (24 grudnia 2026).

### Plan 0.12.0 (decyzja właściciela, 24 grudnia 2026): nowe typy danych i powiadomienia

Format pliku rośnie do 28 (zgoda właściciela).
Decyzje właściciela (25 grudnia 2026): nowe typy w JDBC jak w pgjdbc (tekst PostgreSQL z `getString`/`getObject`, `timetz` też jako `OffsetTime`), a typ złożony dodatkowo jako `java.sql.Struct`; powiadomienia przez metodę `JadeiteConnection.getNotifications(limit czasu)` jak w pgjdbc, bez wątków i słuchaczy.

1. ✅ **24a** Kolumny generowane `VIRTUAL`, domyślny rodzaj w nowym PostgreSQL (format 28; 24 grudnia 2026).
2. ✅ **24b** Typy złożone w kolumnach: `CREATE TYPE ... AS (...)`, `ALTER TYPE ... ATTRIBUTE`, `UPDATE ... SET a.b`, funkcje, JSON, `java.sql.Struct` (format 28, protokół 26; 25 grudnia 2026).
3. ✅ **24c** Zakresy (`daterange`, `int4range`, `tstzrange`... i ich odmiany `multirange`; format 28, protokół 26; 25 grudnia 2026).
4. ✅ **24d** `EXCLUDE` (np. zakaz nakładających się rezerwacji) i indeks `USING gist`, który szuka nakładających się zakresów (format 28; 25 grudnia 2026).
5. ✅ **24e** `LISTEN`/`NOTIFY`, też w JDBC (`getNotifications`) i po TCP (25 grudnia 2026).
6. ✅ **24f** `inet`/`cidr` i `timetz`, też jako `InetAddress` i `OffsetTime` (format 28, protokół 26; 25 grudnia 2026).
7. ✅ **24g** GIN na kilku kolumnach i na zwykłych typach, `CREATE AGGREGATE` (format 28; 25 grudnia 2026).
8. ✅ **24h** Próby z prawdziwymi aplikacjami, audyt, próba przejścia z 0.11.0, dokumenty do wydania (25 grudnia 2026).

### Plan 0.13.0 (decyzja właściciela, 24 grudnia 2026; kolejność orientacyjna)

Decyzje właściciela do 25a (25 grudnia 2026): role, uprawnienia i skróty haseł (Argon2id) są **w pliku bazy** (format 29); po TCP hasło serwera dalej daje pełne prawa, a kto poda `user` i hasło roli, ma tylko jej uprawnienia; połączenie bez serwera to zawsze administrator,
`user` z adresu jest dalej pomijany, a uprawnienia włącza `SET ROLE`; zakres **pełny jak w PostgreSQL**, razem z właścicielami.

1. **25a** Role, `GRANT`/`REVOKE` i uprawnienia do wierszy (RLS):
   - ✅ **25a1** role i członkostwo: `CREATE`/`ALTER`/`DROP ROLE | USER | GROUP`, `GRANT rola TO rola`, `SET ROLE`, `SET SESSION AUTHORIZATION`, `current_user`, `session_user`, `pg_has_role` (format 29; 25 grudnia 2026).
   - ✅ **25a2** właściciele i uprawnienia: `OWNER TO`, `GRANT`/`REVOKE` na obiektach i kolumnach, sprawdzanie w każdej instrukcji, `has_table_privilege` i podobne, `information_schema` (format 29; 25 grudnia 2026).
   - ✅ **25a3** `ALTER DEFAULT PRIVILEGES`, `SECURITY DEFINER`, `security_invoker` w widokach, `REASSIGN OWNED`, `DROP OWNED`, `ALTER FUNCTION ... SECURITY | STRICT | IMMUTABLE`, `ALTER VIEW ... SET (...)` (format 29; 25 grudnia 2026).
   - ✅ **25a4** RLS: `CREATE`/`ALTER`/`DROP POLICY`, `ENABLE`/`FORCE ROW LEVEL SECURITY`, `row_security` (format 29; 25 grudnia 2026).
   - ✅ **25a5** logowanie rolą po TCP i `Db::login`, role z `pg_dumpall` razem z hasłami, Flyway, Liquibase i Hibernate na zwykłej roli (protokół 27; 25 grudnia 2026).
2. ✅ **25b** Partycje: `PARTITION BY RANGE | LIST | HASH`, `PARTITION OF`, `ATTACH`/`DETACH`, `DEFAULT`, podpartycje, pomijanie niepotrzebnych partycji (format 29; 25 grudnia 2026).
3. ✅ **25c** `pg_catalog`, możliwie cały, tylko do odczytu; typy `oid` i `reg*`, `tableoid`, `UNIQUE ... INCLUDE` (format 29; 25 grudnia 2026).
4. ✅ **25d** Kilku piszących naraz (`concurrentWrites=true`, domyślnie wyłączone), wariant B z [`docs/writers.md`](docs/writers.md) (26 grudnia 2026).
5. ✅ **25e** `money` i `xml`: funkcje SQL/XML, `xpath`, `XMLTABLE`, `java.sql.SQLXML` (format 29; własny parser, bez nowej zależności; 26 grudnia 2026).
6. ✅ **25f** Audyt, próba przejścia z 0.12.0, próby z aplikacjami, odzyskana szybkość prostych zmian danych, `lz4_flex` 1.0 (26 grudnia 2026).

### Plan 0.14.0 (decyzja właściciela, 26 grudnia 2026): reszta SQL, na którą trafiają aplikacje

Format pliku rośnie do 30 (zgoda właściciela), przy pierwszym kroku, który tego potrzebuje.

1. ✅ **26a** Braki z Pagili: `tsvector_update_trigger` i `USING gist` na `tsvector`; cały zrzut wczytuje się bez pominięć (bez zmiany formatu; 26 grudnia 2026).
2. ✅ **26b** Drobne instrukcje: `PREPARE`/`EXECUTE`/`DEALLOCATE`, `LOCK TABLE`, `DISCARD`, `ANALYZE`, `SHOW ALL`, `TABLESAMPLE`, `INSERT ... ON CONFLICT DO SELECT`, oryginalny generator jOOQ dla PostgreSQL, brakujące drobne funkcje (bez zmiany formatu; 26 grudnia 2026).
3. ✅ **26c** Daty i liczby: `infinity` w datach, zakresach i `interval`, `NaN` i nieskończoność w `numeric`, zapis dat typu `'today'` i `'January 8, 1999'` (format 30; 26 grudnia 2026).
4. ✅ **26d** Kursory poza funkcją: `DECLARE CURSOR`, `FETCH`, `MOVE`, `CLOSE`, `WHERE CURRENT OF`, `refcursor` (także w JDBC; bez zmiany formatu i protokołu; 26 grudnia 2026).
5. ✅ **26e** Klucze z okresem ważności: `WITHOUT OVERLAPS` i `PERIOD` (format 30; 26 grudnia 2026).
6. **26f** Własne typy i operatory, braki widoków (trzy osobne commity):
   - ✅ **26f1** `macaddr`, `CREATE RECURSIVE VIEW`, wartości domyślne kolumn widoku, `RENAME COLUMN` kolumny z `USING`, aliasy kolumn tabel, `USING INDEX`, `ALTER SEQUENCE ... RENAME TO` (format 30; 26 grudnia 2026).
   - ✅ **26f2** własne typy zakresów (`CREATE TYPE ... AS RANGE`; format 30; 27 grudnia 2026).
   - ✅ **26f3** własne operatory: `CREATE`/`ALTER`/`DROP OPERATOR`, `OPERATOR(schemat.znak)`, pełny `pg_operator` (format 30; 27 grudnia 2026).
7. ✅ **26g** Własne konfiguracje pełnego tekstu (dwa osobne commity). Decyzja właściciela (27 grudnia 2026): lista słów z pliku (`tsearch_data/` obok bazy, jak w PostgreSQL) **albo** wprost w SQL (`StopWordList = '...'`, nasze rozszerzenie), czytana raz i trzymana w pliku bazy.
   - ✅ **26g1** konfiguracje, słowniki `simple`, `synonym`, `thesaurus`, `snowball`, `ts_stat`, `ts_debug`, `ts_rewrite` i podobne, kolumny `regconfig`, `tsvector_update_trigger_column`, `default_text_search_config` (format 30; 27 grudnia 2026).
   - ✅ **26g2** słowniki `ispell` (pliki `.dict` i `.affix`, zapis Ispell i Hunspell; format 30; 27 grudnia 2026).
8. ✅ **26h** Audyt (poprawiony `DROP CONSTRAINT` klucza głównego, od którego zależy widok z `GROUP BY`), próby z aplikacjami, próba przejścia z 0.13.0, pomiary (27 grudnia 2026).

### Plan 0.15.0 (decyzja właściciela, 27 grudnia 2026): geometria, dziedziczenie, rozszerzenia

Format pliku rośnie do 31 (zgoda właściciela). Rozszerzenia piszemy sami i wbudowujemy (bibliotek C z PostgreSQL nie da się wczytać, bez PostGIS), ale ich funkcje, typy i operatory działają **dopiero po `CREATE EXTENSION`**, jak w PostgreSQL; wektory zostają włączone zawsze.

1. ✅ **27a** Typy geometryczne: `point`, `line`, `lseg`, `box`, `path`, `polygon`, `circle`, ich funkcje i operatory, JDBC (format 31; 27 grudnia 2026).
2. ✅ **27b** Indeks `gist` dla geometrii, także szukanie najbliższych (`ORDER BY p <-> punkt LIMIT n`) i `EXCLUDE` (format 31; 27 grudnia 2026).
3. ✅ **27c** Dziedziczenie tabel: `INHERITS`, `ONLY`, `INHERIT`/`NO INHERIT`, zmiany schematu na całej rodzinie (format 31; 28 grudnia 2026).
4. **27d** Mechanizm rozszerzeń i rozszerzenia z samymi funkcjami (trzy osobne commity):
   - ✅ **27d1** `CREATE`/`ALTER`/`DROP EXTENSION`, `pg_extension`, `uuid-ossp`, `fuzzystrmatch` (format 31; 28 grudnia 2026).
   - ✅ **27d2** `unaccent` i `tablefunc` (format 31; 28 grudnia 2026). Reguł z pliku `unaccent.rules` nie kopiujemy (dane PostgreSQL): własny algorytm z rozkładu Unicode i mała tabela z CLDR (licencja Unicode-3.0, wpis w `NOTICE`).
   - ✅ **27d3** `pgcrypto` (format 31; 28 grudnia 2026): skróty i szyfry blokowe z crate-ów RustCrypto (zgoda właściciela), reszta (tryby szyfrowania, `crypt()`, OpenPGP) własna. Przy okazji napisy łączone przez nową linię.
5. **27e** Rozszerzenia z typami albo indeksami (cztery osobne commity):
   - ✅ **27e1** `citext` (format 31; 28 grudnia 2026).
   - ✅ **27e2** `pg_trgm` (format 31; 28 grudnia 2026).
   - ✅ **27e3** `hstore` (format 31; 28 grudnia 2026; `hstore.expected` zweryfikowane — 12 248 / 12 248, 0 różnic z PG 19).
   - ✅ **27e4** `ltree` (format 31; 28 grudnia 2026; `ltree.expected` zweryfikowane — 12 355 / 12 355, 1 różnica w `ltree.differences`).
6. ✅ **27f** Generator jOOQ sam dopisuje rzutowanie typów, które jOOQ wysyła jako tekst (`CastBinding`: `bit`/`varbit`, `vector`/`halfvec`/`sparsevec`, `tsvector`/`tsquery`, geometryczne, sieciowe, `money`, `jsonpath`, zakresy/wielozakresy oraz `Untyped` dla typów rozszerzeń i zakresów użytkownika; 28 grudnia 2026). Świadomie zostają: `DROP TABLE` przy otwartym kursorze i `EXECUTE` po `ADD COLUMN` działają, choć PostgreSQL zgłasza błąd.
7. ✅ **27g** Audyt, próby z aplikacjami, próba przejścia z 0.14.0, dokumenty do wydania (28 grudnia 2026).

### Plan 0.16.0 (decyzja właściciela, 28 grudnia 2026): duże dane i szybkość

1. **28a** ✅ Sortowanie i duże wyniki na dysku (spill-to-disk): aktywne `work_mem` (4 MB, min 64 kB) i `maintenance_work_mem` (64 MB, min 1 MB), plik tymczasowy z opcjonalnym szyfrowaniem XAES-256-GCM na blok, zewnętrzne sortowanie (`ORDER BY`, budowa indeksów), `GROUP BY` / `GROUPING SETS`, `DISTINCT`, `UNION`/`INTERSECT`/`EXCEPT`, Grace Hash Join i przelany Nested Loop, `WITH`, kursory, `SELECT` w transakcji zapisu i `RETURNING` (bez zmiany formatu i protokołu).
2. **28b** ✅ Szybsza budowa indeksów HNSW (`CREATE INDEX ... USING hnsw`, `REINDEX`, `VACUUM`): równoległy budowniczy w pamięci w limicie `maintenance_work_mem` (`hnsw/build.rs`) z blokadami na wycinkach, `repair_layer0`, jednoprzebiegowym zapisem stron i przelewem na dysk po przekroczeniu budżetu; 100 tys. × `vector(128)` w 5,6 s (~17 700 wierszy/s, 8,8× szybciej niż `20j` i 17,4× szybciej niż ścieżka dyskowa; bez zmiany formatu i protokołu).
3. **28c** ✅ Mniejsze indeksy GIN: skompresowane listy kluczy wierszy (*posting lists*: singleton, delta-varint i front-coding w liściach B+drzewa) w miejsce powtarzania termu dla każdego wiersza; ~11,4× mniejsze indeksy przy 100 tys. dokumentów (489 vs ~5 556 stron), pełna obsługa `concurrent_writes = true` przez logiczne wpisy `GIN_ADD`/`GIN_DEL` w `draft.rs` (format 32; stare indeksy GIN dalej działają, `REINDEX` przenosi na nowy układ).
4. **28d** ✅ Strumieniowe BLOB-y: prymitywy strumieniowe w rdzeniu (`overflow::{Reader,Writer}`, `compress::{StreamDecoder,pack_chunked}`, `btree::{ValueReader,get_reader,insert_from}`, `blob::BlobBuffer` z przelewem powyżej 2 MiB do pliku tymczasowego szyfrowanego XAES-256-GCM w blokach 64 KiB), uchwyty BLOB-ów po stronie FFI i TCP (protokół 28: tag `33`, `jd_call` 22–26, TCP 20–24, próg `256 KiB`, sprzątanie przy `jd_close`) oraz `StreamBlob` i strumieniowy `JadeiteBlob`/`JadeiteResultSet`/`JadeitePreparedStatement` w JDBC (bez zmiany formatu pliku `32`).
5. **28e** ✅ `CREATE INDEX CONCURRENTLY` i `DROP INDEX CONCURRENTLY`: trójfazowa budowa bez blokady pisarza (`ddl/concurrent.rs`, `Pager::watch_root`/`ensure_visible`, równoległy `StagedGraph` dla HNSW i `EntrySorter`/`build_compact_filtered` poza pisarzem, nadrobienie `dirty_keys` pod `writer_alone` i bezpieczny fallback przy `TRUNCATE`/DDL); odrzucane w bloku transakcji (`25001`) oraz na tabelach partycjonowanych (`0A000`); bez zmiany formatu (`32`) ani protokołu (`28`).
6. **28f** ✅ Audyt wszystkich zmian `0.16.0` (28a–28e), poprawki i testy regresji (m.in. `format32_gin_postings.jdt`, `pg_opclass` dla rozszerzeń oraz `ALTER TABLE ... DROP COLUMN` na zagnieżdżonych tabelach partycjonowanych z widokiem), benchmarki dużych danych i kontrolny LTO `examples/bench.rs`, próba przejścia `0.15.0 → 0.16.0`, `cargo audit` (0 luk), `schema_changes` (200 rund, ziarno `281`), dokumenty do wydania (29 grudnia 2026).

### Plan 0.17.0 (stabilizacja przed 1.0.0)

1. **29a** ✅ Przegląd i stabilizacja publicznego API Rusta (`jadeite`) i Javy przed `1.0.0`: `#[non_exhaustive]` i buildery, `#[doc(hidden)] pub mod __ffi`, awans `Interrupt`/`Notice`/`collect_notices`/`Db::is_encrypted`, `StatementInfo` i `describe_for_ffi`, cechy i ergonomia (`Debug`, `Hash`, `FromStr`, `SqlError` `Display`/`Error::source`, `Value::data_type`, `Session::indexes`, `Send`/`Sync`), `JadeiteDataSource`, `JadeiteServer.builder`, `importDump(InputStream)`, poprawki błędów w klasach publicznych Javy, `sources.jar` z `hibernate5` i `java22`, pełny angielski rustdoc i Javadoc (0 ostrzeżeń).
2. **29b** ✅ Decyzja o domyślnym `concurrentWrites`: zostaje **`false`** w `1.0.0` (opt-in dla obciążeń „pisze → czeka → pisze”). Pomiary `0.17.0` w `docs/benchmarks.md`: gorący wiersz przy `sync=full` 3,4–8,2× wolniejszy, `UPDATE` 1 000 wierszy −29–37%, jednowątkowy skompresowany GIN −20%, „czyta → czeka → pisze” bez zysku.
3. **29c** ✅ Długi fuzzing i testy odporności w 5 obszarach (parser SQL, format `32` ze skompresowanym GIN, pliki `spill` i szyfrowany `BlobBuffer`, FFI/TCP `28`, deterministyczny planista `sched` z GIN i `CREATE/DROP INDEX CONCURRENTLY`). Dodane nowe testy fuzzingu, długie kampanie release ze świeżym ziarnem `2901` — **0 błędów silnika** (`docs/history.md`).
4. **29d** ✅ Naprawianie uszkodzonych plików `.jdt`: `jadeite::recover` (`RecoverOptions`, `Recovered`, domyślnie `Encryption::Same`), dwustopniowe odzyskiwanie katalogu (przejście `catalog_root` + awaryjny skan zdrowych liści przy zniszczonej stronie `0` lub korzeniu katalogu), nakładka poprawnego prefiksu WAL, `page::verify` CRC32C, odbudowa wszystkich indeksów od zera (B-tree, `UNIQUE`, GIN `32`, GiST, HNSW), oznaczanie zerwanych FK jako `NOT VALID`, FFI `jd_recover` (protokół `28 → 29`), `JadeiteDriver.recover` / `RecoverResult` oraz CLI `JadeiteRecover` (`docs/history.md`).
5. **29e** ✅ Przegląd i domknięcie dokumentacji (`site/docs/`, gwarancje zgodności formatu i API `1.x`), audyt końcowy (17 poprawek utwardzających `recover` / CLI / dokumentację + 5 testów regresji), dwukierunkowa próba przejścia `0.16.0 ↔ 0.17.0`, pełna weryfikacja Rust i Maven (`docs/history.md`).

### Kroki po 0.17.0 (do 1.0.0)

1. **30a** ✅ Niezależny audyt 0.16.0 i 0.17.0: poprawiona kolejność `ORDER BY` przy JOIN-ie przelanym na dysk (błąd w obu wydaniach), `recover` ratuje strony pod uszkodzonym węzłem, pliki tymczasowe znikają po zabiciu procesu (30 grudnia 2026).
2. **30b** ✅ Wydanie 0.17.1, pomiary wobec 0.15.0 i 0.17.0, przegląd kluczy JDBC, wartości domyślnych i publicznych klas, braki w dokumentacji (30 grudnia 2026).
3. **30c** ✅ CI: zadanie `low-memory` i sprawdzenie, czy tag zgadza się z wersją crate-ów; wolniejsze `WITH RECURSIVE` wyjaśnione (przelewanie na dysk), szybsze `DISTINCT` (30 grudnia 2026).

Plan do 1.0.0 (decyzja właściciela, 30 grudnia 2026): bez nowych funkcji, tylko sprawdzanie i poprawki.
- **30d** ✅ testy przy innych ustawieniach domyślnych: szyfrowanie wszędzie, bardzo mały cache, testy Javy z małą pamięcią, kilka naraz; bez błędów, nowy test odzyskiwania plików zaszyfrowanych (30 grudnia 2026).
- **30e** ✅ sześć godzin pod obciążeniem (zapisy, odczyty, kopie, `VACUUM` z wielu wątków; `core/examples/soak.rs`) z zabijaniem procesu: 35 789 zabić, 171 mln przelewów, bez błędów, pamięć i plik nie rosną (30 grudnia 2026).
- **30f** ✅ pliki utworzone każdym JAR-em z Maven Central (0.1.0–0.17.1) otwarte i zmienione w nowej wersji (`scripts/compat/run.sh`): bez różnic; znaleziony i poprawiony błąd `recover`, które gubiło właścicieli i uprawnienia (30 grudnia 2026).
- **30g** ✅ nowe porównanie z H2 i SQLite na stronie i w README; poprawione wolniejsze czytanie przez JDBC (od 0.16.0, do 16%; 31 grudnia 2026).
- **30h** ✅ ta sama aplikacja (KZ-Stargard, wymyślone dane) na H2 i na Jadeite, te same żądania do obu: ok. 37 700 żądań i 272 porównania całej bazy bez różnic w danych, także po zabiciu procesów (30 grudnia 2026).
- **30j** ✅ krótsza powtórka 30d–30h na kodzie wydanym jako 0.17.2: bez błędów bazy (31 grudnia 2026).
- **Kiedy 1.0.0:** gdy 30d–30h przejdą bez poważnego błędu; jeśli coś wyjdzie, najpierw poprawka w 0.17.2 i powtórka.

Przed 1.0.0 jeszcze dwie poprawki, bez nowych funkcji (decyzja właściciela, 1 stycznia 2027), wydane jako 0.17.3:
- **31a** ✅ szybszy odczyt całej tabeli: 7% szybciej niż w 0.17.2, na równi z 0.14.0; filtrowanie w silniku o 15% szybsze (1 stycznia 2027).
- **31b** ✅ puste pliki `jadeite-*.tmp` po zabitych procesach usuwa następny proces, gdy pierwszy raz potrzebuje pliku tymczasowego (`scratch::sweep`: tylko puste i starsze niż godzina; 2 stycznia 2027).
- **31c** ✅ krótka powtórka prób 30d–30h na kodzie 0.17.3: bez błędów bazy (2 stycznia 2027).
- **31d** ✅ testy regresji PostgreSQL 19 uruchomione na Jadeite: 15 poprawionych błędów (domeny, `WITH`, wyrażenia regularne i inne), nowy silnik dopasowania wyrażeń regularnych, braki opisane na stronie (2 stycznia 2027); potem 1.0.0.

### Droga do 1.0.0 (decyzja właściciela, 26 grudnia 2026)

- **0.17.0:** stabilizacja, bez dużych nowości: przegląd publicznego API Javy i Rusta, decyzja o domyślnym `concurrentWrites`, długi fuzzing, naprawianie uszkodzonych plików, dokumentacja.
- **1.0.0:** 0.17 z poprawkami, po sprawdzeniu w prawdziwych aplikacjach. Znaczy: API się nie psuje, a plik z 1.0 otworzy każda wersja 1.x. Nie znaczy „wszystko, co ma PostgreSQL”.

### Po 1.0.0

- **Osobne artefakty na systemy** (decyzja właściciela, 1 stycznia 2027): JAR 0.17.2 ma 59,5 MB, prawie w całości to osiem bibliotek natywnych po ok. 7 MB, a aplikacja używa jednej. Zależność `jadeite` ma dalej domyślnie pobierać wszystkie systemy, a kto chce, wybiera tylko swój (ok. 7–8 MB).
  Zostaje też jeden pełny JAR do ręcznego pobrania (np. DBeaver). Limitu Maven Central to nie zmniejszy. Odrzucone: xz (ok. 40 MB, ale Java go nie ma) i kompilacja pod rozmiar (ok. 50 MB, prawdopodobnie wolniej).
- **Kontrola rozmiaru w CI** (decyzja właściciela, 1 stycznia 2027): ostrzeżenie, gdy biblioteka natywna nagle urośnie (JAR: 13,6 MB w 0.1.0, 59,5 MB w 0.17.2).

Poza planem: dialekt MariaDB/MySQL, Java 8/11.

Java 8 i 11 bez decyzji: odłożone, aż ktoś o nie poprosi (koszty w [`docs/older-java.md`](docs/older-java.md)).

Na później, bez decyzji: dialekt MariaDB albo MySQL (to dwa różne cele, wybrać według aplikacji). Dialekt dopiero, gdy ten z PostgreSQL będzie dojrzały, format
stabilny i znajdzie się konkretna aplikacja; wybierany przy tworzeniu bazy i sprawdzany na prawdziwym MariaDB, nie jak tryby H2. Warstwy „na dialekty” na zapas nie budujemy.

### Obowiązujące decyzje właściciela

- **Kierunki na później:** asynchroniczne I/O (io_uring na Linuksie). **Testy od początku,
  nie na końcu:** fuzzing (parser SQL, format pliku), awaria w każdym momencie zapisu, docelowo testowanie deterministyczne (jak TigerBeetle).
- **Wyniki do Javy** idą strumieniowo (porcjami), nie całe naraz.
- **Pełny tekst:** wzorcem jest PostgreSQL 19 (31 konfiguracji); tokenizer własny, nie port; stemmery z najnowszego Snowball (wersja przypięta,
  patrz „Znane ograniczenia”); `polish` ma własną listę stop-słów `stop/polish.stop`. Świadome różnice w `fts.differences`.
- **GIN:** skompresowane listy kluczy wierszy (*posting lists*, format 32: singleton, delta-varint dla kluczy 4/8 B, front-coding dla pozostałych), do 32 kolumn lub wyrażeń (0.12.0, 24g; każda część osobno). Starsze indeksy GIN (format ≤ 31, wpis na parę `(term, wiersz)`) działają bez zmian do czasu `REINDEX`.
- **Wektory:** pełne zachowanie pgvector, HNSW na własnych stronach, usuwanie z naprawą grafu od razu. `SET` działa w sesji, jak w PostgreSQL.
- **PITR:** błąd archiwum nie psuje commitu, tylko wstrzymuje reset WAL; `restore` tworzy zawsze nowy plik.
- **Tablice:** pełne jak w PostgreSQL (wymiary, dolne indeksy, NULL-e, wszystkie typy), JDBC jak pgjdbc.
- **Serwer:** klasa z `main()` w JAR-ze sterownika, własny protokół (nie PostgreSQL), port 9137; poza loopback wymaga TLS **i** hasła;
  `restore`/`pruneArchive` tylko lokalnie.
- **Regex:** własny silnik ARE zgodny z PostgreSQL, bez zewnętrznej biblioteki.
- **Testy zgodności:** wyniki `*.expected` liczy zadanie CI `postgres` na PostgreSQL 19 z pgvector; lokalnie nie ma PostgreSQL ani Dockera.
  Nowy plik `.sql` bez `.expected` powoduje czerwone CI: właściciel pobiera wtedy artefakt `postgres-expected` i zatwierdza wynik.

## Stan obecny (fazy 1–9; wydania 0.1.0–0.16.0)

Ścieżki w tabeli poniżej są względem `core/`.

### Moduły
| Plik | Odpowiedzialność |
|---|---|
| `src/lib.rs` | Publiczne API: `Db`, `ReadTransaction`, `Transaction`, `Options`, `SyncMode` (+ re-eksport typów SQL) |
| `src/error.rs` | `Error` (`Io`, `Corruption`, `KeyTooLarge`, `ValueTooLarge`, `Locked`, `TransactionAborted`, `Busy`, `PasswordRequired`, `WrongPassword`, `NotEncrypted`, `Sql(Box<SqlError>)`), `Error::sqlstate()`, `Error::add_context`, `Result` |
| `src/stack.rs` | Granice prawdziwego stosu wątku (0.9.0, 21i): zapytania systemowe raz na wątek dla macOS, Linuksa (glibc i musl, z obejściem głównego wątku) i Windowsa; poza nimi `None` = stały limit zapasowy |
| `src/cache.rs` | Współdzielony cache niezmiennych wersji stron: klucz (strona, LSN), 16 części z `RwLock`, CLOCK |
| `src/storage.rs` | Trait `Storage` (plik o dostępie swobodnym), `FileStorage` (prawdziwy plik + blokada + fsync katalogu), `MemStorage` (baza w pamięci: kawałki po 1 MiB, `sync` bez działania), `sim::SimDisk` (symulowany dysk z awariami, tylko testy) |
| `src/backup.rs` | Kopia zapasowa online: strony snapshotu (z pominięciem cache) → `<cel>-partial` w wybranej postaci (zwykła/zaszyfrowana) → fsync → zmiana nazwy |
| `src/compress.rs` | Kompresja wartości: `pack` (bloki 256 KiB, LZ4, blok nieściśliwy zapisany wprost), `unpack` (odporne na uszkodzenia) |
| `src/crypto.rs` | Szyfrowanie: XAES-256-GCM, hasło (Argon2id), blok klucza, `Layout` = postać strony na dysku |
| `src/wal.rs` | Plik WAL: ramki z sumą łańcuchową, numerem i czasem commitu (wersja 2; wersję 1 odtwarza), commit, rollback, odtwarzanie, reset po checkpoincie; segmenty archiwum (`archive`, `Segment`, `SegmentFrames`) |
| `src/restore.rs` | PITR (8e): `restore` (kopia → `<cel>-partial`, segmenty archiwum po kolei do celu `Until`, nagłówek z numerem i nową linią, zmiana nazwy), `prune_archive` |
| `src/recover.rs`, `src/sql/recover.rs`, `src/sql/recover/orphans.rs` | Odzyskiwanie uszkodzonego pliku (0.17.0, 29d): obraz źródła z nakładką WAL, katalog i wiersze (**nowy rodzaj obiektu w katalogu dopisz też tutaj** i do `OWNERS` w teście, który porównuje cały katalog systemowy przed i po), a w `orphans` zdrowe strony pod uszkodzonym węzłem (30a); testy `tests/recover.rs` (`JADEITE_RECOVER_ROUNDS`) |
| `src/crash_tests.rs` | Testy awarii przy każdej operacji zapisu (oba tryby `SyncMode`) + awaria w trakcie odtwarzania |
| `src/sync.rs`, `src/sched_tests.rs` | Blokady, liczniki i zegar silnika (0.10.0, 22i): w zwykłej kompilacji to `std`, w testach mogą iść przez planistę, który wybiera kolejność wątków z ziarna i ma własny zegar (to samo ziarno = ten sam przebieg). `JADEITE_SCHED_ROUNDS`/`SEED`/`TRACE` |
| `src/fuzz_tests.rs` | Psucie plików (22i): WAL, nagłówek, blok klucza, segmenty archiwum, także z poprawną sumą kontrolną. `JADEITE_FILE_ROUNDS`/`SEED` |
| `src/panic_tests.rs` | Panika w środku instrukcji: transakcja musi zostać przerwana (audyt 0.10.0) |
| `tests/schema_changes.rs` | Losowe zmiany schematu na powiązanych obiektach (audyt 0.10.0); **nowy rodzaj obiektu albo zależności dopisz też tutaj**. `JADEITE_DDL_ROUNDS`/`SEED`/`LOG` |
| `tests/logic.rs` | Prawa logiki SQL na losowych zapytaniach (audyt 0.10.0). `JADEITE_LOGIC_ROUNDS`/`SEED` |
| `tests/join_changes.rs`, `tests/insert_plans.rs` | Szybkie drogi z 23a wobec wolnych: łączenie po wartości i sprawdzanie każdej pary, plan `INSERT` z pamięci i zwykłe wykonanie |
| `tests/audit.rs`, Java `AuditTest` | Błędy znalezione w audytach od 0.10.0, po jednym teście na rodzaj |
| `tests/write_paths.rs` | Te same wiersze zapisane każdą drogą dają tę samą tabelę, dziennik wyzwalaczy i kod błędu (23j); **nową drogę zapisu wierszy dopisz też tutaj**. `JADEITE_PATHS_ROUNDS`/`SEED` |
| `tests/extreme_arguments.rs` | Każda funkcja, operator i rzutowanie ze skrajnymi argumentami: nigdy panika ani długie liczenie (23j). `JADEITE_CALLS_ROUNDS`/`SEED` |
| `tests/fuzz.rs` | Psucie tekstu SQL i PL/pgSQL (22i): materiałem są napisy z naszych testów; pilnuje też, że opis kolumn i widok dają to samo co zapytanie. `JADEITE_FUZZ_ROUNDS`/`SEED`/`LOG` |
| `src/page.rs` | Stałe stron, typy stron, CRC32C, helpery odczytu/zapisu liczb (little-endian) |
| `src/pager.rs` | Nagłówek, indeks wersji stron (MVCC), snapshoty (`Snapshot`/`View`), pisarz (`WriteView`), commit/rollback, group commit, checkpoint; traity `PageRead`/`PageWrite` |
| `src/btree.rs` | B+drzewo, iterator zakresowy, sprawdzanie integralności |
| `src/overflow.rs` | Łańcuchy stron przepełnienia dla dużych wartości (zapis, odczyt, zwalnianie, walidacja) |
| `src/sql/lexer.rs`, `parser.rs`, `ast.rs` | Tekst SQL → tokeny → AST (parser własny, wyrażenia metodą Pratta) |
| `src/sql/array.rs` | `Array` (0.3.0): typ elementów, wymiary (`Dimension`: długość, dolny indeks), elementy; tekst jak `array_in`/`array_out`, porównanie jak `array_cmp`, indeksy/wycinki/przypisanie (`get`, `slice`, `set`, `set_slice`), łączenie w tablicę o wymiar większą (`stack`), zapis w wierszu i klucz |
| `src/sql/arrayfn.rs` | Wyrażenia, operatory i funkcje tablicowe (`Bound::Array(Box<ArrayCall>)`): `ARRAY[...]` (`Build`), `a[...]` (`Subscript`), `ANY`/`ALL`, `SET a[i] = v` (`Assign`), `\|\|`, `@>`, `<@`, `&&`, `array_*`, `cardinality`, `string_to_array`, `trim_array` |
| `src/sql/types.rs` | `DataType`, `Value` (32 B, sprawdzane przy kompilacji), rzutowania, porównania, zapis tekstowy jak w PostgreSQL |
| `src/sql/builtin.rs` | Funkcje opisane tabelą (0.11.0, 23b): wiersz w `TABLE` (nazwa, typy, wynik) i gałąź w `eval`; **nową zwykłą funkcję dodawaj tutaj**, nie w `func.rs`. Nazwy argumentów w `named.rs`; testy `tests/builtin_functions.rs`, zgodność CI w `data/postgres/functions.sql` |
| `src/advisory.rs` | Blokady doradcze (0.11.0, 23b): `Advisory` (blokady bazy, zakleszczenia), `Holder` (blokady sesji, w `Temp`) |
| `src/notify.rs` | `LISTEN`/`NOTIFY` (0.12.0, 24e): `Hub` (kto czego słucha), `Notifier` (sesja, w `Temp`), `Inbox` (skrzynka), `Turn` (kolej na ogłoszenie); testy `tests/notifications.rs`, Java `NotificationTest`, zgodność CI w `data/postgres/notify.sql` |
| `src/sql/collation.rs` | Sortowania (0.8.0, 20c): `Collation` (`None` = bajty), definicje z katalogu i wbudowane (`<język>-x-icu`, `unicode`, `C`), `Derivation` = które sortowanie wygrywa w wyrażeniu, klucze, `LIKE` i szukanie bez wielkości liter; testy `tests/collate.rs`, zgodność CI w `data/postgres/collate.sql` |
| `src/sql/encode.rs` | `encode`/`decode` (0.8.0, 20d): `hex`, `base64`, `base64url`, `base32hex`, `escape`; zgodność CI w `data/postgres/encode.sql` |
| `src/sql/expand.rs` | Funkcje zwracające wiersze w liście SELECT, GROUP BY i ORDER BY (0.8.0, 20e): `Binder::set_returning` → `Bound::Srf`, podział na etapy (`Expansion`, `place`) i wykonanie (`Expanding`); zgodność CI w `data/postgres/srf.sql` |
| `src/sql/named.rs` | Argumenty z nazwą (0.8.0, 20d): `arrange` układa je w parserze w zwykłą kolejność i dopisuje pominięte wartości domyślne, więc dalej nikt o nazwach nie wie. Nazwy parametrów są w tabeli `variants`: **nową funkcję z nazwami parametrów w PostgreSQL dopisz tam** |
| `src/sql/numeric.rs` | `Numeric`: dokładne liczby dziesiętne (podstawa 10⁹), skale wyników jak w PostgreSQL |
| `src/sql/numeric/math.rs` | `sqrt`, `exp`, `ln`, `log`, `power` na `numeric` (0.6.0, 18f): skala wyniku wybierana jak w PostgreSQL, liczenie stałoprzecinkowe z zapasem cyfr; zgodność CI w `data/postgres/numeric.sql` |
| `src/sql/json.rs` | `Jsonb` (postać binarna), `Json` (sprawdzony tekst): parser z błędami jak w PostgreSQL, nawigacja bez kopiowania (`Node`), kolejność i klucz indeksu, `@>`, `\|\|`, `jsonb_set` itd. |
| `src/sql/jsonfn.rs` | Operatory i funkcje JSON w SQL: wiązanie typów (`bind_op`, `bind_call`) → `Bound::Json(JsonCall)`, wykonanie (`eval_json`), agregaty `jsonb_agg`/`jsonb_object_agg` |
| `src/sql/func.rs` | Funkcje skalarne jak w PostgreSQL (tekst, liczby, `extract`/`date_part`/`date_trunc`, `greatest`/`least`, `random`): wiązanie (`bind` → `Bound::Call(Call)`, wybór wariantu jak w PostgreSQL) i wykonanie (`eval_call`); `Call::stable` = funkcja STABLE (nie do indeksu) |
| `src/sql/format/number.rs` | `to_char` liczb według wzorca (audyt 0.10.0); zgodność CI w `data/postgres/format_numbers.sql` |
| `src/sql/format.rs` | `to_timestamp(epoka)` i `format` (0.5.0, 16b); `format` nieścisły wobec argumentów; zgodność CI w `data/postgres/format.sql` |
| `src/sql/format/{pattern,moment,input}.rs` | Daty i czas według wzorca (0.6.0, 18h–18i): wspólny podział wzorca (`FM` tylko na następne pole), zapis (`to_char` chwil, `time` i interwałów), czytanie (`to_date`, `to_timestamp`); zgodność CI w `data/postgres/{to_char,to_timestamp}.sql` |
| `src/sql/regex.rs` | Własny silnik ARE (0.5.0, 16e1): parser wzorców i funkcje `regexp_*`; dopasowanie jest od 31d w `regex/matcher.rs` (zbiory pozycji, czas wielomianowy, nawroty tylko przy `\1`; testy losowe `JADEITE_REGEX_ROUNDS`/`SEED`); operatory `~`/`~*`/`!~`/`!~*` przez `Scalar::Regex`; litery całego Unicode jak `C.UTF-8` z glibc (0.15.0); zgodność CI w `data/postgres/{regex,regex_unicode}.sql` |
| `src/sql/jsonpath.rs` | Ścieżki SQL/JSON (0.5.0, 16f; przebudowane w 0.7.0, 19c): budowa ścieżki (`Expr`, `Step`, `Method`), druk kanoniczny (`to_string` jak `jsonpath_out`), `path_match`/`path_first`/`path_array`; typ `jsonpath` (kod katalogu 28), operatory `@?`/`@@` i `jsonb_path_*`; zgodność CI w `data/postgres/{jsonpath,jsonpath_methods}.sql` |
| `src/sql/jsonpath/parser.rs` | Tekst → tokeny → `Path`, składnia jak w PostgreSQL 19 (warunek i wartość to osobne rzeczy: `need`). Nową metodę dopisz do `methods!` i `arguments`, a liczenie do `run::method` |
| `src/sql/jsonpath/run.rs` | Wykonanie: `walk` prowadzi element przez wszystkie kroki, zanim ruszy następny (od tego zależy wynik przy `silent` i `exists` – nie zmieniać na liczenie krok po kroku), `test` = warunki z logiką trójwartościową, `method`; błędy twarde w `Ctx::is_hard` |
| `src/sql/jsonpath/datetime.rs` | Daty i czas w `jsonpath` (0.6.0, 18m): `convert` (metody), `compare`, `text`, `type_name`; wzorce czyta `format::Template` → `Moment`. Nowy błąd, którego nie tłumi `silent`, zgłaszaj przez `Ctx::hard`; zgodność CI w `data/postgres/jsonpath_datetime.sql` |
| `src/sql/srf.rs` | Funkcje zwracające wiersze w FROM (`generate_series`, `unnest`, `jsonb_array_elements`, `jsonb_each`, `jsonb_object_keys` + `json_*`): wiązanie (`bind` → `FuncScan`) i wiersze po jednym (`Scan`); każda inna funkcja skalarna (`Func::Scalar`) = jeden wiersz z jej wynikiem |
| `src/sql/tsearch.rs` | `TsVector`, `TsQuery` (pełny tekst, 8c): tekst wejścia/wyjścia jak w PostgreSQL, postać binarna (format 13), parser zapytań (`parse_query`, tryby `Vector`/`Query`/`Web`, z pomijaniem stop-słów jak w PostgreSQL), składnia `websearch_to_tsquery` (`parse_web`) |
| `src/sql/tsparse.rs` | Podział tekstu na tokeny (`tokenize` → `Token { kind, text }`, rodzaje jak w PostgreSQL: słowa, słowa z łącznikiem i ich części, liczby, e-maile, URL-e, hosty, ścieżki, znaczniki, encje) – kod własny, sprawdzany testem zgodności |
| `src/sql/tsconfig.rs` | Konfiguracje (`regconfig`): `simple` + 31 języków jak w PostgreSQL 19 (`snowball_stemmers_rs`), stop-słowa z `stop/*.stop` (pliki PostgreSQL 19 z projektu Snowball, BSD – patrz `NOTICE`; `polish.stop` własna); `to_tsvector`, `*to_tsquery` |
| `src/sql/tsmatch.rs` | `@@` (logika trójwartościowa, frazy na listach pozycji – z dziwactwami szerokości z PostgreSQL), `ts_rank`, `ts_rank_cd` (te same wzory i to samo f32/f64 co PostgreSQL) |
| `src/sql/tsfn.rs` | Wiązanie i wykonanie funkcji i operatorów pełnego tekstu (`Bound::Ts(Box<TsCall>)`): `@@`, `\|\|`, `&&`, `!!`, `<->`, `setweight`, `strip`, `length`, `numnode`, `querytree`, `ts_delete`, `ts_filter`, `array_to_tsvector`, ranking, `ts_headline` |
| `src/sql/tsheadline.rs` | `ts_headline`: opcje, wybór fragmentów (pokrycia jak w PostgreSQL), zaznaczanie |
| `src/sql/tsdict.rs`, `tsobject.rs`, `tsset.rs`, `parser/tsearch.rs` | Własne konfiguracje i słowniki (0.14.0, 26g1): `tsdict` = co słownik robi ze słowem (`Template`, `Engine`, `Lexer`; tezaurus prosi o następne słowa), `tsobject` = `CREATE`/`ALTER`/`DROP TEXT SEARCH ...`, zapis, wyszukiwanie po nazwie (`find`, ścieżka w `in_path`), `tsset` = `ts_debug`, `ts_parse`, `ts_token_type`, `ts_stat`, `unnest(tsvector)`, `ts_rewrite`; testy `tests/text_search_config.rs` (`JADEITE_TEXT_ROUNDS`/`SEED`), obiekty także w `schema_changes.rs` i `corruption.rs`, Java `CatalogTest`, `FlywayTest`, zgodność CI w `data/postgres/text_search_config.sql` |
| `src/sql/ispell.rs` | Słowniki `ispell` (0.14.0, 26g2): czytanie reguł (`Affixes`), budowa (`Ispell::build`), formy podstawowe (`forms`), wyrazy złożone (`split`, bez rekurencji, `MAX_STEPS`); kolejność wyników jak w PostgreSQL, więc zmieniaj ostrożnie; testy `tests/ispell.rs` (`JADEITE_ISPELL_ROUNDS`/`SEED`), zgodność CI w `data/postgres/ispell.sql` z plikami z `tsearch_data/` |
| `src/sql/gin.rs`, `gin/postings.rs` | Indeks GIN (8c2, 0.3.0, 0.16.0): klasy operatorów (`Ops`: `tsvector_ops`, `jsonb_ops`, `jsonb_path_ops`, `array_ops`, zwykłe typy, `gin_trgm_ops`, `gin_hstore_ops`, `gist_ltree_ops`, `gist__ltree_ops`), termy z wartości (`terms`, `entries`), plany zapytań (`Plan`: `Term`/`Prefix`/`AtLeast`/`And`/`Or`/`Empty`/`All`), szacowanie i zbieranie kluczy wierszy (`estimate`, `fetch`); `gin/postings.rs` (format 32, 28c) = skompresowane listy kluczy (*posting lists*: singleton, `MODE_DELTA`, `MODE_PREFIX`), `build_compact`, `compact` (`VACUUM`), `check` i logiczne wpisy `GIN_ADD`/`GIN_DEL` w `draft.rs` (`NoLog`) dla `concurrent_writes = true`; testy `tests/gin_postings.rs` |
| `src/sql/vector.rs` | `Vector` (f32), `HalfVec` (f16), `SparseVec` (8d1): tekst jak w pgvector (parser jak `strtof`, błędy jak w pgvector), postać w wierszu i klucz indeksu (format 15), porównanie jak w pgvector, jądra odległości (`dense`, `sparse`: suma w f32 po kolei, jak pgvector bez SIMD), `f16` ↔ `f32` |
| `src/sql/bits.rs` | `BitString` – `bit(n)` i `bit varying(n)` jak w PostgreSQL (tekst `B'..'`/`X'..'`, `&`, `\|`, `#`, przesunięcia, rzutowania z liczb i na liczby), odległości Hamminga i Jaccarda z pgvector |
| `src/sql/hnsw.rs`, `hnsw/build.rs` | Indeks HNSW (8d2b): klasy operatorów (`Ops`, 14 jak w pgvector), `WITH` (`options` → `Spec`), postać wektora w węźle (`entry_value`, `Point`, `distance`), strony grafu i rekordy węzłów (`Graph`: wstawianie, usuwanie z naprawą sąsiedztw, `clear`, `destroy`), wyszukiwanie z `iterative_scan` (`Search`), sprawdzanie integralności (`check`); `hnsw/build.rs` (0.16.0, 28b) = równoległy budowniczy w pamięci (`Builder`, `maintenance_work_mem`) z blokadami na wycinkach, naprawą warstwy 0, jednoprzebiegowym zapisem stron i przelewem na dysk |
| `src/rowlock.rs` | Blokady wierszy (0.7.0, 19f): `Locks` (lista zajętych wierszy, właściciele, graf oczekiwań → 40P01, osłona `GRACE`), zmienne wątku `enter`/`lock_row`/`write`/`table`, ponowienie instrukcji (`take_retry`), „cała baza” (`whole`); opis w `docs/row-locks.md` |
| `src/draft.rs` | Kilku piszących naraz (0.13.0, 25d): `Log`, lista zmian drzew jednej transakcji i nanoszenie ich na nowszy stan; przenoszenie brudnopisu w `pager.rs` (`park`, `resume`, `settle_draft`), blokady kluczy i wartości oraz bramka w `rowlock.rs`, ponawianie instrukcji w `lib.rs` (`draft_sql`); testy `tests/concurrent_writes.rs` (`JADEITE_WRITERS_ROUNDS`/`SEED`), `sched_tests.rs`, Java `ConcurrentWritesTest` |
| `src/interrupt.rs` | Przerywanie instrukcji (0.6.0, 18n): `Interrupt` (`cancel`, `run` z limitem czasu), `check` w pętlach, `shield` na czas commitu i rollbacku |
| `src/session.rs`, `src/sql/settings.rs` | Sesja SQL (`Session`, `Db::session`) i jej ustawienia (`SET`/`RESET`/`SHOW`, `SessionHandle`, bloki transakcji, `Scope` transakcji) – parametry `hnsw.*` jak w pgvector, `TimeZone`, `work_mem` i `maintenance_work_mem` |
| `src/sql/spill.rs` | Rozlewanie dużych operacji na dysk (0.16.0, 28a): bezstratny zapis wszystkich wariantów `Value` w blokach pliku tymczasowego (szyfrowanych XAES-256-GCM dla bazy szyfrowanej, usuwanych przy `Drop`), `SpillList`, `IndexedSpill`, `ExternalSorter`, `EntrySorter` i `SpillPartitions` |
| `src/sql/vecfn.rs` | Wiązanie i wykonanie operatorów i funkcji wektorów i bitów (`Bound::Vec(Box<VecCall>)`): wybór wariantu jak w PostgreSQL z pgvector (`resolve`: rzutowania niejawne tylko `vector` → `halfvec` → `sparsevec`, najwięcej dokładnych trafień, remis → 42725), odległości, `+ - * \|\|`, `l2_normalize`, `subvector`, `binary_quantize`, `ARRAY[...]::vector` (`array_to_vector`), agregaty `avg`/`sum` |
| `src/sql/interval.rs` | `Interval` (miesiące, dni, mikrosekundy jak w PostgreSQL), `IntervalFields`: parsowanie (styl PostgreSQL, słowa, `HH:MM:SS`, ISO 8601), tekst, obcinanie do pól i precyzji, działania z datami (`add_to_timestamp`, `between`, `age`) |
| `src/sql/datetime.rs`, `datetime/words.rs` | Daty i czas: kalendarz, szybkie parsowanie ISO (też ze strefą na końcu), zapis tekstowy, `infinity`; `words` = wszystkie inne zapisy dat i słowa `now`, `today` (0.14.0, 26c); testy `tests/special_values.rs`, Java `InfinityTest`, zgodność CI w `data/postgres/{infinity,date_input}.sql` |
| `src/sql/zone.rs` | Strefy czasowe (0.6.0, 18k): `Zone::find` (skrót → nazwa IANA → zapis POSIX, jak w PostgreSQL), `to_local`/`to_utc`, czytnik TZif i reguł rocznych; dane z `jiff-tzdb`; strefa sesji (18l): `SessionZone`, `enter` (zmienna wątku), `Literals`, `Dependence`, `RowsZone`; zgodność CI w `data/postgres/{at_time_zone,session_zone}.sql` |
| `src/sql/expr.rs` | `Binder` (nazwy i typy → `Bound`), funkcje, agregaty, `Session` (dostęp do katalogu), `Subquery`, `eval` (NULL trójwartościowy, LIKE) |
| `src/sql/access.rs` | Wybór klucza, zakresu lub indeksu (`choose_access`), `Cursor` czytający wiersze |
| `src/sql/plan.rs` | SELECT → `SelectPlan`: drzewo `Node` z FROM, spychanie warunków w dół, klucze złączeń, USING |
| `src/sql/sets.rs` | UNION/INTERSECT/EXCEPT, VALUES, WITH: zasięg nazw (`Ctes`), wspólne typy kolumn, reguły rekurencji |
| `src/sql/window.rs` | Funkcje okna: analiza OVER i liczenie po partycjach; `inherited` = okno oparte na innym, `left` = ramka bez wierszy z `EXCLUDE` (0.11.0) |
| `src/sql/orderedset.rs` | Agregaty z `WITHIN GROUP` i `GROUPING(...)` (0.11.0, 23c); testy `tests/reports.rs`, zgodność CI w `data/postgres/reports.sql` |
| `src/sql/order.rs` | Kolejność INNER JOIN-ów (`reorder`, przy każdym wykonaniu) |
| `src/sql/explain.rs` | `EXPLAIN [ANALYZE]` (0.10.0, 22f): `Recorder` w zmiennej wątku (linie opisu i pomiary według numeru węzła); testy `tests/explain.rs`, a na losowych instrukcjach `differential.rs` |
| `src/sql/routine.rs` | Funkcje użytkownika (0.9.0, 21c): `Function`, `Vars` (argumenty widoczne w treści), parametry (`Param`, `Header`), wybór wariantu (`choose`), `CREATE`/`DROP`, wykonanie (`Host::call`: plan treści z pamięci, osobny `Cx`, limit stosu z `stack.rs`), komunikaty `Notice`/`collect_notices` (szybka ścieżka bez `RefCell` przy braku komunikatów); testy `tests/{functions,function_rows}.rs` |
| `src/sql/plpgsql.rs` | PL/pgSQL (0.9.0, 21d–21g): drzewo instrukcji (`Code`, `Stmt`, `Snippet` = kawałek SQL) i wykonanie (`Run`, w tym DML, `RETURNING INTO`, `FOR ... IN DML`, sekwencje, `EXCEPTION`, `EXECUTE`, kursory, `COMMIT`); testy `tests/{plpgsql,procedures}.rs` |
| `src/sql/parser/plpgsql.rs`, `plpgsql/conditions.rs` | Treść PL/pgSQL → `Code` (wyrażenia czyta zwykły parser); nazwy błędów PostgreSQL ↔ SQLState |
| `src/sql/trigger.rs` | Wyzwalacze (0.9.0, 21e, 21f, 21h3; wbudowana `tsvector_update_trigger` 26a, testy `tests/tsvector_trigger.rs`, `JADEITE_WORDS_ROUNDS`/`SEED`, zgodność CI w `data/postgres/tsvector_trigger.sql`): `CREATE`/`DROP`/`ALTER ... RENAME TO` na tabelach i widokach, `WHEN`, `RowRunner` (`BEFORE` i `INSTEAD OF`), `fire_statement`, `fire_after_row`, `Transitions` (`REFERENCING`), `Pending` (odłożone), `check`; testy `tests/{triggers,trigger_kinds}.rs` |
| `src/sql/composite.rs` | Typy złożone (0.12.0, 24b): `CompositeDef`, `Composite` (w `DomainMap` obok domen), `parse`/`convert`/`bind_cast`, zapis w wierszu (`encode`/`decode`), `check_params`, limity zagnieżdżenia; `CREATE`/`ALTER TYPE` w `ddl.rs`, zmiana nazwy atrybutu w tekstach w `labels.rs`; testy `tests/composite_types.rs` (`JADEITE_COMPOSITE_ROUNDS`/`SEED`), Java `StructTest`, zgodność CI w `data/postgres/composite.sql` |
| `src/sql/range.rs`, `rangefn.rs` | Zakresy (0.12.0, 24c): `RangeKind` (6 wbudowanych i `User`), `Range`, `Multirange`, działania na listach zakresów (zakres = lista z najwyżej jednym elementem), zapis i klucz; `rangefn` = wiązanie i wykonanie funkcji i operatorów (`Scalar::Range`); testy `tests/ranges.rs` (`JADEITE_RANGE_ROUNDS`/`SEED`), Java `RangeTest`, zgodność CI w `data/postgres/range.sql` |
| `src/sql/range_type.rs`, `ddl/ranges.rs` | Własne typy zakresów (0.14.0, 26f2): `RangeDef` (jedna definicja zakresu i wielozakresu), `UserRange` w `DomainMap`, `with`, `of`; `ddl/ranges` = `CREATE TYPE ... AS RANGE`; testy `tests/user_ranges.rs` (`JADEITE_USER_RANGE_ROUNDS`/`SEED`), Java `RangeTest`, zgodność CI w `data/postgres/user_ranges.sql` |
| `src/sql/operator.rs`, `parser/operator.rs`, `pg/operators.rs` | Własne operatory (0.14.0, 26f3): `Operator`, `Operators` (pamięć schematu), wybór wariantu (`choose`, razem z wbudowanymi), `Binder::{operate, only_standard, quantified_array}`, `Plain` i `traced` (zapisane teksty), `CREATE`/`ALTER`/`DROP`; `pg/operators` = tabela operatorów wbudowanych z numerami PostgreSQL; testy `tests/operators.rs`, operatory także w `schema_changes.rs` i `corruption.rs`, Java `FlywayTest`, zgodność CI w `data/postgres/user_operators.sql` |
| `src/sql/gist.rs` | Indeks zakresów i `EXCLUDE` (0.12.0, 24d): `Op`, zapis wpisu (`entry`, poziomy według długości), `Query` (szukanie i szacowanie; w planie jako `gin::Plan::Spans`), `conflict`, `check`; testy `tests/exclusion.rs` (`JADEITE_EXCLUDE_ROUNDS`/`SEED`), Java `ExclusionTest`, zgodność CI w `data/postgres/exclusion.sql` |
| `src/sql/aggregate.rs` | `CREATE AGGREGATE` (0.12.0, 24g): `Definition` (stan, krok, funkcja końcowa), `behind_operator` (nazwy funkcji wewnętrznych PostgreSQL → operatory), `Binder::user_aggregate` → `AggKind::User`; w katalogu to `Function` z `Language::Internal`; testy `tests/user_aggregates.rs` (`JADEITE_AGGREGATE_ROUNDS`/`SEED`), zgodność CI w `data/postgres/aggregate.sql`; operatory z `ANY`/`ALL`: `tests/quantified.rs`, `data/postgres/quantified.sql` |
| `src/sql/net.rs`, `datetime::TimeTz` | Adresy `inet`/`cidr` i godzina ze strefą `timetz` (0.12.0, 24f): `Inet` (tekst, klucz, zapis), `NetFn` i `bind_op` (operatory; funkcje są w tabeli `builtin.rs`); testy `tests/net_types.rs`, Java `NetTest`, zgodność CI w `data/postgres/{net,timetz}.sql` |
| `src/sql/privileges.rs`, `privileges/{change,ddl,ask,lists,defaults,owned}.rs`, `parser/roles.rs` | Właściciele i uprawnienia (0.13.0, 25a2): `Object` (klucz w katalogu), `Access`/`AccessMap` (właściciel i nadania; `rights`, `column_rights`, `owns`), osłony `Guard`, `readable` (kolumny bez prawa odczytu), `Writes`; `change` = `GRANT`/`REVOKE`/`OWNER TO`, `ddl` = kto może wykonać instrukcję DDL i sprzątanie po niej, `ask` = `has_*_privilege`, `lists` = `information_schema`, `defaults` = `ALTER DEFAULT PRIVILEGES`, `owned` = `REASSIGN`/`DROP OWNED` (25a3); testy `tests/privileges.rs` (`JADEITE_PRIVILEGE_ROUNDS`/`SEED`), `schema_changes.rs` (co druga runda jako zwykły właściciel), Java `RoleTest`, zgodność CI w `data/postgres/{privileges,default_privileges}.sql` |
| `src/sql/policy.rs` | Polityki wierszy, RLS (0.13.0, 25a4): `CREATE`/`ALTER`/`DROP POLICY`, `subject` (czy polityki ograniczają rolę), `Rules` (polityki tabeli dla tej roli: `using` = warunki odczytu, `checks` = warunki na zapisywany wiersz), `enforce`, `before`; w pliku to `View` z polem `policy`; testy `tests/row_security.rs` (`JADEITE_RLS_ROUNDS`/`SEED`), Java `RoleTest`, zgodność CI w `data/postgres/row_security.sql` |
| `src/sql/partition.rs`, `ddl/partitions.rs`, `exec/spots.rs` | Partycje (0.13.0, 25b): `partition` = opis podziału (`Scheme`, `Bounds`, `Above`), wybór partycji dla wiersza (`route`), lista liści (`Leaves`), klucz wiersza z numerem liścia (`joined_key`); `ddl/partitions` = `PARTITION OF`, `ATTACH`/`DETACH`, przenoszenie zmian tabeli głównej na partycje (`alter_family`, `inherit`, `lose`); `spots` = zapis wierszy do liści (`Spots`); testy `tests/partitions.rs` (`JADEITE_PARTITION_ROUNDS`/`SEED`), losowe partycje także w `write_paths.rs`, `differential.rs` i `schema_changes.rs`, Java `PartitionTest`, zgodność CI w `data/postgres/partitions.sql` |
| `src/sql/inherit.rs`, `ddl/inheritance.rs` | Dziedziczenie tabel (0.15.0, 27c): `inherit` = tabela rodzinna (`family`, `Kin`), potomkowie, sprawdzanie (`check`); `ddl/inheritance` = scalanie kolumn i warunków, `INHERIT`, zmiany `ALTER TABLE` na rodzinie, `settle`, usuwanie i nazwy; testy `tests/inheritance.rs` (`JADEITE_INHERIT_ROUNDS`/`SEED`), rodziny także w `differential.rs`, `schema_changes.rs` i `corruption.rs`, Java `InheritanceTest`, zgodność CI w `data/postgres/inheritance.sql` |
| `src/sql/pg/`, `src/sql/oid.rs` | `pg_catalog` (0.13.0, 25c): `mod` = `Dump`, spis wszystkich obiektów z numerami (`Numbers`), nazwy ↔ numery (`parse`, `shown`, `format_type`); `columns` = kolumny katalogów, `rows` = ich wiersze, `types`/`procs` = wbudowane typy i funkcje z numerami PostgreSQL, `defs` = `pg_get_*def`, `func` = funkcje (`PgCall`, `Set` = zwracające wiersze); `oid` = `Reg`, `RegKind`; testy `tests/pg_catalog.rs`, zgodność katalogów ze sobą w `schema_changes.rs` (`check_catalog`), Java `CatalogTest`, zgodność CI w `data/postgres/pg_catalog.sql` |
| `src/sql/money.rs` | Kwoty `money` (0.13.0, 25e): `Money` (grosze w `i64`), tekst jak `cash_in`/`cash_out`, `Currency` (tabela walut dla `lc_monetary`), działania, `cash_words`; testy `tests/money_xml.rs`, Java `MoneyXmlTest`, zgodność CI w `data/postgres/money.sql` |
| `src/sql/xml.rs`, `xpath.rs`, `xmlfn.rs`, `parser/xml.rs` | Dokumenty `xml` (0.13.0, 25e): `xml` = własny parser do drzewa `Doc` (węzły w jednym wektorze), deklaracja (`Decl`), wypisywanie; `xpath` = XPath 1.0 (`XPath::parse`, `eval`); `xmlfn` = wiązanie i liczenie funkcji (`XmlFn`) i `XMLTABLE` (`XmlTable`, źródło `sqljson::Source::Xml`); `parser/xml` = składnia (`XmlSyntax`); testy `tests/money_xml.rs` (`JADEITE_XML_ROUNDS`/`SEED`), Java `MoneyXmlTest`, zgodność CI w `data/postgres/xml.sql` |
| `src/sql/roles.rs`, `roles/change.rs`, `parser/roles.rs` | Role (0.13.0, 25a1): `Roles` (opis i członkostwo, `can` z `Via` = MEMBER/USAGE/SET), kto teraz działa (`Identity`, `acting`, `enter`), wybór roli (`choose`), `current_user` i `pg_has_role` (`RoleCall`); `change` = `CREATE`/`ALTER`/`DROP ROLE`, `GRANT`/`REVOKE` ról; testy `tests/roles.rs` (`JADEITE_ROLE_ROUNDS`/`SEED`), Java `RoleTest`, zgodność CI w `data/postgres/roles.sql` |
| `src/sql/xmlmap.rs` | `table_to_xml`, `query_to_xml`, `schema_to_xml`, `database_to_xml` i opisy XML Schema (0.13.0): wywołanie to `pg::func::F::Xml` (potrzebuje spisu `Dump`), a zapytanie podane tekstem wykonuje `RunSubquery::query` → `Host::query` (tylko odczyt, w roli wołającego); test `tables_as_xml` w `tests/money_xml.rs`, zgodność CI w `data/postgres/xml.sql` |
| `src/sql/record.rs` | Wiersz jako wartość (0.11.0, 23e): `Shape` (pola), `Record`, budowa i czytanie pól (`row_constructor`, `bind_field`, `expand_row`, `whole_row`); testy `tests/records.rs`, zgodność CI w `data/postgres/records.sql` |
| `src/sql/sqljson.rs`, `parser/json.rs` | SQL/JSON (0.11.0, 23f): `Bound::SqlJson`, `Target` (zamiana wartości z dokumentu na typ SQL z warunkiem domeny), `RowType` (typ wiersza tabeli), źródła w FROM (`Source::{Records, Table}`); testy `tests/sql_json.rs`, zgodność CI w `data/postgres/sql_json.sql` |
| `src/sql/exec/copy.rs`, `parser/copy.rs` | `COPY` (0.11.0, 23g1): `Lines` (linie danych), `split` (pola), `Writer` (zapis wiersza jak w `INSERT`), `Output` (wiersze na tekst, CSV, JSON); testy `tests/copy.rs`, zgodność CI w `data/postgres/copy.sql` |
| `src/sql/prepared.rs` | `PREPARE`, `EXECUTE`, `DEALLOCATE`, `DISCARD`, `LOCK TABLE` (0.14.0, 26b): instrukcje leżą w `Temp` sesji, a `Shared::expand` zamienia `EXECUTE` w zwykły tekst z parametrami; testy `tests/prepared.rs`, Java `PrepareTest`, zgodność CI w `data/postgres/prepared.sql` |
| `src/sql/cursor.rs`, `parser/cursor.rs` | Kursory sesji (0.14.0, 26d): `Cursors` (w `Temp`; bez sesji w zmiennej wątku), `Content` (wiersze), `Walk` (poruszanie się), `CURRENT OF` (`row_keys`, `current_of`); testy `tests/cursors.rs` (`JADEITE_CURSOR_ROUNDS`/`SEED`), Java `CursorTest`, zgodność CI w `data/postgres/cursors.sql` |
| `src/sql/sample.rs` | `TABLESAMPLE` (0.14.0, 26b): o wierszu decyduje skrót klucza i ziarna, więc próba nie zależy od sposobu odczytu |
| `src/sql/geo.rs`, `geofn.rs` | Typy geometryczne (0.15.0, 27a): `geo` = `GeoKind`, `Geometry`, tekst, zapis i obliczenia z tolerancją PostgreSQL; `geofn` = `GeoFn`, wybór wariantu operatora (`bind`, z tabeli `pg/operators.rs`), części figur (`p[0]`), wykonanie; testy `tests/geometry.rs` (`JADEITE_GEOMETRY_ROUNDS`/`SEED`), Java `GeometryTest`, zgodność CI w `data/postgres/{geometry,geometry_tables}.sql` |
| `src/sql/spatial.rs` | Indeks `gist` na figurach (0.15.0, 27b): `Area` (prostokąt figury), krzywa Z, `Window` i `Rows` (szukanie w oknie, ze skokami), `Target` i `Nearest` (najbliższe, `Access::Nearest`), `conflicts`; wspólne z zakresami rzeczy zostają w `gist.rs`; testy `tests/geometry_index.rs` (`JADEITE_SPATIAL_ROUNDS`/`SEED`), Java `GeometryTest`, zgodność CI w `data/postgres/geometry_index.sql` |
| `src/sql/extension.rs`, `extension/`, `parser/extension.rs` | Rozszerzenia (0.15.0, 27d): `AVAILABLE` (lista), `Def` (funkcja rozszerzenia), wpis w katalogu, `create`, `remove`, `alter`, `check`; `extension/` = same funkcje (`fuzzy`, `sound`, `dmetaphone`, `uuid_ossp`, `tablefunc`, `unaccent`, `pgcrypto`; tabelę `latin-ascii.rules` tworzy `scripts/latin-ascii.py` z CLDR); testy `tests/extensions.rs`, rozszerzenia także w `schema_changes.rs`, `corruption.rs` i `extreme_arguments.rs`, Java `FlywayTest`, zgodność CI w `data/postgres/{extensions,tablefunc,unaccent,pgcrypto}.sql` |
| `src/sql/extension/pgcrypto.rs`, `pgcrypto/` | `pgcrypto` (0.15.0, 27d3): tabela funkcji i treść błędów (`Failure`), `hash` (skróty według nazwy, HMAC), `cipher` (tryby ECB, CBC, CFB), `crypt` (`crypt`, `gen_salt`), `pgp` (wiadomości OpenPGP), `key` (klucze RSA i ElGamal), `armor`; testy `tests/pgcrypto.rs` (`JADEITE_CRYPTO_ROUNDS`/`SEED`) z próbkami GnuPG w `tests/data/pgcrypto.txt` |
| `src/sql/base_type.rs`, `extension/citext.rs` | Typy z rozszerzeń (0.15.0, 27e1): `BaseKind`, `BaseDef` (nazwa, schemat i numer w katalogu), `with_casts` (parametr `$1::citext`); `citext` = warianty funkcji wbudowanych (`OVERLOADS`); testy `citext_*` w `tests/extensions.rs` (`JADEITE_CITEXT_ROUNDS`/`SEED`), Java `CitextTest`, zgodność CI w `data/postgres/citext.sql` |
| `src/sql/trigram.rs`, `extension/pg_trgm.rs` | `pg_trgm` (0.15.0, 27e2): `trigram` = trójki tekstu, podobieństwo, `Limits` (progi), trójki wynikające ze wzorca (`required`); `pg_trgm` = tabela funkcji i operatorów (`OPERATORS`), `search` (operator jako warunek dla indeksu); klasa indeksu to `gin::Ops::Trigram` i `Plan::AtLeast`, plan `access::trigram_plan`, trójki wyrażenia regularnego `regex::Needs`; testy `tests/trigrams.rs` (`JADEITE_TRIGRAM_ROUNDS`/`SEED`), indeksy także w `differential.rs`, `schema_changes.rs` i `corruption.rs`, Java `FlywayTest`, zgodność CI w `data/postgres/pg_trgm.sql` |
| `src/sql/hstore.rs`, `extension/hstore.rs` | `hstore` (0.15.0, 27e3): `Hstore` (pary posortowane `(długość, bajty)`, parser `hstore_in`, tekst, zapis, klucz B+drzewa `hstore_cmp`, JSON), 32 funkcje i 14 operatorów, klasa indeksu `gin::Ops::Hstore` (klucze i skróty par), plan `access::hstore_plan`, indeksowanie `h['k']`, `populate_record`/`#=` przez `sqljson::populate_hstore`; testy `tests/hstore.rs` (`JADEITE_HSTORE_ROUNDS`/`SEED`), `differential.rs`, `schema_changes.rs`, `corruption.rs`, `extreme_arguments.rs`, Java `HstoreTest`, `FlywayTest`, `data/postgres/hstore.sql` + `.expected` (12 248 / 12 248 z PG 19) |
| `src/sql/ltree.rs`, `extension/ltree.rs` | `ltree` (0.15.0, 27e4): `Ltree`, `Lquery` (iteracyjne DP, `*`, `@`, `%`, `%*`, `!`, `\|`, `{n,m}`), `Ltxtquery`, etykiety Unicode/`_`/`-` do 1000 znaków i 65 535 poziomów, 41 funkcji i 25 operatorów, klasy indeksów `gin::Ops::Ltree` (`gist_ltree_ops`) i `Ops::LtreeArray` (`gist__ltree_ops`), plan `access::ltree_plan`, `ltree_ops` (B-drzewo); testy `tests/ltree.rs` (`JADEITE_LTREE_ROUNDS`/`SEED`), `differential.rs`, `schema_changes.rs`, `corruption.rs`, `extreme_arguments.rs`, Java `LtreeTest`, `FlywayTest`, `data/postgres/ltree.sql` + `.expected` + `.differences` (12 355 / 12 355 z PG 19) |
| `src/sql/mac.rs` | Adresy `macaddr` i `macaddr8` (0.14.0, 26f1): tekst, działania na bitach, zamiana 6 ↔ 8 bajtów; testy `tests/net_types.rs`, Java `NetTest`, zgodność CI w `data/postgres/macaddr.sql` |
| `tests/view_columns.rs` | Widoki a zmiany kolumn, wartości domyślne kolumn widoku, `USING INDEX`, nazwy sekwencji (0.14.0, 26f1); zgodność CI w `data/postgres/view_columns.sql` |
| `tests/periods.rs` | Klucze z okresem ważności (0.14.0, 26e): `WITHOUT OVERLAPS` i `PERIOD`, losowo wobec modelu (`JADEITE_PERIOD_ROUNDS`/`SEED`); kod w `foreign.rs` (`find_period_rows`, `foreign_period`), `gist::covering`, `ddl::key_index`; Java `PeriodTest`, zgodność CI w `data/postgres/periods.sql` |
| `tests/dump_syntax.rs` | Składnia z `pg_dump` (0.11.0, 23g2): klauzule bez skutku, ustawienia, `OWNED BY`, `NOT VALID`, treść funkcji bez napisu; zgodność CI w `data/postgres/dump.sql` |
| `src/script.rs` | Wczytywanie skryptów i plików `pg_dump` (0.11.0, 23g3): `Loader` (podział na instrukcje z kawałków pliku, dane `COPY`, pomijanie błędów, raport), `kind` = co ze skryptu pominąć albo odrzucić; testy `tests/script.rs` (`JADEITE_SCRIPT_ROUNDS`) |
| `src/sql/rowcmp.rs` | Krotki (0.7.0, 19d): `(a, b) op (c, d)`, `IN`, `IS NULL` zamieniane przy wiązaniu na zwykłe porównania; `(a, b) IN (SELECT ...)` = `SubqueryKind::CompareRow`; zgodność CI w `data/postgres/{rows,row_subquery}.sql` |
| `src/sql/run.rs` | Wykonanie planu: `Cx` (źródło stron), `Query`, JOIN-y, podzapytania, grupowanie, sortowanie |
| `src/sql/exec.rs` | INSERT/UPDATE/DELETE z indeksami i RETURNING, `Rows`, `Row` |
| `src/sql/exec/describe.rs` | Typy parametrów i kolumny wyniku bez wykonania instrukcji (0.6.0, 18o): `describe`, `infer`, `unset`; testy w `tests/parameters.rs`. Także `Open` (0.7.0, 19i): parametry JDBC, których typ wyznacza instrukcja |
| `src/sql/ddl.rs`, `ddl/concurrent.rs` | CREATE/ALTER/DROP; `rebuild` przepisuje tabelę do nowych drzew; `ddl/concurrent.rs` (0.16.0, 28e) = trójfazowe `CREATE/DROP INDEX CONCURRENTLY` (`Pager::watch_root`, budowa na snapshocie poza blokadą pisarza, nadrobienie `dirty_keys` pod `writer_alone`); testy `tests/concurrent_index.rs` |
| `src/sql/domain.rs` | Domeny użytkownika (0.10.0, 22b2): `DomainDef`, `DomainMap` w TLS, łańcuch dziedziczenia (`DEFAULT`/`COLLATE`/`NOT NULL`/`CHECK`), `BoundDomainLevel`, `DomainCheckExpr` (`VALUE` jako syntetyczna kolumna `0`), `bind_target`, `check_value` |
| `src/sql/names.rs` | Nazwy w zapisanych wyrażeniach (0.10.0, 22i): `anchored` dopisuje schemat przy tworzeniu obiektu, `moved` poprawia wszystkie zapisane teksty przed zmianą nazwy albo schematu; testy w `tests/schemas.rs` |
| `src/sql/labels.rs` | Etykiety `ENUM` w zapisanych wyrażeniach (0.10.0, 22j): `renamed` poprawia teksty przy `RENAME VALUE`; test `renamed_label_in_stored_expressions` |
| `src/sql/comment.rs` | `COMMENT ON` (0.10.0, 22e): zapis (`set`) i ukryta tabela `information_schema.comments` (`rows`), widoczna tylko dla zapytań `DatabaseMetaData` (`catalog_scope`); testy `tests/comments.rs`, zgodność CI w `data/postgres/comments.sql` |
| `src/sql/temp.rs` | Tabele, widoki i sekwencje tymczasowe (0.10.0, 22c): schemat `pg_temp_N` sesji, ścieżka (`TempPath`), `ON COMMIT` (`finish`), sprzątanie (`Graves`, `bury`, `orphans`), zakaz sięgania do cudzych (`check_foreign`); testy `tests/temp_tables.rs`, zgodność CI w `data/postgres/temp_tables.sql` |
| `src/sql/stats.rs`, `md5.rs`, `seqmem.rs` | Drobne funkcje (0.10.0, 22g): wariancja i odchylenie standardowe (liczby całkowite i `numeric` dokładnie, zmiennoprzecinkowe metodą Youngsa–Cramera), własne MD5, pamięć `currval`/`lastval` sesji; testy `tests/small_features.rs`, zgodność CI w `data/postgres/{misc,tables}.sql` |
| `src/sql/view.rs` | Widoki (0.2.0): `Recorder` (relacje, kolumny i gwiazdki zebrane przy planowaniu), normalizacja tekstu, `create_view` (reguły OR REPLACE, cykle), zależności (`before_drop` → 2BP01/CASCADE, `before_type_change`, `before_rename` przepisuje teksty), `check`; zapis przez widok (`writable` → `Writable`, `CHECK OPTION`, `updatability`) |
| `src/sql/matview.rs` | Widoki zmaterializowane (0.2.0): `create` (wiązanie jak widok + tabela z wierszami), `refresh` (reguły `CONCURRENTLY`, `exec::replace_rows`) |
| `src/sql/like.rs` | `CREATE TABLE (LIKE ...)` (0.11.0, 23d): `copy` zamienia źródło na opis kolumn, ograniczeń i indeksów, `labels` przenosi komentarze; testy `tests/data_changes.rs`, zgodność CI w `data/postgres/changes.sql` |
| `src/sql/foreign.rs` | Klucze obce i UNIQUE DEFERRABLE: `Effects` zbiera kaskady, wyzwalacze `AFTER` i sprawdzenia, `settle` na końcu instrukcji, `Deferred` = sprawdzenia i wyzwalacze odłożone do końca transakcji; testy `tests/deferrable.rs` |
| `src/sql/system.rs` | `information_schema` – tabele wirtualne liczone z katalogu |
| `src/sql/catalog.rs`, `codec.rs` | Opis tabel, indeksów (`Index`: części `Part` = kolumna albo wyrażenie `IndexExpr`, opcjonalny warunek) i sekwencji w pliku + pamięć schematu (`Objects`); zapis kluczy, wierszy i wpisów indeksów (`index_entry`) |
| `src/sql/mod.rs` | Pamięć sparsowanych zapytań, `check_database` (integralność całego pliku) |
| `tests/db.rs`, `tests/sql.rs` | Testy integracyjne: klucz–wartość i SQL; `tests/data/` = pliki zapisane przez prawdziwe wersje 4–32 (`wal1.jdt`/`wal2.jdt` z niezcheckpointowanym WAL-em w wersji 1 i 2; 7 zaszyfrowany, 9 z JSON-em, 10 z indeksami na wyrażeniach, 11 z `real` i `char(n)`, 12 z `interval`, 13 z `tsvector`/`tsquery`, 14 z indeksami GIN, 15 z wektorami i bitami, 16 z indeksami HNSW, 18 z widokami, 19 z tablicami i indeksami B-drzewo/GIN na tablicach, 20 z indeksami DESC/NULLS, 21 z typem `jsonpath`, `format21_indexes` i 22 z tymi samymi indeksami w starym i krótkim zapisie, 23 z sortowaniami (`tests/collate.rs`) i ograniczeniami DEFERRABLE (`format23_deferrable`, `tests/deferrable.rs`), 24 z funkcjami (`tests/functions.rs`), 25 z wieloma schematami (`tests/schemas.rs`), 32 ze skompresowanymi listami GIN (`format32_gin_postings.jdt`, `tests/gin_postings.rs`) – tworzą je testy `write_format*_fixture` z `#[ignore]`) |
| `tests/differential.rs`, `tests/corruption.rs` | Testy losowe bez wzorca z zewnątrz (audyt, grudzień 2026): te same zapytania na tabeli z indeksami i bez nich (każdy sposób dostępu musi dać to co pełny skan; też po zmianach danych i z pamięci planów), zapis przez widoki z `CHECK OPTION` wobec modelu reguł PostgreSQL, wyzwalacze po wszystkich drogach zapisu (`triggers_match_across_all_write_paths`, 21i); strony uszkodzone z poprawną sumą kontrolną – nigdy panika, przepełnienie stosu ani pętla. Rundy i ziarno: `JADEITE_DIFF_ROUNDS`/`JADEITE_DIFF_SEED`, `JADEITE_CORRUPT_ROUNDS`/`JADEITE_CORRUPT_SEED` (dłuższe przebiegi przy zmianach planera lub formatu) |
| `tests/postgres.rs` | Test zgodności: wyrażenia z `tests/data/postgres/*.sql` porównane z wynikami prawdziwego PostgreSQL (`*.expected`, liczy zadanie CI `postgres` skryptem `scripts/pg-expected.py`; opis w `tests/data/postgres/README.md`); świadome różnice w `*.differences` (test pilnuje, że nadal są różnicami); `-- timezone: ...` ustawia strefę sesji; `-- mode: statements` (21i: `routines.sql`, `triggers.sql`) wykonuje ciąg instrukcji w osobnej bazie |
| `tests/row_locks.rs` | Blokady wierszy z wielu wątków: osłona, `SKIP LOCKED`/`NOWAIT`, savepointy, 40P01, klucze obce i DDL, „cała baza”, przelewy bez zgubionych zmian |
| `tests/session_zone.rs` | Strefa sesji: zasięg ustawienia, zapisane wyrażenia, indeksy przy różnych strefach; `tests/data/zoned_index.jdt` = plik sprzed 18l z indeksami zależnymi od strefy |
| `examples/soak.rs` | Długa próba pod obciążeniem z zabijaniem procesu (30e): każda potwierdzona transakcja musi być w bazie po zabiciu; opcje w komentarzu na początku pliku, przy długich przebiegach katalog na dysku w RAM |
| `scripts/compat/` (w katalogu głównym) | Zgodność plików ze wszystkimi wydaniami (30f): stara wersja tworzy bazy, nowa czyta, zmienia i odzyskuje, a jeden plik przechodzi przez wszystkie wersje. **Nowy rodzaj obiektu albo typ dopisz do `groups.sql`**; uruchamiaj przed każdym wydaniem |
| `examples/bench.rs`, `examples/commits.rs` | Benchmark na 1 mln kluczy; trwałe commity z wielu wątków (także ręczny workflow `commits.yml`: porównanie z poprzednią wersją na Linuksie, Windowsie i macOS) |
| `src/scratch.rs` | Tworzenie plików tymczasowych dla `spill.rs` i `blob.rs` (30a): system kasuje je sam, także po zabiciu procesu |
| `src/blob.rs` | Bufor strumieniowych BLOB-ów (0.16.0, 28d): `BlobBuffer` (w pamięci do 2 MiB, powyżej plik tymczasowy w blokach 64 KiB, dla bazy szyfrowanej XAES-256-GCM ze świeżym nonce przy każdym zapisie bloku; usuwany przy `Drop`), prymitywy strumieniowe w `overflow.rs`, `compress.rs` i `btree.rs` |
| `ffi/src/lib.rs` | Funkcje `jd_*` (API w C dla Javy): tabela uchwytów (liczby, nie wskaźniki), bufor odpowiedzi `[status][treść]`, łapanie paniki → XX000, wyniki porcjami; `jd_indexes` = lista indeksów dla `getIndexInfo` (protokół 3); protokół 4 = `interval`, 5 = `tsvector`/`tsquery` (tekst), 6 = wektory i bity (tekst; `float[]` z Javy to `vector`), 7 = PITR (`jd_restore`, `jd_prune_archive`, `jd_last_commit`, klucz `walArchive`), 8 = baza w pamięci (`mem:` w ścieżce, klucz `keepAlive`), 9 = podpowiedź (`hint`) w błędach, 10 = flagi `jd_execute` (bit 1 = zapytanie `DatabaseMetaData`: widoki zmaterializowane w `information_schema`), 11 = tablice (`Value::Array` tag 25, kolumna `ARRAY` tag 26), 12 = opcje części indeksu w `jd_indexes` (`DESC`, `NULLS FIRST`), 13 = `jsonpath` (wartość 26, kolumna 27), 14 = `timestamptz` z przesunięciem strefy sesji (tag 12: µs i64 + sekundy i32), 15 = `jd_cancel` oraz numer instrukcji i limit czasu w `jd_execute`, 16 = `jd_describe` zwraca typy parametrów, 17 = także kolumny wyniku, 18 = `jd_stop_keep_alive`, 19 = `jd_call` (jedno wejście do wszystkich funkcji, dla FFM i JNI), 20 = parametry 28 i 29, których typ wyznacza instrukcja (30 = tablica enumów, a z nazwą `timestamptz` tablica z czasem bez strefy), 21 = `jd_execute_batch` (cały wsad JDBC jednym wywołaniem; dotyczy tylko biblioteki i sterownika – w TCP osobnego komunikatu nie ma), 22 = komunikaty `SQLWarning` (`Out::notices`) i pole `context` (`Where:`) w błędach (FFI, TCP i JDBC), 23 = schemat w `jd_indexes`, 24 = `ENUM`, 25 = kolumna i element tablicy `record` (29, wartość jako tekst) oraz `jd_import` (skrypt po kawałku; TCP: `IMPORT`), 26 = `jd_notifications` (TCP: `NOTIFICATIONS`) i typ złożony (kolumna 30 z nazwą typu, wartość 28 = nazwa typu, tekst i wartości atrybutów; w tablicy tekst jak przy `ENUM`) oraz `timetz` (wartość i kolumna 31), 27 = nazwa roli w odpowiedzi `jd_open` i `user` w powitaniu TCP oraz `oid` (kolumna i element 32, wartość jak `bigint`; wartość 32 = `money`: grosze i tekst; `regclass` itd. jak `ENUM`: nazwa typu i tekst), 28 = strumieniowe BLOB-y (tag 33, `jd_blob_create`/`read`/`write`/`truncate`/`close`, `jd_call` 22–26, TCP 20–24, `STREAM_BLOB_MIN = 256 KiB`, sprzątanie uchwytów przy `jd_close`), 29 = `jd_recover` (`jd_call` 27, odzyskiwanie uszkodzonych plików `.jdt`, 0.17.0) |
| `ffi/src/conn.rs` | Połączenie JDBC: autocommit, READ COMMITTED z leniwym pisarzem, SERIALIZABLE, tylko do odczytu, 25P02 po błędzie, własna sesja (`SET`, blok ustawień na transakcję JDBC); rejestr otwartych baz (jedno `Db` na plik albo nazwę `mem:` w procesie) |
| `ffi/src/wire.rs` | Format wymiany z Javą: wartości, typy kolumn, błędy, ustawienia (to samo w `Wire.java`) |
| `jdbc/…/Native.java`, `NativeLibrary.java` | Wywołania biblioteki: numery funkcji `jd_call`, wybór drogi, kontrola wersji protokołu; znalezienie pliku biblioteki (z JAR-a do pliku tymczasowego albo `-Djadeite.native.path`) |
| `jdbc/…/NativeCalls.java`, `JniCalls.java`, `src/main/java22/…/FfmCalls.java`, `ffi/src/jni.rs` | Dwie drogi do `jd_call` (0.7.0, 19h): FFM na Javie 22+ (w JAR-ze `META-INF/versions/22`), JNI na 17–21; `-Djadeite.native.jni=true` wymusza JNI (testy i pomiary) |
| `jdbc/…/Floats.java` | Najkrótsze cyfry `double`/`float` (`toString` robi to dobrze dopiero od Javy 19) |
| `jdbc/…/Engine.java`, `LocalEngine.java` | Szew silnika (0.4.0, 14a): interfejs `Engine` (wywołania jak `jd_*`, `PROTOCOL`, rodzaje komunikatów TCP, rekord `Index`, flaga `CATALOG`, `readIndexes`, `ping`); `LocalEngine` = `Native`; `JadeiteConnection` dostaje `Engine` w konstruktorze, klasy JDBC wołają go przez `connection.engine()` |
| `jdbc/…/RemoteEngine.java` | Silnik zdalny (0.4.0, 14b–c; 0.5.0, 15a): klient TCP (też TLS z weryfikacją hosta), ramki pytanie–odpowiedź szeregowane na połączenie (czytanie przyrostowe), handshake z wersją protokołu i hasłem, `socketTimeout` (0 = bez limitu), keepalive, błędy sieci → 08006/08003, `dispose()` zamyka socket bez komunikatów; `cancel` = osobne połączenie z kluczem z handshake (18n) |
| `jdbc/…/JadeiteServer.java` | Serwer (0.4.0, 14b–c; 0.5.0, 15a–b; builder w 0.17.0, 29a): publiczna klasa z `main()` oraz `JadeiteServer.builder(port, dir)` (`--port`, `--dir`, `--password`, `--bind`, `--tls-keystore`, `--tls-password`, `--max-connections`, `--help`; hasła lepiej z `JADEITE_SERVER_PASSWORD`/`JADEITE_TLS_PASSWORD`), poza loopback wymaga TLS i hasła, limit połączeń (53300), rate-limiting prób hasła per adres, ścieżki ograniczone do katalogu (też realpath pod symlinkami), śledzenie kursorów i sprzątanie po rozłączeniu (rollback); `ServerTest`/`ServerSecurityTest` = testy TCP |
| `jdbc/…/JadeiteDataSource.java` | `javax.sql.DataSource` (0.17.0, 29a): `url` lub `path` oraz wszystkie 15 właściwości JavaBean sterownika |
| `jdbc/…/JadeiteImport.java`, `ImportResult.java` | Polecenie w terminalu, które wczytuje plik `pg_dump` (0.11.0, 23g3), i raport z `JadeiteConnection.importDump` (także 1-argumentowe `importDump(InputStream)` w 0.17.0); test `ImportTest` |
| `jdbc/…/JadeiteRecover.java`, `RecoverResult.java` | Polecenie w terminalu do odzyskiwania uszkodzonych plików `.jdt` (0.17.0, 29d; `--password`, `--help`, `JADEITE_PASSWORD`) oraz rekord wyniku `JadeiteDriver.recover`; test `RecoverTest` |
| `jdbc/…/Wire.java`, `SqlText.java` | Kodowanie parametrów i wartości, tekst jak w PostgreSQL (`getString`), wyjątki wg SQLState; `?` → `$n` (z pominięciem napisów i komentarzy, `??` = `?`) |
| `jdbc/…/Jadeite{Driver,Connection,Statement,PreparedStatement,ResultSet,ResultSetMetaData,Array,Struct,Blob,Clob}.java`, `JadeiteCallableStatement.java`, `CallArguments.java` | Implementacja JDBC; `CallArguments` = nazwy parametrów wywołania (z tekstu i `information_schema.parameters`); publiczne tylko `JadeiteDriver` (też `restore`, `pruneArchive`, `recover`), `JadeiteDataSource`, `JadeiteConnection` (kopia, hasło, checkpoint, `lastCommit`, `stopKeepAlive`, `importDump`), `JadeiteServer` (+ `Builder`), `JadeiteImport`, `JadeiteRecover` oraz `RestoreTarget`, `RestoreResult`, `RecoverResult`, `ImportResult` |
| `jdbc/…/JadeiteDatabaseMetaData.java` | `DatabaseMetaData`: zapytania SQL do `information_schema` z kolumnami wg JDBC, nazwy typów jak `udt_name` w PostgreSQL; `getIndexInfo` z `jd_indexes` podanego jako `VALUES`; `getProcedures`/`getProcedureColumns`/`getFunctions`/`getFunctionColumns` (0.9.0, 21i) |
| `jdbc/…/hibernate/JadeiteDialect{,Resolver}.java`, `JadeiteServiceContributor.java`, `src/main/hibernate5/…/JadeiteHibernate5Dialect.java` | Dialekt Hibernate (`PostgreSQLDialect` 16 z poprawkami) i jego wykrywanie (`META-INF/services`); osobny dialekt dla Hibernate 5.6 (0.7.0, 19i) |
| `jdbc/…/flyway/Jadeite{DatabaseType,Database,Connection,Schema,Table,Parser}.java` | Wtyczka Flyway (`META-INF/services/org.flywaydb.core.extensibility.Plugin`), wzorowana na SQLite |
| `jdbc/…/springboot/JadeiteDriverDefault.java` | Podpowiada Spring Bootowi klasę sterownika z adresu (0.9.0, 21b) |
| `jdbc/…/springdata/JadeiteDialectProvider.java` | Dialekt dla Spring Data JDBC (0.10.0, 22h): ten sam co dla PostgreSQL |
| `jdbc/…/jooq/Jadeite{Database,Table,Routine,TableFunction}.java`, `CastBinding.java` | Generator klas jOOQ (0.10.0, 22h; `CastBinding` w 0.15.0, 27f): schemat z `information_schema` i `DatabaseMetaData`, automatyczne rzutowania SQL dla typów wysyłanych jako tekst; jOOQ 3.21, a z `-Dboot3` 3.19 (używaj tylko tego, co mają obie); test `JooqGeneratorTest` |
| `jdbc/…/liquibase/Jadeite{Database,Liquibase4Database,ServiceLocator,BlobType,UuidType,IntervalType,CreateIndexGenerator,UniqueConstraintGenerator,TableRemarksGenerator,SequenceSnapshotGenerator,ColumnExistsPrecondition,ViewDefinitionGenerator}.java`, `Support.java`, `CatalogQueries.java` | Wtyczka Liquibase (pliki `META-INF/services/liquibase.*`): baza z rodziny `AbstractPostgresDatabase` bez `pg_catalog`; osobna klasa dla Liquibase 4 |
| `scripts/third-party.py` | `THIRD-PARTY-NOTICES`: biblioteki Rusta wkompilowane w `jadeite-ffi` na 8 platformach (bez makr proceduralnych) z tekstami licencji z ich katalogów; `--check` w CI. **Po każdej zmianie zależności Rusta uruchom go i zatwierdź wynik** |
| `.github/workflows/ci.yml` | CI: `rust` (testy na 5 systemach, clippy i debug na Linuksie x64), `native` (8 bibliotek: glibc w `manylinux_2_28`, musl w `rust:alpine` z `-crt-static`, macOS arm64 krzyżowo na maszynie Intel `macos-15-intel` – maszyn arm64 bywa brak), `low-memory` (testy Rusta z `work_mem` = 64 kB, 30c; zmiana zapisu `MemoryLimits::default` wymaga poprawy `sed` w tym zadaniu), `java`/`java-alpine` (`./mvnw test` z JAR-em zawierającym wszystkie biblioteki; buduje JDK 25, testy na 25, 17, 21 i 22 przez `-Djvm`), `release` przy tagu `v*` |
| `.github/actions/rust/` | Instalacja rustup (gdy obraz go nie ma, np. `windows-11-arm`) + stabilny Rust z clippy |
| `CHANGELOG.md`, `site/` | Historia zmian (Keep a Changelog, po angielsku) i strona projektu: MkDocs Material, workflow `.github/workflows/site.yml` → <https://ashkanpotasu.github.io/jadeite/>; Material kończy wsparcie 5 maja 2027 (następca: Zensical, czyta ten sam `mkdocs.yml`) |
| `RELEASING.md` | Wydanie do Maven Central: konto, token, klucz GPG, sekrety, tag, ręczne „Publish” w portalu |
| `jdbc/spring-test/` | Aplikacja Spring Boot (encje, repozytoria, migracje); te same scenariusze na schemacie z Flyway (`validate`) i z Hibernate (`create-drop`), także przez TCP (`TcpServer` + `Tcp*Test`, 0.4.0) |
| `jdbc/benchmark/` | Benchmark z H2 i SQLite (18r): `Compare` (procesy, rundy, mediany, sumy kontrolne), `Workload` (operacje), `Target` (ustawienia baz); uruchomienie w `pom.xml`, zmienne `BENCH_ROWS`, `BENCH_ROUNDS` |

### Publiczne API
```rust
Db::open(path) / Db::open_with(path, Options { cache_pages, sync, busy_timeout, password, compression, wal_archive, concurrent_writes })
Db::memory() / Db::memory_with(options)      // baza w pamięci (0.2.0); password/wal_archive → Io(InvalidInput)
                                              // 4096 stron = 16 MiB, SyncMode::Full, 10 s, kompresja włączona
// Db: Send + Sync, wszystkie metody przez &self – współdzielenie przez Arc<Db>
db.put(key, value) / db.delete(key) -> bool   // autocommit: każde wywołanie = osobna transakcja
db.get(key) / db.range(Bound, Bound) / db.iter() / db.prefix(p)   // -> Iter: Result<(Vec<u8>, Vec<u8>)>
                                              // (każde wywołanie = własny snapshot)
let r = db.read();                             // ReadTransaction: spójny snapshot, nigdy nie czeka
r.get / r.range / r.iter / r.prefix / r.check_integrity
let mut tx = db.begin()?;                      // Transaction; drugi pisarz czeka do busy_timeout → Error::Busy
db.try_begin()?                                // to samo bez czekania (dla FOR UPDATE NOWAIT)
tx.put / tx.get / tx.delete / tx.range / tx.iter / tx.prefix   // widzi własne zmiany
tx.savepoint(n)? / tx.rollback_to(n)? / tx.release(n)?   // 0.2.0; też przez SQL (SAVEPOINT, ROLLBACK TO, RELEASE)
tx.commit()? / tx.rollback() / drop(tx) = rollback
db.execute(sql, &[Value]) -> u64 / db.query(sql, &[Value]) -> Rows   // parametry $1, $2...
let s = db.session();                          // Session: execute/query/begin/try_begin/read + ustawienia SET (8d2a)
// query przyjmuje też INSERT/UPDATE/DELETE ... RETURNING i SELECT z nextval (własna transakcja pisząca)
db.import_dump(plik, ImportOptions) / s.import_dump / tx.import_dump   // -> Imported { statements, rows, skipped_count, skipped } (23g3)
tx.execute / tx.query; r.query                // Rows: iterator Result<Row>; row[0], row.get("nazwa")
                                              // Value, DataType, ColumnInfo, SqlError { code, message, detail, hint, position } (#[non_exhaustive], SqlError::new)
db.change_password("nowe")  // tylko zaszyfrowana baza; trwa tyle co otwarcie
db.backup_to(path)          // spójna kopia online (to samo szyfrowanie i hasło); istniejący plik = błąd
db.backup_with(path, BackupOptions { encryption: Encryption::Same | None | Password(p) })
db.checkpoint()       // WAL -> plik bazy (i segment archiwum); w trybie Normal także punkt trwałości
db.last_commit()      // numer ostatniej zatwierdzonej transakcji (8e)
jadeite::restore(cel, RestoreOptions { backup, archive, until: Until::Latest | Time(t) | Commit(n) | Point(nazwa), password })
                      // -> Restored { commit, time, applied }; nowy plik z kopii + archiwum WAL
jadeite::prune_archive(archiwum, kopia, hasło) // usuwa segmenty sprzed kopii, zwraca ich liczbę
jadeite::recover(źródło, cel, RecoverOptions::new().password(p).encryption(enc))
                      // -> Recovered { tables, rows, rows_skipped, kv_entries, kv_skipped, damaged_pages, warnings } (0.17.0, 29d)
db.is_encrypted()     // bool (0.17.0, 29a)
jadeite::Interrupt / jadeite::Notice / jadeite::collect_notices   // anulowanie i ostrzeżenia (0.17.0, 29a)
#[doc(hidden)] pub mod __ffi   // wewnętrzne reeksporty tylko dla jadeite-ffi (29a)
db.close()            // checkpoint ze zwróceniem błędu; Drop robi to samo, ale ignoruje błąd
db.check_integrity()  // -> TreeStats; odpowiednik PRAGMA integrity_check
db.indexes() / r.indexes() / tx.indexes()  // -> Vec<IndexInfo>: klucze główne i indeksy (dla JDBC getIndexInfo);
                                              // IndexInfo::method = IndexMethod::BTree | Gin { opclass } | Hnsw { opclass } (8c2, 8d2b)
```
Limity: `PAGE_SIZE = 4096`, `MAX_KEY_SIZE = 512`, `MAX_VALUE_SIZE = 1 GiB` (jak SQLite; decyzja
właściciela, grudzień 2026). Pole długości to `u32`, więc limit można podnieść do 4 GiB bez zmiany formatu.

Decyzje fazy 5 (właściciel, grudzień 2026): **osobne drzewo na tabelę** (dopisywanie rosnących ID
wypełnia strony w każdej tabeli); wiersze **ułożone wg klucza głównego**, bez klucza – ukryty numer
wiersza; tekst sortowany po bajtach (jak `C.UTF-8`), chyba że kolumna ma `COLLATE` (0.8.0); **własny parser** bez zależności;
API `execute`/`query` z parametrami `$n`; API klucz–wartość zostaje i ma własne drzewo.

Zachowanie 5b (grudzień 2026): **sekwencje nie cofają się po rollbacku** (Hibernate rezerwuje numery
blokami i używa ich dalej) – stan żyje w pamięci, na dysk trafia z transakcją, więc po restarcie
procesu numery nigdy niezatwierdzone mogą wyjść ponownie; strefa domyślnie UTC; daty w ISO, lata 1–294246;
`now()` = początek transakcji.

Decyzje fazy 4 (właściciel, grudzień 2026): **model A** – jeden pisarz naraz + dowolnie wielu
czytelników na snapshotach (jak SQLite WAL / LMDB); optymistyczni współbieżni pisarze ewentualnie
później. API: `db.read()` / `db.begin()` przez `&self`, `busy_timeout` domyślnie 10 s, `Error::Busy`.
Izolacja: snapshot isolation (czytelnik widzi stan z chwili `read()`; pisarz widzi najnowszy stan,
bo jest jedyny – w praktyce serializowalność dla transakcji piszących).

Decyzje fazy 3 (właściciel, grudzień 2026): API `begin()/commit()` + autocommit dla `db.put`,
`flush()` zastąpione przez `checkpoint()`, domyślnie `SyncMode::Full` (bezpieczeństwo ponad
szybkość; kto chce szybciej, przełącza jawnie). Fsync na macOS (`F_FULLFSYNC`, którego używa
`sync_data` w Rust) trwa ~4 ms → ~250 commitów/s w trybie Full; zwykły `fsync` jest 100× szybszy,
ale nie gwarantuje trwałości po utracie zasilania.

Błędy w transakcji: walidacja (`KeyTooLarge`, `ValueTooLarge`) nie przerywa transakcji;
`Io`/`Corruption` wycofuje ją od razu (drzewo mogło być zmienione do połowy), dalsze operacje
dają `TransactionAborted`. Błąd zapisu w commit/checkpoint „zatruwa” pager (`poisoned`): dalsze
zapisy są odrzucane do ponownego otwarcia – po nieudanym fsync nie wiadomo, co jest na dysku.

### Format pliku (wersja formatu 32; wersje 3–31 otwierają się bez konwersji)
Każda strona: bajty `0..4` = CRC32C liczona z **numeru strony + bajtów 4..4096**
(wykrywa przekłamania i strony zapisane pod złym adresem), bajt `4` = typ strony
(`Header=1, Leaf=2, Internal=3, FreeList=4, Overflow=5, HnswMeta=7, HnswNodes=8`). Liczby w little-endian.

Strona 0 – nagłówek:
```
8  magic "JADEITE\0" | 16 wersja u32 | 20 rozmiar strony u32 | 24 liczba stron u64
32 głowa listy wolnych u64 (0 = brak) | 40 korzeń drzewa klucz–wartość u64 (0 = puste) | 48 licznik zmian u64
56 korzeń katalogu SQL u64 (0 = brak tabel) | 64 wersja schematu u64 (rośnie przy CREATE/DROP)
72 numer ostatniej transakcji u64 (8e) | 80 linia (lineage) u64 (0 = jeszcze brak)
```
Wersja 5 dodała: opis tabeli w wersji 2 (indeksy, CHECK, identity), sekwencje i nazwy indeksów w katalogu,
drzewa indeksów. Indeks: klucz = kolumny (01 + wartość, 02 = NULL); UNIQUE bez NULL-i ma klucz wiersza
w wartości, pozostałe wpisy mają go na końcu klucza.
Wersja 6 dodała: klucze obce w opisie tabeli (wersja opisu 3) i wiersze krótsze niż opis tabeli
(sprzed `ADD COLUMN` bez wartości domyślnej; brakujące ostatnie kolumny = NULL).
Wersja 7 dodała szyfrowanie; niezaszyfrowane pliki 6 i 7 różnią się tylko numerem. Plik zaszyfrowany: dwie kopie
bloku klucza (po 4096 B, układ w `src/crypto.rs`), od bajtu 8192 strony po 4136 B: `[nonce 24][zaszyfrowane 4096][podpis 16]`.
Wersja 8 dodała skompresowane wartości (bit `0x4000` w polu długości wartości, opis niżej). Starszy plik dostaje numer 8
w transakcji, która zapisuje pierwszą skompresowaną wartość (`mark_new_format`); bez niej zostaje przy starym numerze
do pierwszej zmiany nagłówka. Blok klucza ma własną wersję (`KEY_BLOCK_VERSION = 7`), niezależną od formatu pliku.
Wersja 9 dodała typy `json` (kod 15 w katalogu; wartość w wierszu jak tekst) i `jsonb` (kod 16; w wierszu `[długość varint][postać binarna]`).
Postać binarna `jsonb` (`sql/json.rs`): bajt typu + treść. `0` null, `1` false, `2` true, `3` liczba (`Numeric::encode`), `4` napis
`[długość varint][UTF-8]`, `5` tablica `[n varint][n × koniec u32][elementy]`, `6` obiekt `[n varint][n × koniec klucza u32]
[n × koniec wartości u32][klucze][wartości]` (końce liczone od początku obszaru kluczy/wartości; klucze posortowane: krótsze
pierwsze, potem po bajtach, bez powtórzeń, bez `\0`). Odczyt z dysku sprawdza całość (`Jsonb::from_stored`), zanim cokolwiek
z niej czyta. Klucz `jsonb` w indeksie (`top_key`) zachowuje kolejność PostgreSQL, ale gubi skalę liczb (`1.0` = `1`), więc
kolumna `jsonb` w kluczu głównym jest też zapisana w wierszu (`key_is_lossless`). Plik dostaje numer 9 przy pierwszej
zmianie nagłówka (każde CREATE/ALTER ją robi), więc tabela z JSON-em nigdy nie trafi do pliku z numerem 8.
Wersja 10 dodała indeksy na wyrażeniach i częściowe (opis tabeli w wersji 4). Indeks w opisie: nazwa, korzeń, flagi (`1` UNIQUE,
`2` ograniczenie, `4` częściowy), liczba części varint, każda część `[numer kolumny + 1 varint]` albo `[0][tekst wyrażenia]`,
przy fladze `4` na końcu tekst warunku. Teksty są parsowane i wiązane przy wczytaniu (`Table::bind_indexes`), jak CHECK.
Wiersz niespełniający warunku nie ma wpisu w indeksie. `CREATE INDEX` zmienia nagłówek, więc taki indeks nie trafi do pliku 9.
Wersja 11 dodała typy `real` (kod 17 w katalogu; w wierszu `f32` LE, w kluczu 4 B big-endian z odwróconym znakiem jak `double`:
`-0` = `0`, NaN największy) i `char(n)` (kod 18, długość = n, 0 = `bpchar` bez limitu; w wierszu jak tekst, **już dopełniony spacjami**;
w kluczu tekst **bez spacji na końcu** + `\0`, bo `'ab'` = `'ab  '`). Klucz obu typów nie odtwarza wartości (`key_is_lossless`), więc
kolumna w kluczu głównym jest też w wierszu. Plik dostaje numer 11 przy CREATE/ALTER, jak przy wersji 9.
Wersja 12 dodała typ `interval` (kod 19 w katalogu; pole długości = `kod pól << 8 | (precyzja + 1 albo 0 = bez)`, kody pól = kolejność
`IntervalFields`, od `0` = wszystkie). W wierszu trzy liczby zigzag-varint: miesiące, dni, mikrosekundy. W kluczu 16 B: „rozpiętość”
(miesiąc = 30 dni, dzień = 24 h) jako i128 big-endian z odwróconym bitem znaku – `1 mon` = `30 days`, jak w PostgreSQL, więc klucz nie
odtwarza wartości i kolumna w kluczu głównym jest też w wierszu. Numer 12 przy CREATE/ALTER, jak przy wersji 9.
Wersja 13 dodała typy `tsvector` (kod 20 w katalogu) i `tsquery` (kod 21); w wierszu `[długość varint][postać binarna]`, w kluczu sama
postać binarna (sama wyznacza swój koniec i odtwarza wartość, więc kolumna w kluczu głównym nie jest powtarzana w wierszu).
`tsvector` (`sql/tsearch.rs`): `[liczba leksemów varint]`, każdy `[długość varint][UTF-8][liczba pozycji varint][pozycje u16 LE]`;
leksemy posortowane po bajtach (jak w PostgreSQL), bez powtórzeń; pozycja = numer (1..16383, 14 bitów) |
waga << 14 (3 = A … 0 = D), rosnąco. `tsquery`: bajt `0` = puste zapytanie, inaczej węzeł: `1` słowo `[flagi: maska wag A=8 B=4 C=2 D=1
| prefiks << 4][długość varint][UTF-8]`, `2` NOT `[węzeł]`, `3` AND / `4` OR `[n varint][n węzłów]`, `5` fraza `[n varint][n−1 odległości
u16 LE][n węzłów]`. Łańcuchy lewostronne są spłaszczone (pierwsze dziecko AND nie jest AND-em itd.), więc równe zapytania mają równe bajty.
Kolejność obu typów = kolejność bajtów postaci binarnej (nasza, nie PostgreSQL – tam zależy od budowy struktur w pamięci).
Odczyt sprawdza całość (kolejność, zakresy, głębokość ≤ 1000) i zwraca `Corruption`. Numer 13 przy CREATE/ALTER, jak przy wersji 9.
Wersja 14 dodała indeksy GIN (`sql/gin.rs`): w opisie indeksu flaga `8`, za częściami bajt klasy operatorów (`1` `tsvector_ops`,
`2` `jsonb_ops`, `3` `jsonb_path_ops`); GIN ma dokładnie jedną część i nie jest UNIQUE (inaczej `Corruption`). Drzewo indeksu ma wpis na
każdą parę (term, wiersz): klucz `[term][klucz wiersza]`, wartość pusta. Term = bajt klasy + treść: `1` leksem, `2` klucz obiektu / napis
w tablicy / napis na górze dokumentu, `7` napis będący wartością w obiekcie (oba: bajty z `00` → `00 FF`, zakończone `00 00`, obcięte do
200 B), `3` null, `4` false, `5` true, `6` liczba (`Numeric::push_key`, `1.0` = `1`), `8` (`jsonb_path_ops`) skrót FNV-1a 64 ścieżki kluczy
i wartości (8 B; tablice nie dodają nic do ścieżki). Wartość bez termów (pusty `tsvector`, `{}`) nie ma wpisów. Numer 14 przy CREATE INDEX.
Wersja 15 dodała typy `vector` (kod 22 w katalogu), `halfvec` (23), `sparsevec` (24), `bit` (25) i `bit varying` (26); pole długości = wymiar
albo liczba bitów (0 = bez). W wierszu `[długość varint][postać]`: `vector` `[wymiar varint][f32 LE…]`, `halfvec` `[wymiar varint][f16 LE…]`,
`sparsevec` `[wymiar varint][nnz varint][numery u32 LE od 0, rosnąco][wartości f32 LE ≠ 0]`, bity `[liczba bitów varint][bajty]` (od
najstarszego bitu, nieużyte bity zerowe). Klucz: `vector`/`halfvec` – każdy element `[1][liczba: 4 B / 2 B jak klucz `real`]`, koniec `[0]`;
`sparsevec` – jak gęsty z zerami: ujemny `[1][numer BE][liczba]`, dodatni `[3][!numer BE][liczba]`, koniec `[1][wymiar BE][0 0 0 0]`;
bity – bajty z `00` → `00 FF`, `00 00`, liczba bitów u32 BE. Kolejność kluczy = kolejność pgvector (elementy po kolei, potem wymiar) i
PostgreSQL (`bitcmp`). Klucze wektorów gubią `-0`, więc kolumna wektorowa w kluczu głównym jest też w wierszu; klucz bitów odtwarza wartość
(też jest w wierszu – `key_is_lossless` traktuje bity ostrożnie). Odczyt sprawdza wszystko (wymiary, NaN, nieskończoność, kolejność numerów,
zera, nieużyte bity) i zwraca `Corruption`. Numer 15 przy CREATE/ALTER, jak przy wersji 9.
Wersja 16 dodała indeksy HNSW (`sql/hnsw.rs`). W opisie indeksu flaga `16`, za częściami `[klasa operatorów u8][m u8][ef_construction u16 LE]`
(klasy 1–4 `vector_l2/ip/cosine/l1_ops`, 5–8 to samo dla `halfvec`, 9–12 dla `sparsevec`, 13 `bit_hamming_ops`, 14 `bit_jaccard_ops`; zakresy
jak w `WITH`, inaczej `Corruption`); dokładnie jedna część, nie UNIQUE, nie razem z GIN. Numer w katalogu (korzeń) wskazuje stronę główną
(typ 7): `24` punkt wejścia u64 (0 = pusty) | `32` jego warstwa u8 | `40` pierwsza strona węzłów u64 | `48` strona do wstawiania u64 |
`56` stos pustych stron węzłów u64 | `64` liczba węzłów u64 | `72` korzeń B+drzewa „klucz wiersza → odwołanie 6 B”. Strona węzłów (typ 8,
łańcuch od `40` przez pole `24`): `6` liczba slotów u16 | `16` początek obszaru rekordów u16 | `18` bajty w dziurach u16 | `24` następna strona u64 |
`32` następna pusta strona (stos) u64 | od `40` sloty u16 (0 = wolny, najwyżej 255); rekordy rosną od końca strony. Rekord: `0` warstwa L u8 |
`1` flagi (1 = wektor w łańcuchu przepełnienia) | `2` długość klucza u16 | `4` długość wektora u32 | `8` liczby sąsiadów warstw 0..=L po u8 |
sąsiedzi (warstwa 0: miejsce na 2·m, wyższe: na m; odwołanie 6 B LE = strona << 8 | slot) | klucz wiersza | wektor albo pierwsza strona łańcucha
u64. Wektor w węźle: `vector` f32 LE, `halfvec` f16 LE, `sparsevec` `[wymiar u32][nnz u32][numery u32][wartości f32]`, bity `[liczba bitów u32]
[bajty]`; w klasach `*_cosine_ops` znormalizowany. Warstwa węzła = funkcja skrótu klucza wiersza (FNV-1a + splitmix, rozkład jak w HNSW:
`floor(-ln(u) / ln(m))`), obcięta tak, by rekord zmieścił się na stronie – ten sam wiersz zawsze dostaje tę samą warstwę. NULL i wektor
zerowy (cosinus) nie mają węzła. Numer 16 przy CREATE INDEX.
Wersja 17 dodała w nagłówku numer ostatniej transakcji (`72`) i linię (`80`, losowa u64 nadawana przy pierwszym commicie; kopia z innym
szyfrowaniem i odtworzona baza dostają nową). Starsze pliki mają tam zera i dostają numer 17 przy pierwszym commicie (każdy commit zmienia
nagłówek w pamięci; na dysk trafia on z transakcją, która zmienia nagłówek, albo jako „odświeżenie” przy checkpoincie – patrz WAL).
Wersja 18 dodała widoki: w katalogu klucz `[6] "public" 00 nazwa` (`catalog::VIEW_TAG`), wartość `[wersja opisu 1][flagi: 0, 1 = LOCAL CHECK OPTION, 2 = CASCADED]
[tekst zapytania][liczba kolumn varint; nazwa + typ jak w opisie tabeli][liczba zależności varint; relacja, liczba kolumn, nazwy kolumn]`.
Tekst jest już znormalizowany (`*` rozwinięte, kolumny tabel z kwalifikatorem), więc przy wczytaniu wystarczy go sparsować. Każda zmiana
widoku podbija wersję schematu. Numer 18 przy CREATE VIEW (zmienia nagłówek).
W tej samej wersji (18 nie była wydana) widoki zmaterializowane: opis tabeli w wersji 5 ma na końcu bajt rodzaju (`0` tabela, `1` widok
zmaterializowany bez danych, `2` z danymi → `Table::materialized`), a opis widoku – flagę `4` (`MATERIALIZED`, nie razem z CHECK OPTION).
Widok zmaterializowany = oba wpisy pod tą samą nazwą (tabela bez klucza głównego, kolumny bez NOT NULL, ukryty numer wiersza); `check_database`
sprawdza, że do siebie pasują.
Wersja 19 dodała tablice (`sql/array.rs`): typ w katalogu `[27][0]` + typ elementu (z parametrami, np. `varchar(3)`; tablica tablic → `Corruption`).
W wierszu `[długość varint][liczba wymiarów u8][na wymiar: długość varint, dolny indeks zigzag varint][bitmapa NULL-i, bit na element]
[elementy różne od NULL jak kolumna typu elementu]`; typ elementów wartości bez parametrów (`general`). Klucz: elementy po kolei (`01` + klucz
elementu, `02` = NULL), `00`, liczba wymiarów u8, długości wszystkich wymiarów u32 BE, potem ich dolne indeksy i32 BE z odwróconym bitem
znaku – kolejność `array_cmp` (NULL największy, krótsza mniejsza, potem wymiary). Klucz nie odtwarza wartości (`key_is_lossless`), więc kolumna
tablicowa w kluczu głównym jest też w wierszu. Odczyt sprawdza wymiary (≤ 6, iloczyn = liczba elementów, górny indeks ≤ `i32::MAX`) → `Corruption`.
Numer 19 przy CREATE/ALTER, jak przy wersji 9. W tej samej wersji (19 nie była wydana) GIN `array_ops` (klasa operatorów `4` w opisie
indeksu; term `9` = 8 B skrótu FNV-1a 64 z `codec::push_key` nie-NULL elementu tablicy, term `10` = pusta tablica `{}`).
Wersja 20 dodała opcje części klucza i kolumny INCLUDE indeksu B+drzewo. W opisie indeksu flaga `32` = za częściami po bajcie na część (bit 0 `DESC`,
bit 1 `NULLS FIRST`; zapisywane tylko, gdy któraś część różni się od zwykłego `ASC NULLS LAST`), flaga `64` = potem `[liczba varint][numery kolumn INCLUDE]`;
dalej klasa GIN / opis HNSW i warunek jak dotąd. GIN i HNSW nie mogą mieć żadnej z tych flag (`Corruption`). Klucz części: znacznik (`0` NULL przed
wartościami, `1` wartość, `2` NULL po nich) + wartość, a przy `DESC` wszystkie bajty części są odwrócone (znacznik NULL dobrany tak, by po odwróceniu
NULL-e były po właściwej stronie). Wpis indeksu z INCLUDE ma wartość `[długość klucza wiersza varint][klucz wiersza]` + na kolumnę `[0]` = NULL albo
`[1][wartość jak w wierszu]`; klucz wpisu bez zmian (nieunikalny albo z NULL-em ma klucz wiersza także na końcu). Numer 20 przy CREATE INDEX.
Wersja 21 dodała typ `jsonpath` (kod 28 w katalogu, bez parametru): w wierszu `[długość varint][kanoniczny tekst ścieżki]`; nie ma równości ani
kolejności, więc nie może być kluczem ani częścią indeksu. Numer 21 przy CREATE/ALTER, jak przy wersji 9.
Wersja 22 dodała krótki zapis kluczy w indeksach B+drzewa: flaga `128` w opisie indeksu (GIN i HNSW nigdy jej nie mają → `Corruption`). Bez flagi obowiązuje zapis
opisany wyżej, więc stare indeksy działają dalej; krótki dostaje każdy indeks budowany od nowa (CREATE INDEX, UNIQUE, `REINDEX`, przepisanie tabeli). Część klucza: NULL przed wartościami
`00`, po nich `FF`; liczba całkowita, data i czas: bajt `01`–`08` = ujemna w 8–1 bajtach, `09`–`F6` = 0–237 wprost, `F7`–`FE` = większa w 1–8 bajtach (big-endian, bez zbędnych
bajtów); inna wartość: `01` + zapis jak w kluczu głównym. `DESC` odwraca bajty części. Z klucza wiersza (na końcu klucza albo w wartości wpisu UNIQUE) zostają tylko kolumny, których
nie ma wśród części indeksu: liczby krótko, reszta jak w kluczu głównym, ukryty numer wiersza krótko. Wpis z INCLUDE ma długość klucza wiersza `0`, gdy ten jest na końcu klucza.
Klucze tabel (klucz główny) bez zmian. Numer 22 przy CREATE/ALTER, jak przy wersji 9.
Wersja 23 dodała sortowania (`sql/collation.rs`). Katalog: klucz `[7] "public" 00 nazwa`, wartość `[wersja 1][dostawca: 1 wbudowany, 2 ICU][flagi: 1 = deterministyczne][locale][reguły: zawsze puste]`.
Opis tabeli w wersji 6: kolumna z flagą `32` ma zapisaną nazwę sortowania, a na końcu opisu jest `[liczba]` i na każdą część indeksu z jawnym `COLLATE` `[numer indeksu][numer części][nazwa]`.
Klucz tekstu z sortowaniem ICU (kolumna, część indeksu, element tablicy): klucz sortowania ICU z `00` → `00 FF`, koniec `00 00`, a przy sortowaniu deterministycznym jeszcze bajty tekstu + `00`. Taki klucz nie
odtwarza wartości, więc kolumna w kluczu głównym jest też w wierszu. Sortowania bajtowe (`C`, `default`, `POSIX`, `C.UTF-8`) mają klucz jak dotąd. Numer 23 przy CREATE/ALTER, jak przy wersji 9.
W tej samej wersji (23 nie była wydana) ograniczenia DEFERRABLE: opis tabeli w wersji 7 ma na końcu `[liczba]` i na każde `[0 = indeks UNIQUE, 1 = klucz obcy][numer][1 = INITIALLY DEFERRED, 0 = IMMEDIATE]`. Indeks UNIQUE DEFERRABLE ma flagę
ograniczenia bez flagi UNIQUE, a jego wpisy wyglądają jak w zwykłym indeksie (klucz wiersza na końcu klucza).
Wersja 24 dodała funkcje (`sql/routine.rs`): katalog, klucz `[8] "public" 00 nazwa 00` + typy argumentów (jak w opisie kolumny), wartość `[wersja 1][język: 1 = SQL, 2 = PL/pgSQL][0 IMMUTABLE, 1 STABLE, 2 VOLATILE][flagi: 1 = STRICT, 2 = void, 4 = trigger, 8 = procedura, 16 = kilka kolumn, 32 = SETOF/TABLE, 64 = wiersz tabeli (jej nazwa za typem); dla 2–16 bez typu wyniku][typ wyniku][liczba parametrów varint]`,
na parametr `[tryb: 0 IN, 1 OUT, 2 INOUT, 3 VARIADIC, 4 TABLE; bit 0x80 = jest wartość domyślna][nazwa, pusta = bez nazwy][typ][tekst wartości domyślnej]`, na końcu `[treść]`. Typy bez parametrów (`varchar`, nie `varchar(10)`). Widoków wołających funkcję nie zapisujemy (wynikają z ponownego związania). W tej samej wersji (24 nie była wydana) opis tabeli w wersji 8 (`TABLE_VERSION = 8`) ma na końcu wyzwalacze (`catalog::put_triggers`): `[liczba varint]` i na każdy m.in. rodzaj (`2` = INSTEAD OF), zdarzenia (bit `8` = TRUNCATE) i flagi `[1 = WHEN, 2 = CONSTRAINT, 4 = DEFERRABLE, 8 = INITIALLY DEFERRED, 16 = OLD TABLE, 32 = NEW TABLE]`. Taka sama lista jest na końcu opisu widoku w wersji 2 (`VIEW_VERSION = 2`). Numer 24 przy CREATE FUNCTION.
Wersja 25 (0.10.0, 22a) dodała wiele schematów: znacznik listy schematów `[9] nazwa`, klucze obiektów `[2],[3],[4],[6],[7],[8]` zawierają nazwę schematu (zgodność wsteczna z plikami formatu 3–24 bez konwersji), `TABLE_VERSION = 9` (schematy sortowań, kluczy obcych i funkcji wyzwalaczy), `VIEW_VERSION = 3` (schematy zależności i funkcji wyzwalaczy), `FUNCTION_VERSION = 2` (schemat `row_of`). Protokół Rust ↔ Java podbity na **23** (`IndexInfo.schema` w `jd_indexes` przed `table`).
Wersja 26 (0.10.0, 22b1–22b2) dodała typy wyliczeniowe `ENUM` i domeny `DOMAIN`: katalog `[10]<schema>\0<name>` (`TYPE_TAG`, `[version u8=1][kind u8: 1=ENUM, 2=DOMAIN]`) i `[11][id u32 BE]` → `<schema>\0<name>` (`TYPE_ID_TAG`), kod typu `29` (`ENUM`, `label_id: u32` LE w wierszu, `sort_order: f32` BE w kluczu, hasz `label_id` w GIN) i `30` (`DOMAIN`, `base_type`, flagi `NOT NULL`/`DEFAULT`/`COLLATE`, lista `CHECK` z flagą `NOT VALID`; wartości w wierszu/kluczu/protokole jako typ bazowy). Protokół Rust ↔ Java podbity na **24** (wartość `27`, typ kolumny `28` z nazwą typu, tablica `elemKind == 28` z `elemTypeName`, parametr wejściowy tablicy enumów/domen `30`). Zgodność wsteczna z formatami 3–25 (`format25.jdt` i `format26.jdt` nietknięte).
W tej samej wersji (26 nie była wydana, 22c) bajt rodzaju w opisie tabeli ma jeszcze `3` = tymczasowa z `ON COMMIT DELETE ROWS` i `4` = z `ON COMMIT DROP` (tylko w schemacie `pg_temp_N`, inaczej `Corruption`; `PRESERVE ROWS` = `0`). Obiekty tymczasowe to zwykłe wpisy katalogu w schemacie `pg_temp_N`; otwarcie bazy usuwa te, które zostały po awarii albo w kopii.
Także w wersji 26 (22d) flaga kolumny `64` w opisie tabeli = generowana: jej wyrażenie leży na miejscu tekstu DEFAULT (flaga `2`), nigdy razem z IDENTITY ani własną sekwencją (`Corruption`). Wartość w wierszu jak w zwykłej kolumnie.
Także w wersji 26 (22e) komentarze: leżą na końcu opisu obiektu, którego dotyczą, a opisy dostały nowe wersje (starsze dalej się czytają): tabela 10, widok 4, funkcja 3, sekwencja, `ENUM`, domena i sortowanie 2. Tabela, widok i domena: `[liczba varint]` i na każdy
`[rodzaj u8: 0 obiekt, 1 kolumna, 2 indeks, 3 ograniczenie UNIQUE, 4 CHECK, 5 klucz obcy, 6 wyzwalacz, 7 indeks klucza głównego, 8 klucz główny][numer varint][tekst]` (pusty tekst, powtórzone albo nieistniejące miejsce → `Corruption`). Pozostałe: jeden tekst (pusty = brak). Schemat: wartość klucza
`[9] nazwa` = `[1][tekst]`.
Także w wersji 26 (22g) lista ograniczeń DEFERRABLE w opisie tabeli (od wersji opisu 10) zna rodzaj `2` = indeks jest kluczem głównym DEFERRABLE (`Index::primary`): najwyżej jeden, tylko w tabeli bez zwykłego klucza głównego i na kolumnach NOT NULL, inaczej `Corruption`.
Wersja 27 (0.11.0, 23d) dodała `NULLS NOT DISTINCT`: opis tabeli w wersji 11 (`TABLE_VERSION = 11`) ma na końcu, za komentarzami, `[liczba varint][numery indeksów varint]`. Taki indeks musi pilnować unikalności, być B+drzewem i nie być kluczem głównym (inaczej albo przy powtórzeniu → `Corruption`). Wpis z NULL-em
wygląda w nim jak każdy inny wpis UNIQUE: klucz wiersza jest w wartości, nie na końcu klucza. Numer 27 przy CREATE/ALTER, jak przy wersji 9.
Także w wersji 27 (23g2, niewydana) opis tabeli w wersji 12 ma za tym `[liczba varint]` i na każde ograniczenie `NOT VALID` `[rodzaj u8: 4 CHECK, 5 klucz obcy][numer varint]`; inny rodzaj, brak takiego ograniczenia albo powtórzenie → `Corruption`.
Wersja 28 (0.12.0, 24a) dodała kolumny `VIRTUAL`: flaga kolumny `128` w opisie tabeli, zawsze razem z `64` (generowana), nigdy w kluczu głównym ani z typem użytkownika (inaczej `Corruption`). W wierszu taka kolumna ma zawsze NULL; pilnuje tego `check_database`. Numer 28 przy CREATE/ALTER, jak przy wersji 9.
W tej samej wersji (28 nie była wydana, 24b) typy złożone: kod typu `31` + numer typu, opis pod kluczem `[10]` `[1][3 = złożony][id u32 LE][następny numer varint][liczba varint]`, na atrybut `[numer varint][nazwa][typ][0 albo 1 + schemat i nazwa sortowania]`, dalej komentarze jak przy tabeli. Numer atrybutu jest stały i nigdy nie wraca.
W wierszu `[długość varint]` i na każdy atrybut różny od NULL, rosnąco: `[numer varint][długość varint][wartość jak w kolumnie]`; nieznany numer = usunięty atrybut (pomijany), brak = NULL, więc `ADD`/`DROP`/`RENAME ATTRIBUTE` nie przepisują tabel. W kluczu: klucz wiersza (`Record::push_key`) z `00` → `00 FF`, koniec `00 00`; nie odtwarza wartości, więc kolumna w kluczu głównym jest też w wierszu.
Także w wersji 28 (24c) zakresy: kod typu `32` (zakres) i `33` (wielozakres), parametr = rodzaj (`1` int4, `2` int8, `3` num, `4` ts, `5` tstz, `6` date). W wierszu `[długość varint][flagi u8: 1 pusty, 2 dolna włącznie, 4 górna włącznie, 8 jest dolna, 16 jest górna][granice jak w kolumnie]`, wielozakres `[długość varint][liczba varint][zakresy]`;
postać niekanoniczna albo zła kolejność → `Corruption`. Klucz: `0` = pusty, inaczej `1`, dolna (`0` = brak, `1` + wartość + `0` włącznie albo `1`) i górna (`1` + wartość + `0` wyłącznie albo `1`, `2` = brak); wielozakres: klucze zakresów i `0` na końcu. Klucz nie odtwarza wartości, więc kolumna w kluczu głównym jest też w wierszu.
Także w wersji 28 (24d) indeksy zakresów i `EXCLUDE`: opis tabeli w wersji 13 ma na końcu `[liczba varint]` i na każdy `[numer indeksu varint][0 = zwykły, 1 = EXCLUDE + operator każdej części u8: 1 =, 2 <>, 3 &&, 4 -|-]`. Taki indeks jest zwykłym B+drzewem bez flag `1`, `32`, `64`, `128`, a flaga ograniczenia `2` jest dokładnie przy `EXCLUDE` (inaczej `Corruption`).
Wpis: `[części równe jak w starym zapisie klucza: 1 + wartość][poziom u8][koniec u64 BE][klucz wiersza]`, wartość pusta albo (`EXCLUDE`) wszystkie części jak w kolumnie; NULL w dowolnej części = brak wpisu. Części równe to wszystkie zwykłe typy, a przy `EXCLUDE` te z `=`. Poziom i koniec są tylko, gdy jest część z zakresem (pierwsza z `&&`, `-|-` albo w zwykłym indeksie; bez nich pierwsza z `=`):
poziom `0`–`64` = liczba bitów długości, koniec = początek zakresu; `65` bez dolnej (koniec = górna), `66` bez górnej, `67` bez obu, `68` pusty. Granice jako u64 w kolejności wartości (`numeric` przez `f64`, z zaokrągleniem).
Także w wersji 28 (24f): kod typu `34` (`timetz`, parametr = precyzja), `35` (`inet`), `36` (`cidr`). `timetz` w wierszu: `[czas na zegarze µs zigzag-varint][przesunięcie w sekundach zigzag-varint]`, w kluczu chwila doby w UTC (i64 BE) i minus przesunięcie (i32 BE), oba z odwróconym bitem znaku.
Adres w wierszu `[4 albo 6 u8][długość maski u8][adres 4 albo 16 B]`, w kluczu `[4 albo 6][adres bez bitów za maską][długość maski][adres]`; za długa maska, `cidr` z bitami za maską albo niezgodny początek klucza → `Corruption`. Klucze odtwarzają wartość.
Także w wersji 28 (24g): GIN ma tyle bajtów klas operatorów, ile części (najwyżej 32; przy jednej wygląda jak dotąd), a przy kilku częściach wpis to `[numer części u8][term][klucz wiersza]`. Klasa `5` = zwykłe typy, term `11` + krótki klucz (jak w wersji 22, rosnąco) z `00` → `00 FF`, obcięty do 200 B, koniec `00 00`; `ENUM` jako numer etykiety.
Agregat = opis funkcji z językiem `3`, `VOLATILE`, bez flag; zamiast treści `[typ stanu][flagi u8: 1 krok wbudowany i STRICT, 2 jest funkcja końcowa, 4 jest INITCOND][tekst kroku][tekst funkcji końcowej][tekst INITCOND]` (dwa ostatnie według flag), kroki jako wyrażenia z `$1` = stan.
Wersja 29 (0.13.0, 25a1) dodała role (`sql/roles.rs`). Klucz `[12] nazwa` → `[wersja 1][numer u32 LE][cechy varint: 1 SUPERUSER, 2 INHERIT, 4 CREATEROLE, 8 CREATEDB, 16 LOGIN, 32 REPLICATION, 64 BYPASSRLS][limit połączeń + 1 varint, 0 = bez][0 albo 1 + ważna do, µs i64 LE]
[hasło: 0 = brak, 1 + pamięć, przebiegi, wątki u32 LE, sól 16 B, wynik 32 B (Argon2id), 2 + przebiegi u32 LE, długość soli u8, sól, StoredKey 32 B (SCRAM z PostgreSQL)][liczba ustawień varint; na każde nazwa, liczba wartości varint, wartości][komentarz]`. Klucz `[13] rola, członek, nadał (u32 BE)` → `[flagi u8: 1 ADMIN, 2 INHERIT, 4 SET]`, wartość 0 = samo członkostwo. Numer `0` to administrator: istnieje także bez wpisu,
musi mieć SUPERUSER; nieznany numer, powtórzenie albo cykl → `Corruption`. Numery pozostałych ról idą z licznika sekwencji i typów i nie wracają.
Także w wersji 29 (25a2) właściciele i uprawnienia. Klucz `[14]` + klucz obiektu w katalogu (baza: `[0]`) → `[wersja 1][właściciel u32 LE][0 = domyślne uprawnienia albo 1 + nadania][liczba kolumn varint; na każdą nazwa + nadania]`, nadania = `[liczba varint]` × `[komu u32 LE, 0xFFFFFFFF = PUBLIC][kto nadał u32 LE][prawa u16 LE][z prawem dalszego nadawania u16 LE]`.
Brak wpisu = właścicielem jest administrator i obowiązują uprawnienia domyślne. Wpis bez obiektu, nieznana rola, prawo niepasujące do rodzaju obiektu → błąd w `check_database`.
Także w wersji 29 (25a3) domyślne uprawnienia: klucz `[15] rola u32 BE, rodzaj u8 (1 tabele i widoki, 2 sekwencje, 3 funkcje, 4 typy, 5 schematy), schemat (pusty = cała baza)` → `[wersja 1][nadania jak wyżej, może być 0]`; wpis równy zwykłym uprawnieniom, z innym nadającym niż ta rola albo z rodzajem 5 i schematem → `Corruption`.
Bit `128` we flagach funkcji = `SECURITY DEFINER`, bit `8` we flagach widoku = `security_invoker` (nigdy w zmaterializowanym).
Także w wersji 29 (25a4) polityki wierszy: opis tabeli w wersji 14 ma na końcu bajt flag (`1` = włączone, `2` = także dla właściciela). Klucz `[16] schemat 00 tabela 00 polityka` → `[wersja 1][polecenie u8: numer w PolicyCommand::LIST][flagi u8: 1 PERMISSIVE, 2 jest USING, 4 jest WITH CHECK][liczba varint][role u32 LE; 0 ról = PUBLIC]
[tekst][zależności jak w widoku][komentarz]`; tekst to zawsze `SELECT (warunek) AS "using", (warunek) AS "check" FROM schemat.tabela`. `USING` przy INSERT, `WITH CHECK` przy SELECT i DELETE, powtórzona rola albo brak tabeli → błąd.
Także w wersji 29 (25b) partycje: opis tabeli w wersji 15 ma na końcu bajt flag (`1` = partycjonowana, `2` = partycja). Partycjonowana (nie ma własnych danych: korzeń tabeli i indeksów = 0): `[1 RANGE, 2 LIST, 3 HASH][liczba części varint]`, na część `[numer kolumny + 1 varint]` albo `[0][tekst wyrażenia]`, `[typ]`, `[0]` albo `[1][schemat][nazwa]` sortowania; potem `[liczba partycji varint]`,
na każdą `[schemat][nazwa][granice: 0 DEFAULT; 1 LIST [n] × (0 = NULL | 1 + wartość); 2 RANGE od i do, na część 0 MINVALUE | 1 + wartość | 2 MAXVALUE; 3 HASH [modulus u32][reszta u32]]`. Partycja: `[schemat][nazwa]` tabeli głównej, `[nazwa klucza głównego nad nią, pusta = brak]`, `[n varint]` × `[rodzaj u8 jak w komentarzach][numer varint]`
= co pochodzi z tabeli głównej (przy indeksie jeszcze nazwa indeksu nad nim, przy CHECK `[1 = także własny]`). Nachodzące na siebie granice, cykl, brak partycji albo tabeli głównej → `Corruption`.
Także w wersji 29 (25c) kod typu `37` (`oid`: w wierszu i w kluczu zapisany jak `bigint`, poza zakresem u32 → `Corruption`) i `38` + rodzaj u8 (`regclass` itd., numer z `RegKind::code`; tylko jako typ kolumny widoku, w tabeli → błąd).
Także w wersji 29 (26 grudnia 2026) numery obiektów (`oid`) na końcu opisów, każdy u32 LE: tabela 16 (tabela; klucz główny: indeks, ograniczenie; każdy indeks i, jeśli jest, jego ograniczenie; CHECK-i; klucze obce; wyzwalacze, a przy CONSTRAINT TRIGGER też ograniczenie), widok 5 (widok, wyzwalacze), polityka 2, funkcja 4, sekwencja, `ENUM` i sortowanie 3,
domena 3 (domena, CHECK-i), typ złożony 2. Schemat: `[2][numer][komentarz]` (dawne `[1][komentarz]` ma pierwszy `public`, numer 2200). Klucz `[17]` → następny wolny numer: od 16384, zawsze parzysty (nieparzysty następny = typ tablicy). Obiekt ze starszego opisu ma numer ze skrótu nazwy (od 2^30), utrwalany przy pierwszym zapisie. Numer nieparzysty,
za mały, powtórzony albo jeszcze niewydany → `Corruption`.
Także w wersji 29 (25e) kod typu `39` (`money`: w wierszu grosze zigzag-varint, w kluczu i64 BE z odwróconym bitem znaku; klucz odtwarza wartość) i `40` (`xml`: w wierszu `[długość varint][tekst]`, sprawdzany przy zapisie, przy odczycie tylko UTF-8; nie może być kluczem ani częścią indeksu).
Wersja 30 (0.14.0, 26c) dodała wartości specjalne. `infinity`/`-infinity`: `date` = skrajny `i32`, `timestamp(tz)` = skrajny `i64`, `interval` = wszystkie trzy pola skrajne; zapis bez zmian. `numeric`: w wierszu skala `2^20` (`-Infinity`), `2^20 + 1` (`Infinity`) albo `2^20 + 2` (`NaN`) i bajt `0`,
w kluczu `00 00 00 00 00 FF`, `02 FF FF FF FF 00` i `02 FF FF FF FF 01 00`. Taki wiersz może dopisać zwykły INSERT, więc starszy plik dostaje numer 30 z pierwszym commitem, nie dopiero przy CREATE/ALTER.
Także w wersji 30 (26e) klucze z okresem: na liście indeksów zakresów rodzaj `2` = `UNIQUE`, `3` = `PRIMARY KEY` z `WITHOUT OVERLAPS` (bez operatorów, bo zawsze same `=` i na końcu `&&`; tylko same kolumny, bez WHERE), a opis tabeli 17 ma za partycjami, a przed numerami obiektów `[liczba varint][numery kluczy obcych z PERIOD varint]`. Zła kombinacja → `Corruption`.
Także w wersji 30 (26f1) kody typu `42` (`macaddr`, 6 B w wierszu i w kluczu) i `43` (`macaddr8`, 8 B); klucz odtwarza wartość. Opis widoku w wersji 6 ma na końcu wartości domyślne: `[liczba varint]` i na każdą `[numer kolumny varint][tekst wyrażenia]` (powtórzenie, zły numer albo widok zmaterializowany → `Corruption`).
Także w wersji 30 (26d) kod typu `41` (`refcursor`): tylko w opisach funkcji i kolumn widoków, kolumna tabeli → 0A000.
Także w wersji 30 (26f2) własne zakresy: pod kluczem `[10]` wpis zakresu `[1][4][id u32 LE][typ końców][0 albo 1 + schemat i nazwa sortowania][schemat][nazwa] wielozakresu[komentarz zakresu][komentarz wielozakresu][numery obu u32 LE]` i wpis wielozakresu `[1][5][id zakresu u32 LE]`; `[11] id` wskazuje zakres.
Kody typu `44` (zakres) i `45` (wielozakres) + id. Wartość i klucz jak we wbudowanych zakresach, ale bez wymogu postaci kanonicznej; w `gist` położenie końca innego typu niż liczby i czas = pierwsze 8 bajtów jego klucza. Wpisy, które do siebie nie pasują → `Corruption`.
Także w wersji 30 (26f3) operatory: klucz `[18] schemat 00 znak 00` + typy argumentów (jeden = przedrostkowy) → `[1][flagi u8: strona lewa, HASHES, MERGES, jest komutator, zaprzeczenie, RESTRICT, JOIN][typy argumentów i wyniku][schemat i nazwa funkcji][schemat i znak komutatora][schemat i znak zaprzeczenia][nazwa RESTRICT][nazwa JOIN]` (cztery ostatnie według flag)
`[komentarz][numer u32 LE]`. Połączenie, które nie pasuje do drugiej strony, albo brak funkcji → błąd w `check_database`. W zapisanych tekstach operator użytkownika to zawsze `OPERATOR(schemat.znak)`.
Także w wersji 30 (26g1) pełny tekst: klucz `[19] schemat 00 nazwa` = konfiguracja `[1][na każdy z 23 rodzajów tokenów: liczba varint, numery słowników u32 LE][komentarz][oid u32 LE]`, `[20] schemat 00 nazwa` = słownik `[1][rodzaj u8: 1 simple, 2 synonym, 3 thesaurus, 4 ispell, 5 snowball][numer słownika tezaurusa u32 LE, 0 = brak][liczba opcji varint, na każdą nazwa i wartość]
[SHA-256 treści][komentarz][oid u32 LE]`, `[21] oid u32 BE` = treść list z plików `[liczba varint]` × `[numer u8: 1 stop, 2 syn, 3 ths, 4 dict, 5 affix][tekst]`. Rodzaj `38` ma dwa nowe kody, które wolno zapisać w kolumnie: `8` = `regconfig`, `9` = `regdictionary` (w wierszu i w kluczu numer jak `oid`). Nieznany słownik, zły skrót treści albo osierocona treść → błąd w `check_database`.
Wersja 31 (0.15.0, 27a) dodała typy geometryczne: kod typu `46` + rodzaj (`1` point, `2` lseg, `3` path, `4` box, `5` polygon, `6` line, `7` circle). W wierszu same liczby f64 LE: punkt `x y`, `lseg` dwa punkty, `box` prawy górny i lewy dolny róg, `line` A B C, `circle` środek i promień, `path` `[1 = zamknięta][liczba punktów varint][punkty]`,
`polygon` `[liczba punktów varint][punkty]`; 0 punktów → `Corruption`. Nie mogą być kluczem ani częścią B-drzewa. Numer 31 przy CREATE/ALTER, jak przy wersji 9.
Także w wersji 31 (27b) `gist` na figurach (point, box, polygon, circle): wpis `[części równe][poziom u8][miejsce u128 BE][klucz wiersza]`. Miejsce = bity x i y lewego dolnego rogu prostokąta figury na przemian (liczby w kolejności wartości). Poziom: `0` = punkt, `n` = bok < 2^(n−126), `254` większy, `255` = NaN, nieskończoność albo ujemny promień (miejsce 0).
Wartość: pusta przy punkcie i poziomie `255`, inaczej prostokąt (lewy dolny i prawy górny róg, 4 × f64 LE), a przy `EXCLUDE` jak przy zakresach wszystkie części. Operator `EXCLUDE` `5` = `~=`. Gdy są i figury, i zakresy, wpisy układa pierwsza taka część.
Także w wersji 31 (27c) dziedziczenie: bit `4` w bajcie flag partycji (przy partycji i tabeli partycjonowanej listy są puste), a za nim `[liczba rodziców varint]` i `[liczba dzieci varint]`, każdy jako `[schemat][nazwa]`, na każdą kolumnę bajt (`1` = tylko odziedziczona, `2` = NOT NULL tylko odziedziczone, `4` = NOT NULL nie przechodzi na dzieci) i na każdy CHECK bajt
(`1` odziedziczony, `2` odziedziczony i własny, `4` `NO INHERIT`). Połączenie musi być zapisane po obu stronach, a kolumny i warunki rodzica muszą istnieć w dziecku → inaczej `Corruption`.
Także w wersji 31 (27d1) rozszerzenia: klucz `[22] nazwa` → `[wersja 1][schemat][wersja rozszerzenia][liczba varint]` × `[rodzaj u8: 1 = funkcja][oid u32 LE]`, `[komentarz][oid u32 LE]`. Funkcja rozszerzenia = opis funkcji z językiem `4`, zawsze STRICT (poza `gen_random_uuid` z `pgcrypto`), treść `rozszerzenie/id`; nieznane id, inne typy niż w `Def`
albo lista niezgodna z funkcjami → `Corruption`. Id funkcji jest więc częścią formatu: nie wolno go zmienić ani usunąć.
Także w wersji 31 (27d2) rodzaj `2` na tej liście = typ złożony, `3` = słownik pełnego tekstu, a rodzaj słownika `6` = `unaccent` (treść reguł pod kluczem `[21]` z numerem `6`); słownik tego rodzaju bez rozszerzenia `unaccent` → błąd w `check_database`.
Także w wersji 31 (27e1) typy z rozszerzeń: kod typu `47` + rodzaj (`1` = `citext`), a pod kluczem `[10]` wpis `[1][6][rodzaj u8][komentarz][oid u32 LE]` (bez wpisu `[11]`, najwyżej jeden na rodzaj). W wierszu jak tekst, w kluczu tekst małymi literami + `\0`; klucz nie odtwarza wartości, więc kolumna w kluczu głównym jest też w wierszu.
Zamiana na małe litery (znak po znaku, `char::to_lowercase`) jest więc częścią formatu: nowsza tabela Unicode w Ruście może wymagać `REINDEX`.
Także w wersji 31 (27e2) rodzaj `4` na liście rozszerzenia = operator (zwykły wpis `[18]`), a GIN ma klasę `6` = `gin_trgm_ops` (`text`, `varchar`, `citext`): term `12` + trzy znaki UTF-8 zapisane jak leksem. Trójki są z małych liter, więc dotyczy ich ta sama uwaga o nowszej tabeli Unicode.
Także w wersji 31 (27e3) `BaseKind::Hstore = 2` (kod typu `47`, parametr `2`; w wierszu `[n varint]` × `[klucz][0 | 1 + wartość]` posortowane po `(długość, bajty)`, w kluczu `[n u32 BE]` × `[klucz + 0][0 | 1 + wartość + 0]` zgodne z `hstore_cmp`), kod typu `48` = `DataType::Record` (tylko w katalogu funkcji/operatorów rozszerzeń, nigdy w tabeli) oraz GIN ma klasę `7` = `gin_hstore_ops` (term `13` = klucz jako tekst, term `14` = 9 B skrótu FNV-1a 64 pary `(klucz, 0/1, wartość)`). W 27e4 doszły `BaseKind::Ltree = 3`, `Lquery = 4`, `Ltxtquery = 5` (kod typu `47`; `ltree` w wierszu `[n varint]` × `[długość varint][etykieta]`, w kluczu `[etykieta + 0]...[0]`, `lquery`/`ltxtquery` jako kanoniczny tekst bez klucza B+drzewa) oraz GIN `8` = `gist_ltree_ops` i `9` = `gist__ltree_ops` (term `15` = etykieta, `16` = 9 B skrótu prefiksu, `17` = 9 B skrótu całej ścieżki).
Wersja 32 (0.16.0, 28c) dodała skompresowane listy kluczy wierszy (*posting lists*) w indeksach GIN: flaga `128` (`Index::compact`) jest teraz dozwolona także na indeksie GIN (nadal zabroniona na HNSW i GiST). W nowym indeksie GIN klucz B+drzewa to `[numer_części?][term][pierwszy klucz wiersza]`, a wartość leży zawsze inline w liściu: pusta (`&[]`) dla singletonu (sam pierwszy klucz), `[1][liczba varint][delta_i varint...]` (`MODE_DELTA = 1`, `delta_i = val_i - val_{i-1} - 1`) dla stałych kluczy 4 B (`u32` BE) albo 8 B (`u64` BE) albo `[2][liczba varint]([wspólny prefiks varint][dł. sufiksu varint][sufiks])*` (`MODE_PREFIX = 2`, front-coding) dla pozostałych kluczy; docelowy rozmiar porcji `700 B`, limit inline `960 B`. Numer `32` pojawia się przy `CREATE`/`ALTER`/`REINDEX`; starsze indeksy GIN (format ≤ 31, bez flagi `128`) działają bez zmian do czasu `REINDEX`.
Węzły to **strony slotowe**. Wspólny nagłówek węzła: `6` liczba komórek u16, `8..16` LSN
(zarezerwowane), `16` początek obszaru komórek u16, `18` bajty w dziurach u16, `20..24` zarezerwowane.
Za nagłówkiem tablica slotów (offsety komórek u16, posortowane wg kluczy); komórki leżą na końcu
strony i rosną w dół, ku slotom. Suma rozmiarów komórek + dziury = `4096 − początek obszaru`.
Liść: sloty od `24`, komórka `[len_klucza u16][len_wartości u16][klucz][wartość]`.
Gdy klucz + wartość > 1000 B (`INLINE_LIMIT`), wartość idzie do łańcucha przepełnienia, a komórka
ma postać `[len_klucza u16][0x8000 | 12][klucz][długość wartości u32][pierwsza strona u64]`
(najwyższy bit pola długości = odwołanie).
Kompresja (`0x4000` w polu długości; długość bez flag = `& 0x3FFF`): wartość, której skompresowana postać z kluczem i 4 B
mieści się w 1000 B, zostaje w liściu jako `[długość po rozpakowaniu u32][strumień]` (pole długości `0x4000 | n`, n > 4).
Inaczej, jeśli skompresowana zajmie mniej stron przepełnienia, łańcuch trzyma strumień, a komórka ma
`[0x8000 | 0x4000 | 16]` i `[długość w łańcuchu u32][pierwsza strona u64][długość po rozpakowaniu u32]` (≠ 0).
Strumień = bloki po 256 KiB danych: `[długość u32][bajty]`; bit 31 długości = blok zapisany bez kompresji (LZ4 by go powiększył),
inaczej blok LZ4 (format bloku, bez ramki). Każdy blok poza ostatnim to dokładnie 256 KiB po rozpakowaniu.
Węzeł wewnętrzny: `24` dziecko_0 u64, sloty od `32`, komórka `[len_klucza u16][dziecko u64][klucz]`.
Dziecko `i` trzyma klucze z `[klucz[i-1], klucz[i])`.
Strona przepełnienia: `6` bajty danych na stronie u16, `8..16` LSN, `16` następna strona u64
(0 = koniec), od `24` dane (do 4072 B). Wszystkie strony łańcucha poza ostatnią są pełne.
Strona wolna: `8` następna wolna u64.

Drzewo tabeli ma korzeń **zawsze na tej samej stronie** (numer w katalogu); puste = pusty liść.
Format katalogu opisuje `sql/catalog.rs`, kluczy i wierszy – `sql/codec.rs` (to też część formatu pliku!).

**Każda zmiana formatu = podbicie `FORMAT_VERSION` w `pager.rs` i aktualizacja tej sekcji.**

### Format WAL (plik `<baza>-wal`, wersja 2; w zaszyfrowanej bazie rozmiar strony = 4136)
```
nagłówek (32 B): magic "JDTWAL\0\0" | 8 wersja u32 | 12 rozmiar strony u32 | 16 sól u64
                 | 24 CRC32C bajtów 0..24 | 28 zarezerwowane
ramka (40 B + 4096 B): 0 numer strony u64 | 8 flagi u32 (1 = commit, 2 = punkt) | 12 suma u32 | 16 sól u64
                 | 24 numer transakcji u64 | 32 czas commitu i64 (µs od 1970, UTC) | 40 strona
```
Wersja 1 (ramka 24 B, bez numeru i czasu) jest odtwarzana przy otwarciu i od razu kasowana – dalej zawsze wersja 2. Numer i czas są
w każdej ramce transakcji (w ramkach wypchniętych przed commitem – zera); czas = `max(teraz, poprzedni)`, więc nie maleje.
Punkt przywracania = ramka z flagą `2` i numerem strony `u64::MAX − 1` przed stronami transakcji: treść `[długość u16 na 4][nazwa od 8]`,
zapieczętowana jak strona (CRC albo szyfrowanie), poza indeksem wersji i checkpointem. Wycofana transakcja z punktem zapisuje go jako
osobny commit bez stron. „Odświeżenie” = ramka samego nagłówka z flagą commit i **tym samym** numerem co ostatnia transakcja – checkpoint
dopisuje ją przed resetem, gdy nagłówek w pamięci (numer) różni się od zapisanego, więc numer przeżywa reset WAL.

Segment archiwum (plik `{linia:016x}-{pierwszy:020}-{ostatni:020}.jdtwal` w katalogu archiwum): nagłówek 64 B `magic "JDTARCH\0" |
8 wersja u32 (1) | 12 rozmiar strony u32 | 16 linia u64 | 24 pierwszy numer u64 | 32 ostatni numer u64 | 40 sól WAL u64 | 48 długość ramek u64
| 56 CRC32C bajtów 0..56 | 60 zarezerwowane`, potem ramki WAL dosłownie (od bajtu 32 WAL-a do ostatniego commitu). Zapis: `-partial`,
fsync, zmiana nazwy, fsync katalogu.
Suma ramki jest łańcuchowa (CRC32C od sumy poprzedniej ramki; pierwsza od CRC soli) i obejmuje
nagłówek ramki bez pola sumy + stronę. Odtwarzanie czyta ramki do pierwszej złej (inna sól albo
suma) i bierze transakcje do ostatniej ramki z flagą commit. Nagłówek bazy (strona 0) też idzie
przez WAL. Reset po checkpoincie: nowa sól (stara + 1), zapis nagłówka, obcięcie pliku, fsync.

### Ważne cechy implementacji
- Zero-copy przy schodzeniu po drzewie (`descend`, `raw_child`, `raw_leaf_get`) z wyszukiwaniem
  binarnym po slotach. To dało ~6× przyspieszenie; nie cofać.
- Insert/nadpisanie/usunięcie w liściu robione **w miejscu** (`leaf_insert_in_place`, `delete`):
  nowa komórka do wolnej przerwy + przesunięcie slotów. Dopiero gdy brak ciągłego miejsca,
  węzeł jest dekodowany i przebudowany (kompaktowanie dziur) albo dzielony. Węzły wewnętrzne
  zawsze przez decode/encode (zmieniają się rzadko). `encode` daje zwartą stronę bez dziur.
- Wartości przepełnienia: `Payload<V>` = `Inline(V)` albo `Overflow { len, first }`. Przy wstawianiu
  `V = &[u8]` (pożyczone od wołającego – bez kopii na stertę; kopia z `Vec` kosztowała ~4% insertu),
  w zdekodowanym węźle `V = Vec<u8>`. `leaf_insert_in_place` robi jedno wyszukiwanie w liściu na
  całą operację: zwalnia stary łańcuch, zapisuje nowy, wstawia komórkę.
- Odczyt łańcucha sprawdza każdą stronę (typ, dokładna liczba bajtów, koniec łańcucha) i długość
  z liścia względem rozmiaru pliku, zanim cokolwiek zaalokuje – uszkodzona długość nie wymusi
  alokacji 1 GiB. `check_integrity` liczy strony łańcuchów (`TreeStats::overflow_pages`) i wykrywa
  strony współdzielone przez dwie wartości.
- Usuwane/nadpisywane komórki są zerowane w miejscu (test `deleted_and_overwritten_values_do_not_remain_in_file`).
- `check_integrity` sprawdza też układ stron (`check_layout`): komórki bez nakładania się,
  zgodny licznik dziur.
- Suffix truncation: separator w rodzicu = najkrótszy prefiks rozdzielający liście.
- Dopisywanie rosnących kluczy do skrajnie prawego liścia → podział 100/0 (99% wypełnienia).
- Brak wskaźników między liśćmi; iterator używa stosu ścieżki (ułatwia zwalnianie stron i przyszłe MVCC/COW).
- Usuwanie zwalnia puste liście i węzły, zwija korzeń z jednym dzieckiem. Niedopełnione strony nie są scalane.
- Zwalniane strony są zerowane (usunięte dane nie zostają w pliku).
- **Transakcje (faza 4)**: pisarz (`WriteView`) trzyma zmienione strony prywatnie (`dirty`), poza
  współdzielonym cache. Commit: brudne strony (posortowane) + nagłówek, jeśli się zmienił, jako
  ramki WAL; ostatnia z flagą commit. Rollback: porzucenie `dirty` + cofnięcie końca WAL. Gdy
  `dirty` > `cache_pages`, część stron idzie do WAL bez flagi commit (`pending`); `spill_some` wybiera najpierw strony przepełnienia, potem
  ćwiartkę liści (kolejno po numerach stron), a węzły wewnętrzne zostawia w pamięci. Wypchnięte strony zostają we wspólnym cache pod swoim LSN (18w);
  nikt inny ich nie zobaczy, **dopóki LSN nigdy się nie powtarza** (także po rollbacku). Strona wracająca do pisarza jest zabierana z cache (`take`).
- **MVCC**: LSN = globalny numer ramki WAL (nie wraca do 0 po resecie). Indeks wersji
  `Versions`: strona → [(LSN, offset w WAL)]. Snapshot = LSN ostatniego widocznego commitu
  + kopia nagłówka; czytelnik bierze najnowszą wersję ≤ snapshot, inaczej stronę z pliku bazy.
  Cache trzyma niezmienne wersje pod kluczem (strona, LSN), LSN 0 = plik bazy; checkpoint po nadpisaniu strony
  podmienia (strona, 0) na nową wersję z cache albo ją usuwa, więc cache zostaje ciepły. Łańcuchy przepełnienia są czytane z pominięciem cache. Szybka ścieżka: `versioned == 0` → bez blokady indeksu.
  Ramki WAL czytane pod blokadą odczytu indeksu (reset WAL nie wejdzie w środek).
- **Rejestr czytelników** podzielony na 16 części, część wybierana per wątek (`reader_shard`);
  każda część ma własną kopię stanu widocznego. Jeden wspólny mutex dławił odczyty z wielu wątków
  (8 wątków: 1,2 mln → 2,8 mln get/s po podziale). Commit (`set_visible`) i checkpoint blokują
  wszystkie części, zawsze w kolejności indeksów.
- **Checkpoint** kopiuje tylko wersje o LSN ≤ najstarszy aktywny snapshot (nie zmienia niczego,
  co czytelnik czyta z pliku bazy); reset WAL tylko, gdy skopiowano wszystkie wersje. Długo żyjący
  czytelnik = rosnący WAL (jak w SQLite).
- **Group commit** (`Full`): commit zapisuje do WAL, oddaje pisarza, potem `sync_to(lsn)`:
  pierwszy czekający robi fsync za wszystkich (`sync_lock`), `mark_durable` publikuje commity
  (widoczne dla czytelników dopiero po fsync). 8 wątków: ~1000 commitów/s zamiast ~250.
  `set_visible` bierze wszystkie części stanu naraz, a `mark_durable` trzyma `sync_state` do końca publikacji (22i) – inaczej commit wraca, zanim jego wątek widzi własne zmiany.
- **Mniej czekania na fsync i kolejka do pisarza (0.11.0, 23i)**: WAL ma za ostatnią ramką zapas zer (`WalWriter::reserve`), więc **długość pliku `-wal` nie mówi, gdzie kończą się ramki**. `sync_to(.., gather)` czeka chwilę na commity innych; `gather` = false, gdy wołający trzyma pisarza.
  Pisarz leży w `WriterSlot`; kto czeka ponad `HANDOVER_WAIT`, dostaje go na wyłączność, najwyżej raz na `HANDOVER_GAP`. Zmianę w kolejce mierz też przy 32 wątkach w `sync=normal`, bo tam zła kolejka zwalnia 30 razy.
- **`synchronous_commit` (0.7.0, 19g)**: czekanie na fsync zależy od commitu (`WriteView::commit_as(wait)`, `Settings::waits_for_disk`), nie tylko od `SyncMode` bazy. Commit bez
  czekania od razu publikuje siebie i wcześniejsze commity innych, które jeszcze czekają. **Nowa droga commitu instrukcji SQL musi przekazać ustawienie sesji.**
- **Kolejność zapisów (nie zmieniać bez testów awarii!)**: checkpoint = fsync WAL → kopiowanie stron
  do pliku bazy → fsync bazy → reset WAL (z fsync). Zwykły commit nie dotyka pliku bazy. Wyjątek (17c): transakcja z co najmniej
  256 nowo przydzielonymi stronami (`DIRECT_WRITE_MIN`), bez archiwum PITR i bez stron wypchniętych wcześniej do WAL, zapisuje **tylko te nowe strony**
  raz do pliku bazy → fsync bazy → dopiero potem stare strony i nagłówek z flagą commit do WAL. Nowych stron nie widzi żaden snapshot, więc awaria
  przed commitem niczego nie psuje (test `direct_write_is_atomic_at_every_crash_point`).
- Odczyt strony przez pisarza: `dirty` → `pending` w WAL → jak czytelnik. Czytelnik: indeks wersji
  (≤ snapshot) → cache (strona, LSN) → ramka WAL albo plik bazy.
- Otwarcie: odtworzenie WAL w pamięci → od razu checkpoint. Nowa baza: nagłówek idzie przez WAL
  (utworzenie jest atomowe – awaria w trakcie = baza pusta, a nie uszkodzona).
- Checkpoint automatyczny, gdy WAL dorośnie do rozmiaru bazy, najmniej 16, najwyżej 128 MiB (`CHECKPOINT_FRAMES`, `checkpoint_frames`; 0.7.0, 19j), oraz przy `close()` i `Drop`. Baza
  w pamięci i archiwum PITR: zawsze 16 MiB (mniej RAM-u, częstsze segmenty). `F_BARRIERFSYNC` zamiast pełnego fsync zmierzone: tylko 5%, więc nie używamy.
- **Wyszukiwanie na stronie (0.7.0, 19j)**: `btree::compare_from` pomija bajty wspólne z oboma końcami zakresu wyszukiwania binarnego; działa tylko dla posortowanych kluczy.
- **Zgadywanie miejsca na stronie (20k, `btree::search_page`)**: dla 8-bajtowych kluczy (liczby, daty i czas w kluczu głównym) miejsce jest liczone z proporcji między pierwszym a ostatnim kluczem, potem
  najwyżej 3 próby i dzielenie na pół. Przy tekstach i kluczach indeksów szkodzi (zapis masowy −16%), więc nie rozszerzaj bez pełnego `jdbc/benchmark`.
- **UPDATE w zapisanym wierszu (20k, `SharedChange::patch`, `exec::patch_rows`, `codec::patch_row_into`)**: gdy nikt nie potrzebuje całego wiersza (bez CHECK, kluczy obcych, zmiany klucza i indeksów, do 64 kolumn), rozpakowywane są
  tylko kolumny z WHERE i SET, a reszta jest przepisywana jako bajty. To trzecia droga UPDATE obok `update` i `change`: **nowe sprawdzenie przy zapisie wiersza dopisz też w niej albo wyłącz ją w `shared_change`**
  (pilnuje `update_in_place_matches_the_full_rewrite`).
- **Krótkie klucze indeksów (0.7.0, 19k, `Index::compact`)**: wpis nie zawiera już gotowego klucza wiersza, tylko składniki – klucz wiersza składa `codec::index_target`. Klucz indeksu
  buduj zawsze przez `codec::push_part(.., ix, i)`, nigdy ręcznie. Flaga opisuje drzewo, które jest w pliku: zmieniaj ją tylko razem z budową indeksu od nowa.
- **`access::Estimates` (0.7.0, 19j)**: szacunki zakresów zapamiętane w `Cx` na czas zapytania (kilka pierwszych). Służą tylko do wyboru drogi, nigdy do wyniku.
- Nowo utworzony plik bazy/WAL: fsync katalogu (bez tego plik może zniknąć po awarii zasilania).
- **Testy awarii** (`crash_tests.rs`): deterministyczny scenariusz 40 transakcji (z rollbackami,
  dużymi wartościami i wypychaniem stron do WAL przy cache 8 stron) uruchamiany ~200 razy z awarią
  przy kolejnej operacji zapisu; symulowany dysk losowo gubi/zachowuje/rozdziera niezsynchronizowane
  zapisy. Sprawdzone mutacjami: brak fsync przy commicie, ignorowanie flagi commit, brak fsync WAL
  przed checkpointem i brak fsync bazy po checkpoincie – każda wykrywana.
- **Stały korzeń tabeli** (`Root::Fixed`): przy podziale treść korzenia idzie na nową stronę, przy
  kurczeniu jedyne dziecko wraca do korzenia. INSERT nigdy nie zmienia katalogu.
- **Pamięć schematu** ważna dla jednej `schema_version`. Transakcja po CREATE/DROP jej nie używa
  (`WriteView::schema_changed`), bo jej numer wersji po rollbacku może dostać ktoś inny.
- **SQL jak w PostgreSQL**: literał `'...'` ma typ z kontekstu; parametr ma typ swojej wartości
  (`Value::Null` – dowolny); każdy błąd SQL przerywa całą transakcję (25P02). Składnia znana
  PostgreSQL, a nieobsługiwana → `0A000`. Literał ułamkowy to `numeric`.
- `choose_access` tylko zawęża odczyt (klucz główny albo indeks: równość, IN, zakres); WHERE jest zawsze
  sprawdzany na wierszu. ORDER BY zgodny z kluczem głównym nie sortuje.
- **Szacowanie** (`BTree::estimate`): schodzi do obu brzegów zakresu i mnoży przez rozgałęzienie drzewa;
  małe zakresy wychodzą dokładnie. Indeks wygrywa, gdy wiersze × `LOOKUP_COST` (6; zmierzone 2–5×) < skan.
  Równość po całym kluczu głównym lub UNIQUE nie wymaga szacowania. JOIN i klucze obce szukają przez
  `equality_access` (bez szacowania).
- **Kolejność z drzewa** (`direction`): klucz indeksu + klucz główny, po kolumnach ustalonych przez `=`; `Scan` umie
  czytać od końca. Indeks bez warunku wchodzi w grę tylko dla ORDER BY; LIMIT zmniejsza koszt odczytu
  (zakładamy równy rozkład pasujących wierszy). Sortowanie z LIMIT trzyma w pamięci ~2 × LIMIT wierszy (min. 1000).
- **Pamięć planów** (`Parsed::plan`): jeden plan na tekst SQL, ważny dla wersji schematu, `search_path` i typów parametrów
  (`Bound::Param`). Tylko SELECT bez podzapytań, `now()`, sekwencji i `information_schema` (`NOT_REUSABLE` –
  **nowa funkcja zależna od chwili wykonania musi tam trafić**). Sposób dostępu jest wybierany przy każdym
  wykonaniu, więc plan się nie starzeje. Prosty INSERT, UPDATE i DELETE (18u) mają osobną pamięć (`Parsed::change`, `exec::change`): **zmianę w wykonaniu
  `exec::insert`/`update`/`delete` wprowadź też tam**. `InsertPlan` (od 23a) obejmuje `DEFAULT`, `IDENTITY` i `RETURNING`; sekwencje z planu zapisuje po instrukcji, a wyrażenie zależne od chwili wykrywa sonda `now` (wtedy bez pamięci). Pilnuje tego `tests/insert_plans.rs`.
- **Bez wspólnych liczników na drodze zapytania (18v)**: blokada albo `Arc` zmieniane przy każdym zapytaniu przez wszystkie wątki dławią odczyty. Dlatego
  uchwyty w `ffi` są w 64 częściach, wynik klonuje `Arc<Link>` połączenia (nie `Arc<Db>`), a częste instrukcje mają kopię z planem w każdej z 16 części wątków
  (`Shared::hot`, po 100 użyciach wspólnej, najwyżej 64 na część). Sąsiednie blokady rozdziela `cache::Padded`. Nowy wspólny stan na tej drodze: dziel na części.
- **Szukanie nazw bez alokacji (0.10.0, 22j)**: mapy w `catalog::Known` pytaj przez `&(schema, name) as &dyn NamePair`, nie przez nowy klucz `(String, String)`, bo robi to każda instrukcja. Zmienne wątku `enum_type`, `domain` i `seqmem` mają znacznik `USED`:
  dopóki wątek nie widział typu użytkownika ani sesji, nie są ruszane. Baza bez typów użytkownika nie bierze też blokady `known` (`Objects::no_types_version`). Nową zmienną wątku ustawianą co instrukcję zrób tak samo i zmierz.
- **Najczęstsza droga zapisu przed resztą (25f)**: `exec::execute_stmt` najpierw próbuje planu z pamięci (`shared_change`), a dopiero potem sprawdza DDL i woła `perform`, który ma ogromną ramkę stosu. Zmienne wątku czytane przy każdej instrukcji trzymaj razem w jednej (`rowlock::FLAGS`), bo każda osobna to ok. 1 ns.
- **Rzadkie instrukcje w `Transaction::execute` (23g3)**: nową instrukcję, którą wykonuje sama transakcja, dopisz do `Prepared::drives_transaction` i `Transaction::drive`, nie jako kolejny warunek w `execute` (drugi warunek zwolnił `UPDATE` po kluczu o 9%).
- **Przenoszenie kolumn (18v, `run::take`)**: gdy lista SELECT to same kolumny w rosnącej kolejności, wartości są przenoszone z wiersza, nie kopiowane.
- **Droga wartości do Javy (30g)**: `fetch_rows`, `JadeiteResultSet.readBatch` i gettery działają dla każdej wartości każdego wyniku. Rzadki przypadek zgłaszaj znacznikiem (`Reader.sawBlob`, `hasBlobs`), nie sprawdzaj go przy każdej wartości.
- **Krótka droga zwykłego zapytania (31a, `Query::is_plain`)**: rzadkie przypadki (`DISTINCT`, `WITH TIES`, blokady, funkcje zwracające wiersze, `EXPLAIN ANALYZE`) są rozstrzygane raz, na starcie. **Nowy krok w `Query::advance` musi trafić też do `is_plain`**, inaczej zwykłe zapytanie go pominie.
  Tak samo nowy typ dopisuj w `codec::Reader::other_value`, a nie w krótkim `value_with`. Pilnuje tego `plain_queries_match_the_general_path`.
- **Bufor odpowiedzi `ffi` (18v)** ma zawsze co najmniej `REPLY` (512) bajtów; `jd_free` liczy na to przy krótszych odpowiedziach. Od 20h bufory do 64 KiB
  wracają do puli wątku (`REPLIES`) i kolejne `reply` bierze je z powrotem – `jd_free` musi więc odtworzyć `Vec` o pojemności równej `len.max(REPLY)`.
- **Ostatni liść (18u, 20h)**: pisarz pamięta do 4 liści (`LeafMemos`: korzeń drzewa → liść, pozycja komórki, czy skrajnie prawy). `get_with` pamięta pozycję
  znalezionej komórki – nadpisanie/usunięcie świeżo czytanego wiersza nie szuka drugi raz (pozycja jest sprawdzana kluczem przed użyciem). Sekwencyjny INSERT
  dopisuje za ostatnim kluczem skrajnie prawego liścia bez schodzenia od korzenia; dla nieskrajnych liści nowy klucz z pamięci jest odrzucany porównaniem
  z pierwszym/ostatnim kluczem (należy do sąsiada → pełne zejście). Każda nowa operacja zmieniająca układ stron musi przejść przez `allocate`/`free`
  (kasują całą pamięć) albo wyczyścić `WriteView::leaf` sama.
- **UPDATE pomija indeksy niezależne od zmienianych kolumn** (`Index::depends_on`): nowa rzecz czytana przez wpis indeksu musi tam trafić.
- **Kolejność JOIN-ów**: zachłannie, zmiana tylko przy ≥ 2× mniejszym koszcie; `Join::output` przywraca
  pierwotny układ kolumn, więc reszta planu nic o zmianie nie wie.
- **Kolejność z JOIN-a (0.6.0, 18s)**: wynik JOIN-a (INNER/LEFT) ma kolejność pierwszej tabeli z lewej (`order::driver`), więc ORDER BY tylko z jej kolumn bierze
  kolejność z indeksu bez sortowania. Zmiana wykonania JOIN-a musi zachować tę kolejność (`State::keep_order` mówi o niej złączeniom; przelane na dysk układa wynik od nowa), a test musi porównywać wiersze po kolei, nie po posortowaniu. `reorder` dostaje `Wanted` i liczy koszt do LIMIT-u. Bez HNSW.
- **Tylko potrzebne kolumny (0.6.0, 18t)**: `State::prune` mówi każdej tabeli, które kolumny czyta zapytanie; reszta wiersza to NULL (`decode_columns`).
  **Nowe miejsce w planie, które czyta kolumny wiersza z FROM, musi trafić do `Query::prune` albo `State::prune`** – inaczej zobaczy NULL.
  Pilnuje tego `differential.rs` (tabela z ponad 64 kolumnami czyta zawsze wszystko); nowy rodzaj zapytania dopisz też tam.
- **Krótki zakres z JOIN-em (20i)**: `order::settled` pomija szukanie kolejności JOIN-ów, gdy pierwsza tabela daje kolejność z indeksu, LIMIT ≤ 100 i każda następna jest czytana po całym kluczu bez własnego warunku.
  `BTree::get_near` pamięta węzeł nad ostatnim liściem, więc kolejne wiersze z indeksu nie schodzą od korzenia (drzewo nie może się zmienić w trakcie, jak przy `Scan`); po dwóch chybieniach z rzędu próbuje coraz rzadziej (`Near`, 20l). Przy ostatnim kandydacie JOIN przenosi lewy
  wiersz zamiast go kopiować (`last` w `JoinState::next`; po odrzuceniu przez ON wiersz wraca na miejsce, bo potrzebuje go LEFT JOIN).
- **Pamięć wierszy w JOIN-ie (18t, `Memo`)**: wiersze znalezione po indeksie są pamiętane dla klucza (do 16 MiB), póki klucze się powtarzają.
- Pełny klucz UNIQUE czytany przez `get`, nie iterator (136 → 830 tys./s).
- Grupowanie: wyrażenia są analizowane normalnie, potem `Bound::over_groups` zamienia klucze i agregaty
  na kolumny wiersza grupy.
- **Klucze obce**: sprawdzane na końcu instrukcji, po kaskadach (`RESTRICT` od razu). Klucz obcy jest zapisany
  w tabeli wskazującej; odwrotną listę (`Objects::referrers`) liczy się raz na wersję schematu.
  Bez indeksu na kolumnie wskazującej kaskada robi jeden pełny skan na instrukcję. Typy obu stron
  muszą być tego samego rodzaju (INT–BIGINT, TEXT–VARCHAR); inne porównywalne → `0A000`.
- **ALTER TABLE**: sam opis zmieniają nazwy, DEFAULT, NOT NULL, kolumna bez wartości domyślnej i dłuższy
  VARCHAR; reszta przepisuje tabelę. Zmiana nazwy kolumny poprawia też teksty CHECK.
  `ALTER SEQUENCE` i zmiana typu kolumny IDENTITY dają sekwencji nowy numer (rollback = stary stan).
- `information_schema`: nazwa bazy to `jadeite`, schematy z katalogu `[9]` (domyślnie `public` + `information_schema`); bez wierszy NOT NULL w `table_constraints`,
  a tabele systemowe są w `tables` i `columns` (0.14.0, 26b), ale nie w `views` ani `schemata`; `column_default` to tekst z SQL (PostgreSQL dopisuje rzutowania).
- **JOIN**: lewa strona wiersz po wierszu; prawa przez klucz główny lub indeks (`lookup`, tylko INNER/LEFT),
  a gdy się nie da – cała w pamięci z tablicą skrótów (bez równości: pętla po wszystkich). Kandydaci są zawsze
  sprawdzani całym warunkiem ON. `bucket` musi dawać ten sam skrót równym wartościom różnych typów.
  Warunków nie wolno spychać pod stronę uzupełnianą NULL-ami (`add_filter`; pilnuje tego test losowy).
- **Podzapytania**: niezależne od wiersza liczone raz (`Subquery::cache`); zależne – kolumny zewnętrzne
  stają się stałymi (`plan_for`), więc działają klucze i indeksy. W zmianach danych wszystko jest liczone
  przed pierwszym zapisem (podzapytanie widzi stan sprzed instrukcji).
- **Szyfrowanie** (decyzje właściciela, grudzień 2026: opcjonalne, hasło chroni klucz, nie dane): kod drzewa i cache widzą
  zwykłe strony, szyfruje dopiero `Layout` przy zapisie do WAL i odczycie. Checkpoint i odtwarzanie przepisują zaszyfrowane
  bajty z WAL bez hasła. Blok klucza idzie przez WAL jako strona `KEY_PAGE`, więc utworzenie bazy i zmiana hasła są atomowe.
  Każdy zapis ma nowy losowy nonce. Podpis obejmuje numer strony; **nie** wykrywa podłożenia starszej wersji tej samej strony.
  Widać rozmiar pliku, numery zapisywanych stron w WAL. Argon2id: 64 MiB × 3 (w testach jednostkowych minimum).
- **Zapytania złożone** to zwykły SELECT czytający z jednego węzła (`NodeKind::Set`/`Recursive`/`Cte`), więc ORDER BY i LIMIT
  nie mają osobnego kodu. Taki sam UNION lub EXCEPT w łańcuchu jest jednym płaskim węzłem; INTERSECT – zagnieżdżony.
- **WITH**: użyte raz działa jak podzapytanie w FROM; użyte wiele razy, rekurencyjne lub z losowością jest liczone raz,
  i tylko tyle, ile ktoś przeczyta (nieskończona rekurencja z LIMIT działa). Wynik siedzi w planie (`Cte::rows`), dlatego
  `with` jest w `NOT_REUSABLE`. Łańcuch WITH ma limit wysokości (`MAX_CHAIN`, ochrona stosu).
- **Warunki wchodzą do podzapytań w FROM** i WITH użytych raz, gdy w środku nie ma grupowania, okien ani LIMIT (`accepts_filter`).
- **Okna** liczone po HAVING, przed DISTINCT i ORDER BY; wszystkie wiersze w pamięci, jedno sortowanie na podział. Agregat jest
  przesuwany (dodaj nowe, odejmij stare); min/max, NUMERIC i DOUBLE przy ruchomym początku ramki liczone są od nowa.
- **`btree::Scan`** = pozycja iteratora bez źródła stron; dzięki temu wiele skanów dzieli jedną transakcję.
- **JSON** (decyzje właściciela, grudzień 2026: oba typy, `Value::Jsonb(Jsonb)` i `Value::Json(Json)`): `jsonb` porównuje się
  jak w PostgreSQL (`compare` = porównanie kluczy z `top_key`; na górze pusta tablica jest mniejsza od `null`, klucze obiektu
  w kolejności zapisu). `json` nie ma równości ani kolejności: ORDER BY, GROUP BY, DISTINCT, UNION, okna i `count(DISTINCT)`
  dają 42883 (`DataType::require`), klucz i indeks – 42704 (`no_btree`). Operatory mają moc `bp::OTHER` (jak w PostgreSQL:
  `j->'a' = 'x'` to `(j->'a') = 'x'`). Ścieżki i listy kluczy (`#>`, `#>>`, `?|`, `?&`, `#-`, `- text[]`, `jsonb_set`/`insert`)
  przyjmują dowolne wyrażenie `text[]` (0.3.0 krok 2b). `jsonb_agg` bierze też NULL (jako `null`), oba agregaty nie są przesuwne w oknach
  (liczone od nowa). `json_agg` i `json_object_agg` doszły w 0.8.0 (20a).
- **Funkcje w FROM** (`NodeKind::Function`): argumenty wiąże się w `leaves` z tabelami stojącymi wcześniej (jak w PostgreSQL
  zawsze LATERAL). Gdy czytają kolumny, funkcja musi być prawą stroną INNER/LEFT JOIN-a, którego lewa strona zawiera te
  tabele (`plan::lateral` przenumerowuje kolumny na lewy wiersz, `FuncScan::lateral = true`); RIGHT/FULL → 42P10, odwołanie
  spoza tego JOIN-a → `0A000`. Złączenie LATERAL (`Join::lateral`) liczy funkcję dla każdego lewego wiersza (`Candidates::Function`),
  nigdy nie trafia do tablicy skrótów i nie bierze udziału w zmianie kolejności JOIN-ów (`order::flatten`). Wiersze powstają po
  jednym (`Scan::next`), więc `LIMIT` przerywa liczenie. Szacunek wierszy funkcji = `UNKNOWN_ROWS`.
- **Indeksy na wyrażeniach i częściowe** (8b3): część klucza to kolumna albo wyrażenie (tylko funkcje niezmienne – `now()`,
  sekwencje i `gen_random_uuid()` → 42P17; podzapytanie → `0A000`; wynik `json` → 42704). Planer dopasowuje warunki
  zapytania do części strukturalnie (`Bound ==`, `access::is_part`), więc `lower(email) = $1` trafia w indeks. Indeks częściowy
  wchodzi w grę tylko, gdy każdy człon jego WHERE wynika z członu WHERE zapytania (`usable`/`implies`: ten sam człon, `=`/`<>`
  z zamienionymi stronami, `x IS NOT NULL` z porównania, IN, BETWEEN, LIKE, `IS TRUE`; od 22f także mocniejsze porównanie z inną stałą, `follows`). `Index::columns` jest niepuste tylko dla
  indeksu „zwykłego” (same kolumny, bez WHERE) – tylko taki może być ograniczeniem UNIQUE i celem klucza obcego. Błąd wyrażenia
  przy zapisie wiersza (np. dzielenie przez 0) przerywa instrukcję, jak w PostgreSQL. `DROP COLUMN` usuwa indeksy używające
  kolumny także w wyrażeniu lub warunku; `RENAME COLUMN` poprawia ich teksty.
- **Sterownik JDBC (9a)** – decyzje właściciela (grudzień 2026): adres w stylu H2 `jdbc:jadeite:<ścieżka>;klucz=wartość`
  (klucze bez względu na wielkość liter: `password`, `sync`, `busyTimeout`, `cachePages`, `compression`; nieznany klucz w adresie
  → 08001, w `Properties` pomijany – Spring podaje `user`), pakiet `io.github.ashkanpotasu.jadeite`, wyniki strumieniowo.
  Połączenia do jednego pliku w procesie dzielą jedno `Db` (rejestr w `ffi/src/conn.rs`; ustawienia poza hasłem bierze pierwsze
  połączenie, hasło musi się zgadzać → 28P01); ostatnie zamknięte połączenie lub wynik zamyka plik pod blokadą rejestru (inaczej
  ponowne otwarcie mogłoby trafić na jeszcze zablokowany plik) – także gdy ostatnie odwołanie puszcza wywołanie z innego wątku, bo uchwyt
  zamknięto w jego trakcie, np. w czasie `backupTo` (`Shared` w `ffi/src/lib.rs`: każde pożyczenie uchwytu oddaje go przez `conn::release`). Transakcje: autocommit = każda instrukcja osobno; READ COMMITTED
  (domyślnie) = odczyty na świeżym snapshocie, pisarz dopiero przy pierwszej zmianie (`StatementInfo::writes` z `Db::describe`);
  SERIALIZABLE/REPEATABLE READ = pisarz od pierwszej instrukcji (także od `SAVEPOINT`), a z `setReadOnly(true)` jeden snapshot na transakcję (wyniki
  zbierane w pamięci); po błędzie 25P02 aż do rollback, `commit` po błędzie wycofuje i zgłasza 25P02. Wynik czytany w autocommit
  i READ COMMITTED idzie porcjami (domyślnie 256 wierszy albo 1 MiB, `setFetchSize`), w transakcji piszącej jest liczony od razu
  (`tx.query`). Mały wynik mieści się w odpowiedzi na `jd_execute` (jedno wywołanie). Zgubione połączenia i wyniki zamyka `Cleaner`.
  Wszystkie typy rdzenia trzymane przez uchwyty są `Send` (sprawdzane przy kompilacji w `lib.rs`) – pula połączeń przekazuje
  połączenie między wątkami, także wirtualnymi (dlatego błąd idzie w odpowiedzi, nie przez zmienną wątku jak w SQLite).
  `getString` daje tekst jak PostgreSQL (boolean `t`/`f` jak pgjdbc; test porównuje z `::text`), `getObject` – typy jak pgjdbc
  (smallint → Integer, json → String). Klucze generowane: dopisanie `RETURNING` do INSERT/UPDATE/DELETE (jak pgjdbc).
- **Java 17+ (0.7.0, 19h)**: sterownik i jego testy są kompilowane z `release 17`, więc bez `switch` po typie, `_`, `getFirst()` i wątków wirtualnych; tylko `src/main/java22` i benchmark
  mają 22. Budowanie wymaga JDK 22+, testy na starszej: `./mvnw test -Djvm=<java 17>`. **Nowa funkcja natywna** = numer w `jd_call` i w `Native.java` (nic w `FfmCalls`/`JniCalls`). Nazwy klasy
  `JniCalls`, jej pakietu i metod są częścią nazw w `ffi/src/jni.rs`. Liczbę zmiennoprzecinkową zamieniaj na tekst przez `Floats.text`, nigdy przez `Double.toString`/`Float.toString`.
- **`TRUNCATE` (0.2.0)**: jak w PostgreSQL (`ONLY`, `*`, `RESTART`/`CONTINUE IDENTITY`, `CASCADE`/`RESTRICT`), bez zmiany formatu.
  Czyści drzewa jak `DELETE` bez `WHERE` (`BTree::clear`, `clear_index_storage`), bez akcji `ON DELETE`; tabela wskazywana przez tabelę
  spoza listy → `0A000` z detalem `Table "x" references "y".`, z `CASCADE` lista rośnie aż do domknięcia. `RESTART IDENTITY` = `ALTER SEQUENCE
  RESTART` sekwencji kolumn (`Column::sequence`), w transakcji (rollback przywraca). Wynik: 0 wierszy (JDBC `executeUpdate` = 0, jak pgjdbc).
- **Widoki (0.2.0, format 18)** – decyzje właściciela (grudzień 2026): **zależności jak w PostgreSQL** (wariant „A”: widok wiązany przy
  `CREATE VIEW`, `SELECT *` rozwinięte na stałą listę kolumn, w pliku zapisane zależności od tabel i kolumn; `DROP TABLE`/`DROP COLUMN`
  z zależnym widokiem → 2BP01, z `CASCADE` znika też widok; `RENAME` tabeli lub kolumny poprawia tekst widoku; `ALTER COLUMN TYPE` kolumny
  używanej przez widok → błąd; format 18) – wariant „tekst sprawdzany przy użyciu” odrzucony, bo migracja przechodząca na Jadeite padałaby na
  PostgreSQL. **Zapis przez widok od razu** (proste widoki jak w PostgreSQL, z `WITH [LOCAL | CASCADED] CHECK OPTION`) i **widoki
  zmaterializowane razem ze zwykłymi** (`CREATE MATERIALIZED VIEW`, `REFRESH MATERIALIZED VIEW`). Kroki: 1 zwykłe widoki ✅,
  2 zapis przez widoki + `CHECK OPTION` ✅, 3 widoki zmaterializowane ✅.
  Krok 1: przy `CREATE VIEW` zapytanie jest planowane z `Recorder`em (w `expr::Session`, `Lookup::recorder()`), który zbiera pozycje
  w tekście; `view::normalize` rozwija `*` (tylko gwiazdki, które naprawdę są w tekście – planer dodaje własne nad UNION) i dopisuje
  kwalifikator do kolumn tabel, potem tekst jest planowany drugi raz i typy porównane. Widok w FROM: `plan::Context::table` szuka tabeli,
  przy 42P01 widoku, i planuje go jak podzapytanie (bez dostępu do zewnętrznych kolumn i WITH, `level + 1`, głębokość ≤ 32 → 54001, typy
  ≠ zapisane → XX000). Plan z widokiem niezdatnym do pamięci planów (`View::reusable`) nie trafia do niej (`Session::volatile`).
  `RENAME` tabeli/kolumny planuje zależne widoki z `Recorder`em i podmienia tokeny po pozycjach (`view::apply` – złe pozycje → XX000, nie
  panika). Element listy SELECT bez aliasu, którego nazwa pochodzi od zmienianej kolumny, dostaje na końcu `AS stara` (`Recorder::items`,
  koniec elementu z `SelectItem::Expr::end`) – jak `t.nowa AS stara` w PostgreSQL; także w podzapytaniach i WITH, bo inaczej zmieniłaby się
  nazwa kolumny czytanej wyżej. Kolumna użyta w `JOIN ... USING` (`ColumnRef::in_using`) zachowuje w widoku starą nazwę przez listę aliasów (0.14.0).
  Krok 2 (zapis): jak przepisanie w PostgreSQL – `view::writable` sprowadza widok (rekurencyjnie, przez widoki pod nim) do tabeli bazowej
  (`Writable`): zapytanie widoku wiązane z kolumnami relacji w FROM (`bind_level`, powody „not automatically updatable” w kolejności
  PostgreSQL, błąd 55000 z detalem), kolumna widoku → miejsce w „wierszu rozszerzonym” = wiersz tabeli + kolumny liczone kolejnych widoków
  (tylko miejsce < liczby kolumn tabeli można zmieniać; inaczej `cannot insert into column ... of view ...` z nazwą widoku, w którym kolumna
  jest liczona). Wyrażenia instrukcji wiąże się z kolumnami widoku (`shape`), potem `remap`. Warunki widoków + WHERE dzielone na część nad
  kolumnami tabeli (indeksy, `matching`) i resztę na wierszu rozszerzonym. `CHECK OPTION` jak `rewriteTargetView`: warunek widoku sprawdzany,
  gdy widok ma opcję albo leży pod CASCADED; kolejność od najgłębszego; po zapisie wiersza (po ograniczeniach tabeli) → 44000 z
  `Failing row contains` (wiersz tabeli); UPDATE sprawdza po `update_rows`. W katalogu bajt flag opisu (1 LOCAL, 2 CASCADED) – format 18 bez
  zmiany numeru (nie był wydany). `CREATE VIEW ... WITH CHECK OPTION` sprawdza tylko swój poziom (jak PostgreSQL). `information_schema`:
  `view::updatability` (wiązanie przez `Session` z pustym `Objects`; blokada `BINDING` w `system.rs` przed rekurencją przez podzapytanie
  do `information_schema`). `information_schema.views.view_definition` = nasz tekst, nie `pg_get_viewdef`.
  Liquibase czyta tekst widoku z `pg_views` dla całej rodziny PostgreSQL – podmienione `JadeiteViewDefinitionGenerator`em
  (`information_schema.views`); Flyway `clean` usuwa najpierw widoki (`DROP VIEW IF EXISTS ... CASCADE`).
  Krok 3 (widoki zmaterializowane; decyzje właściciela: metadane jak PostgreSQL + pgjdbc, `CONCURRENTLY` przyjmowane z regułami PostgreSQL):
  dwa wpisy w katalogu (tabela z danymi i indeksami + widok z tekstem i zależnościami), więc zależności, `CASCADE`, `RENAME` i zmiana typu
  działają jak dla widoku, a SELECT czyta tabelę (planer znajduje ją pierwszą). Tworzenie: wiązanie jak `CREATE VIEW` (`Recorder`, `normalize`),
  potem `catalog::create` i wiersze zapytania (`WITH NO DATA` – bez). `REFRESH`: zapytanie liczone w całości, potem `exec::replace_rows`
  (czyści drzewo i indeksy, wstawia z ukrytymi numerami od 1); `save_table` tylko przy zmianie „ma dane”, więc zwykły REFRESH nie unieważnia
  pamięci planów. `CONCURRENTLY` (jak w PostgreSQL po kolei): bez danych → `0A000`, z `WITH NO DATA` → 42601, powtórzone wiersze bez NULL-i →
  21000 (`Row: (...)` jak tekst rekordu), brak indeksu unikalnego na samych kolumnach bez WHERE → 55000 z podpowiedzią; wynik jak zwykły REFRESH
  (jeden pisarz – czytelnicy i tak nie czekają). Odczyt bez danych → 55000 (`plan::Context::table`, poza planowaniem z `Recorder`em – widok
  na niewypełnionym wolno utworzyć). Zmiany danych → 42809 `cannot change materialized view`, `TRUNCATE`/inne `ALTER TABLE` → `"m" is not a
  table`, `DROP TABLE`/`DROP VIEW`/`DROP MATERIALIZED VIEW` na złym rodzaju → 42809 z podpowiedzią jak w PostgreSQL, klucz obcy do niego → 42809;
  `ALTER TABLE`/`ALTER MATERIALIZED VIEW ... RENAME` → `ddl::alter_matview` (tabela jak zwykła, potem wpis widoku). Widok zwykły na
  zmaterializowanym nie przyjmuje zapisu (jak w PostgreSQL). `information_schema` jak w PostgreSQL bez widoków zmaterializowanych (także
  jako zależności w `view_*_usage`); sterownik JDBC wysyła zapytania `DatabaseMetaData` z flagą katalogu (`jd_execute`, protokół 10 →
  `jadeite::catalog_scope`, ukryte), a wtedy `tables` (`MATERIALIZED VIEW`) i `columns` je pokazują – `getTables`/`getTableTypes`/`getColumns`
  jak w pgjdbc. Flyway `clean` usuwa je najpierw (lista z `getTables`). Liquibase `dropAll` ich nie usuwa (czyta tylko typ `VIEW`; z PostgreSQL tak samo) –
  znikają tylko przez `CASCADE` tabeli, którą czytają.
- **Podpowiedzi w błędach (0.2.0)** – decyzja właściciela (grudzień 2026): pole `SqlError::hint` (`HINT` z PostgreSQL), `SqlError` ma
  `#[non_exhaustive]` (kolejne pola nie łamią API; poza crate'em błąd tworzy `SqlError::new`), w protokole z Javą po szczegółach (protokół 9),
  w JDBC w treści wyjątku po `Detail:` jako `Hint:` (jak pgjdbc). `Display` błędu w Ruście podpowiedzi nie pokazuje. Wpisane: 42883 (funkcje
  i operatory, `error::no_match` – każdy nowy błąd „function/operator does not exist” ma iść przez nią), 2BP01 (`ddl::CASCADE_HINT`, przy
  indeksie ograniczenia „You can drop constraint ...”), `DROP TABLE` widoku / `DROP VIEW` tabeli, widoki bez zapisu i `WITH CHECK OPTION`.
  **Reszta podpowiedzi PostgreSQL – do dopisania w późniejszym terminie** (przy okazji zmian w danym miejscu; tekst trzeba sprawdzić
  z PostgreSQL, np. w zadaniu CI `postgres`). Zasada: podpowiedź tylko tam, gdzie daje ją PostgreSQL, i z tym samym tekstem.
- **Savepointy (0.2.0)** – decyzja właściciela: SQL + metody `Transaction::savepoint/rollback_to/release`. Bez zmiany formatu pliku
  i WAL: savepoint wypycha brudne strony pisarza do WAL (bez flagi commit) i zapamiętuje `pager::Mark` = pozycja WAL (`WalMark`: koniec,
  suma łańcuchowa, mapa `pending`) + nagłówek; `rollback_to` czyści `dirty` i cofa koniec WAL (LSN nie wraca – rośnie dalej). Cofnięcie
  końca WAL jest konieczne: porzucone ramki nie mogą znaleźć się przed późniejszą ramką commitu (mutację bez cofania wykrywają testy awarii –
  scenariusz ma savepoint w co trzeciej transakcji). Semantyka PostgreSQL: `ROLLBACK TO` zostawia savepoint i usuwa późniejsze, `RELEASE`
  usuwa go z późniejszymi, powtórzona nazwa – wygrywa najnowsza, nieznana → 3B001, poza transakcją → 25P01; po błędzie transakcja z savepointami
  nie jest wycofywana (`failed`), dozwolone tylko `ROLLBACK TO` (reszta → 25P02), `commit` wycofuje. `SET`/`SET LOCAL` po savepoincie
  cofane razem z nim (`ScopeMark`, w JDBC `SettingsMark`). `StatementInfo` ma pole `savepoint` (nie jest już `Copy`). JDBC: savepointy
  połączenia mają w rdzeniu nazwy `jdbc N`; w READ COMMITTED savepoint sprzed pierwszego zapisu nie ma odpowiednika w rdzeniu, więc powrót
  do niego porzuca pisarza. W SERIALIZABLE `SAVEPOINT` jako pierwsza instrukcja bierze pisarza – powrót do savepointu sprzed pisarza
  zwalniał blokadę bazy w środku transakcji i pozwalał na zgubioną aktualizację (znalezione w audycie). Połączenie z savepointami jest
  w transakcji: zmiana izolacji albo trybu tylko do odczytu → 25001 (jak pgjdbc, które wysyła `BEGIN` przed `SAVEPOINT`). `JadeiteSavepoint` bez nazwy = `jdbc_savepoint_<id>`. Spring `PROPAGATION_NESTED` działa z
  `JdbcTransactionManager`; `JpaTransactionManager` go nie obsługuje (ograniczenie Springa dla każdej bazy).
- **Baza w pamięci (0.2.0)** – decyzje właściciela (grudzień 2026): adres jak w H2 – `jdbc:jadeite:mem:nazwa` (wspólna dla połączeń
  w procesie, rejestr `ffi/src/conn.rs` z kluczem `Key::Memory`) i `jdbc:jadeite:mem:` (prywatna, poza rejestrem); znika z ostatnim
  połączeniem, `;keepAlive=true` trzyma ją do końca procesu albo do `JadeiteConnection.stopKeepAlive()` (0.6.0, decyzja właściciela: metoda,
  nie SQL `SHUTDOWN`; otwarte połączenia działają dalej, baza znika z ostatnim; plik i `mem:` bez nazwy → 22023) (rejestr trzyma wtedy `Arc`, drugie połączenie z `keepAlive` może to włączyć
  później); `password`/`walArchive` przy `mem:` i `keepAlive` przy pliku lub `mem:` bez nazwy → 22023. W Ruście `Db::memory()` /
  `memory_with` (bez nazw – współdzielenie przez `Arc`). Cała reszta (WAL, MVCC, checkpoint, `backup_to`) bez zmian, tylko `Storage`
  to `MemStorage`; `HibernateDdlTest` w `spring-test` działa na `jdbc:jadeite:mem:hibernate` (typowy zamiennik `jdbc:h2:mem:`).
- **Platformy i wydanie (9c)** – decyzje (grudzień 2026, potwierdzone pierwszym wydaniem 0.1.0): 8 bibliotek
  w jednym JAR-ze, katalogi `native/<platforma>/` jak w `Native.platform()` (`linux-musl-*` gdy istnieje `/lib/ld-musl-*`); Linux glibc
  ≥ 2.28 (obraz `manylinux_2_28`), macOS ≥ 11, biblioteki bez symboli (`CARGO_PROFILE_RELEASE_STRIP` tylko w CI). Maven przez wrapper
  (`jdbc/mvnw`, suma SHA-256 dystrybucji). `-Djadeite.native.dir=<katalog>` (profil `prebuilt-native`) bierze gotowe biblioteki
  zamiast cargo. Wydanie: profil `release` (źródła, javadoc z `doclint all,-missing`, GPG z `MAVEN_GPG_PASSPHRASE`,
  `central-publishing-maven-plugin` z `autoPublish=false` – publikację w portalu zatwierdza człowiek), wersja z tagu przez
  `versions:set`, w repozytorium zostaje `-SNAPSHOT` (po wydaniu podbijana do następnej; crate-y mają ją bez `-SNAPSHOT`). Wersję w `DatabaseMetaData` i `Driver`
  daje `Version.java` z `version.properties` (`src/main/resources-filtered`, filtrowany `${project.version}`), nie stałe w kodzie. Na Windowsie załadowanej biblioteki nie da się usunąć przy wyjściu, więc
  `Native` sprząta stare kopie `jadeite-*` w katalogu tymczasowym (starsze niż godzina). Repozytorium publiczne (decyzja właściciela,
  grudzień 2026): prywatne miało limit 2000 minut Actions miesięcznie (Windows ×2, macOS ×10 – pełny przebieg ~200–250 minut).
  GitHubowi bywa brak maszyn macOS arm64 („capacity constraints”, zadanie anulowane po 15 min) – wtedy ponowić; testy Javy
  innych systemów i tak ruszają (`if: !cancelled()`), wydanie wymaga kompletu bibliotek.
  Lekcje z pierwszego wydania (0.1.0, grudzień 2026): biblioteki macOS budowane na maszynie Intel (`macos-15-intel`, arm64 krzyżowo) –
  zadanie na arm64 dwa razy anulowano bez maszyny; podpis GPG w CI wymaga `--pinentry-mode loopback` w `maven-gpg-plugin` (bez tego
  „No pinentry”, choć lokalnie działało); zadanie `release` najpierw sprawdza sekrety i robi próbny podpis (czytelny błąd zamiast „No pinentry”
  w środku `mvn deploy`). Tag można przesunąć, dopóki wydanie nie jest opublikowane w portalu; po „Publish” wersja jest na zawsze
  (warunki Sonatype), poprawka = nowa wersja. Po synchronizacji z Central (do ~1 h) artefakt jest w `repo1.maven.org`.
- **Hibernate i Flyway (9b)** – decyzja właściciela (grudzień 2026): integracja **w JAR-ze sterownika**, wykrywana przez ServiceLoader,
  Hibernate i Flyway jako zależności `provided` (kto ich nie używa, nie potrzebuje ich klas). Dialekt i wtyczka Flyway mają działać też ze Spring Boot 3 (Hibernate 6.6,
  Flyway 11, Liquibase 4): pilnuje tego `./mvnw test -Dboot3` (krok CI), więc **nie używaj w nich klas, których nie ma w starszej wersji albo które zmieniły pakiet**. Kompilacja z najnowszymi (Hibernate 7.4.18,
  Flyway 13.15), test akceptacyjny z wersjami Spring Boot 4.2 (7.4.15, 12.11) – używane API jest takie samo. `DatabaseMetaData` to
  zapytania do `information_schema` (TABLE_CAT = NULL jak w pgjdbc, katalog `jadeite`); kody typów jak w `ResultSetMetaData`
  (timestamptz = `TIMESTAMP_WITH_TIMEZONE`), Hibernate porównuje przy `validate` kod albo początek nazwy (`varchar(1)` ↔ `varchar`).
  `JadeiteDialect` = `PostgreSQLDialect(16)` + różnice: `@Lob` → `text`/`bytea` z wiązaniem `MATERIALIZED` (`getBytes`/`getString`),
  bez `set client_min_messages` przed DROP (od 9b+ `Float` to `float4`, `char` to `char(1)` – jak w PostgreSQL). Flyway: **jedno połączenie** (`useSingleConnection`, jak SQLite – przy dwóch blokada tabeli
  historii i migracja czekałyby na siebie), blokada = `UPDATE historia ... WHERE false` (czyni transakcję pisarzem; test z dwoma
  równoległymi `migrate` wykrywa jej brak), DDL w transakcji, `clean` usuwa tabele w kolejności kluczy obcych i sekwencje.
  Flyway podaje nazwę bazy z wersją („Jadeite 0.1”), więc `handlesDatabaseProductNameAndVersion` sprawdza początek.
  Flyway 8.0 (Spring Boot 2.6, od 0.8.0, 20g) wymaga dodatkowo `doQuote` (od 8.5 klasa bazowa cytuje sama); pilnuje tego krok CI
  `Flyway 8.0` (`-Dboot2 -Dflyway8.version=8.0.5 -Dtest=FlywayTest`).
  Spring Boot zgaduje sterownik tylko dla baz ze swojej listy, więc od 0.9.0 (21b) podpowiada go `springboot/JadeiteDriverDefault` (`META-INF/spring.factories`): ostatnie źródło
  ustawień, liczone dopiero przy pytaniu. Nie `EnvironmentPostProcessor` (inny pakiet w Boot 4), a środowiska nie wolno podać jako `source` (Boot wchodzi do niego bez końca).
  Aplikacje testowe celowo nie podają `driver-class-name`. HikariCP zamyka połączenie po SQLSTATE `0A000` (jak przy PostgreSQL).
- **Spring Boot 2.7 (0.7.0, 19i)**: `src/main/hibernate5` kompiluje osobno antrun z Hibernate 5.6 (te same nazwy klas co w 7), więc reszta sterownika zna ten dialekt tylko z nazwy; zmianę w `JadeiteDialect`
  powtórz w `JadeiteHibernate5Dialect`, jeśli ma tam sens. Metody wtyczek potrzebne tylko starym wersjom są bez `@Override` – nie usuwać. Sprawdza to `spring2-test` (strefa JVM Europe/Warsaw)
  i `./mvnw test -Dboot2 -pl driver`.
- **Parametry bez typu (0.7.0, 19i)**: `setTimestamp`, `setDate` i `setObject(x, Types.OTHER)` nie mają własnego typu, jak w pgjdbc. `Conn::settle` pyta opis instrukcji o typ miejsca
  (`Open::settle`): w `timestamptz` chwila, gdzie indziej czas lokalny JVM; tekst czytany jak literał. Typy ostatniej instrukcji pamięta połączenie (`Settled`), ważne dla wersji schematu.
- **Kilka instrukcji w jednym tekście JDBC (0.10.0, 22h, `JadeiteStatement.runAll`)**: rdzeń wykonuje zawsze jedną, tekst dzieli sterownik (`SqlText.split`). W autocommit mają wspólną transakcję, wyniki czekają w `pending`. Nowa droga wykonania w `JadeiteStatement` musi iść
  przez `runText`, `singleResult` albo `singleCount`, a nowa droga wsadu oddać klucze wszystkich wierszy (`runBatch`).
- **Nowsze wersje bibliotek (22h)**: Hibernate 8 przeniósł część klas, więc w kodzie dialektu nie używaj `SqlAppender` (`DurationJdbcType` omija go przez `Proxy`). Dialekt Spring Data JDBC (`springdata/JadeiteDialectProvider`) jest wpisany w `spring.factories`, od wersji 3.5.
- **Liquibase 4 (0.7.0, 19e)**: osobna klasa `JadeiteLiquibase4Database` (podklasa `PostgresDatabase`), bo tylko tak Liquibase 4 włącza składnię PostgreSQL. Wspólne rzeczy trzymaj
  w `Support`, zmianę w `JadeiteDatabase` powtórz w niej. Zapytania Liquibase o `pg_catalog` zamienia `CatalogQueries` (rozpoznaje je po początku tekstu; nowa wersja Liquibase 4
  może go zmienić – sprawdź `-Dboot3 -Dliquibase4.version=...`). `JadeiteServiceLocator` działa tylko w Liquibase 4.
- **Liquibase (9d)** – decyzje (grudzień 2026): wtyczka w JAR-ze sterownika jak Flyway, `liquibase-core` jako `provided` (Liquibase 5
  ma licencję FSL, nie Apache – nie dołączamy go; kompilacja z 5.0.5, Spring Boot 4.2 daje 5.0.4). `JadeiteDatabase` dziedziczy po
  `AbstractPostgresDatabase` (składnia SQL rodziny PostgreSQL), **nie** po `PostgresDatabase` – dla niej Liquibase czyta schemat z `pg_class`,
  `pg_index`, `pg_sequence`, pyta o `pg_settings`; Jadeite tego nie udaje (zasada „nie klon”). Schemat idzie przez
  `DatabaseMetaData`. Miejsca, gdzie Liquibase i tak pyta `pg_catalog` dla całej rodziny, są podmienione: sekwencje
  (`JadeiteSequenceSnapshotGenerator`, priorytet + `replaces`, z `information_schema.sequences`), warunek `columnExists`
  (`JadeiteColumnExistsPrecondition`, rejestrowany w bloku `static` `JadeiteDatabase` – fabryka warunków nie ma priorytetów, ostatnia
  rejestracja wygrywa; dla innych baz woła oryginał). Typy: `BLOB` → `bytea` (Liquibase dla PostgreSQL daje `oid`), `UUID` bez sprawdzania
  wersji, `useSerialDatatypes = false` (zawsze IDENTITY), `CREATE INDEX` bez schematu przed nazwą indeksu. `commit()` połyka 25P02: pgjdbc
  przy COMMIT po błędzie po cichu wycofuje, a Liquibase (`updateSql` na pustej bazie) liczy na to. Wersji PostgreSQL nie udajemy –
  podanie 16 włączało zapytania o partycje w `pg_class`. Indeksy dla `indexExists`/`dropAll`: `getIndexInfo` z `jd_indexes` (decyzja
  właściciela: ukryte wywołanie, nie widok SQL – `information_schema` nie ma indeksów, a `pg_indexes` byłby nowym publicznym API).
  Ostrzeżenie „Failed to release change log lock” po `dropAll` jest normalne (Liquibase usuwa też tabelę blokady).
- **`INTERVAL` (9e)** – decyzje właściciela (grudzień 2026): zapis **jak w PostgreSQL** – miesiące i32, dni i32, mikrosekundy
  i64 osobno (`1 month` ≠ `30 days` przy dodawaniu do dat; porównanie przez sprowadzenie do mikrosekund: miesiąc = 30 dni, dzień = 24 h);
  tekst: wyjście w domyślnym stylu PostgreSQL (`1 year 2 mons 3 days 04:05:06`), wejście w tym stylu, słowami (`3 days`, `ago`, `week`),
  `HH:MM:SS` i ISO 8601 (`P1Y2M3DT4H`) – bez stylu SQL-standard i `IntervalStyle`; JDBC: `getString`/`getObject` → tekst jak w PostgreSQL,
  `getObject(.., Duration.class / Period.class)` i `setObject(Duration / Period)` – bez publicznej klasy w stylu `PGInterval`;
  Hibernate: `Duration` → kolumna `interval second(6)` jak w `PostgreSQLDialect`.
  Wykonanie: działania jak w PostgreSQL (`timestamp + interval` najpierw miesiące z obcięciem dnia do długości miesiąca, potem dni
  i czas; `timestamp - timestamp` = dni + czas po `justify_hours`; `interval * liczba` rozlewa ułamki miesięcy na dni i dni na czas;
  `time ± interval` zawija się w dobie), `age`, `justify_*`, `make_interval`, `extract`/`date_part`/`date_trunc` na interwale,
  `sum`/`avg` (suma trzymana w `Accumulator::best` – osobne pole spowalniało GROUP BY o ~5%), `generate_series(ts, ts, interval)`.
  Literał bez typu po `ts +` to interwał, po `ts -` – timestamp (jak w PostgreSQL). `age(` z jednym argumentem zależy od chwili
  wykonania, więc wyklucza pamięć planu (szukane jako `age` + `(`, bo `age` to częsta nazwa kolumny). JDBC: wartość w protokole to
  trzy części + tekst z rdzenia (Java nie powtarza formatowania); `setObject(Duration)` wysyła same mikrosekundy (`36:00:00`, nie
  `1 day 12:00:00`, jak Hibernate dla PostgreSQL), `getObject(Duration)` z miesiącami i `getObject(Period)` z czasem → 22003;
  `setString` do kolumny `interval` → 42804 (tekst to `varchar`, jak w pgjdbc). **Hibernate 7 domyślnie zapisuje `Duration` jako
  `numeric(21)`** (nanosekundy) – także dla PostgreSQL; kolumnę `interval second(6)` daje `@JdbcTypeCode(SqlTypes.INTERVAL_SECOND)` albo
  `hibernate.type.preferred_duration_jdbc_type=INTERVAL_SECOND`. Wiązanie: `H2DurationIntervalSecondJdbcType` z Hibernate
  (`setObject`/`getObject` z `Duration`; nazwa od H2, które wiąże tak samo). Liquibase psuje `INTERVAL SECOND(6)` (także dla PostgreSQL:
  `INTERVAL SECOND(6)(6) SECOND`), stąd `JadeiteIntervalType`.
- **Pełny tekst (8c1)** – zasady: kopiujemy zachowanie, nie kod PostgreSQL. Tokenizer (`tsparse`) próbuje w każdym miejscu
  rozpoznawaczy w stałej kolejności (znacznik, encja, liczba ze znakiem, ścieżka od `/`; dla ASCII: protokół → e-mail → host z portem
  i ścieżką = URL → plik → liczba; potem słowo z łącznikiem → słowo); token złożony idzie przed swoimi częściami (URL, host, ścieżka;
  słowo z łącznikiem, jego części). Konfiguracja: słowa przez stemmer (rosyjski: słowa ASCII angielskim), reszta przez `simple`;
  znaczniki, encje, odstępy i protokoły bez pozycji; stop-słowo zajmuje pozycję; tokeny ≥ 2047 B pomijane, słowa > 1000 B bez stemmera.
  W zapytaniu kilka leksemów z jednego operandu łączy `<->` (`to_tsquery`, `phraseto_`) albo `&` (`plainto_`, `websearch_`);
  stop-słowa w środku frazy zwiększają odległość, na brzegach znikają. `@@`: logika trójwartościowa, fraza bez pozycji (po `strip`)
  = „może” → false; świadomie powtórzone dziwactwa PostgreSQL (szerokość nieudanego węzła = 0, nieudana gałąź OR bierze szerokość
  drugiej) – pilnuje ich test modelowy na 20 tys. losowych przypadków. `text @@ ...` i jednoargumentowe `to_tsvector` używają konfiguracji
  domyślnej, więc są STABLE (indeks → 42P17). Typ `regconfig` to od 0.14.0 `DataType::Reg(RegKind::Config)`, wartość to numer konfiguracji
  i można ją trzymać w kolumnie (`RegKind::is_storable`). Przy okazji operatory bitowe na liczbach całkowitych (`&`, `|`, `#`, `<<`, `>>`; przesunięcie
  ma typ lewego argumentu i zawija się jak w PostgreSQL); `&&`, `<->`, `@@` mają tę samą moc co inne operatory (`'a' && 'b' <-> 'c'` =
  `('a' && 'b') <-> 'c'`). Zwykła funkcja w FROM (`FROM doc, to_tsquery('cat') q`) daje jeden wiersz; agregat → 42803.
  **Licencje w JAR-ze**: `LICENSE`, `NOTICE` (stop-słowa i stemmery Snowball, BSD – warunek 2 wymaga informacji przy dystrybucji
  binarnej) i `THIRD-PARTY-NOTICES` (licencje bibliotek Rusta w bibliotece natywnej) trafiają do `META-INF/` (zasoby w `driver/pom.xml`).
- **Indeks GIN (8c2)**: `CREATE INDEX ... USING gin (część [klasa])`; domyślne klasy `tsvector_ops` i `jsonb_ops` (jak w PostgreSQL),
  `jsonb_path_ops` jawnie. Błędy jak w PostgreSQL: typ bez klasy → 42704 (`data type text has no default operator class for access method
  "gin"`), klasa do innego typu → 42804 (także `ALTER COLUMN TYPE` kolumny z indeksem), UNIQUE → `0A000`; `hash`/`gist`/`spgist`/`brin` → `0A000`,
  nieznana metoda → 42704. Utrzymanie: `codec::index_entries` daje wszystkie wpisy wiersza (B+drzewo: 0 lub 1, GIN: po jednym na term);
  UPDATE przepisuje wpisy tylko, gdy lista się zmieniła. Planer (`access::gin_candidates`): człony WHERE `część @@ stała`, `część @> stała`,
  `stała <@ część`, `część ? stała`, `?|`, `?&` dla jednego indeksu łączy AND (`gin::and`); NOT i samo `@> '{}'` dają `Plan::All` (indeks
  nic nie da). Termy są nadzbiorem (prefiks, wagi, frazy, obcięte napisy, skróty ścieżek), więc **wiersz zawsze sprawdza cały WHERE**.
  `Access::Gin` zbiera klucze wierszy (część wspólna / suma posortowanych list) przy pierwszym odczycie, potem czyta wiersze jak `Points`,
  rosnąco po kluczu głównym (ORDER BY klucza głównego bez sortowania). Koszt: szacunek drzewa dla termu (AND = minimum, OR = suma) ×
  `LOOKUP_COST` – słowo w ponad ~1/6 wierszy przegrywa ze skanem. `EXPLAIN`: `Bitmap Index Scan using ...`.
- **Indeks HNSW (8d2b)** – decyzje właściciela: pełne zachowanie pgvector, graf na własnych stronach, usuwanie z naprawą od razu.
  Błędy jak w pgvector: brak klasy domyślnej (także dla `vector` – pgvector jej nie ma) → 42704, zła klasa → 42704/42804, UNIQUE i wiele
  kolumn → `0A000`, `bit varying`, kolumna bez wymiaru, za dużo wymiarów (vector 2000, halfvec 4000, bit 64 000) i `sparsevec` z ponad 1000
  niezerowymi → XX000; `WITH`: `m` 2..100 (16), `ef_construction` 4..1000 (64), `ef_construction ≥ 2·m`, komunikaty 22023 jak w PostgreSQL
  (wartości przez `settings::parse_int`). `ivfflat` → `0A000`. **Planer** (`access::hnsw_choice`): `ORDER BY część operator stała LIMIT n`
  rosnąco, operator (nie funkcja – `VecCall::op`) z odległością klasy, indeks częściowy przez `usable`; koszt `ef_search × LOOKUP_COST`
  porównany z najlepszym innym dostępem, więc na małej tabeli wygrywa skan. Kursor daje wiersze w kolejności odległości (bez sortowania);
  WHERE sprawdzany na wierszu. Bez `iterative_scan` wynik ma najwyżej `ef_search` wierszy (jak pgvector); `strict_order`/`relaxed_order`
  szuka dalej od odrzuconych kandydatów, aż do `max_scan_tuples` odwiedzonych albo limitu pamięci `4 MiB × scan_mem_multiplier` (liczony
  w przybliżeniu: węzły × (64 B + wektor)); `strict_order` pomija wyniki bliższe niż ostatnio zwrócony. **Wstawianie** jak w pgvector:
  zejście zachłanne, `search_layer` z `ef_construction`, heurystyka wyboru sąsiadów (kandydat odpada, gdy jest bliżej już wybranego niż
  nowego węzła; odrzuceni dopełniają listę); przy pełnej liście (`connect`, 20j) wypada najdalszy zbędny sąsiad (bliżej innego sąsiada niż
  właściciela listy), a liczone są tylko pary z nowym węzłem i dwa najdalsze – każda para od nowa spowalniała budowę 4×. **Zasada (20j): krawędź
  wolno usunąć tylko, gdy zostaje inna droga do tego węzła** (`leads_in_two`); inaczej przejmuje ją bliższy sąsiad (`link`), zbędne miejsce (`swap_spare`)
  albo pierwszy węzeł z miejscem (`hang`). **Nowe miejsce skracające listę sąsiadów musi przejść przez `link`**; pilnuje tego `distant_groups_stay_reachable`.
  **Usuwanie**: każdy sąsiad Y wskazujący na X dostaje `lista \ {X} ∪ N(X)` przyciętą heurystyką; węzły wskazujące na X bez wzajemności (znajduje je
  szukanie w okolicy X) dostają w jego miejsce najbliższego z N(X), a N(X) są na końcu łączone w łańcuch dróg w obie strony (`ensure`); nieznalezione
  odwołania do X trafiają w wolny slot (pomijany) albo w nowy węzeł w tym slocie (zwykła krawędź); usunięty punkt wejścia zastępuje węzeł
  z najwyższą warstwą (`top`, przegląd stron), wybrany przed naprawą. Strony
  węzłów wracają do pliku tylko przy `DROP INDEX`, przepisaniu tabeli i `DELETE` bez `WHERE` (`catalog::clear_index_storage`), więc odwołanie
  zawsze trafia w stronę węzłów tego indeksu. `check_database` sprawdza układ stron, punkt wejścia (najwyższa warstwa), liczbę węzłów, mapę ↔
  węzły i zgodność z tabelą. Odległość w grafie: kwadrat L2, ujemny iloczyn (także cosinus po normalizacji), L1, Hamming, Jaccard; jądro
  gęstych wektorów (`dense`) sumuje w 8 sumach częściowych (SIMD) – wartość wyjściową liczy i tak wykonanie zapytania z wiersza. Zbiory
  odwiedzonych węzłów mają własny prosty hasher (`RefHasher`; SipHash był widoczny w profilu). Testy: błędy, każda klasa operatorów
  z `ef_search` ≥ liczbie wierszy (wynik dokładny), trafność, model losowy z osiągalnością całego grafu po każdej zmianie (`relaxed_order`),
  wyrażenie i częściowy, uszkodzone strony z poprawną sumą kontrolną. Znane: po usuwaniu przy `m` 2–4 pojedyncze węzły
  bywają nieosiągalne (poniżej 1% przy `m = 2`), bo szukanie nie znajduje wszystkich, którzy wskazywali na usuwany; osiągalny wiersz szukanie też może pominąć (wynik przybliżony).
- **PITR (8e)**: numer transakcji rośnie o 1 przy każdym commicie ze zmianą lub punktem (rollback i pusta transakcja go nie zużywają) i jest
  w nagłówku (pole `72`); w pamięci zawsze aktualny, na dysku – z ostatnią ramką nagłówka (odświeżenie przy checkpoincie). Linia (`80`)
  odróżnia historie: `backup_to` (`Encryption::Same`) ją zachowuje (`ensure_lineage` nadaje ją przed kopią), kopia z innym szyfrowaniem
  i `restore` dostają nową (jak „timeline” w PostgreSQL), więc segmenty innej bazy się nie pomieszają. Checkpoint: odświeżenie nagłówka →
  zapis segmentu (`WalWriter::archive`) → reset WAL; gdy segment się nie uda, reset czeka (WAL rośnie), auto-checkpoint w commicie błąd
  ignoruje, `checkpoint()` go zwraca. Otwarcie po awarii z WAL-em v2 nie kasuje go przed checkpointem z archiwizacją (zatwierdzone
  transakcje muszą trafić do segmentu). `restore`: kopia do `<cel>-partial`, segmenty tej linii posortowane po numerach, transakcje
  grupowane do ramki commitu: numer < bieżący – pomijany (segmenty mogą się zachodzić), = bieżący – odświeżenie, > bieżący + 1 – dziura
  (`NotFound`, „missing transactions”); cel czasowy/numer/punkt zatrzymuje przed pierwszą transakcją za celem (punkt: przed transakcją, która
  go zawiera, pierwszy pasujący); cel nieosiągnięty (poza `Latest`) → `NotFound`, jak w PostgreSQL. Każda strona sprawdzana (suma albo
  podpis) przed zapisem; na końcu nagłówek z numerem i nową linią, fsync, zmiana nazwy. `pg_create_restore_point` (`Bound::RestorePoint`
  w `Box`): potrzebuje pisarza (flaga `sequences` w parserze, `NOT_REUSABLE`), nazwy zbiera `Session::with_points` tylko w liście zwykłego
  SELECT (`exec::select` z `writer`), po `into_ready` trafiają do `WriteView::restore_point`; poza tym → `0A000`, w snapshocie → 25006,
  nazwa ≥ 64 B → 22023, NULL → NULL. Katalog archiwum musi istnieć już przy otwarciu (0.10.0, `check_archive_dir`; decyzja właściciela), serwer sam go tworzy. Archiwum to zwykłe pliki (`std::fs`), więc testy awarii (symulowany dysk) go nie obejmują.
- **`INSERT ON CONFLICT`, `MERGE`, `WITH` ze zmianą danych (0.6.0)**: w `MERGE` ten sam wiersz celu zmieniony dwa razy → 21000. CTE ze zmianą danych:
  wszystkie części instrukcji czytają stan sprzed niej (`pager::ReadSnapshot`), zapisy widać dopiero po niej; DML dostaje osobne źródło odczytu
  (`read: &mut Option<&mut dyn PageRead>`), a katalog czyta nadal z pisarza. `exec::with_changes` wykonuje każde CTE raz, po kolei;
  `Prepared::has_modifying_cte` kieruje zapytanie na ścieżkę zapisu. Zmiana widzi wcześniejsze zapytania z listy przez `Env::ctes`, więc wyrażenia zmian
  danych wiąż przez `Env::binder` (zapytanie widoku ich nie widzi: `view::writable`). Wiersz zmienia tylko pierwsza z kilku zmian (`Env::is_touched`/`touch`, stan w
  `exec::Changes`), a skutki kluczy obcych czekają na koniec instrukcji (`Env::settle`). **Nowa droga zapisu wierszy musi wołać `is_touched` i `touch`**, bo stary wiersz
  czyta ze snapshotu i inaczej rozjechałaby indeks z tabelą. `MERGE ... RETURNING *`: najpierw źródło, potem cel. CTE bez RETURNING wolno wykonać, ale nie czytać (0A000).
- **`WITH` przed zmianą danych (0.7.0, 19a)**: `Statement::With` (lista + główna zmiana), ta sama `exec::with_changes`. CTE, z którego główna zmiana nie czyta (`With::after`,
  liczone w parserze), działa po niej, jak w PostgreSQL: inaczej `WITH d AS (DELETE ...) INSERT` tego samego klucza udałoby się u nas, a na PostgreSQL dało 23505. Snapshot
  powstaje tylko, gdy na liście jest zmiana danych albo instrukcja liczy podzapytania już w trakcie zapisów (`exec::late_snapshot`: `DO UPDATE`, MERGE, warunek widoku).
  **Wyrażenie liczone po pierwszym zapisie musi czytać przez `read_src`**, nie wprost z pisarza. Ten sam wiersz w MERGE i innej części → 21000.
- **Nazwy kolumn w widokach (0.14.0, 26f1)**: zapisany tekst musi być jednoznaczny także po dodaniu kolumny, dlatego `NATURAL` jest zapisywane jako `USING`, a tabela dostaje w razie potrzeby listę aliasów (`t AS k(a, b)`); widoki ze starszych wersji poprawia `view::settled` przy pierwszej takiej zmianie. **Nowe miejsce, które dodaje kolumnę do tabeli albo widoku, musi wołać `view::before_add_column`** (przed zmianą; przy partycjach dla całej rodziny, zanim zmieni się pierwsza tabela, bo rodziny zmienionej do połowy nie da się wczytać).
  `Table` z listą aliasów ma zmienione nazwy kolumn; prawdziwe daje `Table::real()`. Wartości domyślne kolumn widoku (`View::defaults`) są zapisanymi wyrażeniami, więc podlegają tym samym zasadom co `DEFAULT` tabeli.
- **`USING INDEX` (0.14.0, 26f1, `ddl::constraint_from_index`)**: UNIQUE zmienia tylko znacznik indeksu, a PRIMARY KEY usuwa indeks i przepisuje tabelę.
- **`NATURAL JOIN` i ramki okien (0.6.0)**: `NATURAL` to `USING` z nazwami wyznaczonymi w planerze (`plan::natural_columns`, w kolejności `plan::star`).
  Przesunięcie `RANGE` ma typ zależny od kolumny, jak funkcje `in_range` w PostgreSQL (`window::range_offset`, `window::Limit`). Ramki: `FrameMode`
  w AST; `RANGE` z przesunięciem porównuje wartości i wymaga jednej kolumny ORDER BY (42P20), `GROUPS` liczy grupy równych wierszy.
- **`UPDATE FROM`/`DELETE USING`, `LATERAL` (0.5.0)**: źródła FROM są liczone w całości przed pierwszym zapisem, a wiersz celu zmienia się najwyżej raz.
  Podzapytanie LATERAL (`NodeKind::LateralSelect`) jest liczone dla każdego lewego wiersza i nie bierze udziału w zmianie kolejności JOIN-ów.
- **Wsad JDBC (0.8.0, 20h)**: `PreparedStatement.executeBatch` bez kluczy generowanych idzie przez `jd_execute_batch` w częściach po 16 MiB parametrów (`JadeitePreparedStatement.nativeBatch`); po TCP wiersz po
  wierszu (`Engine.hasBatches`). Musi zachowywać się tak samo jak droga wiersz po wierszu (`runBatch`): liczby, błędy, zamykanie wyniku. Numer wsadu jest jednorazowy, bo tylko taki wolno szukać w `Running::cancelled`.
- **Anulowanie i limit czasu (0.6.0, 18n)**: znacznik leży w zmiennej wątku; sprawdza go każdy odczyt strony (`pager::check_id`), wiersz (`Cx::accepts`,
  `Query::input`), pętle okien i czekanie na pisarza. Przerwanie = zwykły błąd SQL 57014. **Nowa długa pętla, która nie czyta stron ani wierszy, musi wołać
  `interrupt::check()`**, a kod, który po błędzie zostawiłby stan w połowie – działać pod `shield()` (tak działa commit: po nim nie wolno zgłosić anulowania).
  Pilnuje tego test `statements_are_atomic_at_every_check` (przerwanie przy kolejnych sprawdzeniach każdej instrukcji) – nową instrukcję zmieniającą dane dopisz do niego.
  Limit liczy silnik, tylko czas swojej pracy. Po TCP `cancel` idzie osobnym połączeniem z losowym kluczem (jak w PostgreSQL), także ponad limit połączeń.
  Nie przerywa: samego `sort_by`, kopii z metody `backupTo` (`BACKUP TO` tak), checkpointu ani czytania wyniku zmiany już zatwierdzonej w autocommit (`Cursor::is_committed`).
- **Typy parametrów (0.6.0, 18o)**: parametr bez wartości wiąże się jak literał bez typu (`Bound::Param` z `Ty::Unknown`, tylko w trakcie opisu), a pierwsze
  `coerce` zapisuje jego typ w zmiennej wątku. Dlatego **nowy kod wiązania ma nadawać typ literałom przez `coerce`**, nie przez własne dopasowanie `Bound::Const`.
  Zmiany danych mają w `exec/describe.rs` własne wiązanie na snapshocie (opis nie czeka na pisarza): nową klauzulę INSERT/UPDATE/DELETE/MERGE dopisz też tam.
  Bez kontekstu (`? IS NULL`) wychodzi `text`; PostgreSQL zgłasza 42P18.
- **Strefa sesji (0.6.0, 18l)** – decyzja właściciela: domyślnie **UTC**, nie strefa JVM; bez klucza w URL-u (pula: `connectionInitSql`). Strefa leży
  w zmiennej wątku ustawianej na czas instrukcji i każdego `Rows::next` (`zone::enter`); `None` = UTC = szybka droga. Kod wołany poza tym (np. `Value::to_string`
  w aplikacji) widzi UTC, a warstwa `ffi` używa `Rows::zone().scope(...)`. **To, co zapisane w pliku, nie zależy od strefy**: widoki, CHECK, DEFAULT i indeksy czytają
  literały jako UTC (`Literals::Utc`), tworzenie z literałem, który znaczyłby co innego → `0A000` (`Literals::Stored`). Indeks zależny od strefy → 42P17; ze starego pliku
  jest liczony w UTC i używany tylko przez sesje w UTC (`IndexExpr::valid_here`). **Nowa funkcja czytająca strefę sesji musi przy wiązaniu zgłosić `zone::depends`**
  (inaczej indeks na niej dałby złe wyniki w innej strefie). Stała `timestamptz` nie wyznacza zakresu na kluczu `timestamp` poza UTC (`access::key_value`).
- **Matematyka `numeric` (0.6.0)**: skalę wyniku wyznacza przybliżony rozmiar wyniku liczony na `f64` z tych samych grup po 4 cyfry co w PostgreSQL
  (`leading`, `ln_exponent`) – nie upraszczać, bo zmieni się liczba cyfr. Potęga całkowita ma osobną drogę (`power_int`), skale jak od PostgreSQL 16.
  `power` jest na `numeric` tylko, gdy żaden argument nie jest `real`/`double precision`; `log(b, x)` istnieje tylko na `numeric`.
- **Wiersz jako wartość (0.11.0, 23e, `record.rs`)**: typ `record` nie zna swoich pól; zna je `Derivation::Fields(Shape)`, więc **nowe miejsce, które przekazuje typ kolumny dalej, musi przekazać też `Derivation`** (a zmianę typu przepuścić przez `Derivation::fit`), inaczej `(x).pole` przestanie działać. Wiersz całej tabeli
  buduje `table_row` według `ScopeTable::row`: `Nullable` = tabela po stronie NULL-i (brak wiersza to NULL), `Stored` = zapisane wyrażenie (`0A000`). Typ nie ma zapisu w pliku: **nowe miejsce zapisujące typ w katalogu musi odrzucić `DataType::Record`** (także w tablicy). Głębokość do 24 (`MAX_DEPTH`), bo tekst podwaja się z każdym poziomem.
- **Typy złożone (0.12.0, 24b, `composite.rs`)**: wartość to `Value::Record`, którego `Shape` ma `kind` (numer typu i numery atrybutów); „czy to wiersz” pytaj przez `DataType::is_row()`, a „czy typ zawiera X w środku” przez `DataType::holds`, bo typ użytkownika może siedzieć głęboko (domena, tablica, atrybut).
  Nowa zależność od typu, która patrzy tylko na typ kolumny, przegapi atrybuty. `c IS NULL` na typie złożonym znaczy „wszystkie pola NULL” (`RecordOp::IsNull`), więc nie wolno z niego robić klucza NULL w indeksie. Atrybuty w zapisanych tekstach znajduje `composite::probe` (jak etykiety `ENUM`): **nowe miejsce, które szuka pola po nazwie i nie znajduje, musi wołać `composite::missing_field`**.
  Zmiana atrybutów przebudowuje indeksy (`rebuild_type_indexes`) i sprawdza wszystkie zapisane teksty (`labels::verify`). Parametr z typem złożonym sprzed zmiany atrybutów odrzuca `composite::check_params`: nowa droga wykonania instrukcji z parametrami musi go wołać.
- **Zakresy (0.12.0, 24c)**: `a <@ b` i `a >> b` są wiązane jako `b @> a` i `b << a`. Wartość twórz tylko przez `Range::new`/`Multirange` (postać kanoniczna), bo na niej polega równość i klucz. Do Javy idą jak `ENUM` (tekst z nazwą typu); nowy typ, który ma być tylko tekstem, dopisz tak samo (`wire.rs`, `JadeiteArray.TEXT_TYPES`).
  Typ z tekstem zależnym od strefy musi widzieć `zone::holds_moment`.
- **Własne zakresy (0.14.0, 26f2, `range_type.rs`)**: `RangeKind` nie jest już zamkniętą listą, więc nazwę typu bierz przez `shown()`/`name()`, a do Javy przez `RowsEnums::wire_type_name` (mapy wyniku; mapa wątku jest wtedy pusta). Końce mogą być dowolnego typu użytkownika, także zakresem: pytanie „czy to element, czy zakres” zadawaj najpierw o element.
  Typ końców do zapisu i liczenia daje `stored_element` (`varchar` → `text`). Konstruktor to nazwa typu w wywołaniu (`Binder::range_constructor`), nie funkcja, dlatego funkcja i zakres nie mogą mieć w schemacie tej samej nazwy (42723 w obie strony), a nowe miejsce szukające funkcji po nazwie musi o nim pamiętać. Właściciel i uprawnienia wielozakresu to te od zakresu.
- **Własne operatory (0.14.0, 26f3, `operator.rs`)**: operator bez schematu w zapisanym tekście (CHECK, widok, polityka, indeks) jest **zawsze wbudowany**, a operator użytkownika ma tam zapis `OPERATOR(schemat.znak)`, więc `CREATE OPERATOR` nie zmieni niczego, co już istnieje. **Nowe miejsce, w którym silnik wiąże zapisany tekst,
  musi to włączyć** (`Session::with_stored_path`, `in_schema`, `with_plain_operators` albo osłona `Plain`). Pierwszeństwo ma dokładnie pasujący operator wbudowany, potem dokładnie pasujący użytkownika, potem zwykły wybór wariantu. Wyrażenie, które porównuje bez zapisanego operatora (`IN`, `CASE x WHEN`, `BETWEEN`, `USING`...), zna tylko wbudowane:
  **nowe takie miejsce woła `Binder::comparable`**, nie samo `comparable`, inaczej po cichu użyłoby innego operatora niż PostgreSQL. Baza bez operatorów użytkownika płaci jedno porównanie wersji (`no_operators_version`). Znaki operatorów stoją na listach wywołań (`calls`) obok nazw funkcji. Nowy operator wbudowany dopisz też do `pg/operators.rs`
  (pilnuje tego `builtin_table_matches_the_engine`). Zależności funkcji i operatorów szuka jedna funkcja `routine::dependents(.., Target)`.
- **Własny pełny tekst (0.14.0, 26g1, `tsobject.rs`)**: definicje leżą w mapie typów wątku (`DomainMap::texts`), bo liczenie wyrażeń nie ma dostępu do bazy. Nazwa bez schematu zależy od ścieżki w zmiennej wątku (`tsobject::in_path`): **nowe wejście wykonujące SQL musi ją ustawić**, tak jak strefę.
  W zapisanych tekstach nazwa użytkownika ma zawsze schemat; literał rozpoznaje `names::text_object_at`, więc **nową funkcję z argumentem `regconfig` albo `regdictionary` dopisz tam**, a samo `DEFAULT 'nazwa'` zamienia `names::anchored_default`. Rzutowanie tekstu na `regconfig` w trakcie wykonania jest STABLE. Zmiana słownika albo konfiguracji buduje od nowa indeksy, które z niej korzystają, ale zapisanych `tsvector` nie rusza.
  Nowa opcja słownika: `Template::check`, a gdy jest listą słów, także czytanie jej z pliku i z SQL. Skrót treści (SHA-256) mówi, czy gotowy słownik (`Engine`) z pamięci jest jeszcze aktualny; słowniki z ostatniego wczytania trzyma `RECENT`, żeby transakcja z DDL nie budowała ich przy każdej instrukcji.
- **Typy geometryczne (0.15.0, 27a, `geofn.rs`)**: które operatory istnieją, mówi tylko tabela `pg/operators.rs`; nowy operator to wiersz tam i znaczenie znaku w `geofn::meaning` (pilnuje `every_operator_is_known`). `=` ma tolerancję i dla `box`, `path`, `circle` porównuje pole albo liczbę punktów, więc **równości geometrii nigdy nie sprawdzaj po bajtach ani skrócie**.
- **Indeks figur (0.15.0, 27b, `spatial.rs`)**: jest nadzbiorem (tolerancja PostgreSQL, zaokrąglenia), więc wiersz zawsze sprawdza cały WHERE; zapasy w `spatial::window` i `Area::distance` zmniejszaj tylko z długim przebiegiem `geometry_index.rs`. `&&` w granicach tolerancji nie jest symetryczne: konflikt licz zawsze jako (wiersz z tabeli, nowy wiersz).
  `Nearest` liczy odległość poza kontekstem zapytania, dlatego dostaje ją z gotowym punktem zamiast parametru (`access::nearest`). Nowy operator figur, który ma używać indeksu, dopisz w `spatial::window`.
- **Rozszerzenia (0.15.0, 27d1, `extension.rs`)**: funkcja rozszerzenia to zwykły wpis `Function` z `Language::Native`, ale wywołanie wiąże się jako `Bound::Call(Scalar::Native)`, nie `Bound::User`, więc kod szukający wywołań funkcji użytkownika musi sprawdzić oba (`routine::calls_function`). Treść do pokazania daje `Function::source()`, nie `body`.
  Funkcji rozszerzenia nie wolno usunąć ani podmienić osobno: nowa droga `DROP` funkcji woła `extension::check_drop`. Rozszerzenia usuwaj przed resztą zawartości schematu albo roli. Nowe rozszerzenie: wpis w `AVAILABLE`, testy, tabela na stronie (`features.md`).
  Funkcja, która czyta bazę albo zwraca wiersze (`Eval::Rows`, 27d2), idzie zwykłą drogą funkcji użytkownika (`Host::run_native`), a zapytania dostaje tylko do odczytu. `Output::Records` = kolumny podaje wołający (`AS c(a int, ...)`), więc opis takiej funkcji z katalogu nie ma kolumn, a dostaje je przy wiązaniu (`Function::with_columns`).
  `Output::Columns` (27d3) = stałe kolumny wyniku jako parametry `OUT`.
- **`citext` (0.15.0, 27e1)**: wartość to zwykły `Value::Text`, a pomijanie wielkości liter niesie sortowanie `Derivation::Fold`. **Miejsce, które bierze argument jako `text`, musi zawołać `Derivation::into_text`**, a to, które porównuje typ wartości z typem kolumny, `DataType::value_type()`. „Czy to tekst” mówi `is_string()`, „czy można dać `COLLATE`” `is_collatable()`.
  Typ znika razem z wartością, więc parametr bez typu dostaje w instrukcji rzutowanie (`base_type::with_casts`, w `Settled` i przy `EXECUTE`); nowa droga przekazująca wartości bez typów musi zrobić to samo. `replace(citext, ...)` i podobne wybiera `Binder::extension_schema` po typie argumentu, nie po `search_path`, żeby zapisane wyrażenie znaczyło wszędzie to samo; nową funkcję o nazwie wbudowanej dopisz do `is_overload`.
  Funkcje przenoszone razem zgłaszaj do `view::before_function_move` jedną listą, bo widok z dwiema funkcjami, z których jedna już zmieniła schemat, nie dałby się związać.
- **`pg_trgm` (0.15.0, 27e2)**: trójki (`trigram.rs`) i silnik wyrażeń regularnych muszą tak samo rozumieć literę i małą literę (`regex::is_alnum`, `lower`), inaczej indeks zgubi wiersze. Indeks jest nadzbiorem, więc wiersz zawsze sprawdza cały WHERE. **Nowy element wzorca w `regex.rs` musi trafić do `Needs`** (co na pewno jest w pasującym tekście; w razie wątpliwości nic).
- **`hstore` (0.15.0, 27e3)**: `=`/`<>` oraz B+drzewo (`ORDER BY`, `GROUP BY`, `DISTINCT`) są wbudowane w `types.rs` (nie w katalogu operatorów), natomiast `<`/`<=`/`>`/`>=` (i tym samym `BETWEEN`) zwracają `42883` jak w PostgreSQL. `populate_record` i `#=` przechwytuje `sqljson::populate_hstore`, żeby zachować kształt rekordu i sprawdzenia domen. `extension::set_schema` przenosi operatory grupowo (`operator::set_schema_batch`), a `Def::strict` pozwala na nieścisłe funkcje rozszerzeń (jak `hstore(text, text)`).
  Progi siedzą w `SessionZone` (`zone::limits`), a operatory są STABLE, więc zapamiętany plan ich nie zna, tylko pyta przy wykonaniu. Operatory rozszerzenia to zwykłe wpisy operatorów użytkownika (`Member::Operator`), a klasa `gin_trgm_ops` nie ma wpisu w katalogu: kto jej używa, mówi `extension::trigram_indexes`.
- **UPDATE a GIN (27e2, `exec::same_entries`)**: zmienia tylko wpisy, które się różnią; pozostałe indeksy usuwają i dodają cały wpis.
- **`pgcrypto` (0.15.0, 27d3)**: treść błędu przy złym kluczu i zepsutej wiadomości musi być ta sama (`CorruptData`), dopóki skrót MDC się nie zgadza, bo dokładniejsza pomagałaby zgadywać klucz. Hasła i klucze trzymaj w `Zeroizing`, potęgowanie tajnym wykładnikiem w stałym czasie (`BoxedMontyForm`), a pętla, której długość podaje użytkownik, woła `interrupt::check()`.
  Szyfrów `bf`, `des` i `cast5` nie sprawdza CI (OpenSSL 3 je wyłącza), tylko nasze testy.
- **Napis w kilku liniach (27d3)**: `'a'`, nowa linia, `'b'` to jeden napis (`Lexer::is_continued`); po `E'...'` dalszy ciąg też zna `\`, więc to samo wiedzą `script.rs` (`AfterEscaped`) i Java (`SqlText.continued`).
- **Własność rozszerzeń (27d2)**: do rozszerzenia mogą należeć też typy i słowniki (`Member`): nowa droga ich usuwania woła `extension::check_drop_member`. Słownik filtrujący (`unaccent`) nie kończy szukania, tylko podaje zmienione słowo następnemu (`Lexer::next`).
- **Nazwy `point`, `path`, `box`... bez schematu (27a, `TypeName::geometric`)**: parser oddaje je jako `TypeName::Custom`, bo w pliku sprzed 0.15.0 mogą należeć do typu użytkownika i wtedy to on wygrywa. **Kto nie znajdzie typu użytkownika, pyta `TypeName::geometric`, zanim zgłosi błąd.** Nowych typów o tych nazwach nie da się utworzyć (`ddl::may_name_type`; PostgreSQL pozwala), żeby nic zapisanego nie zmieniło znaczenia. Plik testowy: `format30_user_types.jdt`.
  Następny nowy typ wbudowany o zwykłej nazwie (np. z rozszerzenia) potrzebuje takiej samej ochrony.
- **Adresy i `timetz` (0.12.0, 24f)**: `time` i `timetz` mogą być równe, więc `run::bucket` haszuje `time` jak `timetz` ze strefą sesji; nowe miejsce haszujące wartości różnych typów musi robić to samo. Tekst adresu do wyświetlenia daje `Display`, a rzutowanie na `text` `Inet::full_text` (zawsze z maską).
- **GIN na kilku częściach (24g)**: `Index.gin` to lista klas, po jednej na część (pusta = nie GIN). Term jest nadzbiorem (tekst obcięty do 200 B), a plan `And` może pominąć częsty warunek, więc wiersz zawsze sprawdza cały WHERE.
  Krótkie listy termów (`SHORT_LIST`) AND czyta bez szacowania, bo szacunek kosztuje tyle co ich odczyt (bez tego dwa rzadkie słowa były o 15% wolniejsze).
- **Nazwa typu w komunikacie (24h)**: `DataType::shown()` albo `Ty::name()`, nigdy `base_name()`, bo ta dla typu użytkownika daje `enum`/`domain`/`composite`.
- **Czytanie tabeli porcjami (24h)**: tylko przez `sql::next_rows`, które sprawdza, że klucze rosną; bez tego uszkodzone drzewo zapętla.
- **Części kolumn w `INSERT` (0.12.0, `Insert::paths`)**: gdy `paths` nie jest puste, ta sama kolumna może wystąpić na liście kilka razy; wartości całych kolumn składa `exec::whole_columns`, a potem `distinct` usuwa powtórzenia z listy celów. Plan `INSERT` z pamięci takich instrukcji nie obejmuje. Wcześniej przypisaną wartość pola wyjmuje
  `record::take_field`, żeby wyrażenie policzyło się raz.
- **Operator z `ANY`/`ALL` (0.12.0, `expr::Quantifier`)**: porównania idą dawną drogą (`Quantified`, `SubqueryKind::Compare`), a każdy inny operator to warunek na dwóch udawanych kolumnach (0 = lewa strona, 1 = wartość z prawej), więc widzi go tylko `Bound::any_check`, tak jak warunki domen. `LIKE` jako operator to `BinOp::Like`; nowy operator dopisz w `lexer.rs`, `infix_power` i `infix`.
- **Zmiana nazwy funkcji (0.12.0, `ddl::move_routine`)**: ta sama droga co `SET SCHEMA`. W widoku nazwa funkcji bywa nazwą kolumny albo tabeli, więc `view::before_function_move` dopisuje starą jako alias (miejsca zbierają `Recorder::call_item` i `scan`). Treści funkcji nie zmieniamy, jak w PostgreSQL.
- **Agregaty użytkownika (24g)**: wynik liczy `Accumulator::finish_user`, dlatego `finish` i `add_values` dostają `cx` (kontekst z funkcjami użytkownika); nowe miejsce, które liczy agregat, musi go podać. Teksty zapisane w opisie funkcji (domyślne wartości i kroki agregatu) czytaj i zmieniaj przez `Function::texts`/`rewrite`.
  Agregat jest na liście funkcji (`Lookup::functions`), więc kod, który szuka zwykłej funkcji, idzie przez `Binder::choose` (odrzuca agregat, 42803) albo sprawdza `is_aggregate()`.
- **`gist` a NULL (24f)**: wiersz z NULL-em w dowolnej części nie ma wpisu w tym indeksie; plan może go użyć tylko, gdy `access::never_null` jest prawdą dla każdej części.
- **`EXCLUDE` i indeks `gist` (0.12.0, 24d)**: to ograniczenie ma `Index::constraint`, ale nie jest unikalne: `is_unique()` = `false`, `Index::columns` puste, a „czy to EXCLUDE” mówi niepuste `exclude`. Konflikt sprawdza `exec::check_exclusion` przy dodawaniu wpisu (`add_index_entry`) albo, przy DEFERRABLE, `foreign::KeyCheck` (pamięta całe wiersze).
  Indeks jest nadzbiorem (granice bywają zaokrąglone), więc wiersz zawsze sprawdza cały WHERE. Nowy typ z zakresem musi trafić do `gist::place`, i to rosnąco.
- **Klucze z okresem (0.14.0, 26e, `Index::period`)**: to indeks `EXCLUDE`, więc `is_unique()` = `false`, `Index::columns` i `Table::primary_key` puste. Kolumny ograniczenia czytaj przez `Index::key_columns`, „do czego może wskazywać klucz obcy” przez `Table::referenced_key`, a „co wyznacza resztę wiersza” przez `Table::determining_key`.
  Miejsce, które pokazuje ograniczenia unikalne, sprawdza `is_unique() || period`. Klucz obcy z `PERIOD` (`ForeignKey::period`) może mieć kilka wierszy wskazywanych naraz i pokrycie liczy się z ich sumy, więc nie wolno iść drogą „znajdź jeden wiersz”. Pustego okresu pilnuje `check_row` (przez `check_period`).
- **SQL/JSON (0.11.0, 23f, `sqljson.rs`)**: `ON ERROR` zastępuje tylko błędy danych (`is_soft`: kody 22 i 23), twarde zgłaszaj przez zewnętrzny `Result`. **Warunki domen ukryte w `SqlJson` i `RecordOp::Cast` widzi tylko `Bound::any_check`, nie `any`** (ich kolumna 0 to sprawdzana wartość), więc nowe pytanie o całe
  wyrażenie („czy woła funkcję”, „czy jest niezmienne”) musi sprawdzić oba. Funkcje parsera i wiązania są rozdzielone (`inline(never)`) z powodu stosu; nie łącz ich.
- **`COPY` (0.11.0, 23g1, `exec/copy.rs`)**: `Writer` to kolejna droga zapisu wierszy obok `insert` i `InsertPlan`: **nowe sprawdzenie przy INSERT dopisz też w nim**. `COPY TO` z samego SELECT-u jest odczytem (`Prepared::is_reading_copy`) i działa na snapshocie, a z `RETURNING` albo funkcją piszącą
  idzie przez pisarza. Wynik `TO STDOUT` to `State::Copy` w `Rows`: kawałki całych wierszy, nigdy przecięte w środku (liczy na to `copyOut` do `Writer`). Plik otwieraj tylko przez `target_path` + `open`/`create`: pilnują katalogu serwera i plików Jadeite.
- **Indeks a typ użytkownika (23f)**: zmiana etykiet `ENUM` albo warunków domeny (także złagodzenie) zmienia wynik wyrażeń w indeksach, więc musi wołać `routine::rebuild_label_indexes` albo `rebuild_domain_indexes`. Warunek domeny wiąż przez `domain::bind_check_expr`: tylko ono mówi rejestratorowi widoku, że pozycje nie są z jego tekstu (`Recorder::check`).
- **Krotki (0.7.0, 19d)**: same krotki zapisane wprost po obu stronach porównania (`rowcmp::involved`) są zamieniane na porównania kolumn; inaczej porównuje się wartości `record`. `<` ma postać `a <= x AND (a < x OR reszta)`, żeby pierwszy człon dał zakres
  na kluczu. `IN` z kilkoma krotkami to OR z AND-ów: `access::keys_of_any` robi z niego punkty klucza głównego (także `id = 1 OR id = 2`), a dołożone `a IN (...)`
  pozwala użyć indeksu. `(a, b) = (SELECT ...)` to `CompareRow` z `single` (19g): najwyżej jeden wiersz, brak wiersza = NULL.
- **Wyrażenia regularne (31d, `regex/matcher.rs`)**: najpierw najwcześniejsza pozycja, potem długość całości (najkrótsza, gdy pierwszy kwantyfikator z preferencją jest leniwy; alternatywa jest zawsze zachłanna), dopiero potem podział na części od lewej. Nie upraszczaj do „każda część bierze, ile chce”: to był błąd sprzed 31d.
  Wzorzec podglądu (`(?=...)`) nie tworzy grup. Funkcje są `IMMUTABLE`, więc każda zmiana wyniku wymaga informacji o `REINDEX` w changelogu.
- **`WITH` czytane z głębszego podzapytania (31d, `Bound::shift_outer`)**: plan CTE liczy poziomy `Bound::Outer` od miejsca, gdzie stoi `WITH`, więc `sets::Context::cte` przesuwa je w kopii planu; kopie dzielą wiersze (`SharedRows`). **Nowy węzeł planu z wyrażeniami musi trafić do `NodeKind::shift_outer`** (idzie przez `each_expr`).
- **Jawne rzutowanie na domenę (31d, `assign_bound`)** zostaje w planie także przy przypisaniu do kolumny typu bazowego, bo niesie `CHECK`.
- **`COLLATE` (0.8.0, 20c)**: wynik wiązania to `Typed = (Bound, Ty, Derivation)`. **Nowe miejsce porównujące, sortujące, grupujące albo haszujące teksty musi wziąć `Collation` z `Derivation::resolve`**, a nie wołać samo
  `compare`; wspólny skrót równych tekstów daje `push_equal`. Indeks pasuje tylko przez `access::fits` (to samo sortowanie albo równość przy dwóch deterministycznych), a kolejność z drzewa – tylko przy tym samym.
  Pilnuje tego `differential.rs` (kolumny `sc`, `sp`, `ac`). Sprzeczne sortowania dwóch kolumn → 42P22 (u nas już przy wiązaniu), w UNION 42P21. Klucz obcy z sortowaniem niedeterministycznym wymaga tego samego po obu
  stronach (42P21). Regex i `ILIKE` przy niedeterministycznym → 0A000, jak w PostgreSQL. **Wersja ICU jest częścią danych w indeksach**: podbicie `icu_collator` może zmienić klucze (pilnuje `format23_file_opens`)
  i wymaga wtedy `REINDEX` i informacji w changelogu. `Derivation` ma 16 B, a rzadkie gałęzie `bind` są w osobnych funkcjach, bo inaczej stos rekurencji rósł o połowę.
- **Funkcje zwracające wiersze w SELECT (0.8.0, 20e)**: wyniki są kolumnami za wierszem, jak wyniki okien. Etapy jak `ProjectSet` w PostgreSQL: `GROUP` (użyte w GROUP BY) i
  `LAST` (reszta; przed sortowaniem tylko, gdy ORDER BY od nich zależy, inaczej po nim, i wtedy LIMIT nie ogranicza sortowania ani nie mówi planerowi, ile wierszy potrzeba). Domyślnie są niedozwolone (`Binder::srfs` =
  `Err(powód)`); **nowe miejsce, w którym PostgreSQL je dopuszcza, musi ustawić `Ok`**, a nowe przejście po wyrażeniach planu – objąć `Expansion::exprs`.
- **`DEFERRABLE` (0.8.0, 20f, `foreign::Deferred`)**: transakcja pamięta klucze (nie wyniki), `Transaction::commit` sprawdza je przed zapisem do WAL; autocommit (`Env::deferred` = `None`) sprawdza wszystko na końcu instrukcji.
  Akcji (`CASCADE`, `RESTRICT`...) nie odkłada się nigdy. **`Index::unique` znaczy „drzewo pilnuje powtórzeń”**: przy UNIQUE DEFERRABLE jest `false`, a pytanie „czy to ograniczenie unikalne” zadaje `is_unique()`. Nowa droga zapisu wierszy musi
  wołać `Effects::written`, gdy `Table::checks_writes()`. Zmiana tabeli z czekającymi kluczami → 55006 (`Env::check_unused` – dodaj ją do każdej nowej instrukcji, która zmienia albo usuwa tabelę).
  W JDBC `SET CONSTRAINTS` bierze pisarza od razu, bo tryb należy do transakcji piszącej.
- **Funkcje użytkownika (0.9.0, 21c)**: wywołanie to `Bound::User`, liczone przez `RunSubquery::call` na `Cx` z `Host`. Dlatego **kontekst wykonania twórz przez `Env::cx`** (nie `Cx::new`), a wyrażenie, które może wołać funkcję, licz z `Some(&cx)`;
  `has_subquery()` znaczy „czyta bazę” i obejmuje funkcje. **Nową funkcję wbudowaną rozpoznawaną wprost w `call_with`
  dopisz do `routine::DIRECT`**, inaczej użytkownik utworzy funkcję, której nikt nie zawoła. Plan z pamięci musi ustalić `now()` przed wykonaniem (`clock`). Nazwy wbudowane mają pierwszeństwo.
- **Kolejka po instrukcji (0.9.0, 21h3, `foreign::Effects`)**: najpierw wszystkie kaskady, potem wyzwalacze `AFTER` w jednej kolejności (wiersze i `STATEMENT`), na końcu klucze. Droga zapisu woła `trigger::fire_before_statement` przed zmianami i `effects.end_statement`
  po nich (zawsze, także bez wierszy). Kaskada uruchamia też wyzwalacze `STATEMENT` tabeli wskazującej, nawet gdy nie znajdzie wierszy, jak w PostgreSQL. `has_after_row` znaczy „potrzebne są stare i nowe wiersze” i obejmuje tabele przejściowe.
- **Odłożone wyzwalacze (21h3)**: `Env::deferred` jest zawsze ustawione w instrukcji piszącej; w autocommit kolejkę tworzy i opróżnia `Shared::run`, więc zmiana w funkcji czeka do końca całej instrukcji. `check_deferred` działa w pętli, bo wyzwalacz może odłożyć następne.
  `WHEN` liczy się od razu, a stary i nowy wiersz są zapamiętane, dlatego tabeli z czekającym wywołaniem nie wolno zmienić (55006).
- **Tabele przejściowe (21h3)** to zasięg `Ctes` otaczający zapytania funkcji (`Ctes::transitions`), więc plan zawiera ich wiersze: **gdy `env.ctes` jest ustawione, nie wolno użyć ani zapisać wspólnego planu** (`shared_plan`, `shared_change`, `prepare_shared`).
- **`INSTEAD OF` (21h3)**: celem jest wtedy udawana tabela z kolumnami widoku i korzeniem 0 (`Target::instead`). **Nowy kod w INSERT/UPDATE/DELETE/MERGE, który dotyka drzewa celu, musi ją pominąć**, a wiersze celu czytać przez `Target::matching`.
- **Funkcje w opisie tabeli (0.9.0, 21h2)**: CHECK licz przez `Checks`, wpisy indeksu przez `exec::entries_of`/`checked_entries` (nie wprost `codec::index_entries`), a inne zapisane wyrażenia w `Env::cx_read_only` (funkcja może czytać, nie pisać; tylko `DEFAULT` idzie przez `Env::cx`).
  `Index::calls`/`Checks::calls` = trzeba kontekstu. **Nowe miejsce zapisujące wyrażenie w katalogu dopisz do `routine::dependents`** (DROP FUNCTION, przejęcie wywołania przez nowy wariant). Podmiana funkcji przebudowuje indeksy (`routine::rebuild_indexes`).
  Wiersz przeczytany przed wywołaniem wyzwalacza albo funkcji mógł się zmienić: **nowa droga zapisu po nich musi wołać `check_unmodified`** (27000), a numer ukrytego wiersza liczyć od nowa.
- **Parametry i wiersze z funkcji (0.9.0, 21h1)**: `Function::vars` to tylko parametry wejściowe, `params` – wszystkie (w PL/pgSQL `$n` liczy wszystkie, w SQL tylko wejściowe), `outs` – kolumny wyniku (przy `row_of` z tabeli, uzupełnia katalog). Wywołanie wiąż przez
  `Binder::choose`/`routine::bind_procedure`, nie ręcznie: to one ustawiają nazwy, `VARIADIC` i wartości domyślne. Funkcja, która zwraca wiersze (`returns_rows()`), nigdy nie jest wartością `Bound::User` w wyrażeniu, tylko argumentem `srf::Func::User`; funkcja z kilkoma kolumnami daje w wyrażeniu jeden wiersz `record` (23e). Nowa droga usuwania tabeli
  albo widoku musi wołać `routine::before_relation_drop`. Czy `CALL` da wiersz, wiadomo dopiero po wykonaniu (`StatementInfo::call`).
- **PL/pgSQL (0.9.0, 21d)**: zmienna w wyrażeniu to `Bound::Param`, a nazwy widzi `routine::Names`. Czy zmienna typu użytkownika ma pola, wiadomo dopiero przy wykonaniu (`Frame::has`; parser zna tylko `may_be_record`). Nowa instrukcja: parser, `Stmt`, wykonanie w `Run` i przypadek w `definition_errors`; czego nie ma, daje `0A000` przy `CREATE`.
  Pętla musi wołać `interrupt::check()`.
- **Zmiany w trakcie instrukcji (0.9.0, 21g)**: funkcja może zmienić dane i schemat, gdy wołająca ją instrukcja jeszcze czyta. Stąd cztery zasady. Nowa instrukcja DDL woła `env.check_unused(w, tabela, polecenie)` (`InUse` → 55006; przy samych indeksach `check_idle`).
  Nowe miejsce liczące wyrażenia albo źródła FROM w zmianie danych czyta ze snapshotu, gdy `exec::calls_writer`. Pamięć schematu czytaj tylko przez `Objects` (sprawdza `PageRead::has_private_schema`), a zapamiętany plan porównuj ze
  `routine::schema_epoch`. Powrót do savepointu musi wołać `catalog::keep_sequences`, bo numery sekwencji się nie cofają.
- **`EXCEPTION` i `COMMIT` w procedurze (21g)**: blok łapie tylko błędy SQL, nigdy `Io`, `Corruption`, przerwania ani `rowlock::retry_pending()`. `COMMIT` idzie przez `WriteView::commit_and_continue`; pozwala na niego `tx_control`
  (tylko `CALL`/`DO` w autocommit, nie pod `EXCEPTION`).
- **Stos przy funkcjach (21d, 21i)**: liczy się od `stack::bounds` (prawdziwe granice stosu wątku; zapas release `CALL_RESERVE = 256 KiB` / `HARD_RESERVE = 96 KiB`, debug `1536 KiB` / `1024 KiB`); gdy systemu nie da się zapytać, wraca stały limit od `routine::enter()` (`MAX_STACK` / `HARD_STACK`). **Nowe wejście do silnika, które wykonuje SQL, musi wołać `enter()`.**
  W rekurencji parsera trzymaj zmienne w osobnych funkcjach (`infix_chain`, `call_rest`): każdy bajt ramki liczy się ×100.
- **Tabele tymczasowe (0.10.0, 22c, `temp.rs`)**: zwykłe tabele w ukrytym schemacie sesji `pg_temp_N` tego samego pliku, więc drzewa, MVCC i rollback nie mają osobnego kodu. Schemat jest na ścieżce tylko, gdy sesja ma obiekty tymczasowe;
  ścieżka jest częścią klucza pamięci planów, więc reszta sesji nadal dzieli plany. Nazwę schematu od użytkownika zamieniaj przez `temp::real` (`pg_temp` → `pg_temp_N`), a **nowe miejsce, które wypisuje albo przeszukuje wszystkie obiekty bazy na życzenie sesji, musi pominąć cudze (`temp::visible`)**.
  Cudze obiekty blokuje sprawdzenie tekstu instrukcji (`check_foreign`), nie `resolve_*`, bo silnik sam wiąże cudze widoki przy `DROP` i `RENAME`. Każda droga commitu instrukcji SQL woła `temp::finish` (po odłożonych sprawdzeniach, przed WAL). Po sesji sprząta następny pisarz (`Db::tidy`), po awarii – otwarcie.
- **Widok zależny od klucza głównego (0.14.0, 26h)**: zapytanie, które czyta kolumny spoza `GROUP BY` tylko dzięki kluczowi, zgłasza przy planowaniu tabelę przez `operator::trace`, a `ddl::before_key_drop` znajduje takie widoki i polityki (`Target::PrimaryKey`) przed usunięciem klucza. Nowa instrukcja, która zabiera tabeli klucz, musi go wołać.
- **Kolumny generowane (0.10.0, 22d, `Column::generated`, `exec::Generated`)**: wyrażenie siedzi w `Column::default`, więc **kod czytający `default` musi sprawdzić `generated`**. Wartość liczy się z gotowego wiersza: po wyzwalaczach `BEFORE`, a przed NOT NULL, CHECK
  i kluczami. **Nowa droga zapisu wierszy musi wołać `Generated::fill`/`compute`**, a listę zmienianych kolumn uzupełnić przez `Table::add_generated` (inaczej indeks, klucz obcy albo wyzwalacz `UPDATE OF` nie zauważy zmiany). Pilnuje tego `random_changes_keep_columns_in_step`.
  `ddl::drop_column` może usunąć więcej niż jedną kolumnę, więc numerów kolumn po nim nie używaj bez sprawdzenia.
- **Kolumny `VIRTUAL` (0.12.0, 24a, `Table::virtuals`)**: w wierszu jest NULL, a wartość to wyrażenie wstawiane przy wiązaniu, dlatego **kolumnę tabeli zamieniaj na `Bound` przez `ScopeTable::value`, nigdy wprost `Bound::Column`**. Gdy wiersza może nie być (strona NULL-i, `old`/`new`), użyj opisu z `Table::computing()`: liczy wtedy
  odczyt wiersza (`decode_computed`, `Returning::add`), bo inaczej `coalesce(a, 0)` dałoby 0 zamiast NULL. Po zmianie kolumn wołaj `bind_virtuals` przed wiązaniem CHECK i WHEN, NOT NULL sprawdzaj przez `null_violation`, a wiersz do błędu wypisuj przez `failing_row`. Zapisane wyrażenie woła tylko funkcje wbudowane (`Binder::only_builtin`).
  Pilnuje tego `virtual_columns_match_stored_ones` (`tests/virtual_columns.rs`, `JADEITE_VIRTUAL_ROUNDS`/`SEED`).
- **Komentarze (0.10.0, 22e)**: są polem `comment` w opisie obiektu, więc `RENAME`, `SET SCHEMA`, przepisanie tabeli i `DROP` nie mają osobnego kodu. **Kod, który buduje opis obiektu od nowa (`CREATE OR REPLACE`, podmiana widoku), musi przenieść komentarz** (widok: `View::replacing`).
  Komentarz widoku zmaterializowanego leży w opisie tabeli, nie widoku. `Objects` dzieli po numerze sekwencji tylko jej stan (licznik); opis (nazwa, schemat, komentarz) zawsze czytaj z katalogu.
  Liquibase 5 zna `setTableRemarks` tylko dla klasy `PostgresDatabase`, stąd `JadeiteTableRemarksGenerator`.
- **`EXPLAIN` (0.10.0, 22f, `explain.rs`)**: zwykły opis powstaje w `exec/describe.rs` (bez pisarza), a `ANALYZE` wykonuje instrukcję zwykłą drogą z włączonym `Recorder`em. **Nowy węzeł planu musi dostać `id` z `plan::new_ids` i pomiar w `run.rs`,
  a nowa droga zmiany danych – wpis w opisie w obu miejscach (`exec.rs` i `describe.rs`)**; że drzewa są takie same, pilnuje `explained` w `differential.rs`. Bez `EXPLAIN` koszt to jedno sprawdzenie `Cx::traced`. Instrukcji z funkcji i wyzwalaczy nie opisujemy.
- **Łączenie celu ze źródłem (0.11.0, 23a, `exec::Pairs`, `Target::paired`; wcześniej tylko `MERGE`, 22f)**: wspólne dla `UPDATE ... FROM`, `DELETE ... USING` i `MERGE`. Pary są szukane przez `run::bucket` (ten sam skrót co JOIN, bo `1` = `1.0`; nigdy przez `push_key`), a cały warunek i tak jest sprawdzany na parze.
  Warunki tylko o źródle idą do jego zapytania (`FromSide::restrict`), także w `describe.rs`. Wiersze celu są szukane po kluczach ze źródła, gdy to tańsze niż zwykły odczyt (`Cx::key_budget`); w trakcie liczy przeczytane wiersze i w razie pomyłki wraca do zwykłego odczytu. W `MERGE` nigdy przy `WHEN NOT MATCHED BY SOURCE`,
  bo tam potrzebne są też wiersze bez pary.
- **`PRIMARY KEY DEFERRABLE` (0.10.0, 22g, `Index::primary`)**: zwykły klucz główny układa wiersze tabeli, więc nie może się powtórzyć nawet na chwilę. Odkładany jest dlatego indeksem jak UNIQUE DEFERRABLE, a `Table::primary_key` zostaje puste (ukryte numery wierszy).
  **Pytanie „czy tabela ma klucz główny” zadawaj przez `ddl::has_primary_key`**, a `primary_key` czytaj tylko jako układ drzewa.
- **`DISTINCT ON` (22g, `plan::distinct_on`)**: klucze są początkiem `SelectPlan::order`, a z każdej grupy zostaje pierwszy wiersz (`Query::first_of_group`). `distinct` jest wtedy też prawdą, więc nowy kod dla zwykłego DISTINCT musi sprawdzić `distinct_on == 0`.
- **`CREATE TABLE AS` (22g, `exec::create_table_as`)**: wiersze są liczone w całości, zanim tabela powstanie; po zapytaniu nazwa jest sprawdzana drugi raz, bo funkcja mogła utworzyć taką tabelę.
- **`currval` (22g, `seqmem.rs`)**: pamięć należy do sesji i nie cofa się po rollbacku; wątek widzi ją przez `seqmem::enter`, tak jak strefę. Wynik czytany po porcjach przełącza ją w `Rows::next`.
- **Zestawy grupowania (0.11.0, 23c, `GroupPlan::sets`, `run::group_by_sets`)**: osobna droga obok `Query::group`, tylko gdy zestawów jest co najmniej dwa; **zmianę w grupowaniu wprowadź w obu** (wspólny koniec: `finish_row`). „Czy zapytanie ma GROUP BY” pytaj przez `Select::is_grouped`, bo `GROUP BY ()` ma
  pustą listę wyrażeń. `Aggregate::direct` (argumenty przy `WITHIN GROUP`) czyta wiersz grupy, nie wiersz z FROM, więc nie ma go w `Aggregate::exprs`.
- **`WITH TIES` (23c, `SelectPlan::ties`)**: LIMIT nie jest wtedy górną granicą liczby wierszy; nowe miejsce, które obcina wiersze do LIMIT-u, musi to sprawdzić.
- **Funkcje z tabeli (0.11.0, 23b, `builtin.rs`)**: nie zajmują nazwy, więc nie dopisuj ich do `routine::DIRECT`; o pierwszeństwie własnej funkcji użytkownika decyduje `yields_to`. Funkcję zmienną dopisz do `builtin::is_volatile`, a zależną od strefy sesji zgłoś w `bind` (`zone::depends`).
- **`RETURNING old/new` (0.11.0, 23d, `exec::Returning`)**: wiersz do RETURNING buduje tylko `Returning::add(wiersz, stary, nowy)`. **Nowa droga zapisu wierszy musi podać oba**; plan `INSERT` z pamięci odpada, gdy zapytanie ich używa.
- **`NULLS NOT DISTINCT` (0.11.0, 23d, `Index::nulls_equal`)**: „czy NULL-e wykluczają konflikt” pytaj przez to pole, nie zakładaj, że NULL zawsze pasuje obok NULL-a. Nowa opcja `CREATE INDEX`, `UNIQUE` albo kolumny musi trafić też do `like.rs`, inaczej `LIKE` jej nie skopiuje.
- **`LISTEN`/`NOTIFY` (0.12.0, 24e)**: **nowa droga commitu instrukcji SQL musi wziąć `Notifier::turn` przed commitem i zawołać `publish` po nim**, a koniec instrukcji poza transakcją – `Temp::end_statement(czy się udała)`. To, co sesja zbiera do commitu, cofa `Temp::mark`/`restore` (razem z blokadami doradczymi). Powiadomienia nie biorą pisarza.
- **Blokady doradcze (0.11.0, 23b)**: blokady `_xact_` zwalnia koniec bloku sesji, a w autocommit koniec instrukcji (`end_statement`; przy wyniku czytanym porcjami `Rows::whole_statement`). **Nowa droga wykonania instrukcji w `Session` musi wołać jedno z nich**, a nowe cofanie do savepointu – `Holder::restore`.
- **Role (0.13.0, 25a1, `roles.rs`)**: kto działa, mówi zmienna wątku (`roles::enter`) ustawiana na instrukcję i w `Rows::next`, tak jak strefa; **nowe wejście wykonujące SQL musi ją ustawić**. `current_user` i `pg_has_role` liczą się przy wykonaniu, nigdy przy wiązaniu, bo plany są wspólne dla sesji. Bez sesji i w plikach sprzed formatu 29
  działa administrator `jadeite` (numer 0). Połączenie bez serwera to zawsze administrator, aż do `SET ROLE`. `"$user"` na ścieżce znaczy schemat roli tylko dla zwykłej roli; dla administratora nic nie znaczy, żeby schemat `jadeite` w starej bazie nie zaczął nagle zasłaniać `public`.
  Role trzymają się numerów, nie nazw. `SET ROLE` w JDBC przy otwartym pisarzu idzie przez niego, bo rola mogła powstać w tej transakcji. 
- **Logowanie rolą (0.13.0, 25a5)**: sprawdza je tylko rdzeń (`roles::log_in`, `Db::login`), a serwer podaje mu rolę przy otwieraniu bazy (`conn::connect`, klucze `login` i `loginOptional`, których klient nie może wysłać). Do tego czasu klient może wysłać tylko `OPEN`. Kto się zalogował, mówi `Acting::login`: tam wraca `RESET SESSION AUTHORIZATION`, a ustawienia
  z `ALTER ROLE ... SET` (`Settings::defaults`) są wartościami domyślnymi dla `RESET`. **Nowa czynność JDBC poza SQL, która dotyczy całej bazy albo plików, musi iść przez `Conn::administered`**, a nowe ustawienie z adresu, które dotyczy tylko jednego połączenia, dopisz do wyjątków w `Settings::decode` (inaczej zalogowana rola go nie poda).
- **Uprawnienia (0.13.0, 25a2, `privileges.rs`)**: sprawdzane przy wiązaniu, więc plan w pamięci należy też do roli i wersji schematu. O kogo pytać, mówi osłona w zmiennej wątku: `trusted()` (silnik sam wiąże zapisane wyrażenia, klucze obce, przebudowy: nic nie sprawdza), `names()` (`CREATE VIEW`, treść funkcji: tylko schematy),
  `stored()` (DEFAULT: tylko funkcje i sekwencje), `as_owner(widok)` (tabele widoku czyta jego właściciel). **Nowe miejsce, w którym silnik sam wiąże zapisany tekst, musi wziąć `trusted()`**, inaczej zwykła rola dostanie 42501 od pracy silnika. Kolumnę tabeli zamieniaj na `Bound` tylko przez `ScopeTable` (tam jest `denied`), a **nowa droga
  zapisu wierszy musi sprawdzić cel przez `Writes`**. Nowa instrukcja DDL: wpis w `privileges::ddl` (kto może), a gdy coś usuwa – `may_remove`, bo wpisy po usuniętych obiektach sprząta `tidy`. Nowa droga zmiany nazwy albo schematu przenosi wpis razem z kluczem obiektu. Nowy rodzaj obiektu dopisz do `Kind`. Funkcja sięgająca do plików: `check_file`.
  Szczegóły błędów z wartościami wiersza pokazuj tylko, gdy rola może czytać całą tabelę. Opis tabeli czytany poza instrukcją dekoduj z `CatalogCollations`, nie z mapami wątku (mogą być puste).
  Nieznana rola w `OWNER TO`: bez żadnych ról w bazie ostrzeżenie (migracje i zrzuty z `postgres`), inaczej 42704; w `GRANT` zawsze błąd, a w skrypcie pominięcie.
- **Prawa właściciela i nowe obiekty (0.13.0, 25a3)**: funkcję `SECURITY DEFINER` uruchamia `Host::definer` (rola i ustawienia na czas wywołania), więc **nowe wejście wykonujące treść funkcji musi go wołać**. Nowy obiekt zgłaszaj zawsze przez `privileges::created`/`created_for`: tam dostaje domyślne uprawnienia. Opcje widoku są w `ViewOptions`; przenoś całość, gdy budujesz `View` od nowa.
  `DROP OWNED` zna rodzaje obiektów po kluczu (`catalog::kind_of_key`); nowy rodzaj dopisz do `owned::remove_objects`. Typy usuwaj w kolejności z `ddl::users_first`. Czytając wpisy katalogu po znaczniku, odcinaj go przez `strip_prefix`, bo w uszkodzonym drzewie klucz może być pusty.
- **Polityki wierszy (0.13.0, 25a4, `policy.rs`)**: **nowa droga odczytu tabeli musi zapytać `Rules::of` i dołożyć `Rules::using` przed warunek użytkownika (`policy::before`), a nowa droga zapisu wierszy zawołać `Target::secured` i `enforce` z `RowChecks`** albo, jak szybkie drogi, ustąpić, gdy `Env::limited`.
  Warunek z funkcją użytkownika nie może działać przed politykami. Kolejność przy zapisie: wyzwalacze `BEFORE`, kolumny generowane, polityki, dopiero potem NOT NULL i CHECK. Polityki `SELECT` liczą się przy zapisie tylko, gdy instrukcja czyta kolumny celu; odczyt zaznacza `Table::may_read`, więc nowe miejsce czytające kolumnę celu poza `ScopeTable` musi go zawołać.
  Szczegóły błędów z wartościami wiersza są ukryte, gdy rolę ograniczają polityki. `TRUNCATE` i klucze obce polityk nie pytają. `row_security` jest częścią klucza pamięci planów. Zapisane teksty widoków i polityk czytaj razem przez `catalog::load_queries`.
- **Partycje (0.13.0, 25b)**: partycja to zwykła `Table` z własnym drzewem, a tabela główna nie ma danych (`root` = 0), tylko definicje. `catalog::load` wczytuje całą rodzinę, `load_all`/`load_one` nie; bez niej `Table::loaded_leaves()` daje błąd. **Nowa droga odczytu albo zapisu, która sięga po `t.root`, musi najpierw sprawdzić, czy tabela jest partycjonowana**;
  zapis idzie przez `exec::Spots`, a szybkie drogi (plan `INSERT` z pamięci, `shared_change`) ustępują przy każdej tabeli partycjonowanej i każdej partycji. Klucz wiersza czytanego przez tabelę główną zaczyna się numerem liścia, więc rozdzielaj go przez `partition::place`/`split_key`.
  **Nowa zmiana `ALTER TABLE` musi mieć przypadek w `partitions::alter_family`**, a nowy rodzaj rzeczy w opisie tabeli – znacznik „od rodzica” i miejsce w `inherit` oraz `lose` (`DETACH`). Klucz podziału może wołać funkcje użytkownika: partycję wybieraj przez `exec::routed`/`with_calls` (dają dostęp do bazy), a po zmianie, która może
  zmienić wynik zapisanych wyrażeń, wołaj `partitions::recheck` (robi to `rebuild_indexes_with`). Opis tabeli z granicami typu użytkownika da się odczytać dopiero po ustawieniu map typów. Partycja ma zawsze te same kolumny w tej samej kolejności co tabela główna; reszta kodu na tym polega. Wiersz przeniesiony do innej partycji to dla wyzwalaczy `DELETE` i `INSERT`.
- **Dziedziczenie tabel (0.15.0, 27c)**: `Table` z katalogu to zawsze sama tabela, bez dzieci: tak widzą ją klucze obce, indeksy i DDL. Instrukcja SQL bez `ONLY` dostaje zamiast niej tabelę rodzinną (bez klucza i indeksów, liście = ona i wszyscy potomkowie) i idzie drogami partycji. **Nowe miejsce, które bierze tabelę wymienioną w instrukcji, musi przejść przez
  `Table::named`**, a INSERT i COPY świadomie nie. Zapis dostaje wiersz w układzie rodzica, a `Spots` łączy go z pełnym wierszem dziecka. Ukryta kolumna `tableoid` ma numer, pod którym dziecko ma własną kolumnę, więc warunki dla pojedynczej tabeli rodziny układa `access::for_member`. Nowa zmiana `ALTER TABLE` na kolumnie albo CHECK musi mieć przypadek w
  `ddl/inheritance::change` i `refuse_inherited`; po każdej zmianie u rodzica pochodzenie u dzieci poprawia `settle`. Między zmianą rodzica a dziecka rodzina jest „rozdarta” (`Kin::torn`): odczyt daje 55006, a nie uszkodzenie.
- **`pg_catalog` (0.13.0, 25c, `sql/pg/`)**: zapytanie czyta `Dump`, spis całego katalogu budowany przy pierwszym użyciu i pamiętany w `Objects` dla (wersja schematu, `search_path`); plan z nim nie trafia do pamięci planów. Numer leży w opisie obiektu (pole `oid`, `0` = nadaj przy zapisie): kod, który **kopiuje** opis do nowego obiektu, musi go wyzerować, a ten, który
  buduje od nowa opis istniejącego (`CREATE OR REPLACE`), przenieść, tak jak komentarz. Pilnuje tego `check_numbers` w `schema_changes.rs`. Skrót nazwy (`Numbers::give`) mają tylko role, NOT NULL i to, co wbudowane.
  **Nowy rodzaj obiektu dopisz do `Dump::load`, do wierszy w `rows.rs` i do `check_catalog` w `schema_changes.rs`**, nową funkcję wbudowaną do `procs.rs`, a typ do `types.rs`, w obu z numerem z PostgreSQL. Nazwy z katalogu mają pierwszeństwo przed tabelami użytkownika, ale nie przed nazwami z `WITH`.
  Zapisane wyrażenie nie może czytać spisu (`Session::stored`), bo zmieniałoby wynik po `RENAME`; widok może, byle bez stałej `regclass` obiektu użytkownika. Typ `reg*` odrzuca `ddl::storable`.
- **Kilku piszących naraz (0.13.0, 25d, `concurrentWrites`)**: transakcja ma pisarza tylko na czas instrukcji i commitu; pomiędzy nimi jej strony są prywatne, a `WriteView::resume` przenosi je na nowszy stan albo nanosi od nowa listę zmian (`draft::Log`). Dlatego **zmiana strony, która nie idzie przez `insert`/`delete` B+drzewa, musi wołać `note_unlogged`** (inaczej zginie),
  a **nowa droga zapisu wierszy musi, oprócz `rowlock::write`, sprawdzić klucz i wartości `UNIQUE` przed wstawieniem i zablokować je po nim** (`exec::check_key`/`hold_key`, `claim_value`; odwrotna kolejność blokuje cudzy wiersz). Kto trafi na blokadę, cofa całą instrukcję i wykonuje ją od nowa, więc to, co instrukcja robi poza stronami (komunikaty, powiadomienia, blokady doradcze),
  musi się cofać w `Temp::undo_statement`. Nowa instrukcja, która potrzebuje bazy dla siebie, idzie przez bramkę (`rowlock::pass_gate`). Blokady oddawaj dopiero po opublikowaniu commitu, nigdy przed fsync: wcześniejsze oddanie gubi zmiany. Bez opcji ta droga ma nie kosztować nic poza jednym sprawdzeniem.
- **Wbudowana funkcja wyzwalacza (0.14.0, 26a, `trigger::Handler`)**: `tsvector_update_trigger` nie ma wpisu w katalogu; wyzwalacz ma w opisie schemat `pg_catalog`, a liczy ją `update_tsvector`. Kod, który szuka funkcji wyzwalacza po nazwie, musi najpierw spytać `is_builtin`.
- **`EXECUTE` (0.14.0, 26b)**: samo niczego nie wykonuje, tylko zamienia się w przygotowaną instrukcję. **Każde wejście wykonujące SQL musi najpierw zapytać `Prepared::runs_prepared()`** i wykonać to, co odda `expand`. O wyniku i zapisie wiadomo dopiero po rozwinięciu (`StatementInfo::executes`).
- **`txid_current` (26b)**: numer commitu, którym transakcja się stanie (`WriteView::number`), więc potrzebuje pisarza i kontekstu wykonania: `Bound::asks_transaction()` jest częścią `has_subquery()` i `routine::is_used()`.
- **`specific_name` (26b)**: w SQL `nazwa_numer`, jak w PostgreSQL; w trybie katalogu JDBC sygnatura. Bierz ją zawsze z `system::specific_name`.
- **Oryginalny generator jOOQ (26b)** połyka błędy zapytań i tylko je loguje, a to, co baza potrafi, poznaje po `information_schema.tables` i `columns`, które dlatego pokazują też tabele systemowe. Pilnuje tego `JooqGeneratorTest`.
- **`xml` i `money` (0.13.0, 25e)**: składnia SQL/XML używa węzła `Expr::Json` (`JsonSyntax::Xml`), więc przejścia po wyrażeniach działają bez zmian, a po związaniu to zwykłe `Bound::Call` z nazwami elementów w pierwszym argumencie. Nazwa elementu wzięta z kolumny bez `AS` musi zgłosić się przez `Recorder::item`, inaczej `RENAME COLUMN` zmieniłby XML w widoku.
  Waluta jedzie w `SessionZone` razem ze strefą, więc „czy sesja jest zwyczajna” pytaj przez `zone::is_default()`, a `is_utc()` tylko o strefę; tekst zależny od waluty zgłasza `zone::depends_on_types`, tak jak strefę.
  `Xml::trusted` tylko dla tekstu, który na pewno jest poprawny; reszta przez `Xml::parse`. Do Javy oba typy idą jak `ENUM` (kolumna z nazwą typu), ale wartość `money` ma własny znacznik (grosze i tekst), a wyjątki dla nich rozpoznaje `Wire.isText`. Parsery Javy w `JadeiteSQLXML` mają wyłączone DTD i zewnętrzne encje: nowy musi mieć to samo.
- **Kursory (0.14.0, 26d)**: `DECLARE` jest zwykłym zapytaniem (może potrzebować pisarza), a `FETCH`, `MOVE` i `CLOSE` poleceniem sesji, jak `SHOW`. Nowe miejsce w PL/pgSQL sięga do kursorów przez `cursor::with`. Koniec transakcji i instrukcji zgłasza im `Temp`; **nowa droga, która cofa albo ponawia instrukcję, musi przywrócić też kursory** (`Temp::undo_statement`, `Cursors::restore_all`).
  `WHERE CURRENT OF` wiąże się ze stałą, więc taka instrukcja nie może trafić do pamięci planów (`stable_words`). Zmienna `refcursor` to `Value::Text`, dlatego `routine::fits` przepuszcza parametr tekstowy na miejsce typu `refcursor`.
- **Wartości specjalne (0.14.0, 26c)**: **nowe działanie na dacie, chwili albo interwale musi najpierw zapytać `is_finite`**, a na `numeric` – `is_nan`/`is_infinite` (liczenie na skrajnych liczbach da śmieci albo przepełnienie). W sterowniku Javy każda nowa zamiana daty pyta najpierw `Infinity.of`.
- **`now` i `today` w tekście (0.14.0, 26c, `datetime/words.rs`)**: chwila leży w zmiennej wątku (`words::at`), którą ustawia instrukcja ze słowem zależnym od zegara (`Parsed::clock`) i każde wywołanie funkcji; **nowe wejście wykonujące SQL musi ją ustawić**, a miejsce zapamiętujące plan – sprawdzić `stable_words`. Zapisane wyrażenie z takim słowem → 0A000 (`expr::stored_literal`),
  a rzutowanie tekstu na datę zgłasza zależność od sesji (indeks → 42P17). Rzutowanie tekstu na datę w trakcie wykonania idzie przez `expr::text_to_moment`.
- **Skrypty (0.11.0, 23g3, `script.rs`)**: to samo dzielenie na instrukcje jest też w Javie (`SqlText.split`), więc nową składnię ze średnikiem w środku dopisz w obu miejscach. Nowa instrukcja, której PostgreSQL używa tylko do administracji, trafia do `kind`.
  Porcje danych `COPY` to osobne instrukcje: gdy wynik `COPY` zacznie zależeć od czegoś jeszcze na końcu instrukcji, dopisz to do `can_split`. Po błędzie bez pomijania transakcja musi zostać przerwana (`Transaction::fail`).
- **Klauzule i ustawienia bez skutku (0.11.0, 23g2)**: klauzulę PostgreSQL, która nie zmienia danych ani wyników, przyjmuj przez `Parser::ignore` (ostrzeżenie przy wykonaniu) i sprawdzaj nazwy obiektów. Parametr PostgreSQL dopisz do `settings::FIXED` z wartością, która naprawdę obowiązuje.
- **DEFAULT a własna sekwencja (23g2, `ddl::settle_default`)**: `Column::sequence` z pustym `default` znaczy SERIAL (`nextval` tej sekwencji); kolumna z własną sekwencją, ale bez wartości domyślnej ma zapisane `Expr::Null`. Zmieniając `default` albo `sequence`, wołaj `settle_default`.
- **`NOT VALID` (23g2, `Check::not_valid`, `ForeignKey::not_valid`)**: stare wiersze mogą łamać takie ograniczenie, więc nowe miejsce sprawdzające istniejące dane (integralność, przepisanie tabeli) musi je pominąć. Nowe wiersze są sprawdzane zawsze.
- **`LIKE 'abc%'` (23g2, `access::Limits::starts_with`)**: zakres tylko na kluczach ułożonych po bajtach (`Collation::is_default`) i przy deterministycznym sortowaniu warunku.
- **Nazwy w zapisanych wyrażeniach (0.10.0, 22d i 22i, `expr::stored_path`, `names.rs`)**: funkcje, typy, sortowania i sekwencje z CHECK, DEFAULT, WHEN, indeksów, domen i kolumn generowanych są szukane tylko w schemacie obiektu i w `public`, nigdy w `search_path` sesji. Nazwa z innego
  schematu dostaje go w tekście przy tworzeniu (`names::anchored`), także gdy ścieżka sesji jej nie widzi (23j). Obie implementacje `Lookup::functions` muszą zbierać warianty ze wszystkich schematów ścieżki, bo inaczej indeks liczy co innego niż zapytanie. **Nowe miejsce zapisujące wyrażenie w katalogu musi iść przez `anchored`, być wiązane przez `Session::with_stored_path` albo `in_schema` i trafić do `names::moved` oraz `labels::renamed`** (inaczej `RENAME`, `SET SCHEMA` albo `RENAME VALUE` je zepsuje, a tabeli nie da się otworzyć).
  Zwykły przypadek (`public` i domyślna ścieżka) nic nie kopiuje; bez tego skrótu zapis zwalniał o 10%.
- **Zależności w zapisanych tekstach (audyt 0.10.0)**: co używa typu, sortowania albo sekwencji, mówi `names::dependents`, a funkcji – `routine::dependents`; `DROP` i `CASCADE` korzystają tylko z nich. Opisy odwołują się do siebie nawzajem, więc **przed przeniesieniem albo zmianą nazwy
  przeczytaj wszystkie opisy, a dopiero potem zapisuj**. Każda implementacja `Lookup`, która wiąże zapisany tekst, musi mieć `swap_path`/`restore_path`, a kod czytający opis tabeli – ustawione mapy typów (`ENUM`, domeny). Zmiana, przez którą wyrażenie z indeksu może dać błąd dla istniejącego wiersza
  (funkcja, domena), musi zbudować ten indeks od nowa (`routine::rebuild_indexes_with`), bo usunięcie wiersza liczy wpis ponownie.
- **`CASCADE` może zmienić tabelę, którą masz w ręku (audyt 0.10.0)**: `Dependent::Domain` usuwa całą domenę z jej kolumnami w każdej tabeli. Po `routine::drop_list` opis tabeli czytaj od nowa (`drop_owned_sequence`, `drop_tables`), a numer kolumny szukaj po nazwie.
- **`VALUE` w `CHECK` domeny** ma sortowanie typu bazowego, jak w PostgreSQL; `COLLATE` domeny działa dopiero w domenach zbudowanych na niej.
- **Rzutowanie na domenę nie jest stałą (audyt 0.10.0)**: jej `CHECK` może wołać funkcję użytkownika, a tej nie wolno liczyć przy wyborze klucza lub indeksu (`Cx.source` jest wtedy pożyczone).
- **Panika w instrukcji (audyt 0.10.0)**: `Transaction::sql`/`run` ustawiają `failed` przed pracą i zdejmują dopiero po niej. Nowa droga wykonania SQL w transakcji musi robić to samo.
- **Funkcje skalarne** (9b+, `func.rs`): wybór wariantu jak w PostgreSQL – liczba całkowita w `ceil`/`floor`/`trunc`/`sign`/`sqrt`…
  idzie jako `double precision`, `numeric` zostaje `numeric`; `extract` zwraca `numeric` (sekundy ze skalą 6), `date_part` – `double`;
  `date_trunc(date)` daje `timestamptz`. Składnia specjalna (`extract(f FROM x)`, `substring(x FROM a FOR b)`, `position(a IN b)`,
  `trim(BOTH x FROM y)`, `overlay(... PLACING ...)`) jest w parserze zamieniana na zwykłe wywołanie (`special_call`). Literał bez typu
  w drugim argumencie `substring` to wyrażenie regularne (jak w PostgreSQL, od 0.5.0 działa). Błąd literału przy wiązaniu (`left('a', 'b')` → 22P02)
  zgłasza `func::Fail`, nie 42883. `concat`, `concat_ws` i funkcje dat na `timestamptz` są STABLE (zależą od strefy sesji), więc
  indeks na nich → 42P17 (`Bound::is_immutable`); `random()` jest zmienne (`is_volatile`). `concat` pisze boolean jako `t`/`f`
  (postać wyjściowa), choć `true::text` = `true`.
- **`SELECT ... FOR UPDATE`** (9b+ krok 2; także `NO KEY UPDATE`, `SHARE`, `KEY SHARE`, `OF`, `NOWAIT`, `SKIP LOCKED`, przed lub za
  LIMIT): w modelu jednego pisarza blokadą jest sama transakcja pisząca. Taki SELECT ma `writes()` = true (`Parsed::lock`), więc
  `Db::query` wykonuje go jako transakcję piszącą (autocommit: blokada na czas instrukcji, jak w PostgreSQL). JDBC w READ COMMITTED (0.7.0, 19f,
  decyzja właściciela: wariant B z `docs/row-locks.md`) blokuje **pojedyncze wiersze** (`src/rowlock.rs`, `Session::lock_rows`): pisarz tylko na czas
  instrukcji, blokady w bloku sesji do `commit`/`rollback`/powrotu do savepointu, siły i konflikty jak w PostgreSQL, `SKIP LOCKED` pomija, `NOWAIT` → 55P03,
  zakleszczenie → 40P01, osłona 1 s (`GRACE`) dla pisarza bez własnych blokad. Czego nie da się nazwać kluczem głównym (tabela bez klucza, widok, podzapytanie)
  i ponad 10 000 wierszy – cała baza jak dawniej (pisarz do `commit`). **Nowa droga zapisu wierszy musi wołać `rowlock::write`** (zmiana tabeli w całości –
  `rowlock::table`), inaczej ominie cudze blokady. SERIALIZABLE i `db.begin()` trzymają pisarza od początku. Snapshot tylko
  do odczytu → 25006, `EXPLAIN` niczego nie blokuje. Planer sprawdza reguły PostgreSQL (`check_locks` i `CheckSelectLocking`: DISTINCT,
  GROUP BY, HAVING, agregaty, okna, UNION → 0A000; nieznana nazwa w OF → 42P01; OF na funkcji lub WITH i strona NULL-i złączenia
  zewnętrznego → 0A000). Hibernate wysyła `for no key update of e1_0 [nowait]`.
- **`real` i `char(n)`** (9b+ krok 3, format 11; decyzja właściciela: semantyka PostgreSQL, `Value::Real(f32)`, `Value::Char(String)`):
  `real op real` = `real`, `real` z każdą inną liczbą = `double precision` (`1::real / 3` to double – PostgreSQL wybiera `float84div`);
  `sum(real)` dodaje w f32, `avg(real)` w f64; `real → numeric` przez 6 cyfr znaczących (`Numeric::from_f32`); tekst `real` najkrótszy
  dla f32, wykładnik od 10⁶ (`float_to_text`). Klucz `real` w dostępie (`access::key_value`) tylko ze stałej `real`: `r > 0.1` (double)
  z granicą zaokrągloną do `0.1::real` gubiłoby wiersze równe `0.1::real`. `Value::Char` trzyma tekst dopełniony; `as_str()` zwraca go
  bez spacji na końcu (= rzutowanie na text), więc funkcje tekstowe, `||`, LIKE i porównania działają jak w PostgreSQL bez osobnego kodu;
  wyjątki z postacią wyjściową (ze spacjami): `Display`, `concat`, `octet_length`, `to_jsonb`. Porównanie `text = char`: char bez spacji,
  tekst bez zmian (jak `texteq`). `ALTER ... TYPE` z `char` lub na `char` zawsze przepisuje tabelę (`wider_text`). JDBC (protokół 2):
  `setFloat` wysyła `real` (jak pgjdbc), `getObject` daje `Float`/`String` ze spacjami, `getDouble(real)` przez tekst (0.1, nie 0.1000000015).
- **Tablice (0.3.0, krok 1)**: `DataType::Array(ArrayType)` – typ elementów (`ScalarType`) trzymany wprost w enumie (bez globalnego
  mutexu ani `Box::leak`), więc `DataType` jest `Copy` i mały; `Value::Array(Box<Array>)` (`Value` 32 B). Parser: typ `t[]`,
  `t[n][]`, `t ARRAY[n]` (rozmiary ignorowane), indeksy tylko za kolumną, parametrem i nawiasem (jak gramatyka PostgreSQL), `ARRAY[[..]]`,
  `ARRAY(SELECT)` (`SubqueryKind::Array`), `op ANY/ALL (wyrażenie)` (`Expr::QuantifiedArray`), `UPDATE SET a[i] = v` (kilka przypisań do
  elementów tej samej kolumny działa po kolei). Wiązanie: `ARRAY[...]::t[]` przekazuje typ elementu literałom (`array` z `hint`); indeks
  przez rzutowanie przy przypisaniu na `integer` (`'2'`, `1.6` → 2); wycinek, gdy któraś część ma `:` – wtedy samo `[i]` to `[1:i]`;
  `int[] = bigint[]` dostaje wspólny typ (`comparable` → `common_type`, który porównuje rangi typów elementów). `unnest` w FROM przyjmuje
  dowolne wyrażenie tablicowe (elementy w kolejności wierszowej). Rzutowanie tablicy liczb na wektor: `vecfn::array_to_vector` (1 argument –
  tablica). Nazwa kolumny jak w PostgreSQL: funkcja z jedną kolumną bez nazwanego wyniku (`generate_series`, `unnest`, `*_object_keys`)
  bierze nazwę od aliasu; `*_elements` mają `value`, `*_each` – `key`, `value`.
- `free` na macOS jest drogie (czyta zegar), więc proste zapytania kosztują głównie alokacje. Zapytanie z jedną
  tabelą ma w `plan::select` drogę bez list; `Bound` ma zostać mały (40 B). Duże gałęzie `bind`/`eval`
  są w osobnych funkcjach (`bind_nested`, `eval_nested`), bo powiększały ramkę stosu rekurencji.
- UPDATE/DELETE najpierw zbierają pasujące wiersze, potem zmieniają drzewo. Zmienione klucze UPDATE
  wstawia na końcu, więc `SET id = id + 1` działa zawsze (świadoma różnica: PostgreSQL bywa tu
  zależny od kolejności i zgłasza 23505).
- Zagnieżdżenie wyrażeń ≤ 100 (`MAX_NESTING`, ochrona stosu; AND/OR są płaskie). Więcej → `54001`.
  Podzapytanie liczy się za 8 poziomów, CASE za 2; drzewo FROM też ma limit (do 99 JOIN-ów).
- **Stos** (audyt, grudzień 2026): wywołania z Javy działają na stosie wątku JVM (zwykle 1 MiB, część zajmuje Java), a przepełnienie
  stosu w kodzie natywnym kończy cały proces – nie da się go złapać jak paniki. Najgłębsze dozwolone wejścia (JSON 1000 poziomów, 100
  poziomów wyrażeń, 99 JOIN-ów, 11 podzapytań, `tsquery` 200 poziomów) muszą się mieścić w małym stosie w wersji release – pilnuje tego test
  `deepest_inputs_fit_on_a_small_stack` (`tests/sql.rs`, `496 KiB` na macOS ARM / `608 KiB` na innych systemach w release, w debug 8 MiB). Parser JSON (`Parser::value`), `tree()` i `Node::to_tree` są
  iteracyjne (jawny stos na stercie): rekurencyjny parser brał przy 1000 poziomach ~700 KiB. Dziś najgorzej `@>` na dokumencie 1000
  poziomów (~360 KiB). **Nowa rekurencja po danych użytkownika = nowy przypadek w tym teście.**
  Największe ramki ma Windows x64 (o ok. 1/3 więcej niż Mac z ARM, dlatego tam większy próg w teście). Argumenty wiąż w małej funkcji (`Binder::bind_all`), a dopiero potem wołaj tę z dużą ramką (`call_with`, `srf::bind_with`).
- Wyłączna blokada pliku → `Error::Locked` przy drugim otwarciu (`storage::lock_exclusive`). Linux/macOS: `File::try_lock` (`flock`,
  umowna – plik da się czytać). Windows (decyzja właściciela, grudzień 2026): blokady są tam twarde, a `try_lock` blokuje cały plik,
  więc otwartej bazy nie dało się nawet skopiować (4 testy padały w CI). Jak SQLite: `LockFileEx` na jednym bajcie pod `1 << 62`,
  za końcem pliku – **jedno z dwóch miejsc `unsafe` w rdzeniu** (obok `src/stack.rs`, które pyta system o granice stosu wątku; własne deklaracje bez nowych zależności).
- **Kopia zapasowa** (decyzje właściciela, grudzień 2026: struktura `BackupOptions`, istniejący plik = błąd `AlreadyExists`,
  kompaktowanie później): strony snapshotu `0..page_count` przez `Snapshot::each_page` (`page_version(.., keep: false)` – bez
  wkładania do cache), każda sprawdzona (CRC/podpis), więc uszkodzenie źródła przerywa kopię zamiast ją skazić. `Encryption::Same`
  używa bieżącego bloku klucza (`Pager::key_block`, aktualizowany w `change_password`) i tego samego klucza danych; `Password`
  generuje nowy klucz. Zapis do `<cel>-partial` (pozostałość zastępowana), fsync, `rename`, fsync katalogu. Istnienie celu
  i `<cel>-wal` sprawdzane przed startem (wyścig z kimś, kto w tej chwili tworzy plik, nie jest wykluczony).
- **`BACKUP TO` (0.9.0, 21a)**: wykonują je `Db::execute` i `Session::execute` (nie executor), bez pisarza. W trybie serwerowym ścieżkę ogranicza rdzeń (`SessionHandle::confine_to`, `backup::confine` → 42501), bo serwer w Javie
  nie czyta SQL. **Nowa instrukcja SQL, która dotyka plików, musi przejść przez to samo ograniczenie.** Jeden cel = jedna kopia naraz w procesie (`backup::RUNNING`).
- **Kompresja** (decyzja właściciela, grudzień 2026: LZ4, domyślnie włączona, tylko gdy oszczędza): decyzję podejmuje
  `make_payload` przy każdym zapisie wartości > 1000 B. Kompresja do łańcucha tylko, gdy zmniejsza liczbę stron (inaczej
  odczyt płaciłby za rozpakowanie bez zysku). `Options::compression = false` dotyczy tylko nowych zapisów; stare skompresowane
  wartości dalej się czytają. `unpack` przed alokacją sprawdza długość (≤ 1 GiB i ≤ 256 × rozmiar strumienia).
  `check_integrity` rozpakowuje każdą skompresowaną wartość. Razem z szyfrowaniem rozmiar zajętego miejsca zdradza
  ściśliwość danych (atak typu CRIME, gdy w jednej wartości są sekret i dane atakującego) – udokumentowane na stronie (`limitations.md`).

### Znane ograniczenia
- JDBC: brak wyników modyfikowalnych i `TYPE_SCROLL_SENSITIVE` (przewijany wynik trzyma wszystkie wiersze w pamięci), sekwencji `{fn ...}`; `Blob` ≥ 256 KiB strumieniuje porcjami przez FFI/TCP z przelewem > 2 MiB (0.16.0, 28d), `Clob` to nadal kopia całej wartości w pamięci (`text`, bez dużych obiektów `oid`); `busyTimeout`
  i inne ustawienia są wspólne dla bazy (bierze je pierwsze połączenie); `date_trunc(.., ?)` z `java.sql.Timestamp` liczy
  na czasie lokalnym JVM (świadomie: sesja jest w UTC, a pgjdbc ustawia jej strefę JVM); lokalny `./mvnw package` wkłada do JAR-a tylko bibliotekę bieżącego
  systemu (komplet składa CI); `getIndexInfo`: `CARDINALITY`/`PAGES` = 0.
- Liquibase: `createTrigger` i `createFunction` są tylko w płatnej wersji (wyzwalacze przez `<sql>`); `diff` nietestowane, `generateChangelog` tylko podstawowo.
- `SET` działa dla `search_path` (22a), `TIME ZONE` (18l), `lc_monetary` (0.13.0), `synchronous_commit` (19g), `default_text_search_config` (0.14.0), `work_mem` i `maintenance_work_mem` (0.16.0, 28a), parametrów `hnsw.*` (8d2a), `check_function_bodies` i własnych (`app.x`, 23g2); inne znane parametry PostgreSQL są przyjmowane bez skutku (`settings::FIXED`), nieznane → `0A000`. `set_config` w funkcji zmienia tylko własne parametry.
- `OWNED BY` (23g2): jedna sekwencja na kolumnę, nie na kolumnie generowanej. Treść `BEGIN ATOMIC`/`RETURN` jest tekstem, więc nie tworzy zależności od tabel (w PostgreSQL tak).
- Daty: lata 1–294246, bez lat przed naszą erą (22008), tylko `DateStyle` ISO, MDY. `INTERVAL`: brak wyjścia w stylu SQL-standard / ISO i `IntervalStyle`, wejścia ISO w postaci
  `P0001-02-03T04:05:06`, zapisu `interval(p) '...'` (precyzja przed literałem).
- `real` i `char(n)`: brak `national character` i `char varying` pod nazwą `nchar varying`; wynik działań na `real` liczony w f64
  i zaokrąglany do f32 (dla `+ - * /` to dokładnie wynik działania na f32, jak w PostgreSQL).
- Blokady wierszy (19f) tylko w JDBC READ COMMITTED i tylko po kluczu głównym; inaczej `FOR UPDATE` blokuje całą bazę. Bez `concurrentWrites` pisze jedna transakcja naraz,
  więc dwie transakcje zmieniające różne wiersze czekają na siebie, a zapis obok blokady młodszej niż sekunda czeka do tej sekundy. Blokada w podzapytaniu
  w FROM nie sprawdza reguł (DISTINCT, GROUP BY...) wewnątrz podzapytania.
- `pg_catalog` (25c): puste `pg_amop`, `pg_amproc`, `pg_stats`; funkcji stojących za operatorami wbudowanymi (`int4eq`) nie ma w `pg_proc`, więc `oprcode` ma wtedy nazwę bez numeru; brak `pg_toast`, kolumn systemowych poza `tableoid`, warunku partycji (`pg_get_partition_constraintdef` = NULL); klucz podziału z wyrażenia ma zawsze sortowanie domyślne; `currval` tylko ze stałą nazwą.
  Typ złożony i indeks albo tabela i `ENUM` mogą mieć u nas tę samą nazwę; `'x'::regclass` znajduje wtedy to, co nie jest typem złożonym, a `'x'::regtype` to, co nie jest tabelą.
- Strefy czasowe: przesunięcie najwyżej ±18 h (granica `ZoneOffset` w Javie; PostgreSQL do 167 h); nowa wersja danych IANA może
  zmienić wynik `AT TIME ZONE`, więc indeks na takim wyrażeniu trzeba wtedy utworzyć od nowa (tak samo w PostgreSQL).
- Funkcje skalarne: `to_date` bez roku → 22008 (PostgreSQL daje datę BC); regex: bez `(?b)`, `(?e)` i nazwanych elementów (`[.zero.]`), a wzorzec z `\1` wymagający ponad 2 mln prób → 54000;
  `CREATE INDEX t ((localtime))` wymaga podwójnych nawiasów (PostgreSQL przyjmuje też pojedyncze).
- Funkcje użytkownika (21c–21i): w `CHECK`, indeksie, `USING` i `WHEN` tylko czytają (zapis → `0A000`); `LANGUAGE sql` (jedna lub więcej instrukcji, w tym DML i sekwencje w `VOLATILE`) albo PL/pgSQL; `SELECT` wywołujący funkcję piszącą dostaje pisarza (`Shared::calls_writer` z bezblokadowym `Objects::no_writing_version`, `Db::describe().writes`, `ReadTransaction` → `25006`); głębokość rekurencji zależy od rozmiaru stosu wątku (`core/src/stack.rs`, w Javie `-Xss`; stały limit zapasowy, gdy system nie podaje granic) → `54001`; w `RETURNING` tylko `IMMUTABLE`; funkcji wbudowanej nie można przeciążyć. Parametr ani wynik typu `record` nie działa (`0A000`), `RETURNS record` wymaga parametrów `OUT`, wiersze są zbierane w pamięci, a funkcja `SETOF` w `INSERT ... VALUES` → `0A000`.
- Wyzwalacze: limit głębokości `MAX_TRIGGER_DEPTH = 32` (`54001`); `ENABLE`/`DISABLE TRIGGER { name | ALL | USER }` działa (21j, bit 64 w flagach formatu 24); brak `ENABLE REPLICA`/`ALWAYS TRIGGER` i `CREATE CONSTRAINT TRIGGER ... FROM tabela` (`0A000`); wiersze tabel przejściowych i odłożonych wywołań są w pamięci; kaskady działają przed wyzwalaczami `AFTER`, a nie na zmianę z nimi według nazw jak w PostgreSQL.
- PL/pgSQL (21d–21i): pole typu `record` w zmiennej rekordowej można czytać tylko w całości (`(r.f).x` nie działa); `EXECUTE` bez `SET` (także `SET CONSTRAINTS`), `SAVEPOINT`, `VACUUM`, `BACKUP`. Komunikaty `RAISE NOTICE`/`INFO`/`WARNING` idą do JDBC jako `SQLWarning`, błędy podają numer linii (`Where:`, `PG_EXCEPTION_CONTEXT`), a `IF [NOT] EXISTS (SELECT ...)` pamięta plan (`ReadyPlan::Exists`). Sondy zgodności CI: `routines.sql` i `triggers.sql`.
- Wiersz jako wartość (23e; typ `record`, nie nazwany typ złożony): nie do kolumny, nie jako parametr; `pg_typeof(t)` daje `record`. Typ wiersza tabeli (`ROW(...)::t`, 23f) tylko w zapytaniach: w zapisanych wyrażeniach `0A000`, w widoku tylko `NULL::t` i z tekstu, a taki widok blokuje `RENAME COLUMN` w tej tabeli; nie działa w `RETURNING` ani w kolumnach `JSON_TABLE`. Widok czytający `(q.r).nazwa` blokuje `RENAME COLUMN` tej kolumny (`0A000`).
- `xml` (25e): bez `cursor_to_xml`, `xmlvalidate`, `DEFAULT` w `XMLNAMESPACES` i encji z DTD; dokument do 256 poziomów, XPath do 60 poziomów zagnieżdżenia; `money` bez walut o innej liczbie miejsc niż dwa (jen) i bez `avg` (jak PostgreSQL).
- Typy złożone (24b): do 24 poziomów zagnieżdżenia; `ALTER ATTRIBUTE ... TYPE` tylko, gdy żadna kolumna nie używa typu (jak PostgreSQL); generator jOOQ widzi taką kolumnę jako `OTHER`.
- Własne zakresy (26f2): `canonical` → 42P17, `subtype_diff` bez skutku, brak `anyrange`; atrybutów typu złożonego będącego końcem zakresu nie da się dodać, usunąć ani zmienić (0A000; `RENAME` działa); konstruktorów nie ma w `pg_proc`; w `getUDTs` jest sam zakres, bez wielozakresu.
- Własne operatory (26f3): nie działają w miejscach, gdzie operator wynika ze składni (`IN`, `BETWEEN`, `CASE x WHEN`, `NULLIF`, `IS DISTINCT FROM`, `LIKE`, `USING`; 0A000), w `EXCLUDE` i w kolumnach `VIRTUAL`; dokładnie pasujący operator wbudowany wygrywa także przy `pg_catalog` na końcu `search_path`; `HASHES`, `MERGES`, `RESTRICT`, `JOIN` tylko zapamiętane;
  brak typów `regoper` i `regoperator`, `CREATE OPERATOR CLASS` i funkcji `SETOF` za operatorem; w widoku `a * 2 + 1` z własnym `*` wymaga nawiasów (0A000).
- `gist` na figurach (27b): bez `lseg`, `line` i `path` (jak PostgreSQL); najbliższe tylko z `LIMIT`, rosnąco i dla stałego punktu.
- `gist` (24d): zapytanie używa indeksu, gdy każda zwykła część ma `= stała` (`(room, during)` nie pomaga samemu `during`), nigdy w JOIN-ie; bez `INCLUDE`, `spgist`, `tsquery`; na `tsvector` powstaje GIN z ostrzeżeniem (26a), więc nie razem z zakresem; `EXCLUDE (a WITH <>)` bez części z `=` albo zakresem czyta przy każdym zapisie cały indeks.
- Funkcje w liście SELECT (20e): `INSERT ... VALUES` z taką funkcją i `DEFAULT` w tym samym wierszu → `0A000`.
  `LATERAL (SELECT ...)` nie może czytać zapytania zewnętrznego dalej niż tabele po lewej (`0A000`).
- GIN: bez `IS NULL`, `fastupdate`, parametrów klas operatorów i `gin_pending_list_limit`; `ENUM` tylko z `=` i `IN`; `j <@ stała` bez indeksu (jak w PostgreSQL);
  skompresowane listy kluczy wierszy (*posting lists*, format 32, 0.16.0; starsze indeksy GIN z formatu ≤ 31 działają bez zmian do czasu `REINDEX`); klucze wierszy z indeksu zbierane
  w pamięci przed odczytem pierwszego wiersza (`LIMIT` nie przerywa zbierania). JDBC `getIndexInfo` nie odróżnia GIN (kolumna `TYPE` =
  `tableIndexOther` jak w pgjdbc; protokół bez zmian), API Rusta tak (`IndexInfo::method`).
- Pełny tekst (8c1, 26g): brak `CREATE TEXT SEARCH PARSER | TEMPLATE`; błędne oznaczenia na liście słów `ispell` są błędem już przy `CREATE` (PostgreSQL czasem dopiero przy szukaniu słowa); wbudowanych konfiguracji i słowników nie da się zmienić ani skomentować (0A000), a nazwa wbudowana bez schematu zawsze wygrywa; `ts_rewrite` zostawia kolejność słów z zapytania (PostgreSQL sortuje je po CRC);
  `DROP` konfiguracji, której używa indeks dla wierszy z kolumną `regconfig` → 2BP01 (PostgreSQL pozwala, a indeks potem daje błędy), bez indeksu w kolumnie zostaje sam numer.
  Litery spoza ASCII rozpoznajemy wg Unicode (Rust), PostgreSQL – wg locale bazy, więc w rzadkich znakach podział może się różnić.
- **Wersja stemmerów = część formatu danych**: nowa wersja `snowball_stemmers_rs` może dać inne leksemy, a wtedy zapisane `tsvector`
  i indeksy na `to_tsvector(...)` przestają pasować do nowych zapytań (w PostgreSQL to samo dzieje się przy wersji głównej – zalecany REINDEX).
  Dlatego wersja jest przypięta dokładnie (`=1.1.0`). Właściciel chce najnowszego Snowball, więc nową wersję bierzemy, ale świadomie: przed
  pierwszym wydaniem bez ograniczeń, po nim – w wersji głównej Jadeite, z testem zgodności (nowe `.differences`) i informacją o REINDEX.
- Wektory (8d1): bez IVFFlat; `avg`/`sum` wektorów
  w oknie z ruchomym początkiem liczone od nowa (suma w f32 zależy od kolejności); `halfvec` z tablicy `double precision`
  idzie przez `real` (podwójne zaokrąglenie w skrajnych przypadkach). Ciągi bitów: brak `substring`, `overlay` i `position`.
- HNSW (8d2b, 28b): budowa równoległa w pamięci w limicie `maintenance_work_mem` (0.16.0; powyżej limitu dalsze wiersze trafiają na dysk);
  wolne strony węzłów wracają do pliku przy `VACUUM` (przebudowa grafu), `DROP INDEX`, przepisaniu lub `DELETE` bez `WHERE`; jedna kolumna; koszt w planerze
  nie zależy od `LIMIT` (zawsze `ef_search` odczytów); limit pamięci `iterative_scan` przybliżony; poza testem zgodności (wynik przybliżony).
- `COLLATE`: bez dostawcy `libc`, własnych reguł ICU (`rules`), `ALTER COLLATION` poza `SET SCHEMA`; `upper`/`lower` nie zależą od sortowania (w PostgreSQL z ICU np. turecki ma własne zasady);
  `LIKE`, `position` i `replace` przy sortowaniu niedeterministycznym są wolne (porównują wycinki) i nie używają indeksu.
- JSON: `json_agg` i `json_object_agg` działają (20a); `id` z `.keyvalue()` to kolejny numer obiektu (PostgreSQL bierze go z układu swojego `jsonb`).
- Uprawnienia (25a2): 42501 może wyprzedzić 42703; funkcja w zapisanym wyrażeniu i funkcja wyzwalacza są sprawdzane przy tworzeniu, nie przy użyciu, a `CREATE INDEX` z funkcją nie sprawdza jej wcale; właściciel widoku potrzebuje `SELECT` także przy samym INSERT przez widok; praw do wbudowanych typów i funkcji nie da się zmienić; `has_*` tylko z nazwami, nie w zapisanych wyrażeniach; metadane JDBC pokazują wszystko. `ALTER FUNCTION ... VOLATILE` funkcji używanej w indeksie → 42P17 (PostgreSQL pozwala).
- RLS (25a4): `FOR UPDATE` przez widok nie sprawdza polityk `UPDATE`; przy dwóch błędach naraz kod bywa inny niż w PostgreSQL (`COPY` bez prawa odczytu przy `row_security = off`).
- Role (25a1): `ALTER ROLE ALL` i hasła MD5 z PostgreSQL → `0A000`; brak gotowych ról (`pg_read_all_data`); `NOLOGIN` i `DROP ROLE` nie zamykają otwartych połączeń; `SET ROLE` nie działa w funkcjach.
- Agregaty: `ORDER BY` wewnątrz agregatu w funkcji okna (`OVER`) daje `0A000`.
- Indeksy: `CREATE/DROP INDEX CONCURRENTLY` od 0.16.0 (28e; nie działa w bloku transakcji, na tabelach partycjonowanych, a `DROP INDEX CONCURRENTLY` przyjmuje jeden indeks bez `CASCADE`); `DESC`/`NULLS`/`INCLUDE` tylko w B+drzewie (nie GIN/HNSW); implikacja dla indeksów częściowych tylko z porównań
  tego samego wyrażenia ze stałą.
- Widoki zmaterializowane: brak `ALTER MATERIALIZED VIEW` poza `RENAME`, `SET SCHEMA` i `OWNER TO`; `REFRESH` trzyma nowe wiersze
  w pamięci; `CONCURRENTLY` podmienia wszystkie wiersze (bez różnicowego scalania jak w PostgreSQL). `ALTER TABLE m ADD ...` daje `"m" is not
  a table` zamiast komunikatu PostgreSQL 15+ `ALTER action ... cannot be performed on relation` (tak samo dla widoków).
- Tabele tymczasowe: dane idą przez plik i WAL jak zwykłe; każde `CREATE`/`DROP` unieważnia pamięć planów wszystkich sesji; potrzebna sesja (`Db::execute` → `0A000`); transakcja tylko do odczytu ich nie zmienia; brak tymczasowych funkcji i typów; kopia zapasowa zawiera cudze dane tymczasowe do pierwszego otwarcia.
- Widoki: brak opcji `WITH (...)` ze skutkiem poza `check_option` i `security_invoker`, reguł (zapis przez proste widoki albo wyzwalacze `INSTEAD OF`); `nextval` (poza wartością domyślną kolumny), parametry i `FOR UPDATE` w widoku → `0A000`.
- `USING INDEX`: klucz główny gubi `INCLUDE` indeksu; nie dla indeksów tabel partycjonowanych i partycji.
- Podpowiedzi (`hint`) są tylko w części błędów (patrz „Podpowiedzi w błędach”); pozostałe podpowiedzi PostgreSQL można dopisać później.
- `ORDER BY ... LIMIT` nad JOIN-em kończy wcześniej tylko, gdy wszystkie kolumny ORDER BY są z jednej tabeli (18s); równość z warunku JOIN-a
  (`c.id = 5` przy `c.id = i.cat_id`) nie przechodzi na drugą tabelę.
- Kolumny generowane: `VIRTUAL` bez typów i funkcji użytkownika, bez indeksu i klucza na niej (jak w PostgreSQL; indeks można założyć na wyrażeniu); `GROUP BY a` pozwala czytać kolumnę wirtualną liczoną z `a` (PostgreSQL: 42803); podmiana funkcji nie przelicza zapisanych wartości (jak w PostgreSQL); `ALTER COLUMN ... TYPE` liczy je od nowa z wyrażenia (PostgreSQL rzutuje stare).
- Komentarze (22e): JDBC oddaje komentarze tabel, widoków, kolumn, funkcji, procedur i typów, a pozostałe tylko `obj_description` i `pg_description`. `NOT NULL` nie ma u nas nazwy, więc komentarz do niego → 42704.
- Blokady doradcze: transakcja, która już pisze, czeka na nie z pisarzem w ręku; potrzebna sesja (tak jak `setseed`). `convert_to`/`convert_from` znają tylko UTF8, brak napisów `U&'...'`.
- Dziedziczenie (27c): tabela tymczasowa nie może dziedziczyć po trwałej (0A000), brak `NOT NULL NO INHERIT` w opisie kolumny, najwyżej 32 poziomy; na tabeli z dziećmi `FOR UPDATE` blokuje całą bazę, `WHERE CURRENT OF` → 0A000, `GROUP BY` klucza nie wystarcza dla innych kolumn; `LOCK TABLE ONLY` blokuje też dzieci.
- Partycje (25b): `DETACH ... CONCURRENTLY` działa jak zwykłe; partycje pomija się według warunków ze stałą albo parametrem (także OR), a w JOIN-ie tylko, gdy wiersze są szukane po kluczu lub indeksie.
- `pgcrypto` (27d3): stała lista skrótów, klucze do 16384 bitów, bez podpisów, krzywych eliptycznych i `bzip2` (jak PostgreSQL), opcja `debug` bez skutku, `pgcrypto.builtin_crypto_enabled` zawsze włączone.
- `pg_trgm` (27e2): `gist_trgm_ops` powstaje jako GIN z ostrzeżeniem, więc `ORDER BY w <-> 'x' LIMIT n` czyta całą tabelę; `show_trgm` pokazuje litery spoza ASCII, a nie skrót (`pg_trgm.differences`); w `CHECK` i `DEFAULT` operator trzeba podać ze schematem.
- `hstore` (27e3): `gist_hstore_ops` (i domyślny `USING gist (h)`) powstaje jako GIN z ostrzeżeniem (`EXCLUDE USING gist (h WITH =)` działa jako zwykłe `gist`); w zapisanych wyrażeniach (`CHECK`, `DEFAULT`, indeksy) operatory rozszerzenia wymagają schematu, np. `OPERATOR(public.?)`; `(hs[1])['x']` wymaga nawiasów; brak `=>` jako operatora (usunięty w PostgreSQL 14+); brak automatycznego mapowania `java.util.Map` w JDBC (wartości idą jako tekst).
- `ltree` (27e4): `gist_ltree_ops` i `gist__ltree_ops` (oraz domyślny `USING gist (p)`/`USING gist (arr)`) powstają jako GIN z ostrzeżeniem (`EXCLUDE USING gist (p WITH =)` działa jako zwykłe `gist`); `USING gin (p)` nie ma klasy domyślnej (42704 jak w PostgreSQL), a `USING gin (arr)` używa `array_ops`; w zapisanych wyrażeniach (`CHECK`, `DEFAULT`, indeksy) operatory rozszerzenia wymagają schematu, np. `OPERATOR(public.<@)`; w JDBC wartości idą jako tekst (`createArrayOf("ltree", ...)`, `createArrayOf("lquery", ...)`).
- `citext` (27e1): pomija wielkość liter zawsze, także gdy schematu rozszerzenia nie ma na `search_path` (w PostgreSQL wtedy nie; świadoma różnica); `COLLATE` tylko po bajtach (`C`, `default`), bez zmiany nazwy typu, bez `gist` i funkcji typu `citext_eq`; klucz obcy z `citext` do `text` → 0A000, z `text` do `citext` → 42804; `setString` porównuje z wielkością liter (jak PostgreSQL).
- Rozszerzenia (27d1, 27d2): brak `LANGUAGE C`, więc własnego wariantu `crosstab` z innymi typami nie da się zadeklarować; każde ma jedną wersję, brak `ALTER EXTENSION ... ADD | DROP`; `CREATE EXTENSION` i `SET SCHEMA` → 0A000, gdy funkcja użytkownika o tej samej nazwie jest w zapisanym wyrażeniu.
- SQL poza planem (sprawdzone 22 grudnia 2026): inne rozszerzenia. Pełna lista dla użytkownika: `site/docs/limitations.md`.
- `EXPLAIN`: tylko opcje `ANALYZE`, `COSTS`, `TIMING`, `SUMMARY` i `FORMAT TEXT`; czas wyzwalaczy i kluczy obcych jest w węźle zmiany danych; złączenie celu ze źródłem (`UPDATE FROM`, `DELETE USING`, `MERGE`) nie ma własnej linii; sam `EXPLAIN MERGE` zgaduje klucz z szacunku (`ANALYZE` pokazuje prawdziwy).
- `UPDATE ... FROM`, `DELETE ... USING` i `MERGE` bez równości między celem a źródłem porównują każdą parę wierszy; źródło jest w całości w pamięci.
- `PRIMARY KEY DEFERRABLE`: brak blokad pojedynczych wierszy (`FOR UPDATE` blokuje całą bazę), wiersze nie leżą według klucza. `currval` tylko w sesji i ze stałą nazwą; po `ALTER SEQUENCE` i `RESTART IDENTITY` nieokreślony (55000). `CREATE TABLE AS` bez zmian danych w `WITH`.
- `COPY`: bez `FORMAT binary`, `PROGRAM` i kodowań innych niż UTF-8, nie działa w funkcjach; dane `copyIn` są w całości w pamięci.
- Skrypty (`RUNSCRIPT`, `importDump`): tylko tekst SQL w UTF-8 i jedna baza; z poleceń psql znane są `\restrict` i `\unrestrict`; `ROLLBACK` i savepointy w skrypcie to błąd. Dane tabeli z wyzwalaczami, z kluczem obcym do samej siebie albo w CSV są w całości w pamięci.
- `BETWEEN SYMMETRIC` nie używa indeksu.
- Kursory (26d): wynik przelewa się na dysk powyżej `work_mem` (0.16.0, 28a); `BINARY` bez skutku; `WHERE CURRENT OF` tylko z kluczem głównym, nie przez widok ani po `OPEN ... FOR EXECUTE`; `DECLARE` poza transakcją z błędnym zapytaniem daje 25P01, nie błąd zapytania; `DROP TABLE` przy otwartym kursorze i `EXECUTE` po `ADD COLUMN` działają, choć PostgreSQL zgłasza błąd (27f, świadomie zostawione).
- Klucze z okresem (26e): `PERIOD` tylko z `NO ACTION` (jak PostgreSQL); `WITHOUT OVERLAPS` bez `INCLUDE` i `NULLS NOT DISTINCT`; przy partycjach błąd podaje nazwę tabeli głównej, nie partycji.
- 26b: `TABLESAMPLE SYSTEM` wybiera wiersze, nie strony, i czyta całą tabelę; `txid_current` w transakcji tylko do odczytu → 25006, a numer transakcji wycofanej albo bez zmian może wrócić; `pg_column_size` to nasz rozmiar; `nextval` w argumentach `EXECUTE` → 25006; `LOCK TABLE` nie zatrzymuje czytelników.
- SQL: brak `ALTER INDEX` poza `RENAME TO`; brak podzapytań w `RETURNING`; agregat w oknie z `EXCLUDE` jest liczony od nowa dla każdego wiersza;
  w `WITH RECURSIVE` nie wolno użyć nazwy zdefiniowanej później; warunki nie wchodzą do UNION ani pod grupowanie; wiersze okien są w pamięci (złączenia, sortowanie, grupowanie, `DISTINCT`, `UNION`/`INTERSECT`/`EXCEPT`, `WITH`, kursory, `SELECT` w transakcji zapisu i `RETURNING` przelewają się na dysk powyżej `work_mem` od 0.16.0, 28a);
  UNION dopasowuje literały bez typu do wszystkich części naraz (PostgreSQL parami, więc czasem zgłasza błąd tam, gdzie my nie);
  klucz główny i indeksu
  ≤ 512 B;  UPDATE i DELETE z WHERE trzymają pasujące wiersze w pamięci.
- PITR: segment powstaje dopiero przy checkpoincie (transakcje po nim są tylko w WAL bazy); `Until::Latest` nie wykryje braku
  ostatnich segmentów (nie wie, ile ich było); kopia z innym szyfrowaniem nie nadaje się do PITR (nowa linia); brak `recovery_target_inclusive`
  (cel numer/czas – włącznie, punkt – wyłącznie, jak domyślnie w PostgreSQL); `prune_archive` tylko po kopii; JDBC: błędy odtwarzania
  jako `58030` (I/O).
- Istniejącej bazy nie da się zaszyfrować ani odszyfrować w miejscu ani wymienić klucza danych – tylko przez kopię (`backup_with`) i podmianę pliku.
- Baza w pamięci: nie da się jej zamknąć, póki ktoś ma otwarte połączenie (`stopKeepAlive` tylko wyłącza podtrzymywanie); dane leżą w „pliku” w pamięci i dodatkowo
  w cache (do `cache_pages`) i WAL-u (do checkpointu), więc zajmuje trochę więcej niż same dane; WAL i checkpoint działają jak dla pliku.
- Kopia zapasowa ma ten sam rozmiar co baza (strona po stronie, z wolnymi stronami); kompaktowanie później (decyzja właściciela).
  Długa kopia trzyma snapshot, więc WAL w tym czasie rośnie.
- Kompresja tylko dużych wartości, każdej osobno (bez słownika wspólnego dla wielu wierszy); strony drzewa niekompresowane. Istniejące
  wartości nie są kompresowane wstecz – dopiero przy ponownym zapisie.
- Jedna transakcja pisząca naraz (model A), chyba że `concurrentWrites=true` (25d); wtedy też instrukcje piszące idą po kolei, a `SELECT` w transakcji, która już coś zmieniła, bierze pisarza na swój czas (`pg_sleep` w nim zatrzymuje innych). Czytelników dowolnie wielu.
- Długo otwarty `ReadTransaction` blokuje reset WAL – plik `-wal` rośnie.
- Duża transakcja zapisuje dane dwa razy (WAL + checkpoint), gdy włączone jest archiwum PITR albo strony nie mieszczą się w cache
  i trafiły wcześniej do WAL; bez tego nowe strony idą raz, prosto do pliku bazy.
- Plik `-wal` zostaje po zamknięciu (z samym nagłówkiem, 32 B); SQLite go usuwa.
- Brak automatycznego scalania niepełnych liści przy zwykłym `DELETE` (robi to `VACUUM`).
- Duże wartości `BYTEA`/`Blob` ≥ 256 KiB strumieniują porcjami przez FFI/TCP z przelewem powyżej 2 MiB (0.16.0, 28d; pozostałe typy i `Clob` trzymane w pamięci).

### Wydajność

Pełna historia pomiarów: [`docs/benchmarks.md`](docs/benchmarks.md), aktualne liczby silnika w tabeli na jego początku i na stronie (`features.md`, `comparison.md`). Zasady:
- Wyniki są zaszumione (±10%) i zależą od dnia: porównuj starą i nową wersję naprzemiennie, po 5 przebiegów, i bierz medianę.
- `jdbc/benchmark` rozgrzewa Javę 15 rundami (`WARM_UP`, od 20i; nie zmniejszać). Przy 3 pierwsze odczyty po zapisie pokazywały fałszywe ±10%, gdy zmieniła się droga zapisu (20h). Wyników sprzed 20i nie porównuj
  z nowymi wprost.
- Krótkie przebiegi („get 64 KiB”, pełny skan z filtrem, `generate_series`, `WITH RECURSIVE`, odczyt skompresowanych wartości) skaczą do ±30%
  między kompilacjami tego samego kodu. Podejrzany wynik sprawdź w osobnej pętli na kilka sekund, zanim uznasz go za regresję.
- `Value` ma mieć 32 B, `Bound` 40 B; nie powiększaj `State`, `Query` ani `Accumulator` – rzadkie warianty w `Box`.
- Program w Ruście na macOS używa systemowego alokatora, który co jakiś czas czyta zegar: krótka pętla po wierszach bywa przez to o 8% wolniejsza bez żadnej zmiany w kodzie. Zanim uznasz to za regresję, powtórz pomiar z `mimalloc` (taki ma biblioteka dla Javy).
- Sterownik mierz z JAR-a, nie z `target/classes`: z katalogu Java nie widzi `META-INF/versions/22` i idzie przez JNI, co udaje zwolnienie o 5–10%.
- `jdbc/benchmark` nie obejmuje wszystkiego: przed wydaniem porównaj też `core/examples/bench.rs` z poprzednią wersją (w 20l wykrył, że `ORDER BY ... DESC LIMIT` zwolniło o 18% po 20i). Obie wersje buduj tak samo: z LTO jak w CI (`CARGO_PROFILE_RELEASE_LTO=fat`, `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1`); bez niego nowa wygląda na wolniejszą o 5–12% (25a2). Sam `bench.rs` też nie wystarcza: nie widzi drogi przez JDBC, więc spowolnienie z 0.16.0 wyszło dopiero w 30g. Przed wydaniem uruchom oba, na zmianę z poprzednim JAR-em.
- Optymalizacje zawsze mierz i zapisuj nowe wyniki w `docs/benchmarks.md`, a gdy zmieniają podawane liczby, także na stronie; w README tylko, gdy zmienia się wiersz jego krótkiej tabeli.

## Zasady pracy

- Przed zakończeniem zadania: `cargo clippy --all-targets` **bez ostrzeżeń**, `cargo test --release`
  i `cargo test` (debug – włącza `debug_assert!`) **zielone**; po zmianie w `ffi/` lub `jdbc/` także `./mvnw -q test` w `jdbc/` (sterownik + test Spring Boot)
  (javac z `-Xlint:all -Werror`).
- **fmt nie jest w CI**, a rustfmt 1.11 zawija importy inaczej niż styl repo (`cargo fmt --check` zgłasza tysiące diffów
  w nietkniętych plikach). Nie uruchamiać `cargo fmt` na całym repo – dopasowywać się do stylu sąsiedniego kodu.
- Kod zależny od systemu (`cfg(unix)`/`cfg(windows)`) sprawdzaj lokalnie przynajmniej kompilacją:
  `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc` (i `x86_64-unknown-linux-gnu`); testy na tych systemach robi CI.
- **Protokół Rust ↔ Java** (`ffi/src/wire.rs` i `Wire.java`) zmieniamy w obu miejscach naraz i podbijamy `PROTOCOL`
  (`ffi/src/lib.rs`) oraz `Engine.PROTOCOL` (stała przeniesiona z `Native` w 0.4.0). Nic z Javy nie może wywołać paniki ani UB: zły bufor → 08P01, zły uchwyt → 08003/24000.
- **Blokady, `Condvar`, liczniki atomowe i zegar bierz w `core/src` z `crate::sync`, nie ze `std`** (22i) – inaczej testy deterministyczne ich nie widzą.
- **Uszkodzone dane nigdy nie mogą wywołać paniki** – tylko `Error::Corruption`. Każdy odczyt
  z bufora strony sprawdza granice.
- Testy modelowe: losowe operacje porównywane z `std::collections::BTreeMap`, z małym cache
  (wymusza wyrzucanie stron) i ponownym otwieraniem pliku w trakcie. Nowe funkcje dostają taki test.
- **Nowa, szybsza droga obok starej** (decyzja właściciela, grudzień 2026): najpierw wypisz wszystko, co robi stara (wyniki, błędy i ich kody, anulowanie, limity rozmiaru,
  zamykanie zasobów), a potem dodaj testy, że nowa zachowuje się tak samo. W 20h zielone testy nie wykryły czterech takich różnic w `executeBatch`.
- Generator losowy w testach jest deterministyczny (xorshift) – testy muszą być powtarzalne.
- **`schema_changes.rs` ma domyślnie mało rund** (50 w release, 8 w debug; decyzja właściciela, 27 grudnia 2026), bo zajmował większość czasu CI. Po każdym kroku, który zmienia schemat albo dodaje rodzaj obiektu, i przed wydaniem uruchom u siebie długi przebieg z **nowymi** ziarnami:
  `JADEITE_DDL_ROUNDS=200 JADEITE_DDL_SEED=<nowa liczba> cargo test -p jadeite --release --test schema_changes` (ok. 7 minut) i zapisz użyte ziarno w opisie kroku w `docs/history.md`.
- Po każdej zmianie struktury uruchamiaj `check_integrity()` w testach.
- Aktualizuj ten plik po zakończeniu fazy lub zmianie decyzji.
- **`README.md` jest po angielsku i ma zostać krótki** (decyzja właściciela, 22 grudnia 2026): wizytówka na GitHubie, ok. 150 linii. Szczegóły funkcji, ograniczenia i przykłady
  idą na stronę (`site/docs/`, API Rusta w `rust.md`), nie do README. README zmieniaj przy nowym wydaniu (numer wersji) albo gdy przestaje być prawdziwe.
- **Każda zmiana widoczna dla użytkownika** (nowa funkcja, zmiana API, poprawka błędu) trafia od razu do `CHANGELOG.md`
  (po angielsku, sekcja `## [X.Y.Z] – unreleased`, podsekcje `Added` / `Changed` / `Fixed` / `Removed`, format Keep a Changelog).
  Nowa funkcja lub ograniczenie – także strona `site/docs/` (`features.md`, `limitations.md`). Strona, changelog i README są po angielsku,
  reszta dokumentacji po polsku (decyzja właściciela, grudzień 2026). Sprawdzenie: `mkdocs build --strict -f site/mkdocs.yml`
  (zależności w `site/requirements.txt`).
