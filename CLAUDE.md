# Jadeite – kontekst projektu dla Claude

Ten plik opisuje ustalenia, stan i zasady pracy nad projektem. Czytaj go przed każdą zmianą
i aktualizuj, gdy zapadnie nowa decyzja albo zakończy się faza.

## Właściciel i sposób współpracy

- Właściciel pisze po polsku – odpowiadaj po polsku. Kod, nazwy i identyfikatory po angielsku,
  komentarze i dokumentacja w kodzie po polsku (tak jak w istniejących plikach).
- Właściciel na co dzień programuje w **Javie**, Rusta się uczy. Projekt jest też projektem do nauki.
  Tłumacz decyzje prosto, bez zakładania znajomości wnętrza baz danych; używaj analogii.
- Przy decyzjach, których trudno się wycofać (format pliku, publiczne API), najpierw zapytaj.
- **Commity robi zawsze właściciel** – nigdy nie rób `git commit` ani `git push` sam; po zakończeniu kroku zaproponuj gotowy opis commita.

## Przekazanie pracy

Projekt rozwijają na zmianę **Claude Code** (VS Code), **Antigravity** i **Qwen Code** (czytają `AGENTS.md`, który odsyła tutaj) – od grudnia 2026,
bo jeden limit tygodniowy nie wystarcza. Ten plik jest wspólną pamięcią wszystkich trzech. Gdy praca zostaje przerwana w połowie kroku (koniec limitu,
ucięty czat), zapisz tu: co zrobione, co zostało, co niezatwierdzone, stan testów. Po zakończeniu kroku – wyczyść. Na starcie sprawdź tę
sekcję oraz `git status`/`git log`.

Stan: brak przerwanej pracy. **Wersja 0.5.0 opublikowana w Maven Central 15 grudnia 2026** (tag `v0.5.0`, commit `9fc4c7c`).
Wersje robocze `0.6.0-SNAPSHOT` / `0.6.0` (`1fdca78`), krok **18a (`INSERT ... ON CONFLICT`, `54300fa`)** i **18b (`MERGE`, `4a301d3`)** zacommitowane.
**Krok 18c (`WITH` ze zmianą danych) zacommitowany (`9e3cd91`).**
**Krok 18d (`NATURAL JOIN`) zacommitowany (`4f5d63f` + pętla CI `71b27a2`).**
**Krok 18e (ramki okien `RANGE`/`GROUPS`) ZROBIONY – niezacommitowany, czeka na commit właściciela** (opis w czacie):
AST `FrameMode {Rows,Range,Groups}` zamiast `OverFrame.rows: bool`; parser przyjmuje `GROUPS` i offsety `RANGE`;
`window.rs`: `Frame.mode`, `frame_fn` (ROWS = wiersze, GROUPS = grupy równe przez `groups()`, RANGE = wartościowo
przez `range_frame` + `shift_value`/`range_search` na `expr::exact_math`); RANGE bez offsetów = grupy równe (peers);
offset RANGE rzutowany do typu kolumny ORDER BY (numeric/interval/data), wymaga dokładnie 1 kolumny ORDER BY (42P20),
ujemny offset 22013; NULL zostaje w grupie równych. Testy `window_frames_range_groups`, `window_frames_range_datetime_null`
(Rust) + `windowFramesRangeGroups` (JDBC); sondy CI `data/postgres/window.sql`. Istniejące testy `window_functions`/`error_codes`
zaktualizowane (RANGE z offsetem i GROUPS były „niewspierane"). **Pętla CI domknięta 15 grudnia 2026**: `window.expected`
z artefaktu właściciela pasuje 1:1 do implementacji (1304/1304 sond); przyczyną błędu CI był `window.sql` zacommitowany
bez `.expected` (job `postgres` robi `git diff --exit-code` na `data/postgres` i nowy plik bez wyników traktuje jako różnicę).
`NATURAL [INNER|LEFT [OUTER]|RIGHT [OUTER]|FULL [OUTER]] JOIN` – wspólne kolumny obu stron wyznaczane w planerze
(`plan::natural_columns`), scalone jak `USING` (wspólne najpierw w `SELECT *`); brak wspólnych = CROSS; `ON`/`USING`
przy `NATURAL` → 42601, dwuznaczna wspólna kolumna → 42702. AST `JoinOn::Natural`, parser `joined()`, planer `node()`
(traktuje Natural jak Using z wyznaczonymi nazwami). Testy `natural_join` (Rust) + `naturalJoin` (JDBC).
**Pętla zgodności CI domknięta 15 grudnia 2026** (artefakt właściciela: `natural.expected` zatwierdzony, 1292/1292 sond);
sonda `string_agg(... ORDER BY)` przerobiona na `sum(x)`, bo `string_agg` i `ORDER BY` w agregacie są osobnymi,
niezaimplementowanymi lukami (poza zakresem 18d).
Pełna semantyka PG (zatwierdzona przez właściciela): wszystkie części instrukcji (CTE + główny SELECT) czytają stan
sprzed instrukcji; zapisy CTE niewidoczne dla odczytów wewnątrz, ale commitowane. CTE bez RETURNING wykonuje się,
ale referencja → 0A000 „does not have a RETURNING clause"; z RETURNING – wiersze jako gotowa tabela.
**Mechanizm:** `pager::ReadSnapshot` (własna kopia dirty+WAL-pending nad bazowym snapshotem, `WriteView::read_snapshot`);
DML (insert/update/delete) dostały `read: &mut Option<&mut dyn PageRead>` – odczyty danych przez snapshot (`read_src`),
zapisy do WriteView; odczyt katalogu/schematu nadal z `w` (DML nie zmienia schematu). **Sekwencje są w pamięci
(`Sequence.state: Mutex`), więc snapshot stron ich nie dotyczy – nextval działa.** `exec::select_with_dml_ctes` wykonuje
CTE po kolei (raz), zbiera RETURNING → `plan::DmlCtes`, główny SELECT czyta snapshot + `NodeKind::Rows`.
`Prepared::has_modifying_cte`/`writes()` routuje do ścieżki zapisu; read-only → 25006. AST `With.dml`, parser `dml_in_with`
(RECURSIVE → 42P19, tylko top-level → 0A000). Test `with_data_modifying` (izolacja, DELETE/UPDATE/INSERT, wiele CTE,
bez RETURNING, niewczytywany CTE). Istniejący test `with_queries` zaktualizowany (DELETE bez RETURNING niereferencjonowany
jest poprawny w PG). **Poza zakresem (limitacje):** `MERGE` w WITH; `WITH ... INSERT/UPDATE/DELETE` jako główna instrukcja
(nie SELECT) – parser odrzuca; wiele CTE modyfikujących ten sam wiersz (jak w PG – nieprzewidywalne).
Następne w **0.6.0** (punkt 16 niżej): `NATURAL JOIN`, ramki `RANGE`/`GROUPS`, matematyka
`numeric`, `to_char(interval)`, metody datetime w `jsonpath`; potem JDBC/serwer i benchmark porównawczy / sondy CI.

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
  `Ashkanpotasu`; od wydania 0.1.0 – 11 grudnia 2026 – już na stałe), artefakt sterownika **`jadeite`** (rodzic `jadeite-parent`), budowanie **Maven**, **Java 22+** (FFM bez JNI).

## Podjęte decyzje

| Temat              | Decyzja                                                                                                                                                                                                                                                                                                                                                                   |
|--------------------|---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| Nazwa              | **Jadeite** (crate `jadeite`; marka opcjonalnie „JadeiteDB”). Nie „Jade” – koliduje z frameworkiem JADE w Javie i zajętym crate `jade`.                                                                                                                                                                                                                                   |
| Język rdzenia      | **Rust** (wydajność C + bezpieczeństwo pamięci), edition 2024                                                                                                                                                                                                                                                                                                             |
| Dostęp z Javy      | Sterownik **JDBC** w Javie wywołujący rdzeń przez **Foreign Function & Memory API** (Java 22+). JNI tylko, jeśli trzeba wspierać starsze Javy. Natywne biblioteki dla Linux/macOS/Windows (x64, arm64) spakowane w jednym JAR (model `sqlite-jdbc`).                                                                                                                      |
| URL JDBC           | `jdbc:jadeite:<ścieżka>`                                                                                                                                                                                                                                                                                                                                                  |
| Typ obciążenia     | **OLTP** (aplikacje: dużo małych odczytów/zapisów), docelowo hybryda z naciskiem na OLTP                                                                                                                                                                                                                                                                                  |
| Rozszerzenie pliku | `.jdt`                                                                                                                                                                                                                                                                                                                                                                    |
| Sygnatura pliku    | `b"JADEITE\0"` (8 bajtów, offset 8 w nagłówku)                                                                                                                                                                                                                                                                                                                            |
| Zależności         | Minimalne. Obecnie `crc32c`, `getrandom` (losowość z systemu: `gen_random_uuid()`, klucze i nonce) oraz `aes-gcm`, `argon2`, `zeroize` (szyfrowanie; kryptografii nie piszemy sami; czysty Rust, więc łatwa kompilacja na wszystkie systemy) i `lz4_flex` (kompresja LZ4, czysty Rust, tryb bezpieczny bez `unsafe`) oraz `snowball_stemmers_rs` (stemmery Snowball dla pełnego tekstu, wygenerowane oficjalnym kompilatorem Snowball, MIT; algorytmy najnowszego Snowball – 1.1.0 = Snowball 3.2.1, sprawdzone porównaniem plików `.sbl` z repozytorium Snowball; z polskim – decyzja właściciela, grudzień 2026, zamiast `rust-stemmers` ze starym Snowball bez polskiego; ciągnie `serde` i `serde_derive`, bez wyłączenia). W `ffi/`: `self_cell` (transakcja i wynik pożyczają |

`&Db`, a uchwyt dla Javy musi trzymać bazę razem z nimi – bezpieczna „samo-referencyjna” struktura bez własnego `unsafe`)
i `zeroize` (hasło w rejestrze otwartych baz). Java: tylko JUnit w testach. Każdą nową zależność uzasadnij. **Zawsze najnowsza wersja** (sprawdź `cargo search <nazwa>`; przy dodawaniu `cargo add`, przy okazji `cargo update`). Dotyczy też Javy (faza 9). |
| IDE | Rust: VS Code + rust-analyzer lub RustRover. Część Java (faza 9): IntelliJ IDEA. |

Układ repozytorium (od fazy 9a; workspace Cargo w katalogu głównym, `cargo test` stamtąd testuje `core` i `ffi`):
```
jadeite/
├── core/   ← silnik w Ruście (crate `jadeite`)
├── ffi/    ← biblioteka natywna z API w C (crate `jadeite-ffi`, plik `libjadeite_native`)
├── jdbc/   ← Maven (rodzic `jadeite-parent`; `./mvnw test` sam woła `cargo build --release -p jadeite-ffi`)
│   ├── driver/       ← sterownik JDBC (artefakt `jadeite`) + dialekt Hibernate + wtyczki Flyway i Liquibase
│   └── spring-test/  ← test akceptacyjny Spring Boot + Hibernate + Flyway/Liquibase (niepublikowany)
├── site/   ← strona projektu (MkDocs Material, po angielsku) → GitHub Pages; włącza `CHANGELOG.md` z katalogu głównego
└── .github/  ← CI (9c): testy na wszystkich systemach, biblioteki 8 platform, wydanie do Maven Central (RELEASING.md)
```

## Plan (9 faz)

1. ✅ Pager, strony, sumy kontrolne, buffer pool
2. ✅ B+drzewo (insert/get/delete, zakresy, prefiksy)
3. ✅ WAL, odtwarzanie po awarii, transakcje ACID (grudzień 2026)
4. ✅ MVCC i współbieżność (grudzień 2026) (czytelnicy nie blokują piszących)
5. ✅ Parser SQL, katalog (schemat), executor (5a, 5b, 5c – grudzień 2026)
6. ✅ JOIN-y i podzapytania (6a), planer kosztowy (6b), CTE, UNION, funkcje okna (6c) – grudzień 2026
7. ✅ Szyfrowanie (7a, grudzień 2026: XAES-256-GCM na stronę, klucz z hasła przez Argon2id, szyfrowany też WAL) i kompresja dużych wartości (7b, grudzień 2026: LZ4)
8. JSON z indeksowaniem, wyszukiwanie pełnotekstowe, wyszukiwanie wektorowe (HNSW), backup online, point-in-time recovery
9. ✅ Sterownik JDBC (FFM) + tryb serwerowy (jak w H2; 0.4.0, grudzień 2026)

**Kolejność od fazy 8 (decyzja właściciela, grudzień 2026): 8a → 8b → faza 9 → 8c–8e.** Pierwsze wydanie do Maven Central (9c) – **na sam koniec**, po 8c–8e (decyzja właściciela, grudzień 2026: nie wypuszczamy nieukończonej bazy; workflow CI zostaje i testuje każdy commit). Powód: testem akceptacyjnym
jest aplikacja Spring Boot + Hibernate + Flyway, a dopiero sterownik JDBC pokaże, czego naprawdę brakuje.

Inne ustalone kierunki: SQL z CTE (także rekurencyjnymi), funkcjami okna, indeksami częściowymi
i na wyrażeniach; prepared statements z cache planów; group commit; asynchroniczne I/O (io_uring
na Linuksie). **Testy od pierwszej fazy, nie na końcu**: fuzzing (parser SQL, format pliku),
testy awarii w każdym momencie zapisu, docelowo testowanie deterministyczne (symulowany dysk,
czas i awarie – jak TigerBeetle).

### Najbliższe zadania (w tej kolejności)

1. ✅ **Tablica slotów w stronach + wyszukiwanie binarne** (format w wersji 2, grudzień 2026).
2. ✅ **Strony przepełnienia (overflow)** – format w wersji 3, wartości do 1 GiB.
3. ✅ **Faza 3: WAL + transakcje** (`begin/commit/rollback`, autocommit, `SyncMode::Full/Normal`,
   testy awarii przy każdym zapisie na symulowanym dysku).
4. ✅ **Faza 4: MVCC i współbieżność** (snapshoty czytelników, jeden pisarz, group commit).
5. ✅ **Faza 5: SQL** (zakres i kolejność zatwierdzone przez właściciela, grudzień 2026):
   - ✅ **5a**: `CREATE/DROP TABLE`, `INSERT`, `SELECT` (`WHERE`, `ORDER BY`, `LIMIT/OFFSET/FETCH`),
     `UPDATE`, `DELETE`; `PRIMARY KEY`, `NOT NULL`, `DEFAULT`; liczby całkowite, `DOUBLE PRECISION`,
     `BOOLEAN`, `TEXT`/`VARCHAR(n)`, `BYTEA`.
   - ✅ **5b**: `NUMERIC`, daty, `UUID`, `IDENTITY` i sekwencje, `UNIQUE` (podstawowe indeksy –
     przeniesione z fazy 6), `CHECK`, `RETURNING`, `GROUP BY` i agregaty.
   - ✅ **5c**: `ALTER TABLE`, klucze obce, `information_schema` (pod Flyway i Hibernate).
6. ✅ **Faza 6** (podział zatwierdzony przez właściciela):
   - ✅ **6a**: JOIN-y, podzapytania, `EXISTS`, `CASE`, `INSERT ... SELECT` (bez zmiany formatu pliku).
   - ✅ **6b**: pamięć planów, szacowanie na żywo zamiast statystyk w pliku (bez zmiany formatu, bez
     `ANALYZE`), kolejność JOIN-ów, zakresy przez indeks, `EXPLAIN SELECT`.
   - ✅ **6b+**: szybkie stronicowanie – `ORDER BY ... [DESC] LIMIT` przez klucz główny lub indeks bez
     sortowania (tylko zapytania o jedną tabelę; z JOIN-em nadal sortuje).
   - ✅ **6c**: `WITH` (CTE, też rekurencyjne), `UNION`/`INTERSECT`/`EXCEPT`, `VALUES`, funkcje okna (bez zmiany formatu).
7. ✅ **Faza 7** (podział zatwierdzony przez właściciela):
   - ✅ **7a**: szyfrowanie opcjonalne, wybierane przy tworzeniu bazy; hasło chroni klucz danych, a ten dane.
   - ✅ **7b**: kompresja dużych wartości (LZ4, domyślnie włączona, tylko gdy oszczędza; format 8).
8. **Faza 8** (podział zatwierdzony przez właściciela, grudzień 2026):
   - ✅ **8a**: backup online (`backup_to`) ze spójnego snapshotu, przy okazji szyfrowanie/odszyfrowanie/wymiana klucza
     danych; bez zmiany formatu. W Javie jako metoda sterownika (PostgreSQL nie ma SQL-a do backupu).
   - ✅ **8b**: `jsonb` (operatory i funkcje jak w PostgreSQL) + indeksy na wyrażeniach; format 9. Decyzje właściciela
     (grudzień 2026): także `json` (sprawdzony tekst, operatory parsują przy użyciu); funkcje zwracające wiersze w FROM
     (`jsonb_array_elements`, `jsonb_each`, `jsonb_object_keys`, `generate_series`, `unnest`; jak w PostgreSQL domyślnie
     LATERAL); indeksy częściowe (`WHERE`) razem z indeksami na wyrażeniach; w API `Value::Jsonb(Jsonb)` (własny typ,
     `Jsonb::parse`, `Display` jak w PostgreSQL) i `Value::Json(..)`. Na później: `jsonpath`. Kroki (osobne commity):
     ✅ 8b1 typy + operatory + funkcje (format 9), ✅ 8b2 funkcje w FROM, ✅ 8b3 indeksy na wyrażeniach i częściowe (format 10).
   - potem **faza 9** (podział zatwierdzony przez właściciela, grudzień 2026): ✅ **9a** repozytorium jako `core/` (Rust) + `ffi/` (biblioteka natywna z API w C) + `jdbc/` (Maven), wiązania FFM, podstawowy JDBC (Driver, Connection, Statement, PreparedStatement, ResultSet, transakcje, SQLState), biblioteka ładowana z JAR-a, testy JUnit; ✅ **9b** `DatabaseMetaData`, `JadeiteDialect` (Hibernate), wtyczka Flyway, test akceptacyjny Spring Boot + Hibernate + Flyway; ✅ **9b+** luki znalezione testem 9b: funkcje skalarne, `SELECT ... FOR UPDATE`, typy `real` i `char(n)` (format 11); ✅ **9e** `INTERVAL` (format 12, protokół 4; grudzień 2026); ✅ **9d** wtyczka Liquibase (grudzień 2026; test w sterowniku + ta sama aplikacja Spring Boot na Liquibase); ✅ **9c** biblioteki dla Linux/macOS/Windows × x64/arm64 (GitHub Actions) i publikacja do Maven Central – **wersja 0.1.0 opublikowana 11 grudnia 2026** (`io.github.ashkanpotasu:jadeite`). Tryb serwerowy ✅ w 0.4.0 (punkt 14; grudzień 2026). Wyniki zapytań idą do Javy **strumieniowo** (porcjami wierszy, jak kursor), nie całe naraz (decyzja właściciela).
     A po niej:
   - **8c**: pełny tekst (`tsvector`/`tsquery`, `@@`, indeks odwrócony GIN – też dla `jsonb @>`). Decyzje właściciela (grudzień 2026):
     dwa kroki – **8c1** typy `tsvector`/`tsquery`, `to_tsvector`, `to_tsquery`, `plainto_`/`phraseto_`/`websearch_to_tsquery`, `@@`,
     ranking i prezentacja (format 13, wyszukiwanie pełnym skanem), **8c2** indeks GIN (`USING gin`) dla `tsvector` i `jsonb @>`/`?`
     (format 14); konfiguracje `simple` + języki Snowball (listy stop-słów jak w PostgreSQL); funkcje: `ts_rank`, `ts_rank_cd`, `setweight`, `length`, `strip`, `numnode`,
     `querytree`, operatory `||`, `&&`, `!!`, `<->` na `tsquery` **oraz `ts_headline`** z opcjami.
     Parser tekstu (podział na słowa, liczby, e-maile, URL-e, słowa z łącznikiem) **własny, nie port tabel PostgreSQL** (decyzja
     właściciela, grudzień 2026: kod pisany od zera zamiast tłumaczenia źródeł PostgreSQL), sprawdzany **testem zgodności**: zestaw
     przykładów z wynikami z prawdziwego PostgreSQL zapisanymi w repozytorium (lokalnie nie ma Dockera ani PostgreSQL – wyniki liczy
     zadanie CI na serwerze PostgreSQL). Różnice w rzadkich przypadkach (znaczniki HTML, encje, numery wersji, ścieżki) opisane w dokumentacji.
     Stan (grudzień 2026): ✅ 8c2 gotowe (format 14; decyzje właściciela: wpis na parę (term, wiersz) w zwykłym B+drzewie zamiast list
     wierszy, `jsonb_ops` + `jsonb_path_ops`, jedna kolumna lub wyrażenie + opcjonalne `WHERE`, wielokolumnowy → `0A000`).
     ✅ 8c1 gotowe – wszystkie wyrażenia `fts.sql` zgodne z PostgreSQL poza świadomymi różnicami
     (`fts.differences`); `fts.expected` policzony na PostgreSQL 19 (CI, 10 grudnia 2026) – 218 wyrażeń, różnice tylko te z listy.
     **Język polski** (decyzja właściciela, grudzień 2026): PostgreSQL 19 (wydany 19.11.2026) ma wbudowaną konfigurację `polish`
     (stemmer Snowball, bez stop-słów) i nowe wersje stemmerów wszystkich języków. Wzorcem pełnego tekstu jest **PostgreSQL 19**:
     wszystkie 31 konfiguracji jak w 19 (w `hindi` i `russian` słowa ASCII po angielsku), zadanie CI `postgres` liczy wyniki na PostgreSQL 19.
     **Stemmery: najnowszy Snowball** (decyzja właściciela, grudzień 2026; `snowball_stemmers_rs` w najwyższej wersji). Test zgodności
     pokazał, że PostgreSQL 19 ma już większość zmian Snowball 3.1–3.2 (angielski `skis`/`intern…`, litewski, duński dają to samo);
     jedyna różnica to fińskie `-hön` po `ø` (`Bodøhön`), wpisana w `fts.differences`
     (zmiany obsługi apostrofów nas nie dotyczą: tokenizer, jak w PostgreSQL, dzieli słowa na apostrofie). Druga świadoma różnica: `polish` ma **własną listę stop-słów**
     (`stop/polish.stop`, napisana przez nas, bez cudzej licencji: przyimki, spójniki, zaimki, partykuły, formy „być”; bez słów treściowych
     jak „pan”, „rok”, „zł”), wpisy w `fts.differences`. Stemmer nie usuwa przedrostka `naj-` (jak Snowball).
   - **8d**: wektory jak pgvector. Decyzje właściciela (grudzień 2026): **pełny pgvector** – `vector` (f32), `halfvec` (f16), `sparsevec`
     i `bit`/`bit varying` (typ z PostgreSQL, pgvector dodaje odległości Hamminga `<~>` i Jaccarda `<%>`); indeks **HNSW jak w pgvector**
     (wynik przybliżony, `m` i `ef_construction` w `WITH (...)`, `SET hnsw.ef_search`, z WHERE szukanie dalej jak `iterative_scan`
     w pgvector 0.8 – potrzebny prosty `SET`); graf HNSW na **własnych stronach** (nowy typ strony, nie wpisy w B+drzewie – szybciej;
     zapis i tak przez pager, więc WAL, MVCC, szyfrowanie i kopia zapasowa bez zmian); **test zgodności z pgvector** w CI (zadanie
     `postgres` doinstaluje `postgresql-19-pgvector`, wyniki w `tests/data/postgres/vector.expected`; HNSW poza testem – przybliżony).
     Kopiujemy zachowanie pgvector (licencja PostgreSQL), nie kod. Kroki: **8d1** typy, operatory, funkcje, agregaty (format 15),
     **8d2** `SET` + indeks HNSW (format 16).
     Stan (grudzień 2026): ✅ 8d1 gotowe – `vector.sql` (196 wyrażeń) zgodny z PostgreSQL 19 + pgvector bez żadnych różnic (`vector.expected`
     z CI, 10 grudnia 2026; zadanie `postgres` instaluje `postgresql-19-pgvector` i robi `CREATE EXTENSION vector` – w Jadeite typy wektorowe
     są zawsze, więc wzorcem jest PostgreSQL z pgvector także dla `'..' <-> '..'` bez typów: 42725, nie `tsquery`). Test znalazł dwie rzeczy:
     liczby w wektorach czyta `strtof`, więc także szesnastkowe (`'[0x10]'` = 16; `scan_hex` z poprawnym zaokrągleniem), a jawne rzutowanie
     literału na `bit(n)` obcina/dopełnia jak `varchar(n)` (błąd długości tylko przy przypisaniu do kolumny)..
     **8d2** – decyzje właściciela (grudzień 2026): `SET` **jak w PostgreSQL, w sesji** – nowy obiekt API Rusta `db.session()` (execute/query,
     pamięta ustawienia; każde połączenie JDBC ma swoją sesję), `SET` do końca sesji, `SET LOCAL` do końca transakcji, `RESET`, `SHOW`; `SET`
     przez `db.execute` bez sesji → czytelny błąd. Usuwanie z grafu HNSW **od razu z naprawą sąsiedztw** (DELETE/UPDATE łączy sąsiadów
     usuniętego węzła na nowo; pgvector robi to dopiero w VACUUM, którego nie mamy). Kroki: **8d2a** sesja i `SET` (bez zmiany formatu),
     **8d2b** indeks HNSW (format 16).
     Stan (grudzień 2026): ✅ 8d2a gotowe – `Session<'db>` (`db.session()`; `execute`, `query`, `begin`, `try_begin`, `read`), ustawienia
     w `SessionHandle` (`Arc<Mutex<State>>`, ukryty publiczny typ: sterownik JDBC trzyma go w połączeniu i robi `db.attach(&uchwyt)`).
     Blok transakcji (`open_block`/`close_block`): `saved` (przywracane przy rollbacku) + `local` (`SET LOCAL`); `SET` zmienia sesję
     i `local`, więc jak w PostgreSQL `SET` po `SET LOCAL` zostaje po commit, a `SET LOCAL` po `SET` znika. Transakcja z sesji otwiera
     blok albo dołącza do istniejącego (JDBC otwiera blok przy pierwszej instrukcji transakcji – w READ COMMITTED transakcja to wiele
     snapshotów i dopiero potem pisarz). Transakcja z `Db::begin` przyjmuje tylko `SET LOCAL`; `SET` przez `Db::execute` → `0A000`,
     `SHOW` bez sesji daje wartości domyślne. `StatementInfo::session` = SET/RESET/SHOW (bez pisarza; JDBC wykonuje je zawsze przez
     sesję, także w transakcji tylko do odczytu). Parametry tylko `hnsw.*` (`sql/settings.rs`: wartości jak `parse_int` – `0x10`, `010`,
     `10.5` → 10 – i `parse_real`, nieznany `hnsw.x` → 42602 z „reserved prefix”, inne nazwy → `0A000`). Ustawienia trafiają do
     wykonania przez `Env::settings` (czyta je dopiero HNSW).
     ✅ 8d2b gotowe (format 16) – graf na stronach typu 7 (główna) i 8 (węzły), `sql/hnsw.rs`; opis w „Ważnych cechach” i w formacie.
   - ✅ **8e**: PITR – archiwum WAL + numer i czas commitu w ramkach (WAL w wersji 2, format 17). Decyzje właściciela (grudzień 2026):
     archiwum = katalog w `Options::wal_archive` (JDBC `;walArchive=`), segment zapisywany przed każdym resetem WAL; błąd archiwum nie
     psuje commitu, tylko wstrzymuje reset (jawny `checkpoint()` go zgłasza); segmenty zaszyfrowanej bazy zostają zaszyfrowane.
     Odtwarzanie = funkcja tworząca nowy plik `jadeite::restore(cel, RestoreOptions { backup, archive, until, password })` (istniejący cel
     → błąd; w Javie `JadeiteDriver.restore`); cele `Until::Latest | Time | Commit(n) | Point(nazwa)`; sprzątanie `jadeite::prune_archive`
     (w Javie `JadeiteDriver.pruneArchive`); nazwany punkt przez SQL `pg_create_restore_point(nazwa)` zwracający tekst `X/Y` (numer
     transakcji, która go zapisze, jak `pg_lsn`). Szczegóły w „Ważnych cechach”.
9. ✅ Szybszy odczyt po fazie 4 (zrobione w 0.5.0 jako **17a**, 14 grudnia 2026): odczyt łańcuchów
   przepełnienia z pominięciem cache, `PageCache::with_page` bez `Arc::clone/drop`, bezalokacyjny
   `ReadState::current_readers`, `UpperCache` górnych poziomów drzewa per widok.
10. ✅ Iterator bez dekodowania całego liścia (zrobione w 0.5.0 jako **17b**, 14 grudnia 2026):
   `Scan` czyta komórki wprost ze strony (bez `Node::decode` na liściach i węzłach wewnętrznych),
   `Scan::next_entry`, `BTree::get_with`, `Cursor::next_with`, bezalokacyjny `index_target` (`SmallKey`) i `gin::fetch`.
11. ✅ Checkpoint przyrostowy / większy próg i grupowane I/O dla dużych transakcji (zrobione w 0.5.0 jako **17c**, 15 grudnia 2026):
   jednokrotny bezpośredni zapis nowych stron dużych transakcji (bez archiwum PITR i `spill`), grupowane 1 MiB I/O
   (`DbWriter`/`WalReader`), przyrostowe przycinanie `Versions` + promocja cache (`PageCache::replace`), `spill_some`
   i próg auto-checkpointu 4096 ramek (~16 MiB).
12. ✅ **Wersja 0.2.0 – opublikowana 11 grudnia 2026** (decyzja właściciela, grudzień 2026: luki, na które trafi każdy przenoszący testy z H2, po kolei, osobne commity):
   ✅ baza w pamięci (`Db::memory`, `jdbc:jadeite:mem:`), ✅ savepointy, ✅ `TRUNCATE`, widoki (✅ zwykłe, ✅ zapis przez widoki,
   ✅ zmaterializowane). Tablice (zmiana formatu) – w 0.3.0.
13. ✅ **Wersja 0.3.0 – opublikowana 13 grudnia 2026: tablice** – decyzje właściciela (grudzień 2026): **pełne jak w PostgreSQL** (wiele wymiarów, własne dolne indeksy
   `'[0:2]={...}'`, NULL-e w środku), **elementy wszystkich typów**, które mamy, zachowanie sprawdzane testem zgodności `array.sql`
   (zadanie CI `postgres`), JDBC **jak pgjdbc** (`createArrayOf`/`setArray`/`getArray`, `setObject` z tablicami Javy, `getObject` →
   `java.sql.Array`), **GIN na tablicach w 0.3.0**. Kroki (osobne commity): 1 typ, zapis (format 19), literały, `ARRAY[...]`/`ARRAY(SELECT)`,
   `a[i]`, `a[i:j]`, przypisanie do elementu, porównania i sortowanie, `ANY`/`ALL`, `Value::Array` (w `Box` – `Value` zostaje 32 B);
   2 funkcje i operatory (`array_agg`, `unnest(kolumna)`, `||`, `@>`, `<@`, `&&`, `array_*`, `string_to_array`…) + dziury czekające
   na tablice (ścieżki JSON z parametru, `jsonb - text[]`, `tsvector_to_array`, `vector::real[]`); 3 JDBC (nowy protokół),
   `information_schema`/`DatabaseMetaData`, Hibernate (`List<String>`, `String[]`) z testem w aplikacji Spring Boot, Flyway/Liquibase;
   4 GIN `array_ops` (`@>`, `<@`, `&&`, `=`).
   Stan (grudzień 2026): ✅ krok 1 (format 19) – `array.rs` (wartość, tekst, zapis, klucz), `arrayfn.rs` (wyrażenia), test zgodności
   `tests/data/postgres/array.sql` + `array.expected` (policzony na PostgreSQL 19 w CI; 372 wyrażenia, jedyna świadoma różnica
   w `array.differences`: `ts_filter` z `char[]` zamiast wewnętrznego `"char"[]`); ✅ krok 2a – operatory (`||`, `@>`, `<@`, `&&`), funkcje
   (`array_append/prepend/cat`, `array_ndims/dims/lower/upper/length`, `cardinality`, `array_position(s)`, `array_remove/replace`,
   `array_to_string`, `string_to_array`, `array_fill`, `trim_array`, `array_reverse`, `array_sort`, `array_shuffle`, `array_sample`,
   `generate_subscripts`), agregat `array_agg` (skalary, tablice, okna; bez powiększania `Accumulator`), `VARIADIC` (`concat`,
   `concat_ws`, `json(b)_build_array/object`, `json(b)_extract_path(_text)`); ✅ krok 2b – integracja z JSON (`to_jsonb`/`to_json`
   tablic, ścieżki i listy kluczy z dowolnego `text[]` także w GIN `?|`/`?&`, `jsonb - text[]`), pełnym tekstem (`tsvector_to_array`,
   `array_to_tsvector`, `ts_delete`/`setweight`/`ts_filter`/`ts_rank` z tablicą) i wektorami (`vector::real[]`, `halfvec::real[]`,
   tablica liczb → wektor także przy przypisaniu); ✅ krok 3 – JDBC `java.sql.Array` (`JadeiteArray`, `createArrayOf`, `setArray`,
   `getArray`, `setObject`/`getObject` z tablicami Javy, `getResultSet`, protokół 11 w `ffi/src/wire.rs` i `Wire.java`),
   `ResultSetMetaData`/`DatabaseMetaData` (`Types.ARRAY`, `_int4`, `_varchar`…), Hibernate (`String[]`, `List<String>`, `int[]`
   + zapytania HQL `array_length`/`array_position`/`array_contains`) z testem w Spring Boot na Flyway, Liquibase i Hibernate DDL;
   ✅ krok 4 – GIN `array_ops` (kod `4` w katalogu, term `9` = 8 B FNV-1a 64 z `codec::push_key` elementu, term `10` = pusta tablica `{}`
   dla `<@` i `= '{}'`; `Plan::Empty` dla niemożliwych warunków jak `@> ARRAY[NULL]` czy `&& '{}'`; obsługuje `@>`, `<@`, `&&`, `=`
   w obu kierunkach oraz indeksy na wyrażeniach i częściowe). Wszystkie 4 kroki 0.3.0 gotowe; wydanie w Maven Central 13 grudnia 2026.
14. ✅ **Wersja 0.4.0 – opublikowana 13 grudnia 2026: tryb serwerowy** (decyzja właściciela, 13 grudnia 2026; ostatnia, opcjonalna część fazy 9, „jak w H2").
   Decyzje właściciela (13 grudnia 2026): serwer to **klasa z `main()` w JAR-ze sterownika** (Java, woła silnik przez istniejące FFM –
   zero nowej dystrybucji, jak `org.h2.tools.Server`); bezpieczeństwo od pierwszej wersji: **hasło + TLS**.
   **Protokół: własny** (decyzja właściciela, 13 grudnia 2026) – format z `ffi/src/wire.rs` na TCP; łączy się tylko nasz sterownik
   JDBC (DBeaver/DataGrip po ręcznym dodaniu sterownika; psql/pgAdmin nie – protokół PostgreSQL z `pg_catalog` ewentualnie później, osobno).
   Architektura: `Native.java` (fasada ~17 metod = funkcje `jd_*`) rozdzielona na interfejs `Engine` z dwiema implementacjami:
   lokalna (FFM, jak dziś) i zdalna (klient TCP). Serwer woła `Native` po stronie serwera; odpowiedzi FFI `[status][treść]`
   idą przez socket wprost (ramka `[długość u32][typ u8][treść]`), więc `Wire.java` i kodowanie wartości bez zmian.
   Jeden socket = jedno połączenie JDBC = jeden uchwyt `jd_open` (rejestr w `ffi/src/conn.rs` już współdzieli `Db` na plik/nazwę `mem:`);
   Żądanie/odpowiedź synchronicznie, wiersze porcjami (`jd_fetch`), MVCC i jeden pisarz jak w silniku.
   Plan kroków (osobne commity, **zatwierdzony przez właściciela 13 grudnia 2026**, z propozycjami: port 9137, nazwy kluczy/flag,
   plaintext tylko na loopback, `restore`/`pruneArchive` zdalnie nieobsługiwane w 0.4.0):
   - ✅ **14a** szew w sterowniku: interfejs `Engine` wyciągnięty z `Native` (implementacja `LocalEngine` = FFM), wstrzyknięty do
     Connection/Statement/ResultSet/MetaData/Driver; rekord `Index`, flaga `CATALOG` i czytanie indeksów (`readIndexes`) przeniesione
     do `Engine`, żeby implementacja zdalna nie ładowała biblioteki natywnej; zero zmiany zachowania, testy zielone
     (35 sterownika + 16 Spring Boot, 13 grudnia 2026).
   - ✅ **14b** serwer + protokół + klient (13 grudnia 2026): publiczna klasa `JadeiteServer` z `main()` (`--port`, `--dir`;
     domyślny port 9137, nasłuch tylko 127.0.0.1, wątek platformy na połączenie – FFM przypina wątki wirtualne),
     ramki `[długość u32][rodzaj u8][treść]`, odpowiedzi = bufory FFI `[status][treść]` przekazywane wprost
     (`Wire.Reader.rest()`, `Wire.Writer.error()`); handshake z `Engine.PROTOCOL` (stała przeniesiona z `Native`),
     komunikaty dla wszystkich `jd_*` poza `restore`/`prune` (zdalnie → `0A000`) oraz `PING` (`isValid` pyta serwer);
     URL `jdbc:jadeite:tcp://host:port/ścieżka;klucze...` (IPv6 w nawiasach, port domyślny 9137, ścieżka ograniczona do katalogu
     serwera, `mem:` = rejestr serwera); serwer śledzi kursory połączenia i sprząta po EOF (`jd_close` = rollback);
     błędy sieci → 08006/08003, błędy SQL nie zrywają połączenia; `ServerTest` (14 testów: MVCC wielu klientów, streaming,
     `mem:`, rollback po rozłączeniu, ucieczka ścieżki, zła wersja protokołu, backup/restart) + pełny zestaw zielony
     (65 testów) + smoke z CLI i jshell. Hasło, TLS i `--bind` – w 14c.
   - ✅ **14c** bezpieczeństwo (13 grudnia 2026): hasło serwera (`--password`, URL `serverPassword`, porównanie stałoczasowe
     `MessageDigest.isEqual`; `password` zostaje hasłem szyfrowania bazy), TLS (`--tls-keystore` PKCS12/JKS + `--tls-password`;
     klient `tls=true` + `sslTrustStore`/`sslTrustStorePassword`, domyślnie CA Javy; weryfikacja nazwy hosta – certyfikat musi mieć SAN),
     `--bind` (domyślnie 127.0.0.1): nasłuch poza loopback wymaga TLS **i** hasła, plaintext wolno tylko na loopback;
     klucze klienckie (`serverPassword`, `tls`, `sslTrustStore*`) nie idą do silnika, w trybie wbudowanym dają błąd;
     **SoTimeout 10 s na czas handshake po obu stronach** (bez tego niezgodność TLS/plaintext zakleszczała: serwer czytał
     ClientHello jako długość ramki), potem 0 – długie zapytania i idle w puli bez limitu; `ServerSecurityTest` (11 testów,
     certyfikat self-signed z SAN generuje `keytool` z JDK w `@BeforeAll`); pełny zestaw zielony (76 testów).
   - ✅ **14d** metody sterownika i frameworki przez TCP (13 grudnia 2026): ścieżka `backupTo`/`backupUnencrypted`/`backupEncrypted`
     ograniczona do katalogu serwera (`confine`, też ścieżki względne = względem katalogu); `walArchive` w ustawieniach też ograniczony
     i **tworzony przez serwer** (rdzeń wymaga istniejącego katalogu, klient nie ma jak go utworzyć; błąd I/O → 58030);
     `checkpoint`, `changePassword` (test: stare hasło → 28P01), `lastCommit`, `getIndexInfo` działają przez komunikaty z 14b;
     `restore`/`pruneArchive` zdalnie → `0A000` (statyczne `JadeiteDriver.restore`/`pruneArchive` to operacje lokalne – na hoście serwera);
     test akceptacyjny Spring Boot po TCP: helper `TcpServer` (jedna instancja na JVM, bazy w `target/databases/tcp`, unikalny podkatalog
     na test) + `TcpFlywayAppTest`/`TcpLiquibaseTest`/`TcpHibernateDdlTest` na tych samych `LibraryScenarios` (mem:hibernate-tcp).
     **Helper bez shutdown hooka**: hook zatrzymujący serwer ścigał się z hookiem Springa – opóźniony DROP Hibernate (`create-drop`)
     pożyczał połączenie z puli, która łączyła się z ubitym serwerem, i `borrow` czekał 30 s (surefire ubijał JVM); diagnoza z `jstack`.
     Pełny `DriverTest` w trybie zdalnym pominięty (opcja w planie; testy PITR/plikowe są z natury lokalne).
     Pełny zestaw zielony: 96 testów (64 sterownika + 32 Spring).
   - ✅ **14e** dokumentacja (13 grudnia 2026): CHANGELOG (sekcja 0.4.0 – unreleased), README (stan „fazy 1–9 gotowe",
     sekcja „Tryb serwerowy (0.4.0)" z przykładami i keytool, wiersz w tabeli funkcji, ograniczenia, plan),
     strona: `getting-started.md` (sekcja Server mode + Security), `features.md` (sekcja), `limitations.md` (sekcja),
     `comparison.md` (wiersz tabeli i intro), `index.md` (notka statusu i karta). **0.4.0 opublikowana 13 grudnia 2026**
     (tag i Publish właściciela; wersje podbite do 0.5.0-SNAPSHOT / 0.5.0).
   - ✅ **Audyt 0.4.0** (13 grudnia 2026; zakres: commity 14a–14d + dokumentacja 14e). Naprawione 4 błędy:
     (1) **zbiór śledzonych kursorów rósł bez końca** na długich połączeniach – kursor ukończony przez FETCH
     (natywa zamyka go sama) zostawał w zbiorze; teraz usuwany po ostatnim bajcie porcji = 0 i po błędzie FETCH;
     (2) cicha śmierć pętli `accept` przy nieoczekiwanym błędzie (serwer wyglądał na żywy, a nie przyjmował połączeń)
     – komunikat na stderr; (3) uszkodzona odpowiedź serwera dawała niekontrolowany wyjątek zamiast SQLException
     – teraz 08P01; (4) katalog `walArchive` tworzony także dla baz `mem:` (które i tak odrzucają archiwum, 22023)
     – teraz pomijany. Nowe testy: ramki > 1 MiB (wartość 2 MiB + wynik w wielu porcjach), śledzenie kursorów
     (`trackedCursors()`), certyfikat bez SAN odrzucany (weryfikacja hosta). **99 testów zielonych** (67 + 32).
     Świadomie nienaprawiane (model zagrożeń): `confine()` sprawdza ścieżki leksykalnie – symlink w katalogu serwera
     wskazujący na zewnątrz wymagałby już dostępu do hosta; brak limitu liczby połączeń i rozmiaru ramek oraz
     rate-limitingu prób hasła (zaufany uwierzytelniony klient, jak w H2); klient bez `socketTimeout` – martwy serwer
     bez FIN wykrywa dopiero TCP keepalive (jak pgjdbc z domyślnym socketTimeout=0).
   Propozycje do zatwierdzenia przy planie: domyślny port **9137**, nazwy kluczy/flag jak wyżej, plaintext tylko na loopback,
   `restore`/`pruneArchive` zdalnie nieobsługiwane w 0.4.0.
15. **Wersja 0.5.0** (decyzja właściciela, 13 grudnia 2026): **utwardzenie serwera → luki SQL → wydajność**, w tej kolejności.
   Plan kroków (**zatwierdzony przez właściciela 13 grudnia 2026**):
   - ✅ **15a** utwardzenie serwera I (13 grudnia 2026): limit połączeń (`setMaxConnections`/`--max-connections`,
     domyślnie 100; nadmiar dostaje 53300 po odczytaniu handshake), czytanie ramek **przyrostowe** po obu stronach
     (zadeklarowana długość nie alokuje pamięci, dopóki bajty nie napłyną – koniec ryzyka OOM przy `readNBytes`),
     TCP keepalive po obu stronach, klucz klienta `socketTimeout` (ms, 0 = bez limitu jak pgjdbc; przekroczenie → 08006
     i zerwane połączenie). Testy: limit i zwolnienie miejsca, ramka ~2 GiB z 10 bajtami, milczący serwer + timeout,
     złe wartości klucza. Pełny zestaw zielony: 103 testy (71 + 32).
   - ✅ **15b** utwardzenie serwera II (13 grudnia 2026): rate-limiting nieudanych prób hasła per adres źródłowy
     (opóźnienie wykładnicze 250 ms × 2^prób, sufit 5 s, reset po sukcesie albo 60 s ciszy; delay przed handshake
     w wątku połączenia, nie w accept), `confine()` odporne na symlinki (realpath najgłębszego istniejącego przodka
     musi zostać w katalogu serwera; nieistniejąca końcówka nie może zawierać symlinków). Testy: druga nieudana próba
     opóźniona, sukces czyści licznik; symlink na zewnątrz odrzucany dla bazy, kopii i `walArchive` (na Windows bez
     uprawnień test się pomija – `Assumptions`). Pełny zestaw zielony: 105 testów (73 + 32).
   - ✅ **16a** `UPDATE ... FROM`, `DELETE ... USING` (13 grudnia 2026): parser (`parse_from` wydzielone z SELECT),
     `Update.from` / `Delete.using` w AST. Wykonanie: źródła FROM materializowane **przed zapisem** (jak INSERT ... SELECT;
     plan z sesją, wykonanie po `session.into_used()` – Session trzyma `&mut w`), cel łączony pętlą zagnieżdżoną,
     pierwszy pasujący wiersz wygrywa (każdy wiersz celu co najwyżej raz – jak PostgreSQL). Zakres wiązania: kolumny celu
     + kolumny źródeł za **wierszem rozszerzonym** (`Target::extended_width`, `remap_target` remapuje tylko kolumny celu);
     WHERE dzielone: części czytające tylko cel idą do wyboru wierszy (indeks), reszta na wierszu połączonym (`split_where`);
     RETURNING czyta kolumny źródeł; widoki (też z kolumnami liczonymi), tablice (`SET a[1] = x.v`), FK CASCADE działają.
     Błędy jak w PostgreSQL: powtórzona nazwa celu → 42712, odwołanie do celu w źródle bez LATERAL → 42P01
     „invalid reference to FROM-clause entry” + hint. Testy integracyjne w `sql.rs` (harness zgodności wykonuje same
     wyrażenia, nie instrukcje – precedent 0.2.0). `cargo test --release` 211 testów + clippy czyste; JDBC 105 zielonych.
   - ✅ **16b** `to_char`, `to_date`, `to_timestamp`, `format` (13 grudnia 2026): nowy moduł `sql/format.rs` –
     wspólny tokenizer wzorców (słowa kluczowe DCH najdłuższe-dopasowanie, wielkość liter z tekstu wzorca: UPPER/lower/Title,
     literały w `"..."`, eskapy `\`, FM toggle, TH, FX). `to_char` chwil (YYYY/Y,YYY/YYY/YY/Y, ISO IYYY/IY/IW/ID/IDDD,
     MM/MON/MONTH/RM, DD/DDD/DY/DAY/D/W/WW/Q/CC/J, HH/HH12/HH24/MI/SS/MS/US/SSSS, AM/PM z kropkami, TZ/OF – sesja UTC)
     i liczb (9/0/B/S/MI/PR/V/RN/EEEE/./D/,/G/FM; znak: spacja tylko dla niezerowych z pozycjami 9, `000` bez spacji,
     `S` na końcu → przyrostek, przepełnienie `#`, V przesuwa kropkę, RN rzymskie 1–3999). `to_date`/`to_timestamp`:
     parsowanie pól (lenient: interpunkcja/whitespace luźno, FX dokładnie; YY pivot 69; miesiące po nazwie i rzymskie;
     J/ISO/DDD; AM/PM konsumuje litery; OF ±HH[:MM]; walidacja zakresów → 22008, śmieci → 22007). `to_timestamp(epoch)`
     (NaN/inf → 22008). `format`: %s/%I/%L, %n$, szerokość z '-', %% ; **nieścisły wobec argumentów** (NULL wzorca → NULL,
     NULL w %s → '', %L → 'NULL', %I → 22004; za mało argumentów / zły konwerter → 22023). Czytelne `0A000`:
     `to_char(interval)`, sufiks SP, jednocyfrowy Y/I we wzorcu wejściowym (zależne od bieżącego roku).
     Test integracyjny `to_char_to_date_format` + **`data/postgres/format.sql`** (~160 wyrażeń) – **pętla zgodności CI
     zamknięta 13 grudnia 2026**: właściciel pobrał artefakt `postgres-expected`, `format.expected` zatwierdzony,
     41 rozjazdów poprawionych (m.in.: spacja znaku zawsze dla dodatnich, ostatnia cyfra zera widoczna bez kropki,
     przepełnienie = `#` na pozycjach cyfr z literałami, RN w polu 15 znaków, EEEE małe `e`, TH wielkość z wzorca,
     RM dopełniane do 4, TZ puste dla timestamp/„UTC” dla timestamptz, backslash poza cudzysłowem = literał,
     case ignoruje kropki, FX nie ogranicza szerokości cyfr, nadmiarowe wejście ignorowane, miesiąc 0 → styczeń,
     YY pivot >69 → 1900, Y/I wspierane przez ukryty argument bieżącego roku wstrzyknięty w expr.rs jak `age`,
     format %s boolean → `t`). Jedna świadoma różnica w `format.differences`: brak roku → PostgreSQL daje datę BC,
     Jadeite `22008` (nie ma lat BC).
   - ✅ **16c** `LATERAL` przed podzapytaniem (13 grudnia 2026): parser (`From::Select.lateral`), planer – podzapytanie
     wiązane z `Context.outer` = binder tabel po lewej (jak argumenty SRF), nowy węzeł `NodeKind::LateralSelect`;
     `lateral()` przenumerowuje `Outer(1, c)` o `base` i wymaga INNER/LEFT (RIGHT/FULL z odwołaniem → 42P10 z hintem PG).
     Wykonanie: `Candidates::Lateral` – dla każdego lewego wiersza klon planu z `Outer(1)→Const(row[c])` (jak `plan_for`)
     i `Query`; `Join::lateral()` blokuje przestawianie w order.rs; EXPLAIN: „Subquery Scan (lateral)”.
     **Mapery planu nie wchodzą w odwołania LATERAL** (`Node::visit` omija wyrażenia, WITH odwiedza; `each_dependent`
     jak dla Select) – dzięki temu `outer_columns`/`plan_for` zewnętrznych podzapytań nie psują wewnętrznych `Outer(1)`.
     Guard: odwołanie dalej niż tabele po lewej (poziom > 1) → czytelne `0A000` (PG pozwala – świadoma luka).
     Test `lateral_subqueries` (10 scenariuszy + 4 błędy, w tym LEFT JOIN LATERAL, agregat/EXISTS wewnątrz,
     lateral czytający lateral, regresja SRF).
   - **16d** indeksy `DESC`/`NULLS FIRST/LAST` + `INCLUDE` (**format 20**). Podział: **16d1** DESC/NULLS, **16d2** INCLUDE + JDBC.
   - ✅ **16d1** DESC/NULLS FIRST/LAST części klucza (14 grudnia 2026): `catalog::KeyOpt` (flaga 32 opisu indeksu,
     bajt na część), `FORMAT_VERSION` 20, `codec::push_part` (znacznik NULL 0/2 dobrany do kierunku, DESC odwraca
     bajty części), `index_target` czyta odwrócone części z kopii, próbkowanie w `access.rs` (prefiksy `push_part`,
     zakresy DESC: znacznik `!1`, granice zamienione i odwrócone), `direction()` dopasowuje ORDER BY per część
     z jednolitym odwróceniem (ogon klucza głównego zawsze ASC), FK (`foreign.rs`) próbuje przez `push_part`.
     Domyślne jak w PostgreSQL: ASC → NULLS LAST, DESC → NULLS FIRST. GIN/HNSW z opcjami → 0A000.
     Testy: `index_desc_nulls` (kolejność, EXPLAIN bez Sort, próbkowanie equality/range/BETWEEN/IN na dużej tabeli,
     mieszany ASC/DESC, unikalność DESC, FK do rodzica z DESC, wyrażenie DESC, trwałość), jednostkowy
     `part_keys_sort_as_declared`, fixture `format20.jdt` (`write_format20_fixture` z `#[ignore]`).
   - ✅ **16d2** `INCLUDE` + JDBC `ASC_OR_DESC` (14 grudnia 2026): flaga 64 opisu indeksu + lista kolumn;
     wpis z INCLUDE: wartość = `[długość klucza wiersza][klucz][kolumny INCLUDE z znacznikami NULL]`,
     `index_target` czyta klucz z przedrostka; unikalność tylko na kluczu (wiele NULL-i dozwolone);
     GIN/HNSW z INCLUDE → 0A000, powtórzona kolumna → 42701, nieistniejąca → 42703.
     **PROTOCOL 11 → 12** (`ffi/src/lib.rs` + `Engine.PROTOCOL`): ramka `jd_indexes` ma za każdą częścią
     bajt opcji (bit 0 = DESC, bit 1 = NULLS FIRST); `Engine.Index.parts` to teraz `List<Part(text, desc)>`;
     `getIndexInfo` podaje `ASC_OR_DESC` = A/D (kolumny INCLUDE nie są częściami klucza – jak w pgjdbc).
     `IndexInfo.options` w publicznym API (`KeyOpt` re-eksportowany z `lib.rs`). Testy: `index_include`,
     rozszerzony fixture `format20.jdt` (regeneracja), `DriverTest.getIndexInfo` z DESC/INCLUDE.
   - **16e** wyrażenia regularne – **własny silnik ARE** (decyzja właściciela, 13 grudnia 2026: pełna zgodność
     z PostgreSQL, backreferencje i lookahead; kod pisany od zera jak tokenizer FTS, sprawdzany testem zgodności CI).
     Podział: **16e1** silnik + operatory dopasowania, **16e2** funkcje `regexp_*` i `substring(x FROM pattern)`.
   - ✅ **16e1** silnik ARE + operatory `~`/`~*`/`!~`/`!~*` (14 grudnia 2026): nowy moduł `sql/regex.rs` –
     parser (alternatywa, grupy `(?:...)`, kwantyfikatory zachłanne/leniwe `{n,m}≤255`, klasy z POSIX `[:...:]`,
     collating `[[.x.]]`, kotwice, granice słów `\m/\M/\y/\Y`, `\A/\Z`, eskapy `\d/\s/\w/\xHH/\0nnn/\cX`,
     backreferencje wielocyfrowe, lookahead `(?=)/(?!)`, opcje `(?i)(?n)(?q)(?x)(?w)(?c)`, prefiks `***:`/`***=`;
     lookbehind/atomic/comments → błędy jak PG). Matcher: CPS backtracking, **najdłuższe na najwcześniejszej
     pozycji** (POSIX), przechwyty wg preferencji; świadoma różnica wydajnościowa: backtracking zamiast NFA
     (patologiczne wzorce wolne – zapisane w limitations). Wiązanie: `BinOp::Regex/RegexIc/NotRegex/NotRegexIc`
     (lekser `~*`/`!~`/`!~*`, moc OTHER), `binary()` → `Bound::Call(Scalar::Regex{ic,neg})` na tekstach
     (unknown → text; inne typy → 42883); NULL ścisły. Błędy wzorca → 2201B. Testy: jednostkowe w `regex.rs`,
     integracyjny `regex_operators`, **`data/postgres/regex.sql`** (~130 wyrażeń, `.expected` policzy CI po pushu).
   - ✅ **16e2** funkcje `regexp_*` + `substring(x FROM wzorzec)` (14 grudnia 2026): silnik rozszerzony
     o pozycje bajtowe (`Match.start/end/caps`), `find_from`/`find_all_from` (puste dopasowanie przesuwa o znak),
     `parse_flags` (i/g/c/n/x/w/q, zły → 22023), `compile_with`, `replace` (rozwinięcie `\1..\9`, `\&`, `\\`;
     puste dopasowanie kopiuje znak za nim), `split` (pusty wzorzec → znaki), `count`/`instr`/`like`/`substr`
     (start/occurrence ≥ 1 → 22023; instr zwraca pozycję w znakach), `substring_regex` (pierwszy przechwyt).
     Skalarki: `RegexpReplace/Match/SplitArray/Count/Instr/Like/Substr/SubstringRegex` (wyniki `text[]` przez
     `DataType::Text.array_of()`); SRF w FROM: `regexp_matches` (kolumna `text[]`) i `regexp_split_to_table`
     (`Rows::Regexp`, WITH ORDINALITY, lateral). `substring(x, wzorzec)` i `FROM wzorzec` → wariant regex;
     `FOR escape` (dialect SQL:2003 jak SIMILAR TO) → 0A000. Test `regexp_functions` (~45 asercji + 7 błędów,
     w tym lateral i ORDINALITY), **`data/postgres/regexp.sql`** (~75 wyrażeń dla CI).
   - ✅ **16f** `jsonpath` (14 grudnia 2026): typ `jsonpath` (kod katalogu 28, `Value::Jsonpath(String)` kanoniczny,
     `DataType::Jsonpath`/`ScalarType::Jsonpath`, rzut na tekst, `parse_text` przez `jsonpath::parse`+`to_string`),
     operatory `@?`/`@@` (`BinOp::JsonpathExists`/`Match` w `expr::binary` przed `tsfn`), funkcje
     `jsonb_path_exists/match/query_first/query_array` (`func::Scalar::Path*`, `path_args`/`path_of`) i SRF
     `jsonb_path_query` (`srf::Func::JsonpathQuery`, `Rows::Buffered`). Parser/ewaluator `core/src/sql/jsonpath.rs`:
     predykaty = semantyka istnienia na parach sekwencji + logika trójwartościowa (`B3`, `eval_bool`, `predicate`,
     `cmp_pair` jak `compareItems`); `@@`/`match` singleton boolean → `22038`/NULL; `@?`/`exists` NULL przy błędzie
     tłumionym; wyniki częściowe przy `silent` (`run`/`Outcome`); lax rozwija tablice (member/filtr/operand),
     `[*]`/`[i]` na skalarze = tablica 1-elementowa; zakresy przycinane w lax. Druk kanoniczny jak
     `printJsonPathItem`: klucze/zmienne zawsze cytowane (`$."a"`, `$"x"`), filtr `?(...)`, arytmetyka w nawiasach,
     `!(...)`, `(...) is unknown`; `!`/`is unknown` tylko dla predykatu w nawiasach; słowa kluczowe dozwolone jako
     klucze; cytowane zmienne `$."x"` parsowane z powrotem. Kody: składnia 42601 (puste wejście 22P02), wykonanie 22023,
     member 2203A, wildcard member 2203C, array 22039, subscript 22033, arithmetic singleton 22038, unary numeric 22036,
     div zero 22012, brak zmiennej 42704 (twardo, nietłumiony przy `silent`). **PROTOCOL 13** (wire wartość 26/kolumna 27). Testy: jednostkowe
     `canonical_output`/`syntax_errors`, integracyjny `jsonpath` + `jsonpath_format_21_file_still_works` (fixture
     `format21.jdt`, writer `write_format21_fixture`), JDBC `jsonpathTypeAndOperators`, sondy `data/postgres/jsonpath.sql`.
     Poza zakresem: `.**{n}` i metody datetime.
   - ✅ **17a** wydajność odczytu (14 grudnia 2026):
     `PageRead::read_uncached` (odczyt łańcuchów przepełnienia i `Snapshot::each_page` prosto do bufora na stosie, bez
     `Arc::new` i bez zaśmiecania współdzielonego cache; `commit_inner` nie wkłada stron `Overflow` do cache),
     `ReadState::current_readers` (brak alokacji `BTreeMap` przy `snapshot()`/`Drop`), `Db::get` bez `sql::now()`,
     `BTree::get` bez `descend()` (brak `Vec` i 4. odczytu liścia) przez `PageRead::visit_page` / `PageCache::with_page`
     (brak atomowego `Arc::clone/drop` przy trafieniu w cache – szczególnie na wielu wątkach), oraz prywatny dla widoku
     `UpperCache` (256 slotów stron `Internal`, leniwie od 64 odczytów stron wewnętrznych, z unieważnianiem w `WriteView`).
     Benchmark (mediana z 5 par vs `7fdb19d`): `get 64 KiB` **+64,8%** (54,7 → 90,1 tys./s ≈ 5,6 GiB/s),
     `get spoza cache 65536 B` **+26,0% / +33,5%** (bez/z kompresją), `get losowy` 1/2/4/8 wątków **+12,4% / +11,1% / +12,3% / +20,6%**
     (8 wątków: 3,04 → 3,66 mln/s), `SQL JOIN po kluczu` **+7,3%**. Test `read_optimizations_preserve_mvcc_and_savepoints`.
   - ✅ **17b** iterator B+drzewa bez dekodowania całego liścia (14 grudnia 2026):
     `Scan` przechowuje na stosie `(PageId, n_children, idx)` i bieżący `(leaf, leaf_layout)` zamiast zdekodowanych
     wektorów `Node::Internal`/`Node::Leaf` (`int_child_at`, `leaf_partition_point`, `leaf_cell_at`, z kontrolą
     `MAX_DEPTH`); nowe `Scan::next_entry` i `BTree::get_with` podają wartości inline jako wycinki wprost ze strony
     (bezpośrednie `BTree::get` bez podwójnej kopii dla przepełnień); bezalokacyjne `BTree::last_key`; `Cursor::next_with`
     i `Cx::next_row` dekodują wiersze prosto z bufora strony bez alokowania klucza (dla `SELECT`) ani wartości;
     `index_target` zwraca wycinek kopiowany na stos (`SmallKey` ≤ 64 B); `gin::fetch` używa `Scan::next_entry`.
     Benchmark (mediana z 5 par vs `3da8ea5`): `SQL select przez indeks na wyrażeniu` **+173,9%** (219 → 600 tys./s),
     `SQL @@ przez GIN (AND)` **+161,4%** (61,3 → 160,3 tys./s), `SQL ORDER BY k DESC LIMIT 20` **+51,9%** (81,1 → 123,2 tys./s),
     `SQL zakres 20 wierszy przez indeks` **+45,4%** (61,4 → 89,2 tys./s), `SQL pełny skan z filtrem` **+25,0%** (7,05 → 8,81 mln/s),
     `SQL GROUP BY` **+16,6%** (5,14 → 6,00 mln/s), `SQL ORDER BY v <-> q LIMIT 10` **+13,6%** (2,64 → 2,99 mln/s),
     `SQL to samo bez indeksu` **+12,6%**, `SQL UNION` **+7,8%**, `SQL @@ przez GIN (~100 trafień)` **+6,5%**,
     `pełny skan` **+3,0%** (17,6 → 18,1 mln/s), `pełny skan spoza cache` **+5,4%** (21,2 → 22,4 mln/s).
     Test `btree::tests::scan_bounds_reverse_packed_and_overflow` + rozszerzone `corrupted_nodes_never_panic`.
   - ✅ **17c** duże transakcje, grupowane I/O i przyrostowy checkpoint (15 grudnia 2026):
     jednokrotny zapis nowych stron (`>= DIRECT_WRITE_MIN = 256`) prosto do pliku bazy + `db.sync()` przed lekkim commitem
     nagłówka i starych stron w WAL (gdy `wal_archive` wyłączone i `wal.pending` puste); grupowane 1 MiB I/O (`DbWriter`
     dla ciągłych `PageId` i `WalReader` bez amplifikacji losowych offsetów) w bezpośrednim zapisie, checkpoincie
     i odtwarzaniu; przyrostowe przycinanie `Versions` przy częściowym checkpoincie i promocja zbuforowanych stron
     `(id, lsn) → (id, 0)` przez `PageCache::replace` (ciepły cache po checkpoincie); `spill_some()` wypychający
     bloki `Overflow` albo nie-wewnętrzne strony z zachowaniem gorących węzłów wewnętrznych B+drzewa; próg
     `CHECKPOINT_FRAMES` podniesiony z 1000 (~4 MiB) do 4096 (~16 MiB).
     Benchmark (mediana z 5 par vs `e4e644f`): `autocommit Normal` **+143,1%** (48,5 → 117,8 tys./s),
     `insert 2000 B bez kompresji` **+110,3%** (226 → 476 tys./s ≈ 908 MiB/s), `insert 64 KiB` **+106,2%**
     (11,3 → 23,3 tys./s ≈ 1,46 GiB/s), `insert 65536 B bez kompresji` **+105,2%** (12,7 → 26,0 tys./s ≈ 1,62 GiB/s),
     `insert sekwencyjny z szyfrowaniem` **+30,1%** (2,43 → 3,16 mln/s), `insert 65536 B z kompresją` **+26,7%**,
     `insert sekwencyjny (1 tx + checkpoint)` **+25,0%** (2,54 → 3,17 mln/s), `insert 2000 B z kompresją` **+21,3%**,
     `SQL GROUP BY` **+20,0%** (5,97 → 7,17 mln/s), `SQL INSERT vector(128)` **+19,3%** (490 → 585 tys./s),
     `SQL insert sekwencyjny` **+13,5%** (1,48 → 1,68 mln/s), `insert losowy` **+10,7%** (1,06 → 1,17 mln/s),
     `SQL select po kluczu` **+5,0%** (1,11 → 1,17 mln/s).
     Nowy test awarii `crash_tests::direct_write_is_atomic_at_every_crash_point` (`Full`, `Normal`, szyfrowana + aktywny snapshot).
   Każdy krok z benchmarkiem/testami; luki SQL spoza listy (NATURAL, WITH ze zmianą danych, ramki RANGE/GROUPS, DEFERRABLE,
   matematyka numeric) – świadomie poza 0.5.0.
   **Wydanie 0.5.0 opublikowane w Maven Central 15 grudnia 2026** (po pełnym audycie wszystkich 17 commitów `v0.4.0..3c3ea78`
   i poprawkach w `9fc4c7c`; tag `v0.5.0`; wersje robocze podbite do `0.6.0-SNAPSHOT` / `0.6.0`).
16. **Wersja 0.6.0** (kierunek zatwierdzony 15 grudnia 2026, otwarty na dopisanie kolejnych punktów w trakcie):
    - **Dalsze luki SQL (PostgreSQL):**
      - ✅ **18a** `INSERT ... ON CONFLICT` (`54300fa`, 15 grudnia 2026): `DO NOTHING` / `DO UPDATE SET ... [WHERE ...]`, target kolumnowy/wyrażeniowy z `WHERE` (indeksy częściowe przez `access::predicate_matches`), `ON CONSTRAINT`, `EXCLUDED`, `21000`, `42P10`, `42704`, `RETURNING`, widoki i klucze obce; testy `insert_on_conflict_like_postgres` + `random_on_conflict_matches_model`.
      - ✅ **18b** `MERGE` (15 grudnia 2026): pełny `MERGE` (PG 17+) z `WHEN MATCHED`, `WHEN NOT MATCHED [BY TARGET]`, `WHEN NOT MATCHED BY SOURCE`, `UPDATE`/`DELETE`/`INSERT`/`DO NOTHING`, `RETURNING` + `merge_action()`, `21000`, widokami, kluczami obcymi i hash-indeksem dla `ON`; testy `merge_like_postgres` + `random_merge_matches_model`.
      - ✅ **18c** `WITH` ze zmianą danych (15 grudnia 2026): `WITH d AS (INSERT/UPDATE/DELETE ... RETURNING *)` z pełną
        semantyką PG – izolacja snapshotu (`pager::ReadSnapshot`, `exec::select_with_dml_ctes`, `plan::DmlCtes`,
        `NodeKind::Rows`); CTE czytają stan sprzed instrukcji, zapisy commitowane; bez RETURNING → referencja 0A000;
        RECURSIVE → 42P19, tylko top-level → 0A000, read-only → 25006; test `with_data_modifying`. Poza zakresem:
        `MERGE` w WITH, `WITH ... INSERT/UPDATE/DELETE` jako główna instrukcja.
      - ✅ **18d** `NATURAL JOIN` (15 grudnia 2026): `NATURAL [INNER|LEFT|RIGHT|FULL] JOIN` na wspólnych kolumnach
        (`plan::natural_columns`, scalanie jak `USING`); brak wspólnych = CROSS; `ON`/`USING` przy `NATURAL` → 42601,
        dwuznaczna kolumna → 42702; testy `natural_join` + `naturalJoin`.
      - ✅ **18e** ramki okien `RANGE`/`GROUPS` (15 grudnia 2026): `FrameMode`, offsety wartościowe RANGE
        (numeric/interval/data, 1 kolumna ORDER BY) i grupowe GROUPS; testy `window_frames_range_groups` +
        `window_frames_range_datetime_null` + `windowFramesRangeGroups`; sondy `window.sql`.
      - kolejne: matematyka `numeric` (`sqrt`/`exp`/`ln`/`log`/`power`), `to_char(interval, ...)`,
        metody datetime w `jsonpath` (i opcjonalnie `.**{n}`).
    - **JDBC i serwer:** `Statement.setQueryTimeout` + `Statement.cancel()` (lokalnie i po TCP), `ParameterMetaData`,
      `getBlob`/`getClob`, zamykanie baz `mem:` z `keepAlive=true`.
    - **Jakość i widoczność:** benchmark porównawczy z H2 i SQLite na stronę; dodatkowe sondy zgodności CI dla regex
      (dopisać do `regex.sql`/`regexp.sql` razem z nowym artefaktem `postgres-expected`): lookbehind `(?<=a)b`/`(?<!a)b`,
      `***:a\.b` vs `***=a\.b`, `(?#komentarz)`, `a{1`/`a{`/`a{2}`, `SIMILAR TO` (`%`, `_`, klasy, grupy, `{n}`, eskap),
      `substring FOR` (z/bez markerów, zły escape), `regexp_instr` occurrence 2/3, split/count z `g`, replacement `\0`/`\1\2`.

## Stan obecny (fazy 1–9; wydania 0.1.0, 0.2.0, 0.3.0, 0.4.0 i 0.5.0 w Maven Central)

Ścieżki w tabeli poniżej są względem `core/`.

### Moduły
| Plik | Odpowiedzialność |
|---|---|
| `src/lib.rs` | Publiczne API: `Db`, `ReadTransaction`, `Transaction`, `Options`, `SyncMode` (+ re-eksport typów SQL) |
| `src/error.rs` | `Error` (`Io`, `Corruption`, `KeyTooLarge`, `ValueTooLarge`, `Locked`, `TransactionAborted`, `Busy`, `PasswordRequired`, `WrongPassword`, `NotEncrypted`, `Sql(Box<SqlError>)`), `Error::sqlstate()`, `Result` |
| `src/cache.rs` | Współdzielony cache niezmiennych wersji stron: klucz (strona, LSN), 16 części z `RwLock`, CLOCK |
| `src/storage.rs` | Trait `Storage` (plik o dostępie swobodnym), `FileStorage` (prawdziwy plik + blokada + fsync katalogu), `MemStorage` (baza w pamięci: kawałki po 1 MiB, `sync` bez działania), `sim::SimDisk` (symulowany dysk z awariami, tylko testy) |
| `src/backup.rs` | Kopia zapasowa online: strony snapshotu (z pominięciem cache) → `<cel>-partial` w wybranej postaci (zwykła/zaszyfrowana) → fsync → zmiana nazwy |
| `src/compress.rs` | Kompresja wartości: `pack` (bloki 256 KiB, LZ4, blok nieściśliwy zapisany wprost), `unpack` (odporne na uszkodzenia) |
| `src/crypto.rs` | Szyfrowanie: XAES-256-GCM, hasło (Argon2id), blok klucza, `Layout` = postać strony na dysku |
| `src/wal.rs` | Plik WAL: ramki z sumą łańcuchową, numerem i czasem commitu (wersja 2; wersję 1 odtwarza), commit, rollback, odtwarzanie, reset po checkpoincie; segmenty archiwum (`archive`, `Segment`, `SegmentFrames`) |
| `src/restore.rs` | PITR (8e): `restore` (kopia → `<cel>-partial`, segmenty archiwum po kolei do celu `Until`, nagłówek z numerem i nową linią, zmiana nazwy), `prune_archive` |
| `src/crash_tests.rs` | Testy awarii przy każdej operacji zapisu (oba tryby `SyncMode`) + awaria w trakcie odtwarzania |
| `src/page.rs` | Stałe stron, typy stron, CRC32C, helpery odczytu/zapisu liczb (little-endian) |
| `src/pager.rs` | Nagłówek, indeks wersji stron (MVCC), snapshoty (`Snapshot`/`View`), pisarz (`WriteView`), commit/rollback, group commit, checkpoint; traity `PageRead`/`PageWrite` |
| `src/btree.rs` | B+drzewo, iterator zakresowy, sprawdzanie integralności |
| `src/overflow.rs` | Łańcuchy stron przepełnienia dla dużych wartości (zapis, odczyt, zwalnianie, walidacja) |
| `src/sql/lexer.rs`, `parser.rs`, `ast.rs` | Tekst SQL → tokeny → AST (parser własny, wyrażenia metodą Pratta) |
| `src/sql/array.rs` | `Array` (0.3.0): typ elementów, wymiary (`Dimension`: długość, dolny indeks), elementy; tekst jak `array_in`/`array_out`, porównanie jak `array_cmp`, indeksy/wycinki/przypisanie (`get`, `slice`, `set`, `set_slice`), łączenie w tablicę o wymiar większą (`stack`), zapis w wierszu i klucz |
| `src/sql/arrayfn.rs` | Wyrażenia, operatory i funkcje tablicowe (`Bound::Array(Box<ArrayCall>)`): `ARRAY[...]` (`Build`), `a[...]` (`Subscript`), `ANY`/`ALL`, `SET a[i] = v` (`Assign`), `\|\|`, `@>`, `<@`, `&&`, `array_*`, `cardinality`, `string_to_array`, `trim_array` |
| `src/sql/types.rs` | `DataType`, `Value` (32 B, sprawdzane przy kompilacji), rzutowania, porównania, zapis tekstowy jak w PostgreSQL |
| `src/sql/numeric.rs` | `Numeric`: dokładne liczby dziesiętne (podstawa 10⁹), skale wyników jak w PostgreSQL |
| `src/sql/json.rs` | `Jsonb` (postać binarna), `Json` (sprawdzony tekst): parser z błędami jak w PostgreSQL, nawigacja bez kopiowania (`Node`), kolejność i klucz indeksu, `@>`, `\|\|`, `jsonb_set` itd. |
| `src/sql/jsonfn.rs` | Operatory i funkcje JSON w SQL: wiązanie typów (`bind_op`, `bind_call`) → `Bound::Json(JsonCall)`, wykonanie (`eval_json`), agregaty `jsonb_agg`/`jsonb_object_agg` |
| `src/sql/func.rs` | Funkcje skalarne jak w PostgreSQL (tekst, liczby, `extract`/`date_part`/`date_trunc`, `greatest`/`least`, `random`): wiązanie (`bind` → `Bound::Call(Call)`, wybór wariantu jak w PostgreSQL) i wykonanie (`eval_call`); `Call::stable` = funkcja STABLE (nie do indeksu) |
| `src/sql/format.rs` | `to_char` (chwil i liczb), `to_date`, `to_timestamp` (wzorzec i epoka), `format` (0.5.0, 16b): tokenizer wzorców DCH (FM/TH/FX, wielkość liter z tekstu), nazwy dni/miesięcy (locale C), rzymskie, ISO tygodnie; `format` nieścisły wobec argumentów; zgodność CI w `data/postgres/format.sql` |
| `src/sql/regex.rs` | Własny silnik ARE (0.5.0, 16e1): parser wzorców + matcher CPS (najdłuższe na najwcześniejszej pozycji, backtracking); operatory `~`/`~*`/`!~`/`!~*` przez `Scalar::Regex`; zgodność CI w `data/postgres/regex.sql` |
| `src/sql/jsonpath.rs` | Ścieżki SQL/JSON (0.5.0, 16f): parser (`parse` → `Path`), druk kanoniczny (`to_string` jak `jsonpath_out`), ewaluator (`run`/`Outcome`, `eval_bool`/`predicate` z semantyką istnienia i logiką trójwartościową jak PG, `cmp_pair` jak `compareItems`); typ `jsonpath` (kod katalogu 28), operatory `@?`/`@@` i `jsonb_path_*`; zgodność CI w `data/postgres/jsonpath.sql` |
| `src/sql/srf.rs` | Funkcje zwracające wiersze w FROM (`generate_series`, `unnest`, `jsonb_array_elements`, `jsonb_each`, `jsonb_object_keys` + `json_*`): wiązanie (`bind` → `FuncScan`) i wiersze po jednym (`Scan`); każda inna funkcja skalarna (`Func::Scalar`) = jeden wiersz z jej wynikiem |
| `src/sql/tsearch.rs` | `TsVector`, `TsQuery` (pełny tekst, 8c): tekst wejścia/wyjścia jak w PostgreSQL, postać binarna (format 13), parser zapytań (`parse_query`, tryby `Vector`/`Query`/`Web`, z pomijaniem stop-słów jak w PostgreSQL), składnia `websearch_to_tsquery` (`parse_web`) |
| `src/sql/tsparse.rs` | Podział tekstu na tokeny (`tokenize` → `Token { kind, text }`, rodzaje jak w PostgreSQL: słowa, słowa z łącznikiem i ich części, liczby, e-maile, URL-e, hosty, ścieżki, znaczniki, encje) – kod własny, sprawdzany testem zgodności |
| `src/sql/tsconfig.rs` | Konfiguracje (`regconfig`): `simple` + 31 języków jak w PostgreSQL 19 (`snowball_stemmers_rs`), stop-słowa z `stop/*.stop` (pliki PostgreSQL 19 z projektu Snowball, BSD – patrz `NOTICE`; `polish.stop` własna); `to_tsvector`, `*to_tsquery` |
| `src/sql/tsmatch.rs` | `@@` (logika trójwartościowa, frazy na listach pozycji – z dziwactwami szerokości z PostgreSQL), `ts_rank`, `ts_rank_cd` (te same wzory i to samo f32/f64 co PostgreSQL) |
| `src/sql/tsfn.rs` | Wiązanie i wykonanie funkcji i operatorów pełnego tekstu (`Bound::Ts(Box<TsCall>)`): `@@`, `\|\|`, `&&`, `!!`, `<->`, `setweight`, `strip`, `length`, `numnode`, `querytree`, `ts_delete`, `ts_filter`, `array_to_tsvector`, ranking, `ts_headline` |
| `src/sql/tsheadline.rs` | `ts_headline`: opcje, wybór fragmentów (pokrycia jak w PostgreSQL), zaznaczanie |
| `src/sql/gin.rs` | Indeks GIN (8c2, 0.3.0): klasy operatorów (`Ops`: `tsvector_ops`, `jsonb_ops`, `jsonb_path_ops`, `array_ops`), termy z wartości (`terms`, `entries` → wpisy `[term][klucz wiersza]`), plany zapytań (`Plan`: `Term`/`Prefix`/`And`/`Or`/`Empty`/`All` z `@@`, `@>`, `<@`, `?`, `?\|`, `?&`, `&&`, `=`), szacowanie i zbieranie kluczy wierszy (`estimate`, `fetch`) |
| `src/sql/vector.rs` | `Vector` (f32), `HalfVec` (f16), `SparseVec` (8d1): tekst jak w pgvector (parser jak `strtof`, błędy jak w pgvector), postać w wierszu i klucz indeksu (format 15), porównanie jak w pgvector, jądra odległości (`dense`, `sparse`: suma w f32 po kolei, jak pgvector bez SIMD), `f16` ↔ `f32` |
| `src/sql/bits.rs` | `BitString` – `bit(n)` i `bit varying(n)` jak w PostgreSQL (tekst `B'..'`/`X'..'`, `&`, `\|`, `#`, przesunięcia, rzutowania z liczb i na liczby), odległości Hamminga i Jaccarda z pgvector |
| `src/sql/hnsw.rs` | Indeks HNSW (8d2b): klasy operatorów (`Ops`, 14 jak w pgvector), `WITH` (`options` → `Spec`), postać wektora w węźle (`entry_value`, `Point`, `distance`), strony grafu i rekordy węzłów (`Graph`: wstawianie, usuwanie z naprawą sąsiedztw, `clear`, `destroy`), wyszukiwanie z `iterative_scan` (`Search`), sprawdzanie integralności (`check`) |
| `src/session.rs`, `src/sql/settings.rs` | Sesja SQL (`Session`, `Db::session`) i jej ustawienia (`SET`/`RESET`/`SHOW`, `SessionHandle`, bloki transakcji, `Scope` transakcji) – parametry `hnsw.*` jak w pgvector |
| `src/sql/vecfn.rs` | Wiązanie i wykonanie operatorów i funkcji wektorów i bitów (`Bound::Vec(Box<VecCall>)`): wybór wariantu jak w PostgreSQL z pgvector (`resolve`: rzutowania niejawne tylko `vector` → `halfvec` → `sparsevec`, najwięcej dokładnych trafień, remis → 42725), odległości, `+ - * \|\|`, `l2_normalize`, `subvector`, `binary_quantize`, `ARRAY[...]::vector` (`from_array`), agregaty `avg`/`sum` |
| `src/sql/interval.rs` | `Interval` (miesiące, dni, mikrosekundy jak w PostgreSQL), `IntervalFields`: parsowanie (styl PostgreSQL, słowa, `HH:MM:SS`, ISO 8601), tekst, obcinanie do pól i precyzji, działania z datami (`add_to_timestamp`, `between`, `age`) |
| `src/sql/datetime.rs` | Daty i czas: kalendarz, parsowanie ISO, zapis tekstowy (zawsze UTC) |
| `src/sql/expr.rs` | `Binder` (nazwy i typy → `Bound`), funkcje, agregaty, `Session` (dostęp do katalogu), `Subquery`, `eval` (NULL trójwartościowy, LIKE) |
| `src/sql/access.rs` | Wybór klucza, zakresu lub indeksu (`choose_access`), `Cursor` czytający wiersze |
| `src/sql/plan.rs` | SELECT → `SelectPlan`: drzewo `Node` z FROM, spychanie warunków w dół, klucze złączeń, USING |
| `src/sql/sets.rs` | UNION/INTERSECT/EXCEPT, VALUES, WITH: zasięg nazw (`Ctes`), wspólne typy kolumn, reguły rekurencji |
| `src/sql/window.rs` | Funkcje okna: analiza OVER i liczenie po partycjach |
| `src/sql/order.rs` | Kolejność INNER JOIN-ów (`reorder`, przy każdym wykonaniu) i opis planu dla `EXPLAIN` |
| `src/sql/run.rs` | Wykonanie planu: `Cx` (źródło stron), `Query`, JOIN-y, podzapytania, grupowanie, sortowanie |
| `src/sql/exec.rs` | INSERT/UPDATE/DELETE z indeksami i RETURNING, `Rows`, `Row` |
| `src/sql/ddl.rs` | CREATE/ALTER/DROP; `rebuild` przepisuje tabelę do nowych drzew |
| `src/sql/view.rs` | Widoki (0.2.0): `Recorder` (relacje, kolumny i gwiazdki zebrane przy planowaniu), normalizacja tekstu, `create_view` (reguły OR REPLACE, cykle), zależności (`before_drop` → 2BP01/CASCADE, `before_type_change`, `before_rename` przepisuje teksty), `check`; zapis przez widok (`writable` → `Writable`, `CHECK OPTION`, `updatability`) |
| `src/sql/matview.rs` | Widoki zmaterializowane (0.2.0): `create` (wiązanie jak widok + tabela z wierszami), `refresh` (reguły `CONCURRENTLY`, `exec::replace_rows`) |
| `src/sql/foreign.rs` | Klucze obce: `Effects` zbiera kaskady i sprawdzenia, `settle` na końcu instrukcji |
| `src/sql/system.rs` | `information_schema` – tabele wirtualne liczone z katalogu |
| `src/sql/catalog.rs`, `codec.rs` | Opis tabel, indeksów (`Index`: części `Part` = kolumna albo wyrażenie `IndexExpr`, opcjonalny warunek) i sekwencji w pliku + pamięć schematu (`Objects`); zapis kluczy, wierszy i wpisów indeksów (`index_entry`) |
| `src/sql/mod.rs` | Pamięć sparsowanych zapytań, `check_database` (integralność całego pliku) |
| `tests/db.rs`, `tests/sql.rs` | Testy integracyjne: klucz–wartość i SQL; `tests/data/` = pliki zapisane przez prawdziwe wersje 4–21 (`wal1.jdt`/`wal2.jdt` z niezcheckpointowanym WAL-em w wersji 1 i 2; 7 zaszyfrowany, 9 z JSON-em, 10 z indeksami na wyrażeniach, 11 z `real` i `char(n)`, 12 z `interval`, 13 z `tsvector`/`tsquery`, 14 z indeksami GIN, 15 z wektorami i bitami, 16 z indeksami HNSW, 18 z widokami, 19 z tablicami i indeksami B-drzewo/GIN na tablicach, 20 z indeksami DESC/NULLS, 21 z typem `jsonpath` – tworzą je testy `write_format16_fixture`/`write_format18_fixture`/`write_format19_fixture`/`write_format20_fixture`/`write_format21_fixture` z `#[ignore]`) |
| `tests/differential.rs`, `tests/corruption.rs` | Testy losowe bez wzorca z zewnątrz (audyt, grudzień 2026): te same zapytania na tabeli z indeksami i bez nich (każdy sposób dostępu musi dać to co pełny skan; też po zmianach danych i z pamięci planów), zapis przez widoki z `CHECK OPTION` wobec modelu reguł PostgreSQL; strony uszkodzone z poprawną sumą kontrolną – nigdy panika, przepełnienie stosu ani pętla. Rundy i ziarno: `JADEITE_DIFF_ROUNDS`/`JADEITE_DIFF_SEED`, `JADEITE_CORRUPT_ROUNDS`/`JADEITE_CORRUPT_SEED` (dłuższe przebiegi przy zmianach planera lub formatu) |
| `tests/postgres.rs` | Test zgodności: wyrażenia z `tests/data/postgres/*.sql` porównane z wynikami prawdziwego PostgreSQL (`*.expected`, liczy zadanie CI `postgres` skryptem `scripts/pg-expected.py`; opis w `tests/data/postgres/README.md`); świadome różnice w `*.differences` (test pilnuje, że nadal są różnicami) |
| `examples/bench.rs` | Benchmark na 1 mln kluczy |
| `ffi/src/lib.rs` | Funkcje `jd_*` (API w C dla Javy): tabela uchwytów (liczby, nie wskaźniki), bufor odpowiedzi `[status][treść]`, łapanie paniki → XX000, wyniki porcjami; `jd_indexes` = lista indeksów dla `getIndexInfo` (protokół 3); protokół 4 = `interval`, 5 = `tsvector`/`tsquery` (tekst), 6 = wektory i bity (tekst; `float[]` z Javy to `vector`), 7 = PITR (`jd_restore`, `jd_prune_archive`, `jd_last_commit`, klucz `walArchive`), 8 = baza w pamięci (`mem:` w ścieżce, klucz `keepAlive`), 9 = podpowiedź (`hint`) w błędach, 10 = flagi `jd_execute` (bit 1 = zapytanie `DatabaseMetaData`: widoki zmaterializowane w `information_schema`), 11 = tablice (`Value::Array` tag 25, kolumna `ARRAY` tag 26) |
| `ffi/src/conn.rs` | Połączenie JDBC: autocommit, READ COMMITTED z leniwym pisarzem, SERIALIZABLE, tylko do odczytu, 25P02 po błędzie, własna sesja (`SET`, blok ustawień na transakcję JDBC); rejestr otwartych baz (jedno `Db` na plik albo nazwę `mem:` w procesie) |
| `ffi/src/wire.rs` | Format wymiany z Javą: wartości, typy kolumn, błędy, ustawienia (to samo w `Wire.java`) |
| `jdbc/…/Native.java` | Ładowanie biblioteki (z JAR-a do pliku tymczasowego albo `-Djadeite.native.path`), wywołania FFM, kontrola wersji protokołu |
| `jdbc/…/Engine.java`, `LocalEngine.java` | Szew silnika (0.4.0, 14a): interfejs `Engine` (wywołania jak `jd_*`, `PROTOCOL`, rodzaje komunikatów TCP, rekord `Index`, flaga `CATALOG`, `readIndexes`, `ping`); `LocalEngine` = FFM przez `Native`; `JadeiteConnection` dostaje `Engine` w konstruktorze, klasy JDBC wołają go przez `connection.engine()` |
| `jdbc/…/RemoteEngine.java` | Silnik zdalny (0.4.0, 14b–c; 0.5.0, 15a): klient TCP (też TLS z weryfikacją hosta), ramki pytanie–odpowiedź szeregowane na połączenie (czytanie przyrostowe), handshake z wersją protokołu i hasłem, `socketTimeout` (0 = bez limitu), keepalive, błędy sieci → 08006/08003, `dispose()` zamyka socket bez komunikatów |
| `jdbc/…/JadeiteServer.java` | Serwer (0.4.0, 14b–c; 0.5.0, 15a–b): publiczna klasa z `main()` (`--port`, `--dir`, `--password`, `--bind`, `--tls-keystore`, `--tls-password`, `--max-connections`), poza loopback wymaga TLS i hasła, limit połączeń (53300), rate-limiting prób hasła per adres, ścieżki ograniczone do katalogu (też realpath pod symlinkami), śledzenie kursorów i sprzątanie po rozłączeniu (rollback); `ServerTest`/`ServerSecurityTest` = testy TCP |
| `jdbc/…/Wire.java`, `SqlText.java` | Kodowanie parametrów i wartości, tekst jak w PostgreSQL (`getString`), wyjątki wg SQLState; `?` → `$n` (z pominięciem napisów i komentarzy, `??` = `?`) |
| `jdbc/…/Jadeite{Driver,Connection,Statement,PreparedStatement,ResultSet,ResultSetMetaData,Array}.java` | Implementacja JDBC; publiczne tylko `JadeiteDriver` (też `restore`, `pruneArchive`), `JadeiteConnection` (kopia, hasło, checkpoint, `lastCommit`) oraz `RestoreTarget` i `RestoreResult` |
| `jdbc/…/JadeiteDatabaseMetaData.java` | `DatabaseMetaData`: zapytania SQL do `information_schema` z kolumnami wg JDBC, nazwy typów jak `udt_name` w PostgreSQL; `getIndexInfo` z `jd_indexes` podanego jako `VALUES` |
| `jdbc/…/hibernate/JadeiteDialect{,Resolver}.java` | Dialekt Hibernate (`PostgreSQLDialect` 16 z poprawkami) i jego wykrywanie (`META-INF/services`) |
| `jdbc/…/flyway/Jadeite{DatabaseType,Database,Connection,Schema,Table,Parser}.java` | Wtyczka Flyway (`META-INF/services/org.flywaydb.core.extensibility.Plugin`), wzorowana na SQLite |
| `jdbc/…/liquibase/Jadeite{Database,BlobType,UuidType,IntervalType,CreateIndexGenerator,SequenceSnapshotGenerator,ColumnExistsPrecondition,ViewDefinitionGenerator}.java` | Wtyczka Liquibase (pliki `META-INF/services/liquibase.*`): baza z rodziny `AbstractPostgresDatabase` bez `pg_catalog` |
| `scripts/third-party.py` | `THIRD-PARTY-NOTICES`: biblioteki Rusta wkompilowane w `jadeite-ffi` na 8 platformach (bez makr proceduralnych) z tekstami licencji z ich katalogów; `--check` w CI. **Po każdej zmianie zależności Rusta uruchom go i zatwierdź wynik** |
| `.github/workflows/ci.yml` | CI: `rust` (testy na 5 systemach, clippy i debug na Linuksie x64), `native` (8 bibliotek: glibc w `manylinux_2_28`, musl w `rust:alpine` z `-crt-static`, macOS arm64 krzyżowo na maszynie Intel `macos-15-intel` – maszyn arm64 bywa brak), `java`/`java-alpine` (`./mvnw test` z JAR-em zawierającym wszystkie biblioteki, też Java 22), `release` przy tagu `v*` |
| `.github/actions/rust/` | Instalacja rustup (gdy obraz go nie ma, np. `windows-11-arm`) + stabilny Rust z clippy |
| `CHANGELOG.md`, `site/` | Historia zmian (Keep a Changelog, po angielsku) i strona projektu: MkDocs Material, workflow `.github/workflows/site.yml` → <https://ashkanpotasu.github.io/jadeite/>; Material kończy wsparcie 5 maja 2027 (następca: Zensical, czyta ten sam `mkdocs.yml`) |
| `RELEASING.md` | Wydanie do Maven Central: konto, token, klucz GPG, sekrety, tag, ręczne „Publish” w portalu |
| `jdbc/spring-test/` | Aplikacja Spring Boot (encje, repozytoria, migracje); te same scenariusze na schemacie z Flyway (`validate`) i z Hibernate (`create-drop`), także przez TCP (`TcpServer` + `Tcp*Test`, 0.4.0) |

### Publiczne API
```rust
Db::open(path) / Db::open_with(path, Options { cache_pages, sync, busy_timeout, password, compression, wal_archive })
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
db.close()            // checkpoint ze zwróceniem błędu; Drop robi to samo, ale ignoruje błąd
db.check_integrity()  // -> TreeStats; odpowiednik PRAGMA integrity_check
db.indexes() / r.indexes() / tx.indexes()  // -> Vec<IndexInfo>: klucze główne i indeksy (dla JDBC getIndexInfo);
                                              // IndexInfo::method = IndexMethod::BTree | Gin { opclass } | Hnsw { opclass } (8c2, 8d2b)
```
Limity: `PAGE_SIZE = 4096`, `MAX_KEY_SIZE = 512`, `MAX_VALUE_SIZE = 1 GiB` (jak SQLite; decyzja
właściciela, grudzień 2026). Pole długości to `u32`, więc limit można podnieść do 4 GiB bez zmiany formatu.

Decyzje fazy 5 (właściciel, grudzień 2026): **osobne drzewo na tabelę** (dopisywanie rosnących ID
wypełnia strony w każdej tabeli); wiersze **ułożone wg klucza głównego**, bez klucza – ukryty numer
wiersza; tekst sortowany po bajtach (jak `C.UTF-8`), `COLLATE` później; **własny parser** bez zależności;
API `execute`/`query` z parametrami `$n`; API klucz–wartość zostaje i ma własne drzewo.

Zachowanie 5b (grudzień 2026): **sekwencje nie cofają się po rollbacku** (Hibernate rezerwuje numery
blokami i używa ich dalej) – stan żyje w pamięci, na dysk trafia z transakcją, więc po restarcie
procesu numery nigdy niezatwierdzone mogą wyjść ponownie; strefa zawsze UTC; daty w ISO, lata 1–294246;
`NUMERIC` bez NaN/nieskończoności; `now()` = początek transakcji.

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

### Format pliku (wersja formatu 19; wersje 3–18 otwierają się bez konwersji)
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
Wersja 18 dodała widoki: w katalogu klucz `[6] "public" 00 nazwa` (`catalog::VIEW_PREFIX`), wartość `[wersja opisu 1][flagi: 0, 1 = LOCAL CHECK OPTION, 2 = CASCADED]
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
  `dirty` > `cache_pages`, nadmiar idzie do WAL bez flagi commit (`pending`).
- **MVCC**: LSN = globalny numer ramki WAL (nie wraca do 0 po resecie). Indeks wersji
  `Versions`: strona → [(LSN, offset w WAL)]. Snapshot = LSN ostatniego widocznego commitu
  + kopia nagłówka; czytelnik bierze najnowszą wersję ≤ snapshot, inaczej stronę z pliku bazy.
  Cache trzyma niezmienne wersje pod kluczem (strona, LSN), LSN 0 = plik bazy; checkpoint usuwa
  (strona, 0) po nadpisaniu strony. Szybka ścieżka: `versioned == 0` → bez blokady indeksu.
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
- **Kolejność zapisów (nie zmieniać bez testów awarii!)**: checkpoint = fsync WAL → kopiowanie stron
  do pliku bazy → fsync bazy → reset WAL (z fsync). Commit nigdy nie dotyka pliku bazy.
- Odczyt strony przez pisarza: `dirty` → `pending` w WAL → jak czytelnik. Czytelnik: indeks wersji
  (≤ snapshot) → cache (strona, LSN) → ramka WAL albo plik bazy.
- Otwarcie: odtworzenie WAL w pamięci → od razu checkpoint. Nowa baza: nagłówek idzie przez WAL
  (utworzenie jest atomowe – awaria w trakcie = baza pusta, a nie uszkodzona).
- Checkpoint automatyczny po 1000 zatwierdzonych ramkach (~4 MiB), przy `close()` i `Drop`.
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
- **Pamięć planów** (`Parsed::plan`): jeden plan na tekst SQL, ważny dla wersji schematu i typów parametrów
  (`Bound::Param`). Tylko SELECT bez podzapytań, `now()`, sekwencji i `information_schema` (`NOT_REUSABLE` –
  **nowa funkcja zależna od chwili wykonania musi tam trafić**). Sposób dostępu jest wybierany przy każdym
  wykonaniu, więc plan się nie starzeje.
- **Kolejność JOIN-ów**: zachłannie, zmiana tylko przy ≥ 2× mniejszym koszcie; `Join::output` przywraca
  pierwotny układ kolumn, więc reszta planu nic o zmianie nie wie.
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
- `information_schema`: nazwa bazy to `jadeite`, schemat `public`; bez wierszy NOT NULL w `table_constraints`
  i bez samych tabel systemowych; `column_default` to tekst z SQL (PostgreSQL dopisuje rzutowania).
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
  (liczone od nowa). `json_agg` i `json_object_agg` pominięte – formatowania wyniku nie dało się sprawdzić w PostgreSQL.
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
  z zamienionymi stronami, `x IS NOT NULL` z porównania, IN, BETWEEN, LIKE, `IS TRUE`). `Index::columns` jest niepuste tylko dla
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
  nazwa kolumny czytanej wyżej. Kolumna użyta w `JOIN ... USING` (`ColumnRef::in_using`) → `0A000` (przepisania `USING` jeszcze nie ma).
  Krok 2 (zapis): jak przepisanie w PostgreSQL – `view::writable` sprowadza widok (rekurencyjnie, przez widoki pod nim) do tabeli bazowej
  (`Writable`): zapytanie widoku wiązane z kolumnami relacji w FROM (`bind_level`, powody „not automatically updatable” w kolejności
  PostgreSQL, błąd 0A000 z detalem), kolumna widoku → miejsce w „wierszu rozszerzonym” = wiersz tabeli + kolumny liczone kolejnych widoków
  (tylko miejsce < liczby kolumn tabeli można zmieniać; inaczej `cannot insert into column ... of view ...` z nazwą widoku, w którym kolumna
  jest liczona). Wyrażenia instrukcji wiąże się z kolumnami widoku (`shape`), potem `remap`. Warunki widoków + WHERE dzielone na część nad
  kolumnami tabeli (indeksy, `matching`) i resztę na wierszu rozszerzonym. `CHECK OPTION` jak `rewriteTargetView`: warunek widoku sprawdzany,
  gdy widok ma opcję albo leży pod CASCADED; kolejność od najgłębszego; po zapisie wiersza (po ograniczeniach tabeli) → 44000 z
  `Failing row contains` (wiersz tabeli); UPDATE sprawdza po `update_rows`. W katalogu bajt flag opisu (1 LOCAL, 2 CASCADED) – format 18 bez
  zmiany numeru (nie był wydany). `CREATE VIEW ... WITH CHECK OPTION` sprawdza tylko swój poziom (jak PostgreSQL). `information_schema`:
  `view::updatability` (wiązanie przez `Session` z pustym `Objects`; blokada `BINDING` w `system.rs` przed rekurencją przez podzapytanie
  do `information_schema`). Domyślne wartości kolumn widoku (`ALTER VIEW ... SET DEFAULT`) – brak. `information_schema.views.view_definition` = nasz tekst, nie `pg_get_viewdef`.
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
  połączeniem, `;keepAlive=true` trzyma ją do końca procesu (rejestr trzyma wtedy `Arc`, drugie połączenie z `keepAlive` może to włączyć
  później); `password`/`walArchive` przy `mem:` i `keepAlive` przy pliku lub `mem:` bez nazwy → 22023. W Ruście `Db::memory()` /
  `memory_with` (bez nazw – współdzielenie przez `Arc`). Cała reszta (WAL, MVCC, checkpoint, `backup_to`) bez zmian, tylko `Storage`
  to `MemStorage`; `HibernateDdlTest` w `spring-test` działa na `jdbc:jadeite:mem:hibernate` (typowy zamiennik `jdbc:h2:mem:`).
- **Platformy i wydanie (9c)** – decyzje (grudzień 2026, potwierdzone pierwszym wydaniem 0.1.0): 8 bibliotek
  w jednym JAR-ze, katalogi `native/<platforma>/` jak w `Native.platform()` (`linux-musl-*` gdy istnieje `/lib/ld-musl-*`); Linux glibc
  ≥ 2.28 (obraz `manylinux_2_28`), macOS ≥ 11, biblioteki bez symboli (`CARGO_PROFILE_RELEASE_STRIP` tylko w CI). Maven przez wrapper
  (`jdbc/mvnw`, suma SHA-256 dystrybucji). `-Djadeite.native.dir=<katalog>` (profil `prebuilt-native`) bierze gotowe biblioteki
  zamiast cargo. Wydanie: profil `release` (źródła, javadoc z `doclint all,-missing`, GPG z `MAVEN_GPG_PASSPHRASE`,
  `central-publishing-maven-plugin` z `autoPublish=false` – publikację w portalu zatwierdza człowiek), wersja z tagu przez
  `versions:set`, w repozytorium zostaje `-SNAPSHOT` (po 0.2.0: `0.3.0-SNAPSHOT`, crate-y `0.3.0`). Wersję w `DatabaseMetaData` i `Driver`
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
  Hibernate i Flyway jako zależności `provided` (kto ich nie używa, nie potrzebuje ich klas). Kompilacja z najnowszymi (Hibernate 7.4.18,
  Flyway 13.13), test akceptacyjny z wersjami Spring Boot 4.2 (7.4.15, 12.11) – używane API jest takie samo. `DatabaseMetaData` to
  zapytania do `information_schema` (TABLE_CAT = NULL jak w pgjdbc, katalog `jadeite`); kody typów jak w `ResultSetMetaData`
  (timestamptz = `TIMESTAMP_WITH_TIMEZONE`), Hibernate porównuje przy `validate` kod albo początek nazwy (`varchar(1)` ↔ `varchar`).
  `JadeiteDialect` = `PostgreSQLDialect(16)` + różnice: `@Lob` → `text`/`bytea` z wiązaniem `MATERIALIZED` (`getBytes`/`getString`),
  bez `set client_min_messages` przed DROP (od 9b+ `Float` to `float4`, `char` to `char(1)` – jak w PostgreSQL). Flyway: **jedno połączenie** (`useSingleConnection`, jak SQLite – przy dwóch blokada tabeli
  historii i migracja czekałyby na siebie), blokada = `UPDATE historia ... WHERE false` (czyni transakcję pisarzem; test z dwoma
  równoległymi `migrate` wykrywa jej brak), DDL w transakcji, `clean` usuwa tabele w kolejności kluczy obcych i sekwencje.
  Flyway podaje nazwę bazy z wersją („Jadeite 0.1”), więc `handlesDatabaseProductNameAndVersion` sprawdza początek.
  Spring Boot wymaga `spring.datasource.driver-class-name` (zgaduje klasę tylko dla baz ze swojej listy). HikariCP zamyka połączenie
  po SQLSTATE `0A000` (jak przy PostgreSQL).
- **Liquibase (9d)** – decyzje (grudzień 2026): wtyczka w JAR-ze sterownika jak Flyway, `liquibase-core` jako `provided` (Liquibase 5
  ma licencję FSL, nie Apache – nie dołączamy go; kompilacja z 5.0.5, Spring Boot 4.2 daje 5.0.4). `JadeiteDatabase` dziedziczy po
  `AbstractPostgresDatabase` (składnia SQL rodziny PostgreSQL), **nie** po `PostgresDatabase` – dla niej Liquibase czyta schemat z `pg_class`,
  `pg_index`, `pg_sequence`, pyta o `pg_settings` i ustawia `search_path`; Jadeite tego nie udaje (zasada „nie klon”). Schemat idzie przez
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
  domyślnej, więc są STABLE (indeks → 42P17). Typ `regconfig` tylko w wyrażeniach (wartość = `Value::Text` z nazwą, sprawdzana przy
  rzutowaniu; kolumna → `0A000`, `ddl::storable`). Przy okazji operatory bitowe na liczbach całkowitych (`&`, `|`, `#`, `<<`, `>>`; przesunięcie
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
  nowego węzła; odrzuceni dopełniają listę); przy pełnej liście sąsiada sprawdzany jest tylko nowy węzeł (dotychczasowi już przeszli
  heurystykę) – pełna heurystyka na każdej liście była 3× wolniejsza przy budowie przy trafności wyższej o ~1 punkt. **Usuwanie**: każdy
  sąsiad Y wskazujący na X dostaje `lista \ {X} ∪ N(X)` przyciętą heurystyką; pozostałe odwołania do X trafiają w wolny slot (pomijany) albo
  w nowy węzeł w tym slocie (zwykła krawędź); usunięty punkt wejścia zastępuje węzeł z najwyższą warstwą (`top`, przegląd stron). Strony
  węzłów wracają do pliku tylko przy `DROP INDEX`, przepisaniu tabeli i `DELETE` bez `WHERE` (`catalog::clear_index_storage`), więc odwołanie
  zawsze trafia w stronę węzłów tego indeksu. `check_database` sprawdza układ stron, punkt wejścia (najwyższa warstwa), liczbę węzłów, mapę ↔
  węzły i zgodność z tabelą. Odległość w grafie: kwadrat L2, ujemny iloczyn (także cosinus po normalizacji), L1, Hamming, Jaccard; jądro
  gęstych wektorów (`dense`) sumuje w 8 sumach częściowych (SIMD) – wartość wyjściową liczy i tak wykonanie zapytania z wiersza. Zbiory
  odwiedzonych węzłów mają własny prosty hasher (`RefHasher`; SipHash był widoczny w profilu). Testy: błędy, każda klasa operatorów
  z `ef_search` ≥ liczbie wierszy (wynik dokładny), trafność, model losowy z osiągalnością całego grafu po każdej zmianie (`relaxed_order`),
  wyrażenie i częściowy, uszkodzone strony z poprawną sumą kontrolną. Znane: duplikaty i wektory prawie współliniowe (przy iloczynie
  i cosinusie) psują połączenia (cecha HNSW, pgvector też); przy `m = 2` model losowy znajdował węzeł bez krawędzi wchodzących.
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
  nazwa ≥ 64 B → 22023, NULL → NULL. Archiwum to zwykłe pliki (`std::fs`), więc testy awarii (symulowany dysk) go nie obejmują.
- **Funkcje skalarne** (9b+, `func.rs`): wybór wariantu jak w PostgreSQL – liczba całkowita w `ceil`/`floor`/`trunc`/`sign`/`sqrt`…
  idzie jako `double precision`, `numeric` zostaje `numeric`; `extract` zwraca `numeric` (sekundy ze skalą 6), `date_part` – `double`;
  `date_trunc(date)` daje `timestamptz`. Składnia specjalna (`extract(f FROM x)`, `substring(x FROM a FOR b)`, `position(a IN b)`,
  `trim(BOTH x FROM y)`, `overlay(... PLACING ...)`) jest w parserze zamieniana na zwykłe wywołanie (`special_call`). Literał bez typu
  w drugim argumencie `substring` to w PostgreSQL wyrażenie regularne → `0A000`. Błąd literału przy wiązaniu (`left('a', 'b')` → 22P02)
  zgłasza `func::Fail`, nie 42883. `concat`, `concat_ws` i funkcje dat na `timestamptz` są STABLE (zależą od strefy sesji), więc
  indeks na nich → 42P17 (`Bound::is_immutable`); `random()` jest zmienne (`is_volatile`). `concat` pisze boolean jako `t`/`f`
  (postać wyjściowa), choć `true::text` = `true`.
- **`SELECT ... FOR UPDATE`** (9b+ krok 2; także `NO KEY UPDATE`, `SHARE`, `KEY SHARE`, `OF`, `NOWAIT`, `SKIP LOCKED`, przed lub za
  LIMIT): w modelu jednego pisarza blokadą jest sama transakcja pisząca. Taki SELECT ma `writes()` = true (`Parsed::lock`), więc
  `Db::query` wykonuje go jako transakcję piszącą (autocommit: blokada na czas instrukcji, jak w PostgreSQL), a JDBC w READ COMMITTED
  bierze pisarza przy tej instrukcji i trzyma do `commit` – zgubiona aktualizacja jest niemożliwa. `NOWAIT` = `Pager::begin_within(0)`
  → 55P03; `SKIP LOCKED` czeka (pominięcie „zablokowanych” wierszy przy blokadzie całej bazy pominęłoby wszystkie). Snapshot tylko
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
  dowolne wyrażenie tablicowe (elementy w kolejności wierszowej). Rzutowanie tablicy liczb na wektor: `vecfn::from_array` (1 argument –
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
  poziomów wyrażeń, 99 JOIN-ów, 11 podzapytań, `tsquery` 200 poziomów) muszą się mieścić w 512 KiB w wersji release – pilnuje tego test
  `deepest_inputs_fit_on_a_small_stack` (`tests/sql.rs`, w debug 8 MiB). Parser JSON (`Parser::value`), `tree()` i `Node::to_tree` są
  iteracyjne (jawny stos na stercie): rekurencyjny parser brał przy 1000 poziomach ~700 KiB. Dziś najgorzej `@>` na dokumencie 1000
  poziomów (~360 KiB). **Nowa rekurencja po danych użytkownika = nowy przypadek w tym teście.**
- Wyłączna blokada pliku → `Error::Locked` przy drugim otwarciu (`storage::lock_exclusive`). Linux/macOS: `File::try_lock` (`flock`,
  umowna – plik da się czytać). Windows (decyzja właściciela, grudzień 2026): blokady są tam twarde, a `try_lock` blokuje cały plik,
  więc otwartej bazy nie dało się nawet skopiować (4 testy padały w CI). Jak SQLite: `LockFileEx` na jednym bajcie pod `1 << 62`,
  za końcem pliku – **jedyne `unsafe` w rdzeniu** (własna deklaracja funkcji z `kernel32`, bez zależności `windows-sys`).
- **Kopia zapasowa** (decyzje właściciela, grudzień 2026: struktura `BackupOptions`, istniejący plik = błąd `AlreadyExists`,
  kompaktowanie później): strony snapshotu `0..page_count` przez `Snapshot::each_page` (`page_version(.., keep: false)` – bez
  wkładania do cache), każda sprawdzona (CRC/podpis), więc uszkodzenie źródła przerywa kopię zamiast ją skazić. `Encryption::Same`
  używa bieżącego bloku klucza (`Pager::key_block`, aktualizowany w `change_password`) i tego samego klucza danych; `Password`
  generuje nowy klucz. Zapis do `<cel>-partial` (pozostałość zastępowana), fsync, `rename`, fsync katalogu. Istnienie celu
  i `<cel>-wal` sprawdzane przed startem (wyścig z kimś, kto w tej chwili tworzy plik, nie jest wykluczony).
- **Kompresja** (decyzja właściciela, grudzień 2026: LZ4, domyślnie włączona, tylko gdy oszczędza): decyzję podejmuje
  `make_payload` przy każdym zapisie wartości > 1000 B. Kompresja do łańcucha tylko, gdy zmniejsza liczbę stron (inaczej
  odczyt płaciłby za rozpakowanie bez zysku). `Options::compression = false` dotyczy tylko nowych zapisów; stare skompresowane
  wartości dalej się czytają. `unpack` przed alokacją sprawdza długość (≤ 1 GiB i ≤ 256 × rozmiar strumienia).
  `check_integrity` rozpakowuje każdą skompresowaną wartość. Razem z szyfrowaniem rozmiar zajętego miejsca zdradza
  ściśliwość danych (atak typu CRIME, gdy w jednej wartości są sekret i dane atakującego) – udokumentowane w README.

### Znane ograniczenia
- JDBC: brak `CallableStatement`, `ParameterMetaData`, `getBlob`/`getClob`, wyników przewijanych
  i modyfikowalnych, `cancel`/`setQueryTimeout` (zapamiętany, bez działania), sekwencji `{fn ...}`; `busyTimeout`
  i inne ustawienia są wspólne dla bazy (bierze je pierwsze połączenie); `java.sql.Timestamp` idzie jako `timestamp` (czas lokalny
  JVM) – pgjdbc wysyła go bez typu i serwer dopasowuje do kolumny; lokalny `./mvnw package` wkłada do JAR-a tylko bibliotekę bieżącego
  systemu (komplet składa CI); nazwy kluczy obcych łączone bez tabeli; `getIndexInfo`: `CARDINALITY`/`PAGES` = 0.
- Liquibase: brak procedur i wyzwalaczy (w rdzeniu); `diff`/`generateChangelog` nietestowane.
- Hibernate (znalezione testem 9b): `SET` tylko dla parametrów `hnsw.*` (8d2a).
- `INTERVAL`: brak nieskończoności (`infinity`), wyjścia w stylu SQL-standard / ISO i `IntervalStyle`, wejścia ISO w postaci
  `P0001-02-03T04:05:06`, zapisu `interval(p) '...'` (precyzja przed literałem), operatora `date + time`.
- `real` i `char(n)`: brak `national character` i `char varying` pod nazwą `nchar varying`; wynik działań na `real` liczony w f64
  i zaokrąglany do f32 (dla `+ - * /` to dokładnie wynik działania na f32, jak w PostgreSQL).
- `FOR UPDATE` blokuje całą bazę (jeden pisarz), nie wiersze: dwie transakcje blokujące różne wiersze czekają na siebie, a `SKIP LOCKED`
  czeka jak zwykłe `FOR UPDATE` (kolejka zadań na `SKIP LOCKED` działa poprawnie, ale po jednym pracowniku naraz). Blokada w podzapytaniu
  w FROM nie sprawdza reguł (DISTINCT, GROUP BY...) wewnątrz podzapytania.
- Funkcje skalarne: brak `to_char`/`to_date`/`format`, wyrażeń regularnych (`substring(x FROM 'wzorzec')`, `~`, `regexp_*` → `0A000`),
  `sqrt`/`exp`/`ln`/`log`/`power` dla `numeric` (`0A000` z podpowiedzią rzutowania na `double precision`), `log(b, x)`, `width_bucket`;
  `CREATE INDEX t ((localtime))` wymaga podwójnych nawiasów (PostgreSQL przyjmuje też pojedyncze).
- Funkcje w FROM: zwracające wiele wierszy tylko te z `srf::is_srf` (inne funkcje dają jeden wiersz); brak funkcji zwracających wiersze w liście SELECT, `ROWS FROM(...)`, `LATERAL (SELECT ...)`.
- GIN: tylko jedna część (wielokolumnowy → `0A000`), bez `fastupdate`, parametrów klas operatorów i `gin_pending_list_limit`; `OR` między
  osobnymi członami WHERE nie używa indeksu (`v @@ 'a' OR v @@ 'b'`; `v @@ 'a | b'` – tak); `j <@ stała` bez indeksu (jak w PostgreSQL);
  wpis na parę (term, wiersz) – indeks większy niż w PostgreSQL (tam skompresowane listy wierszy); klucze wierszy z indeksu zbierane
  w pamięci przed odczytem pierwszego wiersza (`LIMIT` nie przerywa zbierania). JDBC `getIndexInfo` nie odróżnia GIN (kolumna `TYPE` =
  `tableIndexOther` jak w pgjdbc; protokół bez zmian), API Rusta tak (`IndexInfo::method`).
- Pełny tekst (8c1): brak `CREATE TEXT SEARCH CONFIGURATION`/słowników,
  `ts_stat`, `ts_rewrite`, `ts_debug`, `ts_lexize`, `ts_parse`; domyślna konfiguracja (`default_text_search_config`) to zawsze `english`.
  Litery spoza ASCII rozpoznajemy wg Unicode (Rust), PostgreSQL – wg locale bazy, więc w rzadkich znakach podział może się różnić.
- **Wersja stemmerów = część formatu danych**: nowa wersja `snowball_stemmers_rs` może dać inne leksemy, a wtedy zapisane `tsvector`
  i indeksy na `to_tsvector(...)` przestają pasować do nowych zapytań (w PostgreSQL to samo dzieje się przy wersji głównej – zalecany REINDEX).
  Dlatego wersja jest przypięta dokładnie (`=1.1.0`). Właściciel chce najnowszego Snowball, więc nową wersję bierzemy, ale świadomie: przed
  pierwszym wydaniem bez ograniczeń, po nim – w wersji głównej Jadeite, z testem zgodności (nowe `.differences`) i informacją o REINDEX.
- Wektory (8d1): bez IVFFlat; `avg`/`sum` wektorów
  w oknie z ruchomym początkiem liczone od nowa (suma w f32 zależy od kolejności, `is_double`); `halfvec` z tablicy `double precision`
  idzie przez `real` (podwójne zaokrąglenie w skrajnych przypadkach). Ciągi bitów: brak `substring`, `overlay` i `position`.
- HNSW (8d2b): budowa jednowątkowa, wiersz po wierszu przez pager (pgvector buduje w pamięci i równolegle; 100 tys. × 128 – patrz wyniki);
  wolne strony węzłów wracają do pliku tylko przy `DROP INDEX`/przepisaniu/`DELETE` bez `WHERE`; jedna kolumna; koszt w planerze
  nie zależy od `LIMIT` (zawsze `ef_search` odczytów); limit pamięci `iterative_scan` przybliżony; poza testem zgodności (wynik przybliżony).
- JSON: `jsonpath` i `jsonb_path_*` działają (16f); brak `.**{n}` (poziomy zstępne) i metod datetime (`.datetime()`, `.date()`, ...),
  `json_agg`/`json_object_agg`,
  `ORDER BY` w agregacie, `jsonb_set_lax`.
- Indeksy: bez `DESC`, `NULLS`, `COLLATE`, `INCLUDE`, `CONCURRENTLY`; implikacja dla indeksów częściowych tylko prosta
  (PostgreSQL dowodzi też `x > 10` ⇒ `x > 5`).
- Widoki zmaterializowane: brak `WITH (...)`, `USING`, `TABLESPACE`, `ALTER MATERIALIZED VIEW` poza `RENAME`; `REFRESH` trzyma nowe wiersze
  w pamięci; `CONCURRENTLY` podmienia wszystkie wiersze (bez różnicowego scalania jak w PostgreSQL). `ALTER TABLE m ADD ...` daje `"m" is not
  a table` zamiast komunikatu PostgreSQL 15+ `ALTER action ... cannot be performed on relation` (tak samo dla widoków).
- Widoki: brak `TEMP`/`RECURSIVE`, opcji `WITH (...)` poza `check_option`, `ALTER VIEW` poza
  `RENAME`, wyzwalaczy `INSTEAD OF` i reguł (zapis tylko przez proste widoki), wartości domyślnych kolumn widoku; `nextval`, parametry i `FOR UPDATE` w widoku → `0A000`; zmiana nazwy kolumny,
  której widok używa w `JOIN ... USING` → `0A000`.
- Podpowiedzi (`hint`) są tylko w części błędów (patrz „Podpowiedzi w błędach”); pozostałe podpowiedzi PostgreSQL można dopisać później.
- SQL: brak `DEFERRABLE`, `ALTER INDEX`, `ADD GENERATED` w ALTER; brak `WITH` przed zmianą danych i zmian danych w `WITH`, `RANGE n`/`GROUPS`/`EXCLUDE`/`FILTER` w oknach, dziedziczenia okien, `NATURAL`, `LATERAL` przed podzapytaniem, `UPDATE FROM`, `DELETE USING`, podzapytań w `RETURNING`, `EXPLAIN` dla zmian danych;
  w `WITH RECURSIVE` nie wolno użyć nazwy zdefiniowanej później; warunki nie wchodzą do UNION ani pod grupowanie; wczytana strona JOIN-a i wiersze okien są w pamięci;
  UNION dopasowuje literały bez typu do wszystkich części naraz (PostgreSQL parami, więc czasem zgłasza błąd tam, gdzie my nie);
  klucz główny i indeksu
  ≤ 512 B; indeks nieunikalny czytany iteratorem (wolny przy małych wpisach – patrz zadanie 10);
  proste zapytania ~10% wolniejsze niż w 5a (przyczyna nieustalona: nie zegar, nie rozmiar `Value`); UPDATE, DELETE z WHERE, sortowanie i `tx.query` trzymają pasujące wiersze w pamięci.
- PITR: segment powstaje dopiero przy checkpoincie (transakcje po nim są tylko w WAL bazy); `Until::Latest` nie wykryje braku
  ostatnich segmentów (nie wie, ile ich było); kopia z innym szyfrowaniem nie nadaje się do PITR (nowa linia); brak `recovery_target_inclusive`
  (cel numer/czas – włącznie, punkt – wyłącznie, jak domyślnie w PostgreSQL); `prune_archive` tylko po kopii; JDBC: błędy odtwarzania
  jako `58030` (I/O).
- Istniejącej bazy nie da się zaszyfrować ani odszyfrować w miejscu ani wymienić klucza danych – tylko przez kopię (`backup_with`) i podmianę pliku.
- Baza w pamięci: `keepAlive=true` trzyma ją do końca procesu (brak `SHUTDOWN` jak w H2); dane leżą w „pliku” w pamięci i dodatkowo
  w cache (do `cache_pages`) i WAL-u (do checkpointu), więc zajmuje trochę więcej niż same dane; WAL i checkpoint działają jak dla pliku.
- Kopia zapasowa ma ten sam rozmiar co baza (strona po stronie, z wolnymi stronami); kompaktowanie później (decyzja właściciela).
  Długa kopia trzyma snapshot, więc WAL w tym czasie rośnie.
- Kompresja tylko dużych wartości, każdej osobno (bez słownika wspólnego dla wielu wierszy); strony drzewa niekompresowane. Istniejące
  wartości nie są kompresowane wstecz – dopiero przy ponownym zapisie.
- Jedna transakcja pisząca naraz (model A); czytelników dowolnie wielu.
- Odczyt jednowątkowy ~15% wolniejszy niż w fazie 3, duże wartości ~4× wolniej (patrz zadanie 9).
- Długo otwarty `ReadTransaction` blokuje reset WAL – plik `-wal` rośnie.
- Duża transakcja zapisuje dane dwa razy (WAL + checkpoint); masowy insert ~25% wolniejszy niż bez WAL.
- Plik `-wal` zostaje po zamknięciu (z samym nagłówkiem, 32 B); SQLite go usuwa.
- Brak scalania stron; iterator dekoduje cały liść naraz.
- Duża wartość jest w całości w pamięci (`Vec<u8>`); brak strumieniowego zapisu/odczytu (BLOB-y).
- Strony przepełnienia idą przez buffer pool – zapis dużej wartości wypycha z cache strony drzewa.

### Wyniki (`cargo run --release --example bench`; 1 mln kluczy 8 B, wartości 100 B, cache 128 MiB)
Maszyna: MacBook Air właściciela (Apple Silicon). Wyniki są zaszumione (±10%) – porównania
„przed/po” rób naprzemiennymi przebiegami obu wersji, po 5 razy, i bierz medianę.

Pomiary z różnych dni się różnią (temperatura, obciążenie) – porównuj tylko kolumny z jednej sesji.

| Operacja | format 1 (liniowo) | format 2 (sloty) |
|---|---|---|
| insert sekwencyjny (+flush) | ~680 000 | ~2 300 000 |
| insert losowy (+flush) | ~520 000 | ~700 000 |
| get losowy | ~1 270 000 | ~1 450 000 |
| pełny skan | ~18 500 000 | ~16 600 000 |

Druga sesja (format 2 vs 3 – przepełnienie, ta sama maszyna, naprzemiennie):

| Operacja | format 2 | format 3 (overflow) |
|---|---|---|
| insert sekwencyjny (+flush) | ~2 630 000 | ~2 780 000 |
| insert losowy (+flush) | ~753 000 | ~764 000 |
| get losowy | ~1 655 000 | ~1 660 000 |
| pełny skan | ~18 600 000 | ~18 670 000 |
| insert 64 KiB (+flush) | – | ~17 600 op/s ≈ 1,1 GiB/s |
| get 64 KiB (dane w cache) | – | ~264 000 op/s ≈ 16 GiB/s |

Plik po 1 mln losowych kluczy: 156 → 161 MiB (+3%, koszt slotów 2 B/wpis).

Trzecia sesja – faza 3 (WAL + transakcje; operacje masowe w jednej transakcji + checkpoint):

| Operacja | op/s |
|---|---|
| insert sekwencyjny (1 tx + checkpoint) | ~1 900 000 (wcześniej ~2,6 mln bez WAL – podwójny zapis) |
| insert losowy (1 tx + checkpoint) | ~940 000 (wcześniej ~760 tys.: WAL zapisuje sekwencyjnie) |
| get losowy | ~1 590 000 |
| pełny skan | ~18 450 000 |
| insert 64 KiB (1 tx + checkpoint) | ~400–800 MiB/s (duży rozrzut) |
| autocommit put, `SyncMode::Full` | ~280 (limit fsync na macOS) |
| autocommit put, `SyncMode::Normal` | ~42 000 |

Czwarta sesja – faza 4 (MVCC, współdzielony cache, group commit):

| Operacja | op/s |
|---|---|
| insert sekwencyjny (1 tx + checkpoint) | ~2 300 000 |
| insert losowy (1 tx + checkpoint) | ~1 000 000 |
| get losowy, 1 / 2 / 4 / 8 wątków | ~1 370 000 / 1 760 000 / 2 600 000 / 2 820 000 |
| pełny skan | ~16 000 000 |
| insert 64 KiB (1 tx + checkpoint) | ~700 MiB/s |
| get 64 KiB | ~3,5 GiB/s (faza 3: ~16 GiB/s – patrz zadanie 9) |
| autocommit put, `SyncMode::Full` | ~253 |
| autocommit put, `SyncMode::Full`, 8 wątków (group commit) | ~1 020 |
| autocommit put, `SyncMode::Normal` | ~46 000 |

Piąta sesja – faza 5a (mediana z 5 przebiegów naprzemiennie ze starą wersją; API klucz–wartość
bez zmian w granicach szumu, ≤ 3%). Tabela `(id BIGINT PRIMARY KEY, v BYTEA)`, 1 mln wierszy:

| Operacja SQL | op/s |
|---|---|
| INSERT sekwencyjny, po jednym wierszu (1 tx) | ~1 360 000 |
| SELECT po kluczu głównym | ~1 030 000 |
| pełny skan z filtrem | ~7 500 000 wierszy/s |
| UPDATE po kluczu głównym (1 tx) | ~550 000 |

Szósta sesja – faza 5b (na przemian z 5a; API klucz–wartość bez zmian, ≤ 4%):

| Operacja SQL | 5a | 5b |
|---|---|---|
| INSERT sekwencyjny (1 tx) | ~1 360 000 | ~1 240 000 |
| SELECT po kluczu głównym | ~1 025 000 | ~920 000 |
| pełny skan z filtrem | ~7 450 000 | ~6 200 000 |
| UPDATE po kluczu głównym (1 tx) | ~542 000 | ~508 000 |
| GROUP BY, 100 grup (wiersze/s) | – | ~5 000 000 |
| INSERT: IDENTITY + losowy UNIQUE (1 tx) | – | ~935 000 |
| SELECT po kolumnie UNIQUE | – | ~826 000 |

Siódma sesja – faza 5c: wszystkie wyniki jak w 5b w granicach szumu (≤ 5%).

Ósma sesja – faza 6a (mediana z 5, na przemian z 5c): API klucz–wartość bez zmian (≤ 2%) oprócz
64 KiB: insert −5%, get −18% (67 → 55 tys./s). To nie regresja: wynik skacze między 67 a 55 tys./s
zależnie od kompilacji, przy tym samym kodzie odczytu (rozmieszczenie kodu w pliku).

| Operacja SQL | 5c | 6a |
|---|---|---|
| INSERT sekwencyjny (1 tx) | ~1 250 000 | ~1 260 000 |
| SELECT po kluczu głównym | ~860 000 | ~790 000 |
| pełny skan z filtrem | ~6 060 000 | ~5 840 000 |
| UPDATE po kluczu głównym (1 tx) | ~497 000 | ~479 000 |
| GROUP BY, 100 grup (wiersze/s) | ~4 710 000 | ~4 540 000 |
| SELECT po kolumnie UNIQUE | ~789 000 | ~741 000 |
| JOIN 1 mln × 1 mln po kluczu głównym (wiersze/s) | – | ~1 070 000 |
| JOIN 1 mln × 1 mln przez tablicę skrótów | – | ~976 000 |
| EXISTS zależne od wiersza | – | ~966 000 |

Dziewiąta sesja – faza 6b (na przemian z 6a; pozostałe wyniki bez zmian, ≤ 2%):

| Operacja SQL | 6a | 6b |
|---|---|---|
| SELECT po kluczu głównym | ~817 000 | ~1 050 000–1 100 000 |
| SELECT po kolumnie UNIQUE | ~738 000 | ~913 000 |
| JOIN 1 mln × 1 mln po kluczu głównym (wiersze/s) | ~1 046 000 | ~1 110 000 |
| zakres 20 wierszy przez indeks | – (pełny skan) | ~55 000 |
| `ORDER BY k DESC LIMIT 20` przez indeks (6b+) | – (sortowanie 1 mln) | ~70 000 |

Dziesiąta sesja – faza 6c (mediana z 5, na przemian z 6b+): bez regresji (najgorszy wynik −2%).

| Operacja SQL | 6c |
|---|---|
| UNION 2 × 1 mln wierszy (wiersze/s) | ~3 640 000 |
| WITH RECURSIVE (kroki/s) | ~4 050 000 |
| `row_number()` w 100 grupach (wiersze/s) | ~1 970 000 |
| okno przesuwne 1000 wierszy, `count` (wiersze/s) | ~1 630 000 |

Jedenasta sesja – faza 7a (na przemian z 6c): bez szyfrowania bez zmian (≤ 4%). „get 64 KiB” w benchmarku czyta strony
z pliku i trwa 0,03 s, stąd skoki 57–72 tys./s między kompilacjami; w pętli na 4 s nowa wersja jest 5% szybsza (76 → 80 tys./s,
strona czytana od razu do `Arc`). Nie wyciągaj wniosków z tej jednej liczby.

| Operacja (dane w cache systemu) | bez szyfrowania | z szyfrowaniem |
|---|---|---|
| insert sekwencyjny (1 tx + close) | ~2 300 000 | ~2 280 000 |
| get spoza cache bazy | ~655 000 | ~330 000 |
| pełny skan spoza cache bazy | ~18 700 000 | ~12 400 000 |
| utworzenie bazy | 23 ms | 88 ms |

Odczyt z cache bazy nie deszyfruje, więc kosztuje tyle samo.

Dwunasta sesja – faza 7b (mediana z 5, na przemian z 7a): bez regresji (wyniki −5…+1%, w dwóch seriach różne
operacje na minusie – szum; wartości 100 B nie przechodzą przez kompresję). Pierwsza wersja bez próbki dawała −9% przy zapisie
64 KiB losowych bajtów (daremna kompresja); próbka 4 KiB (`PROBE`) zbiła to do −2%.
Dokumenty podobne do JSON-a (powtarzalne nazwy pól), zapis + `close`, odczyt z cache bazy 1 MiB:

| Operacja | bez kompresji | z kompresją |
|---|---|---|
| insert 100 tys. × 2 KB (MiB/s) | ~430 | ~630 |
| get 2 KB spoza cache (op/s) | ~560 000 | ~580 000 |
| plik po 100 tys. × 2 KB | 393 MiB | 79 MiB (5×) |
| insert 2000 × 64 KiB (MiB/s) | ~780 | ~910 |
| get 64 KiB spoza cache (op/s) | ~74 000 | ~69 000 |
| plik po 2000 × 64 KiB | 133 MiB | 39 MiB (3,4×) |

Zapis jest szybszy, bo mniej bajtów idzie przez WAL i checkpoint. Wartość 2 KB po kompresji mieści się w liściu.

Trzynasta sesja – faza 8a (mediana z 5, na przemian z 7b): bez regresji (−2…+4%) poza „get spoza cache, kompresja tak”
(2 KB −8%, 64 KiB −20%). To skok między kompilacjami: pętla 4 s na tym samym kodzie z cofniętą zmianą pagera daje
~54 tys./s, z nią ~53 tys./s (po `#[inline]` na `page_version` różnica 1–2%), a wycięcie sekcji backupu nic nie zmienia.
Kopia zapasowa bazy 1 mln kluczy (~120 MiB, dane w cache systemu, z fsync): ~3 200 MiB/s zwykła, ~1 300 MiB/s zaszyfrowana.

Czternasta sesja – faza 8b1 (mediana z 5, na przemian z 8a): bez regresji (−2…+4%) poza trzema wynikami: „get 64 KiB” −8%
i „get 64 KiB spoza cache, kompresja tak” −8% (ścieżka klucz–wartość nietknięta – znany skok między kompilacjami) oraz
„SQL pełny skan z filtrem” −6,6%. Ten ostatni w pętli 4 s: stara ~5,54 mln, nowa ~5,60 mln wierszy/s – też skok, nie regresja
(`Value` nadal 32 B, `Bound` bez zmiany rozmiaru).

Piętnasta sesja – faza 8b2 (mediana z 5, na przemian z 8b1): pierwsza wersja miała `State::Function(Option<Scan>)` – `State`
urósł z 56 do 80 B i SQL UPDATE spadł o 31%, INSERT o 12% (`State` powstaje przy każdym zapytaniu). Po zapakowaniu `Scan`
w `Box` (`State` znów 56 B) wyniki jak w 8b1 (INSERT ~1,34 mln/s, UPDATE ~520 tys./s), reszta w granicach szumu.
**Wniosek: nie powiększaj `State`, `Query` ani `Bound` – rzadkie warianty w `Box`.**

| Operacja SQL | 8b2 |
|---|---|
| `generate_series` z filtrem (wiersze/s) | ~26 000 000 |
| LATERAL `jsonb_array_elements_text`, 100 tys. dokumentów × 10 (elementy/s) | ~11 600 000 |

Szesnasta sesja – faza 8b3 (mediana z 5, na przemian z 8b2): bez regresji (−3,8…+3,6%; `Bound`, `State` i `Query` bez zmian).

| Operacja SQL | 8b3 |
|---|---|
| `CREATE INDEX` na `(body->>'email')`, 100 tys. dokumentów (wiersze/s) | ~1 900 000 |
| SELECT przez indeks na `(body->>'email')` | ~180 000 |

Wyszukiwanie przez indeks na wyrażeniu jest tak samo szybkie jak przez zwykły indeks nieunikalny na kolumnie TEXT
(sprawdzone obok siebie: ~178 / ~176 / ~173 tys./s dla `e`, `lower(e)`, `body->>'email'`). Wolny jest odczyt indeksu
nieunikalnego jako taki (szacowanie + iterator dekodujący cały liść – zadanie 10), a nie wyrażenie.

Siedemnasta sesja – faza 9a (mediana z 5, na przemian z 8b3): rdzeń bez regresji (−2,2…+7,9%; zmiany w rdzeniu to tylko
`PageRead: Send` i wydzielenie `parse` z `prepare`). Sterownik JDBC (`Bench.java`, Java 25, 3 przebiegi, rozrzut ≤ 2%) wobec
tych samych operacji w API Rusta z tej sesji:

| Operacja SQL | Rust | JDBC |
|---|---|---|
| INSERT sekwencyjny (1 tx) | ~1 360 000 | ~984 000 (−28%) |
| SELECT po kluczu głównym | ~1 080 000 | ~744 000 (−31%) |
| pełny skan z filtrem (wiersze/s) | ~6 400 000 | ~5 550 000 (−13%) |
| UPDATE po kluczu (1 tx) | ~525 000 | ~450 000 (−14%) |
| INSERT autocommit, `sync=normal` | – | ~59 000 |

Narzut na wywołanie ~0,3–0,4 µs: arena i kopie argumentów, alokacja i kopia bufora odpowiedzi, opis instrukcji (`describe`)
przed wykonaniem. Pomysły na później: bufor odpowiedzi wielokrotnego użytku, `Linker.Option.critical` dla krótkich wywołań,
pamięć planu po stronie `PreparedStatement`.

Osiemnasta sesja – 9b+ krok 1, funkcje skalarne (mediana z 5, na przemian z 9b): bez regresji (−4,4…+5,4%; `Bound` bez zmian,
nowy wariant `Bound::Call` w `Box`). „get 64 KiB” +23% to znany skok między kompilacjami.

Dziewiętnasta sesja – 9b+ krok 2, `FOR UPDATE` (mediana z 5, na przemian z krokiem 1): nowa wersja na zwykłym poziomie
(SQL INSERT ~1,34 mln/s, UPDATE ~515 tys./s, reszta −1,4…+6,5%), poza WITH RECURSIVE −5,5% (4,42 → 4,18 mln kroków/s; ścieżka
rekurencji nietknięta, sesję wcześniej ta sama operacja dała 4,31 mln). Stara kompilacja w tej serii miała UPDATE 362 tys./s
(+42% dla nowej) – skok między kompilacjami tego samego kodu, nie przyspieszenie.

Dwudziesta sesja – 9b+ krok 3, `real` i `char(n)` (mediana z 5, na przemian z krokiem 2): SQL bez zmian (−0,7…+1,6%) poza
„pełny skan z filtrem” −5,8% (w 4 dodatkowych parach −2…−9%). W pętli 4 s tego samego zapytania (`id % 2 = 0`, 1 mln wierszy):
stara ~6,50 mln, nowa ~6,47 mln wierszy/s (−0,5%) – pojedynczy przebieg 0,16 s w benchmarku łapie skoki między kompilacjami.
„get 64 KiB” −21% (75,9 → 60 tys.) – znany skok, ścieżka klucz–wartość nietknięta. `Value` zostaje 32 B (asercja w `types.rs`).

Dwudziesta pierwsza sesja – 9e, `INTERVAL` (mediana z 5, na przemian z 9d): pierwsza wersja miała sumę interwałów w osobnym polu
`Accumulator` (+16 B) – GROUP BY −5% w każdym przebiegu. Po przeniesieniu sumy do `best` GROUP BY −1,7%, reszta −4,5…+5,6%
(w drugiej serii operacje na minusie inne niż w pierwszej – szum). `Value` zostaje 32 B.

Dwudziesta druga sesja – 8c1, pełny tekst (mediana z 5, na przemian z 9e/8c): `Value` 32 B, `Bound` 40 B, `Expr` 72 B bez zmian
(nowy wariant `Bound::Ts` w `Box`). Klucz–wartość −2,2…+2,9% (poza znanymi skokami „64 KiB”). W pełnym benchmarku SQL INSERT −19%,
UPDATE −31%, GROUP BY −10% w każdym przebiegu – ale te same pętle w osobnym programie (1 mln INSERT, 2 mln UPDATE, na przemian po 3 razy)
dają obie wersje równe (±3%, raz jedna, raz druga szybsza). To skok między kompilacjami (por. sesja 19), nie kod. Gałąź operatorów
bitowych i tak wydzielona z `binary` do `bitwise` (`#[inline(never)]`) – INSERT/UPDATE wiążą wyrażenia przy każdym wykonaniu.

Dwudziesta trzecia sesja – 8c2, GIN (mediana z 5, na przemian z 8c1): klucz–wartość i SQL bez zmian (−1,4…+1,8%) poza znanymi skokami
„64 KiB” (do −30% przy nietkniętej ścieżce) i SQL INSERT −13%, UPDATE −26%, INSERT z UNIQUE −10%. Osobny program (1 mln INSERT, 1 mln UPDATE,
0,5 mln INSERT z UNIQUE, na przemian po 5): INSERT i UPDATE równe, INSERT z UNIQUE −8% w każdej parze – `index_entries` zwracało `Vec`
(alokacja na każdy wpis zwykłego indeksu). Po `codec::Entries` (`Option` dla B+drzewa + `Vec` dla GIN) −3% (949 → 919 tys./s, w szumie).
Tabela 100 tys. dokumentów `tsvector` po 10 słów ze słownika 10 tys. (każde słowo w ~100 dokumentach):

| Operacja SQL | 8c2 |
|---|---|
| `CREATE INDEX ... USING gin` (dokumenty/s) | ~250 000 |
| `v @@ 'słowo'` przez GIN, ~100 trafień (zapytania/s) | ~9 700 |
| `v @@ 'a & b'` przez GIN (zapytania/s) | ~47 000 |
| INSERT z indeksem GIN, 4 słowa (1 tx) | ~72 000 |

Dwudziesta czwarta sesja – 8d1, wektory i bity (mediana z 5, na przemian z 8c2): bez regresji (−4,4…+5,5%; najgorsze WITH RECURSIVE −4,4%,
ścieżka rekurencji nietknięta – ta operacja skacze między kompilacjami, por. sesja 19). `Value` 32 B, `Bound` 40 B bez zmian (nowy wariant
`Bound::Vec` w `Box`), `Accumulator` bez nowych pól (stan `avg` wektora w `best` jako `f64` LE). 100 tys. wektorów `vector(128)`:

| Operacja SQL | 8d1 |
|---|---|
| INSERT `vector(128)` z parametru (1 tx) | ~460 000 |
| `ORDER BY v <-> $1 LIMIT 10` pełnym skanem (wiersze/s) | ~2 490 000 (~25 zapytań/s na 100 tys.) |

Dwudziesta piąta sesja – 8d2a, sesja i `SET` (mediana z 5, na przemian z 8d1): bez regresji (−4,9…+6,4%). Najgorsze „SQL pełny skan
z filtrem” −4,9% i „select po kluczu” −3,3% – pierwszy to znany skok krótkiego przebiegu (por. sesja 20); `Env` ma jedno pole więcej
(odwołanie do ustawień), `Value`, `Bound`, `State`, `Query` bez zmian, a `Db::execute`/`query` tworzą ustawienia domyślne bez alokacji.

Dwudziesta szósta sesja – 8d2b, HNSW (mediana z 5, na przemian z 8d2a): bez regresji (−4,8…+3,7%; najgorsze „ORDER BY v <-> q” pełnym skanem
−4,8% – jeden przebieg 0,8 s, ścieżka skanu nietknięta poza dodatkowym sprawdzeniem `hnsw_choice` w planerze). Pierwsza wersja budowała
100 tys. × 128 w 104 s: odległość szła przez `&mut dyn Iterator` z `match` na element (→ `dense`, 8 sum częściowych: 8,3 → 4,9 s na 10 tys.),
pełna heurystyka przy każdej aktualizacji listy sąsiada (→ sprawdzany tylko nowy węzeł jak w pgvector: 4,9 → 1,7 s, trafność −1 punkt)
i SipHash w zbiorze odwiedzonych (→ `RefHasher` + rezerwacja: 1,7 → 1,3 s, zapytania +20–40%). 100 tys. losowych wektorów `vector(128)`
(rozkład jednostajny w kostce – najtrudniejszy przypadek dla HNSW; na 10 tys. trafność 63 / 84 / 97% przy `ef_search` 40 / 100 / 400):

| Operacja SQL | 8d2b |
|---|---|
| `CREATE INDEX ... USING hnsw` (wiersze/s) | ~5 250 (~19 s) |
| KNN `LIMIT 10`, `ef_search` 40 (zapytania/s; trafność@10) | ~4 700 (27%) |
| KNN `LIMIT 10`, `ef_search` 200 (zapytania/s; trafność@10) | ~1 540 (59%) |
| INSERT z indeksem HNSW (1 tx) | ~3 400 |
| DELETE 10% wierszy z naprawą grafu (wiersze/s) | ~5 500 |

Dwudziesta siódma sesja – 8e, PITR (mediana z 5, na przemian z 8d2b): bez regresji (−2,6…+7,1%). Większa ramka WAL (40 zamiast 24 B
na 4 KiB strony) i odczyt zegaru przy commicie nie są widoczne: autocommit `Full` 253 → 253, `Normal` ~46 300 → ~46 400 commitów/s.
Benchmark nie mierzy archiwizacji (segment = kopia zatwierdzonej części WAL przy checkpoincie, sekwencyjny zapis + fsync).

Dwudziesta ósma sesja – 0.2.0, widoki z zapisem (mediana z 5, na przemian z wersją sprzed kroku 2): zmienione ścieżki INSERT/UPDATE
bez zmian (SQL INSERT −1,8%, UPDATE +0,8%, INSERT z UNIQUE −1,4%; dla tabeli `Target` to tylko dodatkowy `Arc` i `Option`). Najgorsze
GROUP BY −5,2% i `generate_series` −6% – ścieżki nietknięte (planowanie SELECT bez zmian), znane skoki między kompilacjami.

Dwudziesta dziewiąta sesja – 0.2.0, widoki zmaterializowane (mediana z 5, na przemian z wersją sprzed kroku 3): bez regresji (−5,1…+6,8%).
Najgorsze `CREATE INDEX USING gin` −5,1%, JOIN po kluczu −4,5% i SELECT po kluczu −4,1% – na gorących ścieżkach doszło tylko sprawdzenie
`Table::materialized` (planer, cel INSERT/UPDATE/DELETE); część przebiegów nowej wersji nakładała się na testy Mavena (rozrzut do −25%).

Trzydziesta sesja – 0.3.0, tablice krok 1 (mediana z 5, na przemian z `7d7cba8`): bez regresji. SQL w granicach szumu (−4,7…+6,4%;
`SQL insert` −4,0%, `SQL select po kluczu` −4,7%, `SQL update` −2,6%, `GROUP BY` −2,1%), poza znanymi skokami krótkich przebiegów
(`generate_series` −6,9%, `WITH RECURSIVE` −5,2%) oraz znanym skokiem między kompilacjami dla nietkniętej ścieżki `get 64 KiB` z kompresją
(−19,3%). `Value` zostaje 32 B, `Bound` 40 B.

Trzydziesta pierwsza sesja – 0.3.0, całość po krokach 1–4 (mediana z 5, na przemian z `7d7cba8` / 0.2.0): bez regresji. Gorące ścieżki SQL
bez zmian (`SQL select po kluczu` −0,1%, `SQL pełny skan z filtrem` −0,0%, `SQL insert` −2,3%, `IDENTITY + UNIQUE` +0,6%, `SQL select przez indeks`
+0,2%, `JOIN po kluczu` −0,1%, `CREATE INDEX USING gin` +3,6%, `@@ przez GIN` +1,4…+1,5%, `INSERT z GIN` +2,7%, HNSW −2,2…+2,8%);
`SQL update po kluczu` −5,5%, `generate_series` −6,6% (krótki przebieg) oraz ten sam znany skok między kompilacjami dla nietkniętej kompresji
`get spoza cache 65536 B / 2000 B` (−19,8% / −8,6%).

Trzydziesta druga sesja – 0.5.0, krok 17a (mediana z 5, na przemian z `7fdb19d`): wyraźne przyspieszenie odczytów bez regresji.
`get 64 KiB` +64,8% (54 650 → 90 085 op/s ≈ 5,6 GiB/s), `get spoza cache 65536 B` bez/z kompresją +26,0% / +33,5% (72,4 → 91,3 tys. / 49,4 → 66,0 tys.),
`get spoza cache 2000 B` z kompresją +8,2%, `get losowy` 1/2/4/8 wątków +12,4% / +11,1% / +12,3% / +20,6% (1 wątek 1,25 → 1,41 mln/s,
8 wątków 3,04 → 3,66 mln/s), `SQL JOIN po kluczu głównym` +7,3% (1,14 → 1,22 mln/s), `SQL select przez indeks` +2,0%, `insert 64 KiB` +5,2%,
`CREATE INDEX USING gin` +4,5%. (Próg `UpperCache` podniesiony z 16 do 64 stron wewnętrznych, żeby krótkie zapytania zakresowe 20 wierszy nie alokowały tablicy.)

Trzydziesta trzecia sesja – 0.5.0, krok 17b (mediana z 5, na przemian z `3da8ea5`): duże przyspieszenie skanów i indeksów bez regresji.
`SQL select przez indeks na wyrażeniu` +173,9% (219 → 600 tys./s), `SQL @@ przez GIN, dwa słowa (AND)` +161,4% (61,3 → 160,3 tys./s),
`SQL ORDER BY k DESC LIMIT 20` +51,9% (81,1 → 123,2 tys./s), `SQL zakres 20 wierszy przez indeks` +45,4% (61,4 → 89,2 tys./s),
`SQL pełny skan z filtrem` +25,0% (7,05 → 8,81 mln/s), `SQL GROUP BY` +16,6% (5,14 → 6,00 mln/s),
`SQL ORDER BY v <-> q LIMIT 10` +13,6% (2,64 → 2,99 mln/s), `SQL to samo bez indeksu` +12,6% (6,52 → 7,34 mln/s),
`SQL UNION` +7,8% (3,77 → 4,06 mln/s), `SQL @@ przez GIN (~100 trafień)` +6,5% (11,5 → 12,3 tys./s),
`SQL EXISTS` +4,6%, `SQL update po kluczu` +4,5%, `SQL select po kluczu` +2,8% (1,10 → 1,13 mln/s),
`pełny skan` +3,0% (17,6 → 18,1 mln/s), `pełny skan spoza cache` bez/z szyfrowaniem +5,4% / +2,8% (21,2 → 22,4 mln/s).
`get 64 KiB` bez zmian (−0,2%, 90,4 → 90,3 tys./s po przywróceniu bezpośredniego `BTree::get` bez podwójnej kopii);
znany skok między kompilacjami dla nietkniętej ścieżki kompresji `get spoza cache 65536 B / 2000 B` (−20,2% / −6,6%, por. sesje 30–31).

Trzydziesta czwarta sesja – 0.5.0, krok 17c (mediana z 5, na przemian z `e4e644f`): ogromne przyspieszenie zapisów i brak regresji.
`autocommit put, SyncMode::Normal` +143,1% (48,5 → 117,8 tys./s), `insert 2000 B bez kompresji` +110,3% (226 → 476 tys./s ≈ 908 MiB/s),
`insert 64 KiB (1 tx + checkpoint)` +106,2% (11,3 → 23,3 tys./s ≈ 1,46 GiB/s), `insert 65536 B bez kompresji` +105,2% (12,7 → 26,0 tys./s ≈ 1,62 GiB/s),
`insert sekwencyjny z szyfrowaniem` +30,1% (2,43 → 3,16 mln/s), `insert 65536 B z kompresją` +26,7% (14,3 → 18,1 tys./s),
`insert sekwencyjny (1 tx + checkpoint)` +25,0% (2,54 → 3,17 mln/s), `insert 2000 B z kompresją` +21,3% (347 → 421 tys./s),
`SQL GROUP BY` +20,0% (5,97 → 7,17 mln/s dzięki ciepłemu cache po checkpoincie), `SQL INSERT vector(128)` +19,3% (490 → 585 tys./s),
`insert sekwencyjny bez szyfrowania` +18,3% (2,55 → 3,01 mln/s), `SQL insert sekwencyjny` +13,5% (1,48 → 1,68 mln/s),
`insert losowy (1 tx + checkpoint)` +10,7% (1,06 → 1,17 mln/s), `SQL CREATE INDEX USING gin` +5,2%, `SQL select po kluczu` +5,0% (1,11 → 1,17 mln/s),
`SQL INSERT z indeksem GIN` +5,0%, `SQL JOIN po kluczu` +3,7% (1,20 → 1,25 mln/s), `SQL update po kluczu` +3,3% (519 → 537 tys./s).
(W pierwszym podejściu 50-procentowy `spill_some` w losowej kolejności `HashMap` razem z `direct` dawał dwa `db.sync()` i dziury w pliku;
ograniczenie `direct` do `wal.pending.is_empty()` i spójny `spill_some` odwróciły regresje −31…−48% w +11…+110%.)

Optymalizacje wydajności zawsze mierz i zapisuj nowe wyniki tutaj i w README.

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
- **Uszkodzone dane nigdy nie mogą wywołać paniki** – tylko `Error::Corruption`. Każdy odczyt
  z bufora strony sprawdza granice.
- Testy modelowe: losowe operacje porównywane z `std::collections::BTreeMap`, z małym cache
  (wymusza wyrzucanie stron) i ponownym otwieraniem pliku w trakcie. Nowe funkcje dostają taki test.
- Generator losowy w testach jest deterministyczny (xorshift) – testy muszą być powtarzalne.
- Po każdej zmianie struktury uruchamiaj `check_integrity()` w testach.
- Aktualizuj `README.md` i ten plik po zakończeniu fazy lub zmianie decyzji.
- **Każda zmiana widoczna dla użytkownika** (nowa funkcja, zmiana API, poprawka błędu) trafia od razu do `CHANGELOG.md`
  (po angielsku, sekcja `## [X.Y.Z] – unreleased`, podsekcje `Added` / `Changed` / `Fixed` / `Removed`, format Keep a Changelog).
  Nowa funkcja lub ograniczenie – także strona `site/docs/` (`features.md`, `limitations.md`). Strona i changelog są po angielsku,
  reszta dokumentacji po polsku (decyzja właściciela, grudzień 2026). Sprawdzenie: `mkdocs build --strict -f site/mkdocs.yml`
  (zależności w `site/requirements.txt`).
