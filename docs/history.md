# Historia prac (zakończone kroki)

Archiwum przeniesione z `CLAUDE.md` 15 grudnia 2026. **Nie trzeba go czytać na starcie** – zajrzyj, gdy zmieniasz daną funkcję i chcesz
wiedzieć, jak i dlaczego powstała. Opisy pokazują stan z chwili zakończenia kroku; stan obecny, obowiązujące decyzje i ograniczenia są
w [`CLAUDE.md`](../CLAUDE.md), a przy rozbieżności rację ma kod i `CLAUDE.md`. Nowe zakończone kroki dopisuj na końcu.

## Plan 9 faz (wszystkie gotowe)

1. ✅ Pager, strony, sumy kontrolne, buffer pool
2. ✅ B+drzewo (insert/get/delete, zakresy, prefiksy)
3. ✅ WAL, odtwarzanie po awarii, transakcje ACID (grudzień 2026)
4. ✅ MVCC i współbieżność (grudzień 2026) (czytelnicy nie blokują piszących)
5. ✅ Parser SQL, katalog (schemat), executor (5a, 5b, 5c – grudzień 2026)
6. ✅ JOIN-y i podzapytania (6a), planer kosztowy (6b), CTE, UNION, funkcje okna (6c) – grudzień 2026
7. ✅ Szyfrowanie (7a, grudzień 2026: XAES-256-GCM na stronę, klucz z hasła przez Argon2id, szyfrowany też WAL) i kompresja dużych wartości (7b, grudzień 2026: LZ4)
8. ✅ JSON z indeksowaniem, wyszukiwanie pełnotekstowe, wyszukiwanie wektorowe (HNSW), backup online, point-in-time recovery
9. ✅ Sterownik JDBC (FFM) + tryb serwerowy (jak w H2; 0.4.0, grudzień 2026)

**Kolejność od fazy 8 (decyzja właściciela, grudzień 2026): 8a → 8b → faza 9 → 8c–8e.** Pierwsze wydanie do Maven Central (9c) – **na sam koniec**, po 8c–8e (decyzja właściciela, grudzień 2026: nie wypuszczamy nieukończonej bazy; workflow CI zostaje i testuje każdy commit). Powód: testem akceptacyjnym
jest aplikacja Spring Boot + Hibernate + Flyway, a dopiero sterownik JDBC pokaże, czego naprawdę brakuje.

Inne ustalone kierunki: SQL z CTE (także rekurencyjnymi), funkcjami okna, indeksami częściowymi
i na wyrażeniach; prepared statements z cache planów; group commit; asynchroniczne I/O (io_uring
na Linuksie). **Testy od pierwszej fazy, nie na końcu**: fuzzing (parser SQL, format pliku),
testy awarii w każdym momencie zapisu, docelowo testowanie deterministyczne (symulowany dysk,
czas i awarie – jak TigerBeetle).

## Zadania i wersje (numeracja oryginalna)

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

## Notatki z kroków 18c–18e (z sekcji „Przekazanie pracy”)

**Wersja 0.5.0 opublikowana w Maven Central 15 grudnia 2026** (tag `v0.5.0`, commit `9fc4c7c`).
Wersje robocze `0.6.0-SNAPSHOT` / `0.6.0` (`1fdca78`), krok **18a (`INSERT ... ON CONFLICT`, `54300fa`)** i **18b (`MERGE`, `4a301d3`)** zacommitowane.
**Krok 18c (`WITH` ze zmianą danych) zacommitowany (`9e3cd91`).**
**Krok 18d (`NATURAL JOIN`) zacommitowany (`4f5d63f` + pętla CI `71b27a2`).**
**Krok 18e (ramki okien `RANGE`/`GROUPS`) zacommitowany (`fab9869` + pętla CI `2d42851`)**:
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

## 18f: matematyka `numeric` (15 grudnia 2026)

`sqrt`, `exp`, `ln`, `log`/`log10`, `log(b, x)`, `power`/`pow` na `numeric` (`sql/numeric/math.rs`). Metody: pierwiastek całkowity Newtonem;
`exp` = `10^w * e^r` z szeregiem Taylora dla `r / 2^m` i podnoszeniem do kwadratu; `ln` = przybliżenie `f64` poprawiane krokami Halleya (każdy
potraja liczbę cyfr); `ln 10` z szeregów `atanh`. Sprawdzone na 3000 losowych wyników z modułem `decimal` Pythona (zero różnic w wartościach);
skale wyników sprawdza dopiero test zgodności (`numeric.sql`). Przy okazji naprawione `trunc(x, n)` dla kolumny `numeric(p,s)` (dawało 42883).
Testy: `values_and_scales_like_postgres`, `random_values_are_correctly_rounded`, `numeric_math_functions`.
Pętla CI domknięta 15 grudnia 2026: `numeric.expected` (238 wyrażeń, PostgreSQL 19) zgodny od pierwszego razu, bez różnic.

## 18g: `^`, `|/`, `||/` i `width_bucket` (15 grudnia 2026)

`BinOp::Pow` (moc `bp::EXP`, między `*` a minusem jednoargumentowym) wiąże się przez `func::bind("power")`; pierwiastki to wywołania `|/` i `||/`
zawsze na `double precision`. `width_bucket` z granicami w `func.rs` (`double precision`) i `numeric/math.rs` (dokładnie), z tablicą progów
w `arrayfn.rs`. Testy: `numeric_math_functions`, sondy `data/postgres/operators.sql`.
Pętla CI (15 grudnia 2026, 103 wyrażenia): poprawiony NaN w `width_bucket` (większe od każdej liczby); cztery wyniki `||/` w `operators.differences`,
bo glibc używana przez PostgreSQL myli się o ostatni bit (`||/ 27` → `3.0000000000000004`), a `cbrt` dołączany przez Rusta na Linuksie – nie.

## 18h: `to_char(interval, ...)` (15 grudnia 2026)

`sql/format/moment.rs`: jeden kod dla chwil i interwałów (w PostgreSQL też), `time` idzie jako interwał. Własny podział wzorca zamiast
wspólnego tokenizera, bo tamten był niedokładny: `FM` przełączało cały dalszy wzorzec, `Hh24` było słowem kluczowym, a `FF1`–`FF6`, `AD`, `TZH`,
`TZM`, `IYY`, `SSSSS` i `TM` wychodziły jako zwykły tekst. Tokenizer w `format.rs` został dla liczb (i do kroku 18i dla `to_date`/`to_timestamp`).
Reguły sprawdzone w kodzie PostgreSQL 19 (`formatting.c`), bez kopiowania go. Świadomie inaczej: bardzo długie interwały (miliony lat)
liczymy na `i64`, w PostgreSQL `J` i `DDD` przepełniają się tam na `int`. Testy: `to_char_of_intervals`, sondy `data/postgres/to_char.sql`.
Pętla CI domknięta 15 grudnia 2026: `to_char.expected` (103 wyrażenia) zgodny od pierwszego razu.

## 18i: `to_date` i `to_timestamp` od nowa (15 grudnia 2026)

Zaczęło się od `FF1`–`FF6`, ale stary parser z 0.5.0 miał ciche błędy (`.5` z `MS` = 5 ms, rok `12345` czytany jako 1234, `WW` pomijane), więc
czytanie jest napisane od nowa (`sql/format/input.rs`) na podziale wzorca wspólnym z `to_char` (`pattern.rs`). Reguły z kodu PostgreSQL 19.
Ukryty argument z bieżącym rokiem zniknął: PostgreSQL dla `Y`/`YYY` bierze rok najbliższy 2020, nie bieżącą dekadę. Testy:
`random_input_never_panics`, `reads_back_what_to_char_wrote`, sondy `data/postgres/to_timestamp.sql`.
Pętla CI domknięta 15 grudnia 2026: `to_timestamp.expected` (133 wyrażenia) zgodny od pierwszego razu.

## 18j: skróty stref czasowych (15 grudnia 2026)

`datetime::zone_abbreviation`: 145 skrótów o stałym przesunięciu z domyślnej listy PostgreSQL 19, w literałach `timestamptz` i w `to_timestamp`
(`TZ`). 50 skrótów zależnych od daty (`MSK`...) i pełne nazwy wymagają bazy stref (IANA) – to osobna decyzja, bo oznacza nową zależność
i aktualizacje danych. Sondy: `data/postgres/time_zones.sql`.
Pętla CI domknięta 16 grudnia 2026: `time_zones.expected` (165 wyrażeń) zgodny od pierwszego razu.

## 18k: pełne strefy czasowe (16 grudnia 2026)

`AT TIME ZONE`, `AT LOCAL`, `timezone()`, nazwy IANA i zapis POSIX, 50 skrótów zależnych od daty, strefa w literałach `timestamptz`, w `date_trunc`
i `generate_series`, nowe `date_add`/`date_subtract`. Nowa zależność `jiff-tzdb` (same dane, 207 KB, bez własnych zależności, MIT); czytanie
TZif i reguł POSIX jest nasze (`sql/zone.rs`), bo pełne `jiff` albo `chrono-tz` dokładałoby drugi kalendarz obok `datetime.rs`.
Sprawdzenie: 169 180 przeliczeń w 553 strefach zgodnych z modułem `zoneinfo` Pythona (ta sama wersja danych 2026f), także gęsto wokół zmian czasu.
Test SQL znalazł błąd, którego sondy bez kolumn nie widziały: `kolumna AT TIME ZONE '...'` była brana za literał `timestamp with time zone '...'`.
Szybkość: ~0,1 µs na przeliczenie. Sondy: `data/postgres/at_time_zone.sql`.
Pętla CI domknięta 16 grudnia 2026: `at_time_zone.expected` (141 wyrażeń) zgodny od pierwszego razu.

## 18l: strefa sesji, `SET TIME ZONE` (16 grudnia 2026)

Decyzja właściciela: `SET TIME ZONE` tak, ale domyślnie **UTC** (pgjdbc wysyła strefę JVM; u nas ta sama aplikacja daje to samo na każdym komputerze).

Budowa: strefa sesji leży w zmiennej wątku (`zone.rs`, `enter`), ustawianej na czas instrukcji i na czas każdego `Rows::next` – dzięki temu nie trzeba
było dodawać argumentu do kilkudziesięciu funkcji, a `None` = UTC idzie starą, szybką drogą. Otwarty wynik pamięta strefę, w której powstał.
Porównania `timestamp` z `timestamptz` wyrównują wartości przy wykonaniu (`compare`, skrót w JOIN-ach, `age`, odejmowanie).

Najważniejsze ryzyko: indeks jest jeden, a sesje mają różne strefy. Dlatego wszystko, co zapisane w pliku (widoki, CHECK, DEFAULT, indeksy), czyta
literały w UTC, a nowy indeks zależny od strefy sesji to 42P17, jak w PostgreSQL. Stary plik z takim indeksem (wcześniej wolno było go utworzyć,
bo strefą było zawsze UTC) otwiera się dalej; indeks liczony jest w UTC i używają go tylko sesje w UTC (`tests/data/zoned_index.jdt`).
Odrzucone: zakaz otwierania takich plików i ciche usuwanie indeksów.

Protokół Rust ↔ Java 14: przy każdym `timestamptz` idzie przesunięcie w strefie sesji, więc Java nie potrzebuje własnych danych stref.
Sondy: `data/postgres/session_zone.sql` z nową dyrektywą `-- timezone: ...` (w CI przez `PGTZ`).
Pętla CI domknięta 16 grudnia 2026: `session_zone.expected` (115 wyrażeń) zgodny od pierwszego razu.

## 18m: daty i czas w `jsonpath` (16 grudnia 2026)

Metody `.datetime([wzorzec])`, `.date()`, `.time([p])`, `.time_tz([p])`, `.timestamp([p])`, `.timestamp_tz([p])` i funkcje `jsonb_path_*_tz`
(także `jsonb_path_query_tz` w FROM). Bez zmiany formatu pliku i protokołu: ścieżka jest w pliku tekstem, a wynik to zwykły napis JSON.

Budowa: wzorce czyta ten sam kod co `to_timestamp`, z dodatkową flagą trybu standardowego (`format/input.rs`, `Template` i `Moment`): znaki muszą
zgadzać się dokładnie, a o typie wyniku decydują pola wzorca. Zamiany, porównania i tekst są w `jsonpath/datetime.rs`. Element sekwencji w ewaluatorze
to teraz własny typ `Item` (dokument, boolean, data) zamiast `Value`, bo `timetz` i `timestamptz` z zachowanym przesunięciem nie mają odpowiednika w `Value`.

Twarde błędy: brak `_tz` (0A000) i zły znak we wzorcu (22007) przerywają zapytanie nawet w filtrze i przy `silent`. Kod 22007 bywa też zwykłym błędem
danych, więc sam SQLSTATE nie wystarcza – twardy błąd zaznacza `Ctx::hard`.

Indeksy: `.time_tz()` z chwili i skróty stref we wzorcu czytają strefę sesji także w funkcjach bez `_tz`, a PostgreSQL uważa te funkcje za niezmienne.
Dlatego indeks na takiej ścieżce wolno utworzyć, ale jest liczony w UTC i używany tylko przez sesje w UTC (`jsonpath::watch_zone`).
Sondy: `data/postgres/jsonpath_datetime.sql`.
Pętla CI domknięta 16 grudnia 2026: `jsonpath_datetime.expected` (136 wyrażeń) zgodny od pierwszego razu.

## 18n: `Statement.cancel()` i `setQueryTimeout` (16 grudnia 2026)

Wątku wykonującego instrukcję nie da się bezpiecznie zatrzymać z zewnątrz, więc sama sprawdza znacznik (`core/src/interrupt.rs`). Leży on w zmiennej wątku,
jak strefa sesji, a sprawdzenie jest w jednym miejscu dla wszystkich odczytów stron (`pager::check_id`) i w kilku pętlach, które stron nie czytają.
Znacznik i zegar są naprawdę sprawdzane co 8. wywołanie, reszta tylko zmniejsza licznik w osobnej zmiennej wątku (pierwsza wersja zaglądała
do `RefCell` przy każdym wierszu i kosztowała 2–6% przy skanach, 9% w `generate_series`). Przy commicie i rollbacku znacznik jest wyłączony (`shield`): inaczej aplikacja
mogłaby dostać „anulowano” dla zmiany, która jest już zapisana.

Limit czasu liczy silnik, a nie minutnik w Javie (jak w pgjdbc), więc działa tak samo lokalnie i po TCP i nie potrzebuje dodatkowego wątku. Liczy się tylko praca
silnika: wolne czytanie wyniku przez aplikację nie zużywa limitu.

`cancel()` po TCP: główne połączenie czeka na odpowiedź, więc prośba idzie osobnym, z 128-bitowym losowym kluczem z handshake. Odrzucone: osobny wątek
czytający na serwerze dla każdego połączenia (koszt przy każdym zapytaniu, a anulowanie jest rzadkie). Klucz, który nie pasuje, dostaje tę samą odpowiedź.
Wsad: `cancel()` zwykle trafia między drobnymi instrukcjami, gdy w silniku nic nie trwa, więc sterownik wysyła następną z flagą `CANCELLED`.

Testy: przerwanie przy kolejnych sprawdzeniach 13 rodzajów instrukcji (też z powrotem do savepointu) z porównaniem całej treści i `check_integrity`; `CancelTest` w Javie.

## 18o: `ParameterMetaData` (16 grudnia 2026)

`getParameterMetaData()` musi podać typy `?`, zanim aplikacja ustawi wartości, a rdzeń do tej pory brał typ parametru z jego wartości. Rozwiązanie korzysta z
tego, że literał bez typu (`'...'`) i tak dostaje typ z kontekstu: parametr bez wartości idzie tą samą drogą, a pierwsze nadanie typu jest zapamiętywane.
Tak samo działa PostgreSQL.

Zmiany danych wiążą się w osobnym, krótkim kodzie na widoku tylko do odczytu. Odrzucone: zwykłe wykonanie z przerwaniem po wiązaniu – wymagałoby pisarza, więc samo
pytanie o typy czekałoby na cudzą transakcję. Wartości już ustawione podają swój typ, jak w pgjdbc.

Test: 1172 wyrażenia z testów zgodności z PostgreSQL z literałami zamienionymi na parametry – wartość wykrytego typu daje ten sam wynik co literał. Typów nie
porównano wprost z `pg_prepared_statements`. Przy okazji nieużywane `jd_describe` (liczba parametrów) zwraca teraz typy (protokół 16).

Uzupełnienie: `PreparedStatement.getMetaData()` przed wykonaniem (wcześniej `null`). Wiązanie i tak liczy kolumny wyniku, więc ten sam opis zwraca je razem z typami
parametrów (protokół 17). Kluczy generowanych (`RETURN_GENERATED_KEYS`) opis nie pokazuje, bo nie są wynikiem instrukcji. Test porównuje opis z kolumnami prawdziwego wyniku.

## 18p: `Blob` i `Clob` w JDBC (17 grudnia 2026)

Jadeite nie ma dużych obiektów (`oid`), a wartości idą do Javy w całości, więc `JadeiteBlob` i `JadeiteClob` to zwykłe kopie w pamięci nad `bytea`
i tekstem. Działają dalej po przejściu do następnego wiersza i po zamknięciu wyniku, a ich zmiana nie rusza bazy (`locatorsUpdateCopy` = `true`).
pgjdbc ma `getBlob` tylko dla `oid`; nasze zachowanie na `bytea` jest bliższe H2. Protokół i rdzeń bez zmian.

`getBlob` na kolumnie innej niż `bytea` i `getClob` na `bytea` dają 22003 zamiast cichej zamiany. `getObject(i)` nadal zwraca `byte[]` i `String`.
Pozycje i długości `Clob` liczą się w znakach `char` Javy (emoji = 2), jak w `String`.

Testy: `LobTest` (lokalnie i po TCP, 3 MB zapisane strumieniem po kawałku) oraz pola `java.sql.Blob`/`Clob` encji w teście Spring Boot.

## 18q: `stopKeepAlive` dla baz w pamięci (17 grudnia 2026)

Baza `mem:nazwa` z `keepAlive=true` żyła do końca procesu. `JadeiteConnection.stopKeepAlive()` usuwa odwołanie, które trzyma rejestr w `ffi/src/conn.rs`, więc
baza znika z ostatnim połączeniem, tak jak bez `keepAlive`. Działa też po TCP (protokół 18).

Wybór właściciela. Odrzucone: SQL `SHUTDOWN` (PostgreSQL go nie zna), metoda statyczna z nazwą bazy (nie działa po TCP), `keepAlive=false` w adresie
(przypadkowy wpis w konfiguracji mógłby skasować dane). Odrzucone też zamykanie cudzych połączeń i błąd 55006, gdy są otwarte.

Nowe połączenie z `keepAlive=true` włącza podtrzymywanie z powrotem, więc pulę z tym kluczem w adresie trzeba po wywołaniu zamknąć. Testy: `KeepAliveTest`.

## 18r: benchmark porównawczy z H2 i SQLite (17 grudnia 2026)

Moduł `jdbc/benchmark` (niepublikowany, CI tylko go kompiluje): ten sam kod JDBC dla trzech baz, każda w osobnym procesie JVM, rundy na zmianę, mediany. Sumy
kontrolne wyników muszą się zgadzać, inaczej program kończy się błędem. Ustawienia baz i tego, co gwarantuje commit, są w `Target.java`.

Wyniki: strona `comparison.md` i `docs/benchmarks.md`. Na stronie są wszystkie wyniki, także przegrane.

## 18s: `ORDER BY ... LIMIT` z kolejności indeksu przy JOIN-ie (17 grudnia 2026)

Benchmark 18r pokazał, że typowa strona wyników (JOIN, ORDER BY, LIMIT 20) łączy i sortuje wszystkie pasujące wiersze. JOIN czyta lewą stronę wiersz po wierszu,
więc jego wynik ma kolejność pierwszej tabeli z lewej. `order::driver` znajduje tę tabelę i przelicza na nią ORDER BY, a `access::choose_access` wybiera dostęp tak
samo jak dla jednej tabeli. `order::reorder` zna teraz cel (kolejność i LIMIT): może postawić tę tabelę na początku, choć bez LIMIT-u lepsza byłaby inna.

Tylko INNER i LEFT (RIGHT i FULL dokładają na końcu wiersze bez pary) i tylko, gdy wszystkie kolumny ORDER BY są z tej tabeli. HNSW celowo pominięty: daje
najwyżej `ef_search` wierszy, a JOIN mógłby część odrzucić. Testy: `join_takes_order_from_an_index` i nowe zapytania w `differential.rs`; obie reguły sprawdzone mutacją.

## 18t: szybszy JOIN i GROUP BY (17 grudnia 2026)

Profil zapytania „JOIN + GROUP BY” z benchmarku pokazał, że winny był głównie planer: zaczynał od 1000 kategorii i szukał produktów przez indeks, bo zakładał
10 wierszy na klucz zamiast 1000. Trzy zmiany:

- **Szacowanie** (`order::rows_per_key`): gdy druga strona złączenia jest kluczem unikalnym, wierszy na klucz jest `wiersze tabeli / wiersze drugiej tabeli`.
- **Pamięć znalezionych wierszy** (`run::Memo`): JOIN po indeksie zapamiętuje prawe wiersze dla klucza (do 16 MiB). Co 10 000 lewych wierszy sprawdza,
  czy klucze się powtarzają; gdy trafień jest poniżej 2%, przestaje pamiętać.
- **Tylko potrzebne kolumny** (`State::prune`, `codec::decode_columns`): pozostałe zostają NULL-em, a teksty nie są kopiowane.

Test losowy porównuje teraz tabelę z pomijaniem kolumn z tabelą o ponad 64 kolumnach, która zawsze czyta wszystkie. Z 11 mutacji wykrytych 10; jedenasta
(warunek z losowością w `Memo`) to zabezpieczenie na przyszłość, bo planer nie przenosi dziś takich warunków do tabeli.

## 18u: szybszy UPDATE po kluczu (17 grudnia 2026)

Profil pokazał, że ok. 43% czasu instrukcji to szukanie wiersza, a duża część reszty to praca zbędna. Zmiany (bez formatu pliku i API):

- **Pamięć planów** (`Parsed::change` → `SharedChange`, `exec::shared_change` i `exec::change`): prosty UPDATE i DELETE na tabeli, bez FROM, RETURNING, podzapytań,
  `now()` i `DEFAULT`. Ważność jak dla SELECT-a (`PlanKey`: wersja schematu, strefa, typy parametrów). Widoki i reszta idą starą drogą.
- **Ostatni liść** (`PageRead::note_leaf`, `PageWrite::recent_leaf`): nadpisanie i usunięcie wiersza zaczyna od liścia, z którego go odczytano, bez drugiego
  schodzenia od korzenia. Każde przydzielenie lub zwolnienie strony i powrót do savepointu kasuje tę pamięć.
- **Indeksy niezależne od zmienianych kolumn** (`Index::depends_on`) są pomijane, a stary wiersz jest kopiowany tylko, gdy ktoś go potrzebuje (`keeps_old`).
- Drobne: `encode_row` od razu rezerwuje miejsce na teksty, DELETE nie kopiuje usuwanej wartości.

Testy: model losowy na dwóch tabelach o tych samych kluczach (`repeated_changes_match_reference_model`), zmiany schematu między wykonaniami
(`repeated_changes_follow_the_schema`), `recent_leaf_is_forgotten_when_pages_move`. Wszystkie 16 mutacji wykryte (cztery dopiero po dopisaniu testów).

## 18v: szybsze odczyty z wielu wątków (17 grudnia 2026)

Dwa wątki były wolniejsze niż jeden. Przyczyna nie leżała w Javie, tylko w miejscach, które zmieniało każde zapytanie każdego wątku. Zmiany (bez formatu pliku, API i protokołu):

- **Uchwyty w `ffi`**: zamiast jednej blokady 64 części według numeru; skończony wynik jest porzucany bez blokady rejestru baz (połączenie trzyma bazę dłużej niż on).
- **Licznik odwołań połączenia** (`conn::Link`): wynik klonuje `Arc<Link>`, a nie wspólny `Arc<Db>`.
- **Częste instrukcje** (`Shared::hot`): po 100 użyciach wspólnej kopii część wątków (`reader_shard`, 16 części) dostaje własną, razem z planem; najwyżej 64 na część.
  Pełna pamięć w każdej części kosztowała do 70 MB (256 dużych zapytań, 16 wątków), tak jest 17 MB.
- **`cache::Padded`**: blokady części cache, rejestru czytelników i instrukcji leżą na osobnych liniach pamięci procesora.
- **Mniej alokacji** (29 → 12 na zapytanie): bufor odpowiedzi od razu 512 B, opisy kolumn bez kopiowania, kolumny przenoszone z wiersza do wyniku (`run::take`).

Testy: `hot_statements_in_many_threads_follow_the_schema`, `moved_columns_match_computed_ones`, `hot_statements_get_their_own_copy`, `replies_of_every_length`,
`connections_closed_during_queries_free_the_file`. Z 9 mutacji 8 wykrytych (dwie po dopisaniu testu); usunięcia blokady rejestru przy ostatnim odwołaniu (`Shared::drop`,
kod sprzed tego kroku) test nie wykrywa nawet w 12 tys. prób, bo okno wyścigu jest zbyt wąskie.

## 18w: szybszy DELETE i duże transakcje (17 grudnia 2026)

Transakcja, która zmienia losowe strony i nie mieści się w cache, wypychała do WAL wszystkie strony naraz, a potem czytała większość z powrotem. Przy 100 tys. usunięć
z tabeli 1 mln wierszy z 2 indeksami: 5 razy po 32 tys. stron i 130 tys. powrotów. Zmiany (tylko `pager.rs` i `cache.rs`, bez formatu, API i protokołu):

- **Wypychanie ćwiartkami** (`WriteView::spill_some`), kolejno po numerach stron od miejsca ostatniego wypychania. Mniejsze porcje (do 1/32) nic już nie dawały.
- **Wypchnięte strony zostają we wspólnym cache** pod swoim LSN. Nikt inny ich nie zobaczy, bo LSN nie powtarza się nawet po rollbacku. Strona potrzebna znów
  pisarzowi jest z cache zabierana (`PageCache::take`), więc nie ma kopii ani duplikatu.
- **Stara wersja zmienianej strony** (`PageCache::demote`) wypada z cache w pierwszej kolejności.
- Strony pisarza są w `Arc`, więc po commicie trafiają do cache bez kopiowania.

Samo zostawienie stron w cache, bez dwóch pozostałych zmian, nie dało nic. `Arc` spowolnił najpierw zapis dużych wartości o 8% (nowa strona budowana na stosie i zerowana
dwa razy); naprawia to wzór pustej strony (`Pager::zero`) i `blank`. Tego wzoru nie wolno używać przy odczycie: wspólny licznik dławiłby wątki.

Testy: `spilled_pages_stay_private_and_survive_savepoints`, `freed_slots_are_reused_and_demoted_versions_go_first`. Z 9 mutacji 7 wykrytych; dwie pozostałe nie psują wyniku
(węzły wewnętrzne i tak unieważnia `overwrite`, a zgubione miejsce w cache odnajduje CLOCK).

## 18x: przegląd przed wydaniem 0.6.0 (17 grudnia 2026)

Przegląd zmian od 0.5.0: sondy SQL porównywane z regułami PostgreSQL, długie testy losowe i nowy test losowy zmian danych. Znalezione i poprawione:

- **Panika przy uszkodzonym katalogu** (`catalog::entry_name`): klucz krótszy niż prefiks. Błąd był też w wydanych wersjach; wykryło go ziarno 1001 testu uszkodzeń.
- **Ramki `RANGE` z przesunięciem** (`window.rs`): na `real`/`double precision` wiersz wypadał z własnej ramki, `time` zawijało się o północy, `date` z interwałem dawało błąd,
  a `date` z liczbą działało, choć PostgreSQL tego zabrania. Granice liczą się teraz jak funkcje `in_range`, osobno dla każdego rodzaju typu.
- **`WITH` ze zmianą danych**: zmiana nie widziała wcześniejszych zapytań z listy (42P01), więc nie działało np. przenoszenie wierszy do archiwum (`Env::ctes`).
- **`MERGE`**: `RETURNING *` zwracał cel przed źródłem, a nieosiągalna klauzula `WHEN` była przyjmowana (teraz 42601).
- **`NATURAL JOIN`** po wcześniejszym złączeniu układał kolumny `*` w złej kolejności (`plan::star`).
- **Anulowanie po zatwierdzeniu**: w autocommit wynik `INSERT ... RETURNING` dłuższy niż jedna porcja dawał się „anulować”, choć zmiana była już zapisana.

Zależności: `cpufeatures`, `hybrid-array`, Spring Boot 4.2.1, Flyway 13.15.0, Surefire 3.7.0. `cargo audit` bez uwag, dane stref (2026f) najnowsze.

Testy: `random_changes_match_between_configurations` (te same losowe zmiany danych w bazie z indeksami i małym cache oraz w bazie zwykłej),
`window_range_offsets_of_every_type`, `data_modifying_ctes_read_earlier_ctes`, `star_order_of_natural_join_and_merge`, `committedChangeCannotBeCancelled`,
sondy zgodności `window_range.sql`.

## 18y: kilka zmian tego samego wiersza w jednym `WITH` (17 grudnia 2026)

Znalezione przy przygotowaniach do `WITH ... INSERT` jako głównej instrukcji, w gotowej już 0.6.0. Każda zmiana z listy `WITH` czyta stan sprzed instrukcji, więc druga zmiana
tego samego wiersza pracowała na jego starej wersji: zwykle kończyło się to błędem „index has no entry”, a gdy nie czytała indeksowanej kolumny, indeks po cichu przestawał
zgadzać się z tabelą. Dwa `INSERT`-y do tabeli bez klucza głównego brały te same numery wierszy (23505). Test losowy z 18x omijał ten przypadek celowo, a nie powinien.

Teraz jak w PostgreSQL: wiersz zmienia tylko pierwsza zmiana (`exec::Changes`), `ON CONFLICT` widzi wiersze wstawione wcześniej w tej samej instrukcji, a klucze obce są
sprawdzane po wszystkich zmianach. Testy: `several_changes_in_one_with_touch_a_row_once` i trzy losowe zmiany naraz w `random_changes_match_between_configurations`.

## 19a: `WITH` przed zmianą danych (17 grudnia 2026)

`WITH ... INSERT | UPDATE | DELETE | MERGE` jako główna instrukcja (`Statement::With`, `exec::with_changes`), `MERGE` na liście `WITH` i zmiany danych w `WITH RECURSIVE`
(42P19 tylko dla zmiany, która czyta samą siebie). Kolejność jak w PostgreSQL: najpierw to, z czego główna zmiana czyta, potem ona, na końcu reszta listy. Sterownik JDBC
dopisuje `RETURNING` (klucze generowane) także za listą `WITH` (`SqlText.words` pomija teraz nawiasy).

Przy okazji znaleziony błąd z 0.6.0: podzapytania w `ON CONFLICT DO UPDATE` i w `MERGE`, liczone już w trakcie zapisów, widziały wiersze zmienione przez tę samą
instrukcję (np. `SET v = (SELECT count(*) FROM t)` liczyło też wiersz przed chwilą wstawiony). Teraz taka instrukcja robi snapshot (`exec::late_snapshot`).
Poprawka przeniesiona do 0.6.0 na gałęzi `release-0.6`.

Testy: `with_before_a_data_change`, `late_subqueries_see_the_state_before_the_statement`, `withBeforeDataChange` (JDBC), MERGE i główna instrukcja w teście losowym,
przerywanie w `statements_are_atomic_at_every_check`. Kolejności wykonania nie sprawdza zadanie CI z PostgreSQL (liczy tylko wyrażenia), tylko testy według jego kodu.

## 19b: `mimalloc` na macOS i Alpine (17 grudnia 2026)

Pomiar w CI (`docs/benchmarks.md`, sesja 42) pokazał duży zysk tylko tam, gdzie systemowy alokator źle znosi wiele wątków: musl i macOS. Biblioteka natywna (`ffi`, nie rdzeń)
używa tam `mimalloc`, pozostałe platformy zostają przy systemowym. `local_dynamic_tls`, bo bibliotekę ładuje działająca Java. `scripts/third-party.py` dołącza teraz też licencje
kodu w C z `c_src/` (Microsoft). Skrypt i workflow pomiaru usunięte po decyzji, są w commicie `458efd8`.

Domyślny w bibliotece Rusta mimalloc 3 (3.3.2) wywracał cały proces Javy (SIGSEGV w `mi_thread_init`), gdy bibliotekę załadował wątek, który potem się skończył – tak działa
`JadeiteServer`. Znalazł to `KeepAliveTest`; benchmark ładował bibliotekę w głównym wątku i niczego nie pokazał. Powtórzone: mimalloc 3 pada 15 razy na 15, mimalloc 2 (2.3.2)
i systemowy przechodzą 60 na 60, więc włączona jest cecha `v2`. Pilnuje tego `LibraryThreadsTest` (osobny proces Javy, w CI na każdym systemie).

## 19c: pełny `jsonpath` z PostgreSQL 19 (17 grudnia 2026)

Miały być cztery braki z listy (`.**{n}`, metody liczbowe, metody tekstowe, kody błędów). Porównanie z oficjalnymi testami regresji PostgreSQL 19 (`jsonpath.sql`,
`jsonb_jsonpath.sql`, 1171 zapytań, skrypt jednorazowy poza repozytorium) pokazało jednak ponad 300 różnic, także w zwykłych wynikach, więc parser i wykonanie są napisane
od nowa. Zostało 16 różnic, wszystkie znane: `jsonb_path_query` na liście SELECT, `pg_input_is_valid`, numery `id` z `.keyvalue()`, inna strefa w tamtych testach, lata po 294246 i
treść jednego komunikatu.

Najważniejsze, co było źle: ewaluator liczył krok po kroku dla wszystkich elementów naraz, a PostgreSQL prowadzi każdy element do końca ścieżki. Stąd inne wyniki przy `silent` i
`exists`. Do tego rozwijanie tablic bez limitu poziomów, kropka w `like_regex` pasująca do końca linii, `null <= null`, parser znak po znaku bez kluczy spoza ASCII.
Trzy nasze starsze testy zapisywały złe zachowanie i są poprawione według kodu PostgreSQL.

Druk różni się od PostgreSQL w jednym miejscu: `(exists (...)).type()` i podobne zachowują nawiasy, bo bez nich tekst nie daje się przeczytać z powrotem (a my właśnie tekst zapisujemy
w pliku). Testy: `jsonpath_methods`, `random_paths_round_trip` (20 tys. losowych ścieżek: druk i parser, ten sam wynik), najgłębsze ścieżki na stosie 512 KiB, sondy
`data/postgres/jsonpath_methods.sql`.
Pętla CI domknięta 17 grudnia 2026: `jsonpath_methods.expected` zgodny od pierwszego razu.

## 19d: próba z prawdziwymi aplikacjami: PetClinic i Keycloak (17 grudnia 2026)

**Spring PetClinic** (Spring Boot 4.2, skrypty SQL dla PostgreSQL) działa po zmianie samego adresu i klasy sterownika: wszystkie testy bez Dockera, test współbieżności 10 razy na
świeżej bazie, te same testy po TCP, 400 zapisów z 8 procesów naraz i restart po `kill -9`.

**Keycloak 26.8.3** (101 tabel, Liquibase 4.33, Hibernate 7.4) nie działa od ręki, bo na sztywno wybiera klasę Liquibase dla PostgreSQL i sam pyta `pg_class`, `pg_index` i
`pg_database`. Żeby zobaczyć resztę braków, sterownik był owinięty próbną nakładką (poza repozytorium), która odpowiadała pustym wynikiem na te zapytania, usuwała `FOR UPDATE` z
blokady migracji, zamieniała `oid` na `bytea` i podawała wersję PostgreSQL 17. Z nią przeszły wszystkie 237 migracji, a potem próba przez API administratora: realm, klienci, role, grupy,
400 użytkowników z 8 wątków, 200 logowań, odświeżanie sesji, usuwanie, zdarzenia, eksport i restart po `kill -9`, bez błędu SQL poza jednym brakiem: krotkami.

Poprawione:
- **krotki w porównaniach** (`rowcmp.rs`): Hibernate tak szuka encji z kluczem złożonym, `(a, b) IN ((?, ?))`;
- **Spring Boot 3 nie działał wcale**: dialekt używał klasy Hibernate, która między wersjami 6 i 7 zmieniła pakiet. Jest własny `DurationJdbcType`, a test akceptacyjny ma profil
  `-Dboot3` (Spring Boot 3.5, Hibernate 6.6, Flyway 11), też w CI. Znalezione przez PetClinic z lipca 2025;
- rozszerzenia Liquibase rozpoznają bazę po nazwie (`Support.isJadeite`), bo `instanceof JadeiteDatabase` wywracał Keycloaka z Liquibase 4.

Zostawione do decyzji: obsługa Liquibase 4 i blokady pojedynczych wierszy (lista „Do zrobienia” w `CLAUDE.md`).
Testy: `row_comparisons`, krotki w `differential.rs` (4000 rund), `LiquibaseFourTest`, sondy `data/postgres/rows.sql`. Pętla CI domknięta w 19e: jedna różnica,
`(1, 2) + (3, 4)` to w PostgreSQL 42804, nie 42883 (poprawione).

## 19e: Liquibase 4 (17 grudnia 2026)

Były dwie przeszkody. **Rejestracja:** Liquibase 4 przerywa start, gdy klasy z `META-INF/services` nie da się załadować, a `JadeiteDatabase` ma nadklasę dopiero z wersji 5.
`JadeiteServiceLocator` pomija taką klasę (Liquibase 5 ma tę poprawkę u siebie, więc tam lokator się wyłącza). **Składnia:** w Liquibase 4 składnia PostgreSQL działa tylko dla
podklas `PostgresDatabase`, a ta klasa pyta też o wnętrze PostgreSQL. Stąd osobna `JadeiteLiquibase4Database`, której połączenie (`CatalogQueries`) zamienia pięć znanych zapytań
Liquibase na `information_schema`. SQL użytkownika przechodzi bez zmian.

Przy okazji: `DROP SEQUENCE ... CASCADE` w silniku (Liquibase 4 zawsze je wysyła) i `COLUMN_SIZE` = 0 dla `numeric` bez precyzji, jak w pgjdbc (było 1000, więc
`generateChangelog` opisywał kolumnę jako `numeric(1000)`, czyli bez miejsc po przecinku).

Testy: `./mvnw test -Dboot3` uruchamia teraz cały `LiquibaseTest` sterownika na Liquibase 4.31.1 (kompilacja z 5) i scenariusze Liquibase w aplikacji Spring Boot 3.5; ręcznie także
4.33.0 (`-Dliquibase4.version=4.33.0`). `LiquibaseTest` sprawdza też `generateChangelog`. Liquibase 4 pamięta w procesie „nic do zrobienia” także po `rollback`, przy każdej bazie,
dlatego test czyści `FastCheckService`.

## 19f: blokady wierszy (17 grudnia 2026)

Właściciel wybrał wariant B z [`row-locks.md`](row-locks.md): w transakcji JDBC READ COMMITTED `SELECT ... FOR UPDATE` bierze pisarza tylko na czas instrukcji i zapisuje zablokowane
wiersze na liście w pamięci (`core/src/rowlock.rs`). Zapisy, klucze obce, `TRUNCATE` i `ALTER TABLE` pytają tę listę; czekanie z wykrywaniem zakleszczeń (40P01), `SKIP LOCKED`
naprawdę pomija, `NOWAIT` patrzy na wiersz. Instrukcja, która jeszcze nic nie zmieniła, czeka bez pisarza i wykonuje się od nowa. Osłona: pisarz bez własnych blokad czeka do
sekundy na młode blokady, więc zwykłe „zablokuj, potem zmień” nie kończy się 40P01. Tabela bez klucza głównego, widoki, podzapytania i ponad 10 000 wierszy – cała baza jak dawniej.

Zmiana działania: autocommit `FOR UPDATE NOWAIT` na zablokowanym wierszu zgłasza `could not obtain lock on row in relation "t"`. Testy: `core/tests/row_locks.rs` (wiele wątków, także
przelewy między kontami bez zgubionych zmian) i `DriverTest.selectForUpdateLocksSingleRowsUntilCommit`.

## 19g: drobne braki z próby 19d (18 grudnia 2026)

- **`SET synchronous_commit`** działa naprawdę, a nie jest tylko przyjmowane: `off` = commit bez czekania na fsync (jak `sync=normal`, ale dla sesji albo transakcji), każda inna
  wartość = z czekaniem, także w bazie otwartej z `sync=normal`. Domyślna wartość to tryb bazy. Różnica wobec PostgreSQL: tam proces w tle dopisuje takie commity na dysk po
  ułamku sekundy; u nas robi to następny commit, który czeka, checkpoint albo zamknięcie bazy.
- **Krotka równa podzapytaniu**: `(a, b) = (SELECT x, y ...)` i pozostałe porównania (`SubqueryKind::CompareRow` z `single`); brak wiersza = NULL, więcej niż jeden = 21000.
- **`prepareCall`** dla zwykłego SQL (`PlainCall`); `{call ...}` nadal 0A000.

Testy: awaria przy każdym zapisie z `synchronous_commit` zmienianym między transakcjami (mutacje bez fsync wykrywane), commity z czterech wątków na przemian z czekaniem i bez,
krotki w `differential.rs` (4000 rund), `DriverTest.prepareCallRunsPlainSql`, sondy `data/postgres/row_subquery.sql`.

## 19h: Java 17 i 21 (18 grudnia 2026)

Właściciel wybrał wariant B z [`older-java.md`](older-java.md). Sterownik jest kompilowany pod Javę 17, a do biblioteki natywnej prowadzą dwie drogi: `FfmCalls` (Java 22+,
`src/main/java22` → `META-INF/versions/22` w JAR-ze) i `JniCalls` (Java 17–21, `ffi/src/jni.rs`). Obie wołają jedną funkcję `jd_call` z numerem właściwej funkcji (protokół 19), więc
lista funkcji jest tylko w `Native.java` i w `jd_call`. Warstwa JNI jest napisana bez dodatkowej biblioteki: potrzebuje trzech funkcji z tablicy JVM.

- `switch` po typie (Java 21) zamienione na `if (x instanceof T t)` z tą samą kolejnością gałęzi.
- `Double.toString` i `Float.toString` przed Javą 19 nie zawsze dają najkrótsze cyfry (`7.942000000000001E21`), co zmieniałoby `getString` i `getBigDecimal`. Stąd `Floats`, sprawdzane w
  teście wobec nowej Javy na ponad milionie liczb.
- CI: buduje JDK 25, testy działają na Javie z macierzy (`-Djvm`): 17 na Linuksie, macOS, Windowsie i Alpine, 21 i 22 na Linuksie, Spring Boot 3.5 także na 17. Osobny krok
  sprawdza, że gotowy JAR wybiera właściwą drogę.

Pomiary: [`benchmarks.md`](benchmarks.md), „19h”.

## 19i: Spring Boot 2.7 (18 grudnia 2026)

Wariant C z [`older-java.md`](older-java.md): starsze projekty, które przeszły już na Javę 17.

- **Hibernate 5.6**: osobny `JadeiteHibernate5Dialect` w `jdbc/driver/src/main/hibernate5`. Hibernate 5 i 7 mają klasy o tych samych nazwach, więc ten katalog kompiluje osobno wtyczka
  antrun z biblioteką 5.6. Hibernate 5 nie szuka `DialectResolver` przez `META-INF/services`; zgłasza go `JadeiteServiceContributor`. Zmiana wielu wierszy encji
  z dziedziczeniem `JOINED` idzie przez `WITH` zamiast tabeli tymczasowej.
- **Flyway 8.5 i 9**: dwie metody, które są tam abstrakcyjne, a w nowych wersjach ich nie ma. **Liquibase 4.9**: tekstowa wersja zapytania o sekwencje i błąd opakowany dwa razy.
- **Parametry, o których typie decyduje instrukcja** (`Open` w rdzeniu, protokół 20): `setObject(x, Types.OTHER)` oraz `java.sql.Timestamp` i `Date`. Dotąd `Timestamp` szedł jako czas lokalny
  JVM, więc w kolumnie `timestamptz` chwila była poza UTC przesunięta; CI działa w UTC, dlatego nikt tego nie widział. `spring2-test` działa teraz w strefie Europe/Warsaw.
  Koszt: około 0,1 µs na wykonanie (typy ostatniej instrukcji pamięta połączenie; bez tego 0,3–0,6 µs). `date_trunc(.., ?)` świadomie zostaje przy czasie lokalnym.
- Testy: moduł `jdbc/spring2-test` (w zwykłym `./mvnw test`), a `-Dboot2` uruchamia testy sterownika z Flyway 8.5 i Liquibase 4.9. W Liquibase 4.9 warunek `foreignKeyConstraintExists` bez
  nazwy tabeli nie działa w żadnej bazie (sprawdzone na H2).

## 19j: szybsze commity i wyszukiwanie (18 grudnia 2026)

Przegląd wydajności przed 0.7.0: profile pięciu operacji, w których Jadeite przegrywa z H2 albo SQLite.

- **Checkpoint** robiony, gdy WAL dorośnie do rozmiaru bazy (16–128 MiB), a nie zawsze po 16 MiB. Commit co wiersz spędzał ok. 80% czasu na czekaniu na dysk w checkpointach.
- **`btree::compare_from`**: wyszukiwanie binarne na stronie nie czyta bajtów wspólnych z oboma końcami zakresu, a resztę porównuje po 8 bajtów.
- **`access::Estimates`**: planer schodził po drzewie kilka razy dla tych samych zakresów; teraz raz na zapytanie.
- **Błąd znaleziony przy okazji** (był też wcześniej): wstawianie do uszkodzonej strony HNSW mogło wywołać panikę. Znalazł go dłuższy przebieg `corruption.rs` (3000 rund, ziarno 777);
  stały test: `corrupted_hnsw_pages_never_panic`.

Fałszywy trop: `gettimeofday` i `clock_gettime` wysoko w profilu macOS to uśpione wątki JVM, nie nasz kod. Pomiary: [`benchmarks.md`](benchmarks.md), „19j”.

## 19k: krótkie klucze indeksów, format 22 (18 grudnia 2026)

Decyzja właściciela: zmiana formatu przed wydaniem 0.7.0, tylko dla nowych indeksów. Powód: indeks `(category_id, id)` zajmował 60 MiB na 1 mln wierszy, w SQLite 16 MiB.
Każda liczba brała 8 bajtów i znacznik, a klucz główny był we wpisie drugi raz.

- **Liczby** (także daty i czas) zajmują 1–9 bajtów. Pierwszy bajt mówi, ile bajtów ma liczba, i zastępuje znacznik wartości, a kolejność bajtów nadal jest kolejnością liczb.
- **Klucz wiersza** we wpisie ma tylko te kolumny klucza głównego, których indeks jeszcze nie zawiera. Odczyt składa go z części (`codec::index_target`).
- **Zgodność**: flaga `128` przy indeksie w katalogu. Stare indeksy czytamy i zmieniamy po staremu, nowe i przebudowane są krótkie; w jednej tabeli mogą być oba rodzaje.
- **Planer**: liczba wpisów całego indeksu bez warunku to liczba wierszy tabeli (wcześniej osobny szacunek z drzewa, który bywał za duży).
- **Testy**: kolejność i odczyt liczb brzegowych, każdy typ jako klucz główny w kilku układach indeksu, pliki `format21_indexes.jdt` (zapisany kodem sprzed zmiany) i `format22.jdt` z tymi
  samymi danymi i zmianami, losowe indeksy wielokolumnowe w `differential.rs`, więcej rodzajów indeksów w `corruption.rs`.

Pomiary: [`benchmarks.md`](benchmarks.md), „19k”.

## 19l: `REINDEX` i `ALTER COLUMN ... RESTART` (18 grudnia 2026)

- **`REINDEX`** (`INDEX`, `TABLE`, `SCHEMA`, `DATABASE`, `SYSTEM`; opcje `VERBOSE` i `CONCURRENTLY` przyjmowane, bez wpływu): `ddl::reindex` usuwa drzewo i buduje je z wierszy tabeli. Stare indeksy, także
  z ograniczeń UNIQUE, dostają krótki zapis z formatu 22. Klucz główny to sama tabela, więc nie ma czego przebudowywać. W przeciwieństwie do PostgreSQL działa też w bloku transakcji.
- **Próba z prawdziwą aplikacją właściciela** (Spring Boot 4.2, Hibernate, Flyway z 53 migracjami pisanymi dla H2, 392 testy), na kopii samego kodu. Z 289 instrukcji migracji brakowało u nas
  jednej rzeczy: `ALTER COLUMN id RESTART WITH n`, więc doszła razem z `SET GENERATED` i `SET INCREMENT`.
- Pozostałe zmiany w aplikacji to składnia samego H2, której nie ma też PostgreSQL: `CLOB` → `TEXT`, `BLOB` → `BYTEA`, `CHAR(10)` → `chr(10)`, `locate(a, b)` → `position(a in b)`,
  w `regexp_replace` `$1` → `\1` i flaga `g`.

## 19m: przygotowanie wydania 0.7.0 (18 grudnia 2026)

**Próba przejścia z 0.6.0** (JAR z Maven Central): jeden program przez JDBC tworzy bazę z 24 kolumnami różnych typów, wszystkimi rodzajami indeksów, kluczami obcymi, widokami, widokiem
zmaterializowanym i sekwencją, a potem przerywa proces bez zamknięcia (niepusty WAL). Kopie tej bazy dostają w 0.6.0 i w 0.7.0 te same zmiany, a cała treść i wyniki ok. 270 zapytań przez
indeksy są porównywane.

- Baza jawna i szyfrowana: wyniki identyczne przed zmianami i po nich, `check_integrity` czyste, także po `REINDEX DATABASE` i w kopii zapasowej.
- Archiwum WAL zaczęte w 0.6.0 działa dalej w 0.7.0 i daje się odtworzyć do końca i do punktu.
- 0.6.0 odrzuca plik w formacie 22 (`unsupported format version 22`), a różne wersje klienta i serwera dają 08001 z numerami protokołów.
- **Znalezione** (nie regresja, 0.6.0 robi to samo): po budowie indeksu HNSW od nowa grupa prawie jednakowych wektorów, daleka od reszty, bywa nieosiągalna; zwykłe zapytania miały trafność 1000/1000.
  Opisane w ograniczeniach, zadanie w planie 0.8.0.

Zależności: nowsze było tylko `cc` (1.15.0), dane stref 2026f są najnowsze, `cargo audit` bez uwag.

## 20a: `string_agg`, `json_agg`, `json_object_agg`, `FILTER` i `ORDER BY` w agregacie (18 grudnia 2026)

- **AST i parser (`ast.rs`, `parser.rs`):** `Expr::Call` dostało opcjonalny `agg: Option<Box<AggSpec>>` (`order` i `filter`), żeby nie powiększać `Expr` ani ramki stosu parsera; `Expr::visit_columns` odwiedza także `FILTER` i `ORDER BY` agregatu.
- **Wiązanie (`expr.rs`, `window.rs`, `plan.rs`):** `Aggregate` ma opcjonalny drugi argument (`arg2`), `filter` i `order`; `jsonb_object_agg` korzysta teraz z `arg`/`arg2` zamiast pomocniczego `JsonOp::AggPair`. Dla `string_agg` oba argumenty koercjonują się do `bytea` albo `text` (inne typy → `42883`). Przy `DISTINCT` każde wyrażenie z `ORDER BY` musi pojawić się na liście argumentów (`42P10`). W oknach (`OVER`) na agregatach działa `FILTER` (`42P20` dla funkcji okna w samym `FILTER`), `ORDER BY` i `FILTER` na funkcjach okna niebędących agregatami dają `0A000`, a bez `OVER` na funkcjach nie-agregujących – `42809`.
- **Wykonanie (`run.rs`, `jsonfn.rs`, `json.rs`):** `Accumulator` zamiast `items: Vec` trzyma `extra: Option<Box<AggExtra>>`, dzięki czemu struktura zmalała. `FILTER` sprawdza się przed ewaluacją argumentów (i też w `Accumulator::remove` przy przesuwaniu okna). Przy `ORDER BY` zebrane wartości sortuje `finish_group`, a następnie odtwarza w kolejności przez `add_values`. `string_agg` ignoruje wartości `NULL` i traktuje `NULL` jako pusty separator (jak `string_agg_transfn` w PG); `json_agg`/`json_object_agg` zachowują kolejność i oryginalne formatowanie `json` (dla kolumny tablicowej w `json_agg` separator `", \n "`, klucze `timestamp`/`timestamptz` w ISO-8601 przez `moment_text`, klucz `NULL` → `22004` w `json_object_agg` i `22023` w `jsonb_object_agg`). `Query::prune` obejmuje wszystkie wyrażenia agregatu.
- **Testy:** `aggregates_string_json_filter_order`, losowy test modelowy `random_aggregates_filter_order_matches_model` w `core/tests/sql.rs` oraz plik zgodności `core/tests/data/postgres/aggregates.sql` + `aggregates.expected` (133 wyrażenia policzone na PostgreSQL 19 w CI, 0 różnic).

## 20b: `VACUUM` i zmniejszanie pliku (18 grudnia 2026)

- **Składnia i reguły transakcyjne (`ast.rs`, `parser.rs`, `sql/mod.rs`, `lib.rs`, `exec.rs`):** `VACUUM [(opcje)]` (`FULL`, `FREEZE`, `VERBOSE`, `ANALYZE`/`ANALYSE`, `TRUNCATE`, `DISABLE_PAGE_SKIPPING`, `SKIP_LOCKED`, `INDEX_CLEANUP`, `PROCESS_MAIN`, `PROCESS_TOAST`, `SKIP_DATABASE_STATS`, `ONLY_DATABASE_STATS`) oraz starsza składnia bez nawiasów i lista tabel `[ONLY] tabela [(kol...)]`; lista kolumn bez `ANALYZE` → `42601`, uruchomienie wewnątrz transakcji (`Transaction::execute`) → `25001`, widok/indeks → `42809`, brak relacji → `42P01`. Po udanym `VACUUM` poza transakcją `Db::execute_prepared` woła `checkpoint_quiet()`.
- **Kompaktowanie B+drzew i HNSW (`btree.rs`, `overflow.rs`, `hnsw.rs`):** `BTree::compact` zbiera liście po kolei od lewej, pakuje gęsto komórki (bez rozpakowywania i kopiowania łańcuchów przepełnienia), buduje minimalne poziomy wewnętrzne z `shortest_separator` i zwalnia stare strony (z zachowaniem stałego korzenia tabeli/indeksu). `hnsw::has_waste` wykrywa wolne sloty/dziury/puste strony węzłów – wtedy indeks jest przebudowywany, inaczej kompaktowane jest jego drzewo mapy.
- **Relokacja i skracanie pliku (`ddl.rs`, `pager.rs`, `cache.rs`, `restore.rs`):** przy `truncate = true` najpierw (`2a`) stałe korzenie tabel i indeksów leżące na lub powyżej `live_count` trafiają na wolne strony poniżej tej granicy, potem (`2b`) pozostałe żywe strony z ogona pliku kopiowane są w wolne miejsca poniżej `live_count`, a `btree::remap_pages`, `overflow::remap_chain` i `hnsw::remap_pages` przepisują wszystkie wskaźniki (w tym 6-bajtowe odwołania węzłów HNSW). `WriteView::truncate_pages` ustawia nowy `page_count` i czyści listę wolnych; fizyczny `set_len` wykonuje `checkpoint_inner` (po `complete && db.sync()` i `cache.remove_above(page_count)`), a `Pager::open` i `restore` docinają ewentualny ogon po przerwanej awarii. Aktywni czytelnicy MVCC widzą stare strony w nietkniętym pliku aż do zamknięcia swojego snapshotu i kolejnego checkpointu.
- **Testy:** `vacuum_like_postgres` w `core/tests/sql.rs` (B+drzewa, UNIQUE, indeksy częściowe, GIN, HNSW, overflow, KV, `TRUNCATE false`, MVCC reader, szyfrowana baza, baza w pamięci, PITR, błędy) oraz `vacuum_is_atomic_at_every_crash_point` w `core/src/crash_tests.rs` (zwykła i szyfrowana baza na `SimDisk`).

## 20c: `COLLATE` (18 grudnia 2026)

Zaczęte w Antigravity (moduł, katalog, parser), dokończone w Claude Code.

- **Sortowania (`collation.rs`):** ICU4X (`icu_collator` 2.4.1). Brak sortowania (`None`) to porównanie bajtów jak dotąd, bez dodatkowego kosztu. Format 23.
- **Wiązanie (`expr.rs`, `plan.rs`, `sets.rs`, `view.rs`, `srf.rs`):** każde wyrażenie niesie `Derivation`: jawne `COLLATE` wygrywa z sortowaniem kolumny, a to z domyślnym. Sprzeczność dwóch kolumn to błąd dopiero tam, gdzie trzeba porównać.
- **Wykonanie (`run.rs`, `access.rs`, `foreign.rs`, `exec.rs`):** JOIN-y, grupy, DISTINCT, zbiory, okna, agregaty, klucze obce i `ON CONFLICT` porównują podanym sortowaniem; indeks jest brany tylko, gdy ma właściwe.
- **Znalezione po drodze:** `DROP COLLATION ... CASCADE` zapisywał stare opisy tabel zmienionych wcześniej przez kaskadę; ramki stosu rekurencyjnego wiązania urosły o połowę (wykrył to test w debug) – po zmniejszeniu
  `Derivation` do 16 B i wydzieleniu rzadkich gałęzi są w większości mniejsze niż przed krokiem.
- **Testy:** `tests/collate.rs` (z plikiem `format23.jdt`), kolumny z sortowaniami w `differential.rs` (2000 rund, ok. 700 tys. zapytań bez różnic; celowo zepsuty dobór indeksu jest wykrywany), `corruption.rs`, `CollationTest.java`,
  sondy `data/postgres/collate.sql`.
- **Przy okazji:** niestabilny test `ServerTest.stalledExcessConnectionDoesNotBlockAcceptLoop` nie zgaduje już czasu, tylko czeka na odmowę następnego połączenia.

## 20d: `ALTER INDEX`, `encode`/`decode`, argumenty z nazwą (18 grudnia 2026)

- **`ALTER INDEX ... RENAME TO` (`ddl::rename_index`):** indeks klucza głównego i UNIQUE zmienia nazwę razem z ograniczeniem (ta sama droga co `RENAME CONSTRAINT`). Działa też dla
  indeksów widoków zmaterializowanych i w zapisie `ALTER TABLE indeks RENAME TO`, jak w PostgreSQL. Inne postacie → `0A000`. Format pliku bez zmian.
- **`encode`/`decode` (`encode.rs`):** pięć formatów z PostgreSQL 19, własny kod.
- **Argumenty z nazwą (`named.rs`):** układane w zwykłą kolejność już w parserze, więc indeksy na wyrażeniach i pamięć planów działają bez zmian. Widok i indeks trzymają tekst tak, jak go napisano.
- **`COLLATE`:** `starts_with` z sortowaniem niedeterministycznym daje `0A000`, jak w PostgreSQL. `position(a IN b COLLATE c)` bez nawiasów przyjmujemy, choć PostgreSQL go odrzuca (`collate.differences`).
- **Testy:** `alter_index_rename` i `named_arguments` w `tests/sql.rs`, `ALTER INDEX` w teście przerywania, sondy `data/postgres/encode.sql`.

## 20e: funkcje zwracające wiersze w liście SELECT (18 grudnia 2026)

- **Działanie (`expand.rs`):** kilka funkcji idzie równo, krótsza jest dopełniana NULL; funkcja w argumencie innej jest liczona poziom niżej. Etapy (przed grupowaniem, na końcu) jak w PostgreSQL.
- **Miejsca:** lista SELECT, GROUP BY, ORDER BY i `INSERT ... VALUES` z jednym wierszem (parser zamienia go na `INSERT ... SELECT`). Gdzie indziej `0A000`.
- **Wydajność:** kolejność z indeksu działa dalej, a wiersze powstają na bieżąco, więc `LIMIT` przerywa liczenie. Warunek na zwykłej kolumnie wchodzi do podzapytania z taką funkcją.
- **Poprawki 20d z `encode.expected`:** `encode(..., 'base64')` kończy pełny wiersz znakiem nowej linii także na końcu, `base64url` przyjmuje `+` i `/`, a `base32hex` pomija niepełną końcówkę.
- **Testy:** `set_returning_functions_in_select`, cztery nowe rodzaje zapytań w `differential.rs`, sondy `data/postgres/srf.sql`. Test zgodności porównuje teraz wszystkie wiersze i kolumny wyniku, nie tylko pierwszą wartość.

## 20f: `DEFERRABLE` (18 grudnia 2026)

- **Zakres:** klucze obce i `UNIQUE`, `SET CONSTRAINTS { ALL | nazwy } { DEFERRED | IMMEDIATE }`, `ALTER TABLE ... ALTER CONSTRAINT`. `PRIMARY KEY DEFERRABLE` → `0A000`: tabela jest ułożona wg klucza głównego, więc dwa wiersze nie mogą mieć go jednakowego nawet przez chwilę.
- **Działanie (`foreign::Deferred`):** transakcja pamięta same klucze do sprawdzenia, a `commit` patrzy na stan końcowy. Savepoint dzieli wcześniejsze klucze z transakcją (łańcuch paczek), więc kosztuje tyle samo przy każdej liczbie wierszy.
- **`UNIQUE DEFERRABLE`:** zwykły indeks z wpisami jak w nieunikalnym, a powtórzeń szuka to samo sprawdzenie, które obsługuje klucze obce. Dlatego nie może być celem klucza obcego ani `ON CONFLICT` (55000, jak w PostgreSQL), a planer nie wie, że wiersz jest najwyżej jeden.
- **Format:** wersja opisu tabeli 7 w niewydanym jeszcze formacie 23, plik testowy `format23_deferrable.jdt`.
- **JDBC i Liquibase:** błąd wychodzi z `commit()`, `DEFERRABILITY` w `getImportedKeys`, atrybuty `deferrable` i `initiallyDeferred` (dla `addUniqueConstraint` w Liquibase 5 potrzebny `JadeiteUniqueConstraintGenerator`). `UNIQUE` zapisany w kolumnie `createTable` Liquibase tworzy zawsze bez `DEFERRABLE`, także dla PostgreSQL.
- **Przy okazji:** `NO ACTION` bez indeksu na kolumnie wskazującej czyta tabelę raz na instrukcję, a nie raz na usunięty klucz. Poprawka 20e z `srf.expected`: funkcja zwracająca wiersze w PARTITION BY/ORDER BY okna → `0A000`.
- **Testy:** `tests/deferrable.rs` (z modelem 3000 losowych transakcji), `deferrableConstraints` w `DriverTest`, changelog Liquibase, `statements_are_atomic_at_every_check`.

## 20g: próby z prawdziwymi aplikacjami: RealWorld i JPetStore (18 grudnia 2026)

Pierwsze próby z **MyBatis** (czysty JDBC, ręczny SQL – inny klient niż Hibernate z 19d). Katalogi prób poza repozytorium: `~/jadeite-trials`
(klony aplikacji, JDK 17, sondy JDBC).

- **RealWorld** (`gothinkster/spring-boot-realworld-example-app`: Spring Boot 2.6.3, MyBatis 2.2.2, Flyway 8.0.5, GraphQL DGS, Java 17 – droga JNI):
  wszystkie 68 testów oraz smoke test API i GraphQL (rejestracja, logowanie, artykuł z tagami, komentarz, polubienie, obserwowanie, feed drugiego
  użytkownika, listy po tagu/autorze/polubionych, `articles(first:)`).
- **JPetStore** (`mybatis/jpetstore-6`: Spring 5.3.39, MyBatis 3.5.19, WAR na Tomcat 9 z Cargo, Java 25 – droga FFM): 98 testów jednostkowych
  (25 mapperów na prywatnej bazie `mem:`) i 10 testów integracyjnych w Chrome (logowanie, wyszukiwanie, koszyk, zamówienie z sekwencją tabelową
  `sequence`, historia zamówień, rejestracja, profil). Aplikacja w WAR na bazie plikowej; schemat i dane ze skryptów HSQL przez
  `jdbc:initialize-database`.
- **Jedyna luka sterownika: Flyway 8.0** (Spring Boot 2.6) wymaga `Database.doQuote(String)` – od 8.5 klasa bazowa cytuje identyfikatory sama,
  więc wtyczka go nie miała (`AbstractMethodError` przy starcie). Dopisany w `JadeiteDatabase` bez `@Override`, jak metody dla starszych wersji
  z 19i; pilnuje tego nowy krok CI „Flyway 8.0” (`-Dboot2 -Dflyway8.version=8.0.5 -Dtest=FlywayTest`).
- **Adaptacje po stronie aplikacji** (składnia SQLite/HSQL i środowisko, nie braki Jadeite): `LIMIT offset, count` → `LIMIT ... OFFSET ...`
  (dwa zapytania w `ArticleReadService.xml`); testy RealWorld potrzebują bazy prywatnej per połączenie – `jdbc:jadeite:mem:` bez nazwy, jak
  SQLite `:memory:` (`ArticleRepositoryTransactionTest` to `@SpringBootTest` bez rollbacku i celowo zatwierdza dane; wspólna nazwana baza
  `mem:` dawała „duplicate key” w późniejszych klasach – sprawdzone sondą, że rollback z HikariCP, także z `getGeneratedKeys`, działa);
  w JPetStore wyłączony enforcer bytecode 8 (Jadeite wymaga Javy 17+) i wymuszony locale JSTL `en_US` (przeglądarka właściciela wysyła `pl`,
  a ceny w testach są z kropką).
- Kolumna o nazwie `timestamp` (JPetStore, `orderstatus`) i tablica `sequence` działają bez zmian – jak w PostgreSQL.
- **Aplikacja właściciela (KZ-Stargard, powtórka 19l na 0.8.0)**: Spring Boot 4.2, Hibernate 7, Flyway 12, WebAuthn, Java 25 – **392/392 testów**,
  a aplikacja uruchomiona na bazie plikowej: 53 migracje, `validate` Hibernate, logowanie (BCrypt, sesje, CSRF), wymuszona zmiana hasła (`UPDATE`)
  i siedem stron panelu; po restarcie Flyway waliduje schemat, a zmienione hasło działa (dane trwale na dysku). **Zero luk sterownika** – wszystkie
  poprawki to znana z 19l składnia H2 w migracjach (`CLOB`→`TEXT`, `BLOB`→`BYTEA`, `CHAR(10)`→`chr(10)`, `locate(a,b)`→`position(a in b)`
  w `MediaService`, `'$1'`→`'\1'` + flaga `g` w `REGEXP_REPLACE`), adresy `jdbc:h2:` w `application-test.yml` i dwóch `@DataJpaTest(properties=…)`
  oraz sumy kontrolne zmienionych migracji. `ALTER COLUMN ... RESTART WITH` (V2) działa od 19l bez zmian. `DatabaseBackup` (`BACKUP TO`, H2-only)
  degradował łagodnie przez `isSupported()` – przy przenosinach zastąpiłaby go kopia bez zatrzymywania z 0.7.0. Próba na kopii w
  `~/jadeite-trials/kz-stargard`, oryginał nietknięty (`git status` czysty).

### Poprawka po 20e: przepełnienie stosu w testach na Windows x64

CI `rust (windows-latest)` padało od 20e (`STATUS_STACK_OVERFLOW` w `deepest_inputs_fit_on_a_small_stack`): 99 zagnieżdżonych `generate_series` potrzebowało ok. 540 KiB
przy limicie 512 KiB, bo na każdym poziomie leżały duże ramki `Binder::call` i `srf::bind` (na Macu z ARM było to 407 KiB, więc test przechodził). Argumenty są teraz wiązane
przed wejściem do dużych funkcji (`Binder::bind_all`, potem `call_with` albo `srf::bind_with`): ok. 310 KiB na Windows x64 (policzone z ramek w asemblerze), 279 KiB na Macu;
`lower(...)` i `coalesce(...)` na Macu 343 → 279 KiB. Próg testu na Macu z ARM obniżony do 400 KiB.

## 20h: wydajność – UPDATE, zapis masowy, JDBC jednym wywołaniem (19 grudnia 2026)

Punkt 6 planu 0.8.0. Punkt wyjścia (pomiar z sesji 36 na HEAD `9c06562`): zapis masowy z 2 indeksami 472 tys. wierszy/s (SQLite 569 tys.),
UPDATE po kluczu w 1 transakcji 755 tys. (923 tys.), zakres 20 wierszy + JOIN 61,2 tys. zapytań/s (74,6 tys.) – każde ~1,2× wolniej niż SQLite.

**Sonda na poziomie silnika** (poza repozytorium: `~/jadeite-trials/probe`, te same operacje bez JDBC) i profile `samply` pokazały, że sam silnik
jest już na poziomie **całego stosu JDBC SQLite** (UPDATE 890 tys./s, zapis masowy 553 tys./s, zakres+JOIN 70 tys./s), a różnica 1,2× to głównie
narzut warstwy JDBC/FFI (~15%) oraz alokacje (`malloc` 12–22% czasu) i schodzenie po drzewie (`leaf_search` ~18% w UPDATE, `raw_child`+`leaf_search`
~21% w zakresie). Rozkład zapisu masowego: sama tabela 1,05 mln wierszy/s, indeks UNIQUE(code) dokłada 0,49 µs/wiersz, indeks `(category_id,id)` 0,34 µs.

**Silnik:**
- **Pamięć liści (18u) rozszerzona**: zamiast jednego wspólnego miejsca 4 (`LeafMemos`: korzeń drzewa → liść, pozycja komórki, flaga skrajnie prawy) –
  INSERT z indeksami dotyka drzewa tabeli i każdego indeksu przy każdym wierszu i pojedyncze miejsce wyrzucało się co operację (pierwsza wersja zmian
  nie dała pomiarowo nic). `get_with` pamięta pozycję znalezionej komórki: nadpisanie/usunięcie świeżo przeczytanego wiersza pomija drugie wyszukiwanie
  w liściu (pozycja jest sprawdzana kluczem przed użyciem, więc wyciek pamięci między drzewami/wierszami jest bezpieczny).
- **Sekwencyjny INSERT** (klucz większy od ostatniego w skrajnie prawym liściu) dopisuje bez schodzenia od korzenia; zapamiętany liść dla klucza
  losowego (indeksy) jest odrzucany od razu porównaniem z pierwszym/ostatnim kluczem, bez pełnego szukania. Próba z pamięci dla `Put::New` tylko gdy
  liść jest skrajnie prawy – inaczej kosztowała więcej niż oszczędzała. Pomiar: INSERT bez indeksów 1,05 → 1,13–1,14 mln/s.
- **Ścieżka zejścia od korzenia** (`Descent`): pierwsze 8 poziomów w tablicy inline zamiast `Vec` (zapis masowy alokował 3 takie ścieżki na wiersz).
- **`update_rows`**: gdy `SET` nie dotyka kolumn klucza głównego, klucz nie jest przeliczany (`checked_key` na wiersz był zbędny); kodowanie wiersza
  (`encode_row_into`) i wartości `SET` idą do buforów używanych ponownie w pętli instrukcji (także w pętli INSERT). UPDATE w sondzie: 890 → 977–990 tys./s.

**FFI i sterownik (koszt na wywołanie – płaciła go każda operacja):**
- **`executeBatch` jednym wywołaniem natywnym** (protokół 21, `jd_execute_batch`, numer funkcji 19): `PreparedStatement` koduje parametry raz przy
  `addBatch()` (dotąd: kodowanie do walidacji i drugie przy wykonaniu), cały wsad idzie w jednym buforze (`[wiersze u32][na wiersz: len u32 + parametry]`);
  Rust wykonuje wiersze pod jedną blokadą połączenia, z jednym uchwytem przerwania i jedną odpowiedzią (`[wykonane u32][liczby u64×wykonane][błąd u8][błąd]`).
  Limit czasu liczy się dla wiersza osobno (jak dotąd), `CANCELLED` przerywa pierwszy wiersz, błąd wiersza zatrzymuje resztę i wraca jako
  `BatchUpdateException` z liczbami wykonanych. Klucze generowane (`RETURNING`), zapytania katalogu i silnik zdalny nie mają tej drogi – zostają przy wierszach.
  Poprawki po przeglądzie (Claude Code, każda z testem): wsad jest dzielony na części po 16 MiB parametrów, a większy wiersz idzie osobno (jeden bufor
  ponad 2 GiB dawał `NegativeArraySizeException`); otwarty wynik tej samej instrukcji jest zamykany; zapytanie we wsadzie daje znów `0100E`; `cancel()`
  wysłany tuż przed wejściem do biblioteki już nie przepada – wsad ma numer użyty tylko raz (`batchId`), a połączenie pamięta 16 ostatnio anulowanych numerów.
  Dotąd każdy wiersz płacił m.in.: arenę Javy i 2 kopie buforów, `utf8(sql)`, alokację odpowiedzi, `Arc<Interrupt>`, szukanie uchwytów i blokadę połączenia.
- **Bufory odpowiedzi z puli wątku**: `jd_free` odkłada (do 4, ≤64 KiB) zamiast zwalniać, `reply` bierze z powrotem – para malloc/free na wywołanie mniej.
- **Połączenie pamięta `describe` ostatniej instrukcji** (PreparedStatement wykonuje ten sam tekst tysiące razy) i **jeden uchwyt `Interrupt` na kolejne
  instrukcje** (`Running.shared`, dopóki nikt go nie trzyma – otwarty wynik dostaje własny, więc `cancel` jednego nie rusza drugiego; `retain` czyści rejestr
  **przed** wzięciem uchwytu – odwrotna kolejność powodowała nieograniczony wzrost listy i degradację 16 → 47 → 79 µs/op z każdą rundą; złapane mikrobenchem).
- `Interrupt::reset()` w rdzeniu (czyszczenie znacznika przy ponownym użyciu uchwytu).

**Naprawa testu:** `statements_are_atomic_at_every_check` zakładał, że instrukcja w autocommit i w transakcji ma tyle samo punktów przerwania; przy
`DEFERRABLE` odłożone sprawdzenia w autocommit liczą się w instrukcji (koniec instrukcji = koniec transakcji), a w transakcji czekają na `commit`, więc
wariant w transakcji ma punktów mniej (pomiar: 2248 wobec 2341 – różnica to flush odłożonych sprawdzeń). Test przyjmuje teraz przebieg w transakcji,
który zakończył się przed n-tym sprawdzeniem (wycofuje całą transakcję i sprawdza treść). Atomiczność nie była naruszona – asercje treści po anulowanym
autocommit przechodziły; test wcześniej omijał tę szczelinę tylko dzięki krokowi pętli `n`.

**Pomiary** (`jdbc/benchmark`, 5 rund na przemian ze starą wersją, mediany; tabela w `benchmarks.md`, 20h; końcowy przebieg Claude Code): zapis masowy 483 → 570 tys. wierszy/s (+18%),
UPDATE po kluczu 776 → 829 tys. (+7%). Różnice w odczytach z tej tabeli (select po kluczu +8%, indeks tekstowy −6%, zakres + JOIN −10%) okazały się skutkiem zbyt krótkiej rozgrzewki Javy w benchmarku:
przy 15 rundach zamiast 3 znikają (po/przed 1,00–1,01), a zyski zapisu masowego (1,20) i UPDATE (1,07) zostają. SQLite szybszy: zapis masowy 1,03×, UPDATE 1,16×, zakres + JOIN 1,34×. Cel „krótki zakres z JOIN-em” nie został osiągnięty.
Sonda silnika przed/po: UPDATE 890 → 990 tys./s, INSERT bez indeksów 1,05 → 1,14 mln/s, zapis masowy z 2 indeksami 553 → 573 tys./s.

## 20i: wydajność – krótki zakres z JOIN-em (19 grudnia 2026)

Zapytanie z benchmarku: 20 produktów jednej kategorii w kolejności `id` z dołączoną nazwą kategorii. Pomiar samego silnika (bez JDBC) pokazał koszt 4,8 µs na start i 0,55 µs na wiersz,
a bez JOIN-a 2,0 i 0,39 µs. Cztery zmiany:

- **Lewy wiersz jest przenoszony, nie kopiowany**, gdy kandydat z prawej tabeli jest ostatni (zwykle jedyny). Kopia oznaczała przydział i zwolnienie pamięci na każdy tekst wiersza.
- **`Memo` pamięta ostatni klucz osobno**: przy jednej kategorii nie powstaje tablica skrótów, a klucz jest składany wprost w buforze. Klucz z losowością albo podzapytaniem wyłącza teraz `Memo`,
  bo przy chybieniu jest liczony drugi raz.
- **`BTree::get_near`**: wiersze wskazane przez indeks leżą blisko siebie, więc szukanie zaczyna od węzła nad poprzednim liściem. Klucz musi leżeć między dwoma kluczami tego węzła, inaczej schodzi od korzenia.
- **`order::settled`**: gdy kolejność wynika z indeksu pierwszej tabeli, LIMIT ≤ 100, zakres ma najwyżej 10 tys. wierszy, a każda dołączana tabela jest czytana po całym kluczu bez własnego warunku, nie szukamy lepszej
  kolejności JOIN-ów (1,4 µs na zapytanie).

Silnik przed/po: to zapytanie 15,3 → 11,6 µs, ten sam zakres bez JOIN-a 9,4 → 8,4 µs, JOIN 100 tys. wierszy 0,285 → 0,265 µs na wiersz.

Testy: `get_near_matches_get` (40 tys. szukań w drzewie o kilku poziomach), `short_ordered_joins_match_full_sort` (krótka droga wobec sortowania całości: brak pary, kilka par, dodatkowe warunki, inne sortowania),
400 rund `differential.rs`. Każde z czterech celowych zepsuć kodu wykrywa co najmniej jeden test.

Przy okazji benchmark rozgrzewa Javę 15 rundami zamiast 3 (powód w 20h).

**Pomiary** (`jdbc/benchmark`, 1 mln wierszy, 5 rund, mediany; tabela w `benchmarks.md`, 20i): zakres 20 wierszy + JOIN 62,5 → 77,9 tys./s (+25%; SQLite 76,3 tys., czyli remis), JOIN + GROUP BY 5,51 → 6,06 mln/s (+10%),
pozostałe operacje w granicach ±2%. Wobec SQLite zapis masowy jest na równi (585 i 597 tys./s), wyraźnie wolniejszy zostaje tylko UPDATE (821 i 967 tys./s, 1,18×).

## 20j: HNSW – małe odległe grupy nie giną z grafu (19 grudnia 2026)

**Problem** (znaleziony w 19m): kilka jednakowych wektorów daleko od reszty bywało po `CREATE INDEX` nie do znalezienia. HNSW to sieć dróg, po której szukanie idzie od sąsiada do sąsiada, a każdy węzeł ma
ograniczoną liczbę dróg. Przy pełnej liście wyrzucaliśmy zawsze **najdalszego** sąsiada, a to często był jedyny most do odległej grupy. pgvector wyrzuca najdalszego **zbędnego** (takiego, który leży bliżej
innego sąsiada), więc gubi rzadziej, ale też gubi: w naszym doświadczeniu 46 układów ze 180, u nas było 154.

**Rozwiązanie**: lista jak w pgvector, a dodatkowo droga znika dopiero wtedy, gdy zostaje inna. Jeśli nie ma objazdu przez jeden lub dwa węzły, drogę przejmuje sąsiad leżący bliżej (`link`), a gdy i to
nie pomaga – pierwszy węzeł z wolnym miejscem (`hang`). Przy usuwaniu to samo: sąsiedzi usuwanego dostają drogi między sobą, węzły wskazujące na niego bez wzajemności – drogę do jego najbliższego sąsiada,
a nowy punkt wejścia jest wybierany przed naprawą. Format pliku się nie zmienił; stary indeks korzysta z poprawki po `REINDEX`.

**Cena**: budowa i usuwanie są wolniejsze (tabela w `benchmarks.md`, 20j), najbardziej na danych całkiem losowych. Pierwsza wersja budowała 100 tys. × 128 ponad 4 razy wolniej niż dawniej; po profilowaniu zostało 2,3×.

**Testy**: `distant_groups_stay_reachable` (30 układów: wielkość grupy, kolejność, duplikaty, `m` 2/4/8, usunięcie mostów) i `hnsw_finds_a_small_distant_group` (SQL: `CREATE INDEX`, `REINDEX`, `DELETE`); oba padają na
dawnej regule. Istniejący `hnsw_index_matches_exact_model` wykrył po drodze lukę w naprawie po usuwaniu.

## 20k: wydajność – UPDATE po kluczu (19 grudnia 2026)

Ostatnia część punktu 6. Profil pokazał trzy rzeczy do usunięcia, reszta rozkłada się po 1–6% na wiele miejsc:

- **Szukanie wiersza na stronie (25% czasu)**: wyszukiwanie binarne skacze po stronie 5–6 razy, a każdy skok to czekanie na pamięć. Dla liczb miejsce jest teraz zgadywane z proporcji, jak w słowniku (`search_page`).
  Pierwsza wersja zgadywała przy każdym kluczu i pełny benchmark pokazał zapis masowy wolniejszy o 16%, a DELETE o 7%: teksty w indeksach są nierówno rozłożone i strzały chybiają. Zostało tylko dla kluczy 8-bajtowych.
- **Rozpakowanie i spakowanie całego wiersza** przy zmianie jednej kolumny: `patch_row_into` podmienia kolumny w bajtach wiersza.
- **Drobne kopie**: pusty wiersz tworzony klonowaniem NULL-i, klonowanie parametrów.

**Błędy znalezione przy okazji (oba z testem):** UPDATE kolumny spoza klucza na tabeli z `UNIQUE DEFERRABLE` (20f, niewydane) wywoływał panikę, bo szybka droga nie zachowywała starego wiersza; uszkodzony numer drzewa
w indeksie HNSW (zero) dawał panikę zamiast `Corruption` (znalezione przez `corruption.rs` z 4000 rund).

**Testy**: `update_in_place_matches_the_full_rewrite` (ta sama seria UPDATE-ów na tabeli bez CHECK i z CHECK-iem, który wymusza pełną drogę; też błędy i wiersze sprzed ADD COLUMN), `page_search_guesses_well_and_never_fails`.

## 20l: przygotowanie wydania 0.8.0 (19 grudnia 2026)

**Próba przejścia z 0.7.0** (JAR z Maven Central, ten sam program co w 19m): jedna baza z 24 kolumnami różnych typów, wszystkimi rodzajami indeksów, kluczami obcymi i widokami, zostawiona z niepustym WAL-em
po przerwanym procesie. Kopie dostają w 0.7.0 i 0.8.0 te same zmiany, a cała treść i wyniki zapytań są porównywane.

- Baza jawna i szyfrowana: wyniki identyczne przed zmianami i po nich. Po `REINDEX DATABASE` i `VACUUM` różni się tylko kolejność wierszy HNSW o tej samej odległości. `check_integrity` czyste, też w kopii zapasowej.
- `VACUUM` po `REINDEX`: 3203 → 2043 strony.
- Nowości 0.8.0 działają na pliku z 0.7.0 (zmiana sortowania kolumny z `UNIQUE`, `DEFERRABLE`, zmiana nazwy indeksu, agregaty, funkcje w liście SELECT).
- Archiwum WAL zaczęte w 0.7.0 działa dalej w 0.8.0 i daje się odtworzyć do końca i do punktu.
- 0.7.0 odrzuca plik w formacie 23, a różne wersje klienta i serwera dają 08001 z numerami protokołów.
- HNSW: grupa odległych jednakowych wektorów jest znajdowana (90/90) przed `REINDEX` i po nim, trafność zwykłych zapytań 1000/1000.

Zależności: nowsze były tylko `block-buffer` (0.12.3) i `smallvec` (1.16.7), dane stref 2026f są najnowsze, `cargo audit` bez uwag.

**Znalezione spowolnienie**: `core/examples/bench.rs` na przemian z 0.7.0 pokazał `ORDER BY k DESC LIMIT 20` wolniejsze o 18%. Krok 20i zaczyna szukanie wiersza od węzła poprzedniego wiersza. Gdy wiersze leżą
losowo, za każdym razem chybia, a każda próba to zbędny odczyt strony. Teraz po dwóch chybieniach z rzędu próby rzedną (co 4, 8 ... 64 wiersze), a trafienie przywraca je przy każdym wierszu
(`Near`, test `near_gives_up_on_scattered_keys`). Zostaje ok. 10–15% straty wobec 0.7.0 w takim zapytaniu na bardzo krótkich wierszach: głównie zgadywanie miejsca na stronie z 20k, które zwykłe odczyty po kluczu
przyspiesza o ok. 7%. Próba z osobną drogą `get_with` przy pomijaniu nic nie dała i została wycofana.

## 21a: `BACKUP TO 'plik'` w SQL (19 grudnia 2026)

Kopia online bez `unwrap`: z `JdbcTemplate`, skryptu albo DBeavera. Robi dokładnie to co `backup_to` (ten sam klucz i hasło, snapshot, zmiana nazwy na końcu).

- **Nie jest zmianą danych** (`writes()` = false): nie bierze pisarza i nie czeka na niego, działa na połączeniu tylko do odczytu. Wykonują ją `Db::execute` i `Session::execute`, nie executor. W transakcji → 25001,
  także gdy to pierwsza instrukcja przy wyłączonym autocommicie (`StatementInfo::backup`, sprawdzane w `Conn::run`).
- **Katalog serwera**: ścieżka jest w tekście SQL (albo w parametrze), więc `JadeiteServer.confine` jej nie widzi. Serwer dopisuje do ustawień otwarcia `serverDir`, a sprawdza rdzeń (`backup::confine`): `..`, ścieżki
  bezwzględne, dowiązania, także plik `-partial`. Kod 42501, nie 08001, bo po klasie 08 HikariCP zamyka połączenie. Adres JDBC nie przyjmuje `serverDir`, a klient z własnym protokołem dostaje 22023.
- **Dwie kopie naraz do jednego pliku** pisały do tego samego `-partial` (błąd sprzed tego kroku, dotyczył też `backupTo`). Teraz druga dostaje błąd (`backup::RUNNING`, test `concurrent_backups_to_one_file_do_not_mix`).
- Anulowanie i limit czasu działają, bo pętla kopiująca woła `interrupt::check()`; plik `-partial` znika.

## 21b: Spring Boot bez `driver-class-name` (19 grudnia 2026)

Próba się udała: jedna klasa (`springboot/JadeiteDriverDefault`) działa na Boot 2.7.18, 3.5.16 i 4.2.1, więc zostaje. Wystarczy `spring.datasource.url=jdbc:jadeite:...`.

- **Zdarzenie zamiast `EnvironmentPostProcessor`**: ten interfejs w Boot 4 zmienił pakiet, a w 4.2 starego już nie ma. `ApplicationEnvironmentPreparedEvent` nazywa się wszędzie tak samo.
- **Źródło ustawień na końcu listy**: klasa podana przez użytkownika wygrywa. Adres jest czytany dopiero przy pytaniu o sterownik, bo `@DynamicPropertySource` w testach ustawia go po zdarzeniu.
- **Pułapka**: środowisko podane jako `source` źródła ustawień zapętlało start aplikacji, bo Boot wchodzi do zagnieżdżonych środowisk. Teraz jest w zwykłym polu.
- Dotyczy tylko `spring.datasource.url`. Drugie źródło danych z własnym przedrostkiem nadal wymaga klasy.
- Testy: aplikacje testowe nie podają już sterownika (bez nowej klasy padają z „Failed to determine a suitable driver class”), a `DriverDefaultTest` sprawdza inne bazy i pierwszeństwo klasy użytkownika.

## 21c: funkcje w języku SQL (19 grudnia 2026)

Pierwszy krok wariantu D z [`triggers.md`](triggers.md). Kod: `core/src/sql/routine.rs`, testy `core/tests/functions.rs`.

- **Wywołanie, nie wklejanie.** PostgreSQL potrafi wkleić treść prostej funkcji w zapytanie. My zawsze ją wywołujemy, bo tylko tak działa rekurencja, a tą samą drogą pójdzie PL/pgSQL. Koszt: ok. 120 ns
  na wywołanie (`sum(f(a))` 186 ns na wiersz wobec 66 ns za `sum(a + 1)`); funkcja czytająca wiersz po kluczu 394 ns wobec 487 ns za podzapytanie skorelowane. Plan treści leży w opisie funkcji.
- **Argumenty** to w planie treści zwykłe parametry o typach z definicji. Kolumna o tej samej nazwie wygrywa z argumentem, jak w PostgreSQL w języku SQL.
- **Wybór wariantu** jak w PostgreSQL: rzutowania niejawne, najwięcej dokładnych trafień, typy preferowane, literał bez typu woli tekst.
- **Widoki** zapisują funkcję tekstem, a PostgreSQL numerem. Dlatego nowy wariant, który widok zacząłby wołać zamiast dotychczasowego, jest odrzucany.
- **`now()`** w funkcji musi być tą samą chwilą co w transakcji, także gdy plan pochodzi z pamięci (`SharedPlan::clock`).
- **`RETURNING f(x)`** liczy się na końcu instrukcji, więc tylko dla `IMMUTABLE`: inna funkcja mogłaby zauważyć, kiedy jest liczona.
- **Stos:** wywołania jedno w drugim mogą zająć 256 KiB, czyli ok. 30 poziomów.
- **Flyway:** `clean` musi usuwać funkcje (inaczej ponowna migracja kończy się 42723), stąd `information_schema.routines` i `parameters` już w tym kroku.

## 21d: PL/pgSQL, który liczy i czyta (19 grudnia 2026)

Kod: `core/src/sql/plpgsql.rs` (drzewo instrukcji i wykonanie), `parser/plpgsql.rs` (czytanie treści), `plpgsql/conditions.rs` (nazwy błędów), testy `core/tests/plpgsql.rs`.

- **Własne są tylko instrukcje sterujące.** Każde wyrażenie to kawałek tekstu do `;`, `THEN` albo `LOOP`, czytany zwykłym parserem SQL jako `SELECT <tekst>`. Dzięki temu w funkcji działa wszystko, co
  działa w zapytaniu. Zmienna jest w planie zwykłym parametrem.
- **Co i kiedy jest sprawdzane**, jak w PostgreSQL: składnia i typy zmiennych przy `CREATE`, nazwy tabel i kolumn dopiero przy wykonaniu (tabela może powstać później). Składnia, której jeszcze nie ma, daje `0A000` przy `CREATE`.
- **Kolumna i zmienna o tej samej nazwie** → 42702, jak w PostgreSQL; `#variable_conflict` to zmienia. W języku SQL dalej wygrywa kolumna.
- **`RETURNS void`** działa w obu językach.
- **Stos.** Testy na małym stosie wykryły trzy rzeczy. Parser brał do 17 KB na zagnieżdżony blok (teraz ok. 3 KB, a bloki i wyrażenie w nich mają wspólny limit 100 poziomów). `expr_bp` i `prefix` przestały być łączone przez
  kompilator, więc także zwykły SQL zużywał dwa razy więcej stosu na poziom; podział jest teraz jawny (`infix_chain`, `call_rest`). Limit wywołań nie widział stosu zajętego przez wyrażenie *wokół* wywołania, więc liczy się od początku
  instrukcji (`routine::enter`), a parsowanie i wiązanie treści pilnują jeszcze dalszej granicy (`check_depth`).
- **Rekurencja** (limit 256 KiB): funkcja SQL 31 poziomów (8,5 KB na poziom), PL/pgSQL 40 (6,6 KB), przez zapytanie w `FOR` 31.
- **Nie porównane z prawdziwym PostgreSQL.** Zachowanie odtworzone z dokumentacji; sonda w CI jest w kroku 21i.

## 21e: wyzwalacze `BEFORE ... FOR EACH ROW` (19 grudnia 2026)

Kod: `core/src/sql/trigger.rs`, rozszerzenia w `ast.rs`, `parser.rs`, `catalog.rs`, `routine.rs`, `plpgsql.rs`, `parser/plpgsql.rs`, `ddl.rs`, `exec.rs`, `system.rs`, testy `core/tests/triggers.rs` (13 testów) plus przypadki w `corruption.rs` i `sql.rs::deepest_inputs_fit_on_a_small_stack`.

- **Format 24 (bez podbicia numeru pliku):** funkcja ma flagę `RETURNS_TRIGGER = 4` (bez typu wyniku), a opis tabeli wersję 8 (`TABLE_VERSION = 8`) z listą wyzwalaczy na końcu. Starsze pliki i `format24.jdt` (wersja tabeli 7) otwierają się bez zmian.
- **Składnia i walidacja:** `CREATE [OR REPLACE] FUNCTION ... RETURNS trigger` (tylko `LANGUAGE plpgsql`, w SQL → `42P13`, bezpośrednie wywołanie z SQL → `0A000`), `CREATE [OR REPLACE] TRIGGER ... BEFORE INSERT|UPDATE [OF cols]|DELETE [OR ...] ON table FOR EACH ROW [WHEN (...)] EXECUTE FUNCTION|PROCEDURE func(args...)`, `DROP TRIGGER [IF EXISTS] ... ON table [CASCADE | RESTRICT]`, `ALTER TRIGGER ... RENAME TO`. Nieuwzględnione formy (`AFTER`, `INSTEAD OF`, `FOR EACH STATEMENT`, pominięte `FOR EACH ROW`, `CONSTRAINT TRIGGER`, `TRUNCATE`, `REFERENCING`, inne `ALTER TRIGGER`) dają `0A000` już przy tworzeniu.
- **Zmienne i zwrot:** w PL/pgSQL doszły `NEW`, `OLD`, `TG_NAME`, `TG_WHEN`, `TG_LEVEL`, `TG_OP`, `TG_RELID`, `TG_RELNAME`, `TG_TABLE_NAME`, `TG_TABLE_SCHEMA`, `TG_NARGS`, `TG_ARGV` (tablica `text[]` indeksowana od 0, albo `NULL` przy 0 argumentów). `RETURN NEW` / `OLD` / rekord `%ROWTYPE` lub `RECORD` (ze sprawdzeniem kształtu wiersza → `42804`), `RETURN NULL` pomija wiersz, brak `RETURN` → `2F005`.
- **Wykonanie:** wyzwalacze uruchamiają się alfabetycznie po nazwie; `WHEN` dostaje aktualny `NEW` po poprzednich wyzwalaczach, a `RETURN NULL` przerywa łańcuch i pomija wiersz. Dla tabel z wyzwalaczami `BEFORE ... FOR EACH ROW` wyłączone są szybkie ścieżki `SharedChange`/`patch_rows` oraz `DELETE` bez `WHERE`, a `UPDATE`/`DELETE` działają wiersz po wierszu z dostępem do żywego `WriteView` (wyzwalacz widzi wcześniejsze zmiany tej samej instrukcji). Obsłużone są: `INSERT` (`VALUES`, `SELECT`, `ON CONFLICT DO NOTHING/UPDATE`), `UPDATE`, `UPDATE ... FROM`, `DELETE`, `DELETE ... USING`, `MERGE`, zapis przez widoki z `CHECK OPTION` oraz modyfikujące CTE (`WITH ... RETURNING`).
- **Czas transakcji (`now()`):** `BeforeRunner::fire` inicjalizuje `env.now` raz (`get_or_init`), więc wszystkie wiersze zmienione jedną instrukcją dostają ten sam znacznik `now()`.
- **DDL i `information_schema`:** `DROP FUNCTION` (`2BP01`/`CASCADE`), `DROP TABLE`, `ALTER TABLE RENAME TO` i `RENAME COLUMN` (przepisuje `WHEN`), `DROP COLUMN` (`2BP01`/`CASCADE` + przenumerowanie `UPDATE OF`), `ALTER COLUMN TYPE` (`0A000` dla kolumny użytej w `WHEN`), `DROP COLLATION` (`2BP01`/`CASCADE`). Nowe widoki `information_schema.triggers` i `information_schema.triggered_update_columns` oraz typ `trigger` w `information_schema.routines`.

## 21f: zmiany danych w funkcjach, wyzwalacze `AFTER` i `STATEMENT`, kaskady, limit głębokości (19 grudnia 2026)

Kod: zmiany w `pager.rs`, `btree.rs`, `lib.rs`, `session.rs`, `ffi/src/conn.rs`, `sql/{ast,parser,catalog,routine,plpgsql,parser/plpgsql,trigger,system,foreign,exec,run,mod}.rs`, testy w `core/tests/{triggers,plpgsql,functions,corruption,sql}.rs`. Format pliku zostaje w wersji 24 (`TABLE_VERSION = 8`; `format24.jdt` bez zmian).

- **Funkcje piszące i `SELECT`, który pisze:** funkcje SQL obsługują wiele instrukcji (`Code::SqlMany`), DML (`INSERT`/`UPDATE`/`DELETE`/`MERGE`, modyfikujące CTE) oraz `nextval`/`setval` w funkcjach `VOLATILE` (nie-`VOLATILE` odrzucane z `0A000`, pośrednio też przy wykonaniu). PL/pgSQL obsługuje DML (`RETURNING ... INTO [STRICT]`, `ROW_COUNT`, `FOUND`), `PERFORM` z DML, `FOR ... IN DML`, buforowane `FOR ... IN SELECT` dla funkcji piszących oraz sekwencje (zapisywane przez `Run::save_seqs` po policzeniu fragmentu). `Objects::writing_objects` wyznacza domknięcie przechodnie funkcji i widoków piszących dla danej wersji schematu; `Shared::calls_writer` / `stmt_calls_writer` i `Db::describe` oznaczają `writes = true` dla `SELECT` wołających takie funkcje (w tym przez widoki i wrappery). `PageRead::is_writable`/`write_with` oraz `Cx::with_writer` / `Env::cx_rw` (z `late_snapshot`) pozwalają funkcjom `VOLATILE` zapisywać do żywego `WriteView` podczas czytania ze snapshotu w `SELECT`, `INSERT ... SELECT`, `UPDATE`, `DELETE` i `MERGE`; `ReadTransaction` zwraca `25006`. `ffi/src/conn.rs` nie używa starego opisu `writes = false` z cache dla `SELECT` wewnątrz transakcji bez pisarza.
- **Wyzwalacze `AFTER` i `FOR EACH STATEMENT`:** kodowanie `TriggerTiming::After => 1` i `TriggerLevel::Statement => 1` w `TABLE_VERSION = 8`; pominięte `FOR` domyślnie daje `FOR EACH STATEMENT`; `WHEN` na `STATEMENT` odrzuca odwołania do kolumn (`42P01`). Podpięte `BEFORE STATEMENT`, `AFTER ROW` i `AFTER STATEMENT` we wszystkich ścieżkach zapisu (`INSERT`, `ON CONFLICT DO UPDATE`, `UPDATE`, `UPDATE ... FROM`, `DELETE`, `DELETE` bez `WHERE`, `DELETE ... USING`, `MERGE`, widoki i modyfikujące CTE). `information_schema.triggers` pokazuje `BEFORE`/`AFTER`, `ROW`/`STATEMENT` i numeruje `action_order` osobno dla każdej pary `(timing, event)`.
- **Kaskady FK i `DEFERRABLE`:** `Effects::settle` drenuje kaskady i `after_rows` w pętli aż obie kolejki będą puste, potem uruchamia `after_stmts`, na końcu `checks`. Kaskady (`ON DELETE/UPDATE CASCADE`, `SET NULL`, `SET DEFAULT`) uruchamiają wyzwalacze `BEFORE ROW` i `AFTER ROW` na tabeli potomnej (nigdy `STATEMENT`); zwrócenie `NULL` w `BEFORE` dziecka ponawia sprawdzenie `Cause::ParentChanged` (`23503`). `Env::deferred` i `Host::deferred` używają `Mutex<Deferred>` (zachowując `Rows<'static>: Send`), więc odłożone klucze obce naruszone w wyzwalaczu lub funkcji czekają na `COMMIT`.
- **Limit głębokości wyzwalaczy:** `MAX_TRIGGER_DEPTH = 32` (`TriggerGuard` w `routine::Host::call_trigger`), przekroczenie daje `54001`. Testy `deepest_inputs_fit_on_a_small_stack` (400 KiB na macOS ARM) i `recursion_depth_limit` obejmują autorekursję `BEFORE`/`AFTER`, rekurencję wzajemną `a <-> b` oraz rekurencję przez kaskadę `ON UPDATE CASCADE`.

## 21g: `EXCEPTION`, `EXECUTE`, kursory, `DO`, procedury i `CALL` z `COMMIT` (19 grudnia 2026)

Zaczął Antigravity, skończył Claude (przegląd, poprawki, testy). Kod: `sql/{plpgsql,parser/plpgsql,routine,exec,catalog,parser,trigger,ddl,view,matview,mod}.rs`, `pager.rs`, `lib.rs`; testy `core/tests/{plpgsql,procedures,row_locks}.rs`,
`interrupt.rs`, przypadki w `sql.rs::deepest_inputs_fit_on_a_small_stack` i `corruption.rs`, `DriverTest.procedures`, `FlywayTest`. Format 24 bez nowego numeru: funkcja z flagą `8` to procedura (`format24.jdt` utworzony od nowa, z procedurą i wyzwalaczami).

- **`EXCEPTION`** działa na savepoincie transakcji, zakładanym tylko wtedy, gdy funkcja coś zapisuje albo woła. `WHEN OTHERS` nie łapie `57014` (przerwanie), `P0004` (`ASSERT`), błędów dysku i uszkodzeń. Są `SQLSTATE`, `SQLERRM`,
  `GET STACKED DIAGNOSTICS` i samo `RAISE`.
- **`EXECUTE`** (`INTO [STRICT]`, `USING`, w pętli `FOR`) czyta tekst od nowa za każdym razem i nie zmienia `FOUND`. Tą samą drogą idzie zmiana schematu wpisana wprost (`Stmt::Command`): `CREATE`, `ALTER`, `DROP`, `TRUNCATE`,
  `REFRESH`, `REINDEX`. Wzór z migracji `DO $$ ... IF NOT EXISTS ... THEN ALTER TABLE ... $$` działa.
- **Kursory**: wynik jest liczony w całości przy `OPEN`; `FETCH`/`MOVE` we wszystkich kierunkach, `SCROLL`, argumenty, `FOR r IN kursor`.
- **`DO`, procedury, `CALL`**: `COMMIT` i `ROLLBACK` tylko w instrukcji wywołanej poza transakcją, nie pod `EXCEPTION` (`2D000`). Po nich transakcja jest nowa: nowe `now()`, kursory zamknięte.

Błędy znalezione przy przeglądzie, których nie wykryły zielone testy (wszystkie z własnym testem):

- **DDL na tabeli, którą właśnie ktoś czyta albo zmienia**, psuło indeksy i strony. Teraz `55006`, jak w PostgreSQL (`routine::InUse`, `Env::check_unused`).
- **Zapytanie wołające funkcję, która zmienia czytaną tabelę**, chodziło po zmienianym drzewie (`database corruption`). Dotyczyło też zwykłych instrukcji z 21f: `INSERT ... VALUES ((SELECT f(id) FROM t))`, `UPDATE ... FROM (SELECT f(id) ...)`,
  `SELECT (SELECT f(id) FROM t)`. Teraz czytają ze snapshotu (`exec::calls_writer`, `exec::reads_tables`).
- **Plan sprzed zmiany schematu** w wołanej funkcji był używany dalej (`routine::schema_epoch`, `PageRead::has_private_schema`).
- **Numer z sekwencji wydany w wycofanym bloku** mógł po ponownym otwarciu wyjść drugi raz (`catalog::keep_sequences`).
- `WHEN OTHERS` mogło połknąć sygnał „wiersz zajęty, zacznij instrukcję od nowa” (`rowlock::retry_pending`).
- Wtyczka Flyway się nie kompilowała (`functions()` po zmianie nazwy).

Różnica wobec PostgreSQL: w pętli `FOR r IN SELECT ... FROM t` wolno zmienić schemat `t` wprost w treści pętli (wiersze są już w pamięci); PostgreSQL daje `55006`.

## 21h1: argumenty funkcji i funkcje zwracające wiersze (19 grudnia 2026)

Kod: `sql/{ast,parser,parser/plpgsql,named,routine,plpgsql,srf,expand,expr,catalog,system,view,ddl,exec}.rs`, `ffi/src/conn.rs`; testy `core/tests/function_rows.rs`, przypadki w `interrupt.rs`, `DriverTest.functionRowsAndOutParameters`.
Format 24 bez nowego numeru (niewydany): opis funkcji ma tryb i wartość domyślną każdego parametru (`format24.jdt` utworzony od nowa).

- **Argumenty**: `IN`, `OUT`, `INOUT`, `VARIADIC`, `DEFAULT`, wywołanie z nazwami (`f(b => 2)`) i z `VARIADIC tablica`. Wartość domyślna jest tekstem wiązanym przy każdym wywołaniu, więc `DEFAULT now()` działa.
  Funkcji użytkownika parser nie zna, więc nazwy zostają w drzewie (`Expr::Named`), a miejsca znajduje `routine::choose`.
- **Wiersze**: `RETURNS SETOF typ`, `RETURNS TABLE (...)`, `RETURNS [SETOF] tabela`, kilka parametrów `OUT`. W `FROM` zawsze (także `LATERAL` i `WITH ORDINALITY`), w liście SELECT przy jednej kolumnie.
- **PL/pgSQL**: `RETURN NEXT`, `RETURN QUERY`, `RETURN QUERY EXECUTE ... USING`, `RETURN rekord`, nazwa tabeli jako typ zmiennej. Typy kolumn muszą się zgadzać dokładnie, jak w PostgreSQL (`varchar` zamiast `text` → 42804).
- **`CALL` z parametrami `OUT`** zwraca jeden wiersz, a w PL/pgSQL wpisuje wyniki do zmiennych. Czy będzie wiersz, wiadomo dopiero po wykonaniu, stąd `StatementInfo::call` i osobna droga w `ffi`.
- **Zależności**: tabela albo widok, którego wiersz zwraca funkcja, nie da się usunąć bez `CASCADE` (2BP01); zmiana nazwy poprawia opis funkcji.
- **GROUP BY i ORDER BY z funkcją zmienną**: `SELECT f() ... GROUP BY f()` to jedna funkcja, nie dwie (`Binder::same_srf`); dotyczyło też wbudowanych z losowym argumentem (0.8.0).
- **Flyway `clean`** usuwa funkcje przed tabelami, bo funkcja `RETURNS SETOF tabela` nie pozwala usunąć tabeli.

## 21h2: funkcje w `DEFAULT`, `CHECK`, indeksach, `USING` i `WHEN` (19 grudnia 2026)

Kod: `sql/{catalog,codec,exec,ddl,foreign,matview,trigger,routine,expr,mod}.rs`; testy `core/tests/stored_functions.rs`, `triggers.rs` (`row_changed_by_its_own_statement`), przypadki w `interrupt.rs`.
Format bez zmian: w pliku nadal jest sam tekst wyrażenia, a zależności wynikają z ponownego związania (`format24.jdt` ma teraz tabelę z takimi wyrażeniami).

- **Dostęp do bazy**: do tej pory te wyrażenia liczyło się bez kontekstu. Teraz wiersz sprawdza `Checks`, a wpisy indeksu liczy `entries_of`. Kontekst powstaje tylko, gdy wyrażenie woła funkcję (`Checks::calls`, `Index::calls`), więc zwykły zapis nic nie płaci.
- **Czytanie tak, pisanie nie**: w `CHECK`, indeksie, `USING` i `WHEN` funkcja liczy się w środku zapisu wiersza, więc może tylko czytać (`Env::cx_read_only`). W `DEFAULT` może też pisać, np. brać numer z tabeli-licznika.
- **Zależności**: `routine::dependents` znajduje widoki, wartości domyślne, ograniczenia, indeksy i wyzwalacze. `DROP FUNCTION` → 2BP01 z ich listą, `CASCADE` je usuwa. Nowy wariant, który przejąłby zapisane wywołanie → `0A000`.
- **`CREATE OR REPLACE FUNCTION` przebudowuje indeksy**, które wołają funkcję (także przez inną funkcję). PostgreSQL tego nie robi i zostawia w indeksie stare wyniki; u nas skończyłoby się to błędem przy usuwaniu wiersza.
- **Funkcja, która tylko udaje `IMMUTABLE`** (czyta zmieniającą się tabelę): przy usuwaniu wiersza błąd 55000 z podpowiedzią `REINDEX`, a nie „uszkodzona baza”.
- **Wczytywanie tabeli**: indeksy wiąże się po odczytaniu opisu (`decode_bound`), a kształt wiersza dla `SETOF tabela` czyta się bez wiązania, bo inaczej tabela → funkcja → ta sama tabela zapętliłaby się.
- **Błędy z 21e–21g znalezione po drodze** (niewydane): tabela bez klucza głównego, do której w trakcie INSERT-u dopisywał wyzwalacz, dawała konflikt numerów wierszy; a wiersz zmieniony przez wyzwalacz `BEFORE` albo funkcję w trakcie UPDATE/DELETE
  kończył się „uszkodzeniem indeksu” (teraz 27000, jak w PostgreSQL). Szybka droga prostego UPDATE/DELETE (`shared_change`) nie obsługuje funkcji, które zapisują; idą zwykłą.
- **Wydajność**: sprawdzenie „czy wiersz się nie zmienił” kosztowało 12–13% w `ON CONFLICT DO UPDATE` i `MERGE`, więc działa tylko, gdy w bazie jest funkcja, która zapisuje. Po tym różnic ponad szum nie ma.
- Zauważone przy pomiarze, bez zmian: `MERGE` z jednym wierszem źródła czyta całą tabelę celu zamiast szukać po kluczu.

## 21h3: `INSTEAD OF`, `CONSTRAINT TRIGGER`, `TRUNCATE` i `REFERENCING` (20 grudnia 2026)

Kod: `sql/{ast,parser,catalog,trigger,foreign,exec,view,plan,sets,plpgsql,routine,ddl,system,mod}.rs`, `lib.rs`; testy `core/tests/trigger_kinds.rs`, przypadki w `interrupt.rs`, `DriverTest.insteadOfAndDeferredTriggers`.
Format 24 bez nowego numeru (niewydany): opis wyzwalacza ma nowe flagi, a opis widoku (wersja 2) listę wyzwalaczy (`format24.jdt` utworzony od nowa).

- **`INSTEAD OF`**: widok z takim wyzwalaczem jest dla INSERT, UPDATE, DELETE i MERGE „udawaną tabelą”: wiersze daje jego zapytanie, a zapis robi wyzwalacz. Reszta instrukcji (WHERE, FROM, RETURNING) działa tą samą drogą co zwykle.
  Prosty widok nad takim widokiem też przyjmuje zapis. `UPDATE ... FROM` uruchamia wyzwalacz dla każdej pasującej pary, jak PostgreSQL. MERGE wymaga wyzwalaczy na wszystkie swoje akcje albo na żadną.
- **`CONSTRAINT TRIGGER`**: odłożone wywołania czekają w tej samej kolejce co klucze `DEFERRABLE`, więc savepointy, `SET CONSTRAINTS` i 55006 przy zmianie tabeli działają od razu. Wyzwalacz uruchomiony przy `COMMIT` może odłożyć następne.
- **`REFERENCING`**: tabele przejściowe są widoczne jak nazwy z `WITH` wokół każdego zapytania funkcji, także w `EXECUTE`. Zasłaniają prawdziwe tabele o tej samej nazwie i nie można ich zmieniać (42809).
- **`TRUNCATE`**: najpierw `BEFORE` wszystkich tabel z listy (także z `CASCADE`), potem czyszczenie, potem `AFTER`.

Poprawki zachowania z 21f i wcześniejszych kroków:

- Kaskada klucza obcego uruchamia też wyzwalacze `STATEMENT` tabeli wskazującej (wcześniej tylko wierszowe).
- Po `ON CONFLICT DO UPDATE` i `MERGE` wyzwalacze `AFTER ... STATEMENT` idą w kolejności PostgreSQL: DELETE, UPDATE, INSERT. W `WITH` z kilkoma zmianami tej samej tabeli uruchamiają się raz.
- `OLD` w INSERT, `NEW` w DELETE i oba w wyzwalaczu `STATEMENT` czytają się jako NULL (PostgreSQL od 11), zamiast błędu 55000.
- W autocommit odłożony klucz obcy naruszony wewnątrz funkcji czeka do końca całej instrukcji, a nie do końca instrukcji w funkcji.
- `DROP VIEW` widoku, którego używa trwająca instrukcja → 55006.

Nieporównane z prawdziwym PostgreSQL (sonda w 21i) i bez pomiaru wydajności (też 21i).

## 21i: stos wątku, komunikaty, kontekst błędów, metadane, testy i pomiary (20 grudnia 2026)

Ostatni krok przed wydaniem 0.9.0. Format pliku bez zmian (wersja 24, `format24.jdt` nietknięty); protokół Rust ↔ Java podbity z 21 na **22**.

- **Mierzenie prawdziwego stosu wątku (`core/src/stack.rs`, `core/src/sql/routine.rs`):** bez nowej zależności (właściciel odrzucił `stacker`). Zapytania systemowe raz na wątek dla macOS (`pthread_get_stackaddr_np`/`pthread_get_stacksize_np`), Linuksa (`pthread_getattr_np`/`pthread_attr_getstack`, z obejściem głównego wątku w musl przez `getpid() == syscall(SYS_gettid)`) i Windowsa (`GetCurrentThreadStackLimits`); gdy systemu nie da się zapytać, zostają stałe limity zapasowe. Zapas release: `CALL_RESERVE = 256 KiB`, `HARD_RESERVE = 96 KiB` (debug: `1536 KiB` / `1024 KiB`). Testy `recursion_scales_with_thread_stack` (Rust) i `DriverTest.recursionScalesWithJavaThreadStack` (Java 512 KiB vs 2 MiB); `deepest_inputs_fit_on_a_small_stack` zaktualizowany (`496 KiB` macOS ARM / `608 KiB` inne w release).
- **Kontekst błędów i komunikaty (`SqlError::context`, `Notice`/`collect_notices`):** `RAISE NOTICE`, `INFO` i `WARNING` są zbierane (limit 4096) i dostarczane do JDBC jako `SQLWarning` (`Statement`, `ResultSet`, `Connection.getWarnings()`, także przez TCP). Błędy z funkcji SQL, PL/pgSQL i wyzwalaczy niosą numer linii (`Where: ...`, także `PG_EXCEPTION_CONTEXT` w `GET STACKED DIAGNOSTICS`).
- **Cache `IF [NOT] EXISTS (SELECT ...)` w PL/pgSQL:** `Parsed::reusable_exists` + `ReadyPlan::Exists(Arc<SelectPlan>, bool)` (bez `Subquery::cache`, żeby nie współdzielić starego wyniku). Czas w pętli spadł z 1 115 ns (21d) do **336 ns/obrót** (3,3× szybciej).
- **Metadane JDBC (`JadeiteDatabaseMetaData.java`):** `getProcedures`, `getProcedureColumns`, `getFunctions`, `getFunctionColumns`.
- **Testy losowe i sondy zgodności PostgreSQL:** `differential::triggers_match_across_all_write_paths` (100 rund × 25 kroków po wszystkich drogach zapisu), `DriverTest.batchTriggersMatchSingleRowExecution`, tryb `-- mode: statements` w `scripts/pg-expected.py` i `core/tests/postgres.rs` oraz nowe pliki `core/tests/data/postgres/{routines,triggers}.sql` (bez ręcznych `.expected` – policzy je zadanie CI `postgres`).
- **Gorące ścieżki wykryte przy benchmarku:** pierwsza wersja 21i spowalniała `select by primary key, 8 threads` w `jdbc/benchmark` (−16,5% wobec 0.8.0), bo `Db::query_prepared` brał drugi snapshot dla `calls_writer` i blokował `Objects::known`, a `jd_execute` wołało `collect_notices` dwa razy z `RefCell`. Dodano bezblokadowe `Objects::no_writing_version`, jeden snapshot w `Db::query_prepared`, pojedyncze parsowanie w `Shared::describe_with`, szybkie `collect_notices` bez pożyczania `RefCell` (i raz na `jd_execute`), pomijanie `Param`/`Const` w `exec::calls_writer` oraz strażnik `has_triggers` w `exec::insert`. Odczyt 8-wątkowy wzrósł z 2,86 do **3,25 mln/s (+13,4%)**. Szczegóły pomiarów: [`benchmarks.md`](benchmarks.md).
- **Weryfikacja na prawdziwym PostgreSQL 19 (3 443 sondy):** za pierwszym razem zgodnych było 3 438/3 442. Poprawiono 3 realne różnice wobec PostgreSQL 19: `42P13` przy tworzeniu funkcji wyzwalacza z zadeklarowanymi parametrami (`Function::new`), `42P17` zamiast `42804` dla funkcji niezwracającej `trigger` w `CREATE TRIGGER` (`trigger.rs`, `Host::call_trigger`) oraz błąd `0A000` dla DML/sekwencji w nie-`VOLATILE` funkcji SQL dopiero przy wykonaniu zamiast przy `CREATE` (`parse_sql_body`; do `routines.sql` dopisano `SELECT f_bad_ro();`). Czwartą różnicą była niedeterministyczna kolejność kaskady w `triggers.sql` (`D:3:3`, `D:1:50` w stercie PG vs kolejność klucza głównego w Jadeite) – sonda sortuje teraz `ORDER BY msg`. Odświeżone `routines.expected` i `triggers.expected` przechodzą w 100% (3 443/3 443). Testy skalowania rekurencji (`plpgsql::recursion_scales_with_thread_stack`, `DriverTest.recursionScalesWithJavaThreadStack`) uwzględniają cache stosów wątków w glibc (do 4× większy stos z puli).

## 21j: `ENABLE`/`DISABLE TRIGGER`, JDBC `CallableStatement`, sondy regex i optymalizacja `INSERT`/`UPDATE` (20 grudnia 2026)

Format pliku bez zmian (wersja 24, `format24.jdt` nietknięty); protokół Rust ↔ Java bez zmian (22).

- **`ALTER TABLE [IF EXISTS] table ENABLE | DISABLE TRIGGER { name | ALL | USER }`:** pole `Trigger::disabled` zapisane w wolnym bicie `64` flag wyzwalacza (`catalog.rs`, zgodne wstecznie z formatem 24). `ENABLE REPLICA | ALWAYS TRIGGER` daje `0A000`, nieznana nazwa `42704`, widok `42809`. Strażniki `!tr.disabled` w `trigger.rs` (`matches_event`, `has_transitions`, `fire_pending`), `exec.rs` (`insert`, `shared_change`, szybkie `delete`) i `foreign.rs` (`end_statement`). `information_schema.triggers` nadal wypisuje wyłączone wyzwalacze, jak w PostgreSQL. Testy: `core/tests/triggers.rs` (`enable_and_disable_trigger`, `disabled_trigger_persists_across_reopen`, `cached_change_invalidation_on_trigger_toggle`) oraz dopisane sondy w `core/tests/data/postgres/triggers.sql`.
- **JDBC `CallableStatement` (`SqlText.translateCall`, `JadeiteCallableStatement`):** zastępuje `PlainCall`. Obsługuje `{call proc(?, ?)}`, `{? = call func(?, ?)}`, warianty bez nawiasów oraz zwykłe `CALL` z `registerOutParameter`, `IN`/`OUT`/`INOUT`, `wasNull()` oraz odczytem po indeksie i po nazwie (przez jednowierszowy `JadeiteResultSet::inMemory`). Zwykły SQL (Liquibase) działa bez zmian. Testy w `DriverTest` i `ServerTest.callableStatementOverTcp`.
- **Dodatkowe sondy regex, `SIMILAR TO ... ESCAPE` i zgodność z PostgreSQL 19 (3 513/3 513):** dopisano `SIMILAR TO ... ESCAPE <expr>` (w tym `ESCAPE ''`) w `ast.rs`/`parser.rs`/`ddl.rs`/`expr.rs`/`regex.rs`/`func.rs`, poprawiono komentarz nagłówkowy w `regex.rs` oraz dopisano nowe sondy do `regex.sql`, `regexp.sql` i `triggers.sql`. Pierwsze porównanie ze świeżym artefaktem `postgres-expected` wykazało 4 różnice (3 509/3 513; `triggers.expected` zgodny w 100%), wszystkie naprawione zgodnie z PostgreSQL 19: niedomknięty komentarz `(?#...` biegnie do końca wzorca bez błędu (`regex.rs`), `substring(... for ...)` i `SIMILAR TO ... ESCAPE` przyjmują pusty znak ucieczki `''` i zwracają `22025` dla długości > 1 (`func.rs`), a `regexp_instr` przyjmuje pełne 7 argumentów (`start`, `N`, `endoption`, `flags`, `subexpr` w `regex.rs`/`func.rs`/`named.rs`, dzięki czemu `regexp_instr('a1b2', '\d', 1, 1, 'g')` daje `22P02` zamiast `22023`). Po poprawkach `postgres.rs` przechodzi 3 513/3 513.
- **Optymalizacja `UPDATE` po PK i prostego `INSERT`:**
  - `UPDATE` po kluczu głównym (`patch_pk_one` w `exec.rs`): używa `BTree::get_with` (zapamiętuje liść i slot w `recent_leaf` dla następnego `insert`), `decode_columns_into`, lekkiego `ParamsOnly` bez tworzenia `Cx`, bufora TLS `ChangeScratch` oraz `Prepared` zapamiętanego obok `StatementInfo` w `Conn::described`. W `jdbc/benchmark` (5 rund, 1 mln wierszy): 824 tys. → **1 036 315/s (+26%, +12% szybciej niż SQLite 925 tys./s)**.
  - Prosty `INSERT` (`ChangeKind::Insert`): pamięta plan bez wiązania, zero-copy `direct_row` dla parametrów `0..n` (z bezpiecznikiem bajtowym dla `VARCHAR(max)`), `row_key_into` / `index_entry_into` / `add_index_entry_into`, `In::params_into` we wsadzie FFI oraz `Transaction::prepare_for_batch` / `execute_prepared`. W `jdbc/benchmark`: 511 tys. → **522 781/s (+2,3%, 91% SQLite 572 tys./s)**; w `core/examples/bench.rs`: `SQL insert sekwencyjny` 1,87 → 1,91 mln/s, `SQL update po kluczu` 884 → 912 tys./s.
  - Test równości ścieżek szybkich: `core/tests/sql.rs::shared_insert_and_patch_pk_parity`. Szczegóły: [`benchmarks.md`](benchmarks.md).

## 21k: optymalizacja zapisu masowego, audyt i przygotowanie wydania 0.9.0 (21 grudnia 2026)

Format pliku bez zmian (wersja 24, `format24.jdt` nietknięty); protokół Rust ↔ Java bez zmian (22).

- **Optymalizacja `bulk insert, 2 indexes`:** profil `/usr/bin/sample` wykrył `"values"` w `NOT_REUSABLE` (`core/src/sql/parser.rs`), przez co wszystkie `INSERT ... VALUES (...)` omijały `ChangeKind::Insert` / `direct_row`. Usunięto `"values"` z `NOT_REUSABLE`, zliczając `values` w `parse_within` (`Insert`: `selects == 0 && values <= 1 && no default`; reszta: `values == 0`), dodano strażniki w `exec::shared_insert` (puste/nierówne wiersze, `OnceCell` dla `CHECK` zależnych od zegara) i obsługę nieograniczonego `Varchar(None)` w `direct_insert_row`. Testy: `parser::reusable_flags_for_values`, `core/tests/sql.rs::cached_insert_values_edge_cases`. Wynik w `jdbc/benchmark` (5 rund, 1 mln wierszy): 523 → **792 tys./s** po audycie (813 tys./s przed audytem; **+40% szybciej niż SQLite** 567 tys./s). Szczegóły: [`benchmarks.md`](benchmarks.md).
- **Audyt wszystkich zmian 0.9.0 (68 plików od `v0.8.0`):** poprawiono znalezione błędy w rdzeniu, FFI, JDBC, serwerze i Flyway (wszystkie z testami regresji):
  - Rdzeń/FFI: `Prepared::validate_params` w `Transaction::execute_prepared`, omijanie `describe_cached` w połączeniach read-only autocommit gdy funkcja staje się pisząca (`ffi/src/lib.rs::read_only_autocommit_sees_function_turning_writer`), `check_interrupt` w pierwszym wierszu `execute_batch_row`.
  - Wyzwalacze, FK, katalog, widoki, parser i regex: limit `MAX_TRIGGER_DEPTH` na kaskadach `check_deferred` (`54001`), `InUse::tables` wokół `check_deferred` (`55006`), `KeyCheck` po `BEFORE UPDATE`, scalanie `updated_cols` i deduplikacja `BEFORE STATEMENT` po nazwie, `Deferred::rename_table`/`rename_constraint`, strefa `Stored` w `bind_when_in`, `check_unused` i `rowlock::table` w `drop_tables`/`release_referrers`/`drop_collation`/`create_view`/`alter_view`, pełna macierz ważności wyzwalaczy w `trigger.rs`/`catalog.rs`, stałopunktowe `Objects::writing_objects`, `MERGE ... DO NOTHING` na niezapisywalnym widoku, wyrównanie `before_upd`/`after_upd` do `upd_cols`, `BEFORE STATEMENT` przed `late_snapshot`, `Env::read_only_fn`, `collect_calls` dla ramek okien/indeksów przypisań/`ConflictTarget`, komentarze `(?#...)` w `skip_x` (`regex.rs`), `bit_count`/`get_bit`/`set_bit` w `DIRECT`, `arrange` z pominiętym domyślnym `VARIADIC`, `ON CONFLICT` w `InUse::contains`, odrzucanie zmiany `VARIADIC` w `CREATE OR REPLACE` (`42P13`), `NULL` w `information_schema.routines` dla procedur.
  - PL/pgSQL: `Code::tables` w strażniku savepointu, propagacja zależności z indeksów przypisań, `Ready::reusable`, `Session::new` z `into_used()`, typy `(Value, DataType)` w `EXECUTE ... USING`, `TX_BOUNDARY` po zagnieżdżonym `COMMIT`/`ROLLBACK`, priorytet `RAISE;`, poprawne `row_count` dla `SELECT ... INTO` i `MOVE 0`, `Slot::Computed` dla `CASE NULL`, blokada przypisania do kursora (`Pl::place_any`/`place`), `self.line = head` w `WHILE`, wielkość liter w `ERRCODE`, `RETURN NEXT NULL` w `SETOF tabela`, zamykanie `bound_cursor` po `FOR`.
  - Java/JDBC/serwer/Flyway: `detachAndCloseResults` dla `closeOnCompletion()` w `JadeiteCallableStatement`, `22023` przy niezgodnej liczbie OUT, `describe()`/`getParameterMetaData()` dla `{? = call ...}`, `SqlText.translateCall` z komentarzami, `functionReturnsTable` w `getFunctions`/`getFunctionColumns`, łączenie ostrzeżeń w `commit()` i `setAutoCommit(true)`, ograniczenie ścieżki `BACKUP` w `JadeiteServer` (np. `esc.jdt/.`), `JadeiteParser` we Flyway ignoruje `$1`/`${var}`.
  - Nowe testy: `audit_090_plpgsql_fixes`, `audit_090_function_fixes`, `audit_090_trigger_and_fk_fixes`, `audit_090_exec_and_regex_fixes`, `read_only_autocommit_sees_function_turning_writer`, `DriverTest.audit090CallableMetadataAndWarnings`, `ServerTest.audit090BackupConfinementRejectsTrailingDot`, `FlywayTest.parserIgnoresNonDollarQuoteDollars`.
- **Próba przejścia z 0.8.0** (JAR z Maven Central): baza jawna i szyfrowana (`password=secret`) w formacie 23 z wszystkimi typami, indeksami (B-drzewo, `DESC NULLS FIRST INCLUDE`, na wyrażeniu, częściowy, GIN `jsonb`/`tsvector`/`array`, HNSW), sortowaniami ICU (`pl-x-icu` i bez wielkości liter), `DEFERRABLE` FK/UNIQUE, widokami, widokiem zmaterializowanym, sekwencją, archiwum WAL, punktem `p080` i niezcheckpointowanym WAL-em. W 0.9.0: identyczny odczyt (44/44 linie dla jawnej i szyfrowanej, także z niezcheckpointowanego WAL-u), działają funkcje SQL/PL/pgSQL i `SQLWarning`, wyzwalacze (`AFTER`, `INSTEAD OF`, `DISABLE`/`ENABLE`), procedury i `CallableStatement`, `BACKUP TO`, `REINDEX DATABASE`, `VACUUM`, ponowne otwarcie i PITR (`p080`: 2 wiersze, `p090`: 6, `latest`: 7). 0.8.0 czysto odrzuca plik w formacie 24 (`XX001: unsupported format version 24`), a klient 0.8.0 odrzuca serwer 0.9.0 (`08001: Jadeite server speaks protocol 22, the driver expects 21`).
- **Zależności i dokumenty:** `cargo update` zaktualizował tylko `libc` (`0.2.191 → 0.2.192`; `jiff-tzdb` już najnowszy, `icu_*` przypięte, `mimalloc` bez zmian), odświeżony `THIRD-PARTY-NOTICES`, `cargo audit`: 0 podatności (79 crate-ów). Usunięto `driver-class-name` z przykładów Spring Boot w `README.md`, `site/docs/index.md` i `site/docs/getting-started.md`; zaktualizowano `CHANGELOG.md`, `RELEASING.md`, `site/docs/comparison.md`, `docs/benchmarks.md` i `CLAUDE.md`.

## 22a: wiele schematów (21 grudnia 2026)

Pierwszy krok wersji `0.10.0`. Podbite wersje w `core/Cargo.toml`, `ffi/Cargo.toml` i 5 `jdbc/**/pom.xml` (`0.10.0` / `0.10.0-SNAPSHOT`); format pliku **24 → 25** (zgodność wsteczna z plikami formatu 3–24, `core/tests/data/format24.jdt` nietknięty); protokół Rust ↔ Java **22 → 23** (`IndexInfo.schema` w `jd_indexes` przed `table`).

- **Katalog i pamięć (`core/src/sql/catalog.rs`, `core/src/rowlock.rs`, `core/src/pager.rs`):** znacznik listy schematów `[9]` (pozwala też usunąć i ponownie utworzyć `public`), klucze obiektów `[2],[3],[4],[6],[7],[8]` z nazwą schematu, `TABLE_VERSION = 9`, `VIEW_VERSION = 3`, `FUNCTION_VERSION = 2`. `Objects` i `Known` indeksowane po `(schema, name)`, `rowlock` po `(table_id, key)`. `check_database` sprawdza schematy `[9]`, właścicieli indeksów `[4]` (łącznie z `pk_name`) i klucze obce `(schema, table)`.
- **SQL (`settings.rs`, `ast.rs`, `parser.rs`, `expr.rs`, `plan.rs`, `view.rs`, `matview.rs`, `foreign.rs`, `trigger.rs`, `routine.rs`, `plpgsql.rs`, `exec.rs`, `exec/describe.rs`, `ddl.rs`, `system.rs`, `matview.rs`):** `CREATE` / `ALTER RENAME` / `DROP SCHEMA [IF EXISTS] [CASCADE | RESTRICT]`, nazwy zastrzeżone `pg_*` (`42939`) i `information_schema` (`42501`), `ALTER TABLE` / `VIEW` / `MATERIALIZED VIEW` / `SEQUENCE` / `FUNCTION` / `PROCEDURE` / `ROUTINE` / `COLLATION ... SET SCHEMA`, `SET [LOCAL] search_path` / `SHOW` / `RESET` / `SET SCHEMA 'x'`, `current_schema()`, `current_schemas(bool)` (w tym `NULL`), `REINDEX SCHEMA`, kwalifikowane `schema.obj`, przesłanianie między tabelą a widokiem według `search_path`, przypinanie schematów w widokach i `view_definition`, `TG_TABLE_SCHEMA`, ochrona `information_schema` (`42501`), `display_signature()` dla komunikatów błędów funkcji, pełna propagacja `search_path` (w tym `bind_checks`, `shared_insert`, `shared_modify`, `update`, `delete`, `merge`) i izolacja cache planów/`describe`/`Settled`/`Code::layout` per `search_path`.
- **FFI, JDBC, Flyway, Liquibase:** protokół 23 (`Engine.Index.schema`), czyszczenie `Conn::described` w `session_command`/`RollbackTo`/`end`/`commit`, `JadeiteConnection.setSchema`/`getSchema`, kwalifikowane złączenia schematów w `JadeiteDatabaseMetaData` (`KEYS`, `getPrimaryKeys`, `getIndexInfo`, `getProcedures`, `getProcedureColumns`, `getFunctionColumns`), `supportsSchemasInProcedureCalls`/`supportsSchemasInIndexDefinitions` → `true`; we Flyway `SHOW`/`SET search_path`, `doGetCurrentSchema()`, `changeCurrentSchemaTo()`, `doCreate()`, `doDrop()`, `doClean()`; w Liquibase `Support.currentSchema()`, usunięcie przepisywania `SHOW SEARCH_PATH`, `lower(table_schema) = lower(?)`.
- **Testy i sonda PG:** `core/tests/schemas.rs` (w tym `format25.jdt` i `format25_file_opens`), schemat `aux` w `core/tests/corruption.rs`, `DriverTest.multipleSchemasAndMetadata`, `ServerTest.multipleSchemasOverTcp`, `FlywayTest.multipleSchemasMigrateAndCleanIndependently`, `LiquibaseTest.customSchemaUpdateAndDropAll` (`liquibase/schemas.xml`) oraz sonda `core/tests/data/postgres/schemas.sql` (`-- mode: statements`, bez `.expected` – policzy CI `postgres`).

## 22b1: typy wyliczeniowe `ENUM` (22 grudnia 2026)

Format pliku **25 → 26** (wspólny dla `22b1` i `22b2`, zgodny wstecznie z plikami formatu 3–25, `core/tests/data/format25.jdt` nietknięty); protokół Rust ↔ Java **23 → 24**.

- **Katalog i zapis (`pager.rs`, `enum_type.rs`, `types.rs`, `codec.rs`, `array.rs`, `gin.rs`, `catalog.rs`):** znaczniki `[10]<schema>\0<name>` (`TYPE_TAG`) i `[11][id u32 BE]` → `<schema>\0<name>` (`TYPE_ID_TAG`), kod typu `29` z niezmiennym `type_id: u32`. Każda etykieta ma niezmienne `label_id: u32` (4 B LE w wierszu) i `sort_order: f32` (4 B memcomparable IEEE-754 BE w kluczach B+drzewa); GIN `array_ops` haszuje `label_id`, więc nie wymaga przebudowy przy przeindeksowaniu `sort_order`. `DataType::Enum(u32)` / `ScalarType::Enum(u32)` (nadal `Copy`), `Value::Enum(Arc<EnumLabel>)` (rozmiar `Value` nadal 32 B, `Bound` ≤ 40 B). Mapa aktywnych enumów w TLS (`enum_type::enter`/`replace`), dodatkowo utrwalana w `Rows`, `Description` i `RowsEnums` dla FFI.
- **SQL (`ast.rs`, `parser.rs`, `parser/plpgsql.rs`, `expr.rs`, `arrayfn.rs`, `plan.rs`, `view.rs`, `routine.rs`, `plpgsql.rs`, `ddl.rs`, `exec.rs`, `exec/describe.rs`, `system.rs`, `mod.rs`):** `CREATE TYPE ... AS ENUM (...)` (dozwolone puste `()`), `ALTER TYPE ... ADD VALUE [IF NOT EXISTS] ... [BEFORE | AFTER ...]` (z automatycznym przeindeksowaniem `f32` i przebudową PK/indeksów B+drzewa po wyczerpaniu precyzji), `RENAME VALUE ... TO ...`, `RENAME TO ...`, `SET SCHEMA ...`, `DROP TYPE [IF EXISTS] ... [CASCADE | RESTRICT]` (kolumny, domyślne, CHECK, WHEN, indeksy, widoki, funkcje). Przepisywanie odwołań w widokach (`view.rs`) i w `DEFAULT`/`CHECK`/`INDEX`/`TRIGGER WHEN` tabel (`ddl::rename_type_in_tables`). Funkcje `enum_first`, `enum_last`, `enum_range` (1- i 2-argumentowa, jako `ArrayFn` – bez ryzyka nieświeżych stałych; `55000` dla `enum_first`/`enum_last` na pustym enumie, `42883` dla nieznanych argumentów `unknown` i `id1 != id2`). Rzutowania `enum <-> text/varchar`, odrzucanie rzutowań/porównań między różnymi enumami. Parser PL/pgSQL bez dostępu do katalogu (`Kind::Type` + `may_be_record()` + obsługa `Slot::Row` w `store`/`assign`/`declare`). `information_schema.user_defined_types` zwraca wiersze tylko w `CATALOG_SCOPE` (zgodnie z PG 19). `check_database` weryfikuje spójność `[10]`/`[11]`, schematy i `Enum(id)` w kolumnach tabel, widoków i funkcji.
- **FFI, JDBC, Hibernate, Flyway:** protokół 24 (wartość `27`, typ `28` z nazwą typu, tablica `elemKind == 28` z `elemTypeName`, parametr tablicy enumów `30` → `Open::Array`). `ResultSetMetaData` zwraca `Types.OTHER` i nazwę typu (`_typ` dla tablic). `JadeiteConnection.createArrayOf` robi odczyt przez `CATALOG_SCOPE` na `user_defined_types` i rzuca `42704` bez psucia otwartej transakcji (`25P02`). `JadeiteDatabaseMetaData`: `data_type = 'ARRAY'` zamiast `left(udt, 1) = '_'`, rozróżnianie funkcji zwracających enum od funkcji zwracających wiersz tabeli (`EXISTS ... information_schema.tables`) oraz `getUDTs`. `JadeiteDialect` nadpisuje `getCreateEnumTypeCommand` (zostawia samo `create type ... as enum (...)` bez `CREATE CAST ... WITH INOUT AS IMPLICIT`). `JadeiteSchema` (`Flyway`) sprawdza `enums().isEmpty()` w `doEmpty()` i usuwa enumy po tabelach i sekwencjach w `doClean()`.
- **Testy i sonda PG:** `core/tests/enums.rs` (w tym 30 wstawień `BEFORE`/`AFTER` wymuszających przeindeksowanie `f32`, `format26.jdt` i `format26_file_opens`), enum + `enum[]` + GIN w `core/tests/corruption.rs`, `DriverTest.enumTypesMetadataAndArrays`, `ServerTest.enumsOverTcp`, `FlywayTest.enumsMigrateAndClean`, `LiquibaseTest.enumTypeMigration` (`liquibase/enums.xml`), `@JdbcTypeCode(SqlTypes.NAMED_ENUM)` w `spring-test` (`Event.Status`), sonda `core/tests/data/postgres/enums.sql` (`-- mode: statements`, `enums.expected` z CI `postgres` / PG 19 zweryfikowane: 3 663/3 663 po poprawce `55000` i `42883`).

## 22b2: domeny użytkownika `CREATE DOMAIN` (22 grudnia 2026)

Współdzielony format pliku **26** (`core/tests/data/format25.jdt` i `format26.jdt` nietknięte); protokół Rust ↔ Java bez zmian (**24**).

- **Katalog i typy (`domain.rs`, `types.rs`, `enum_type.rs`, `catalog.rs`, `codec.rs`, `gin.rs`, `hnsw.rs`, `access.rs`, `tsfn.rs`):** `TYPE_TAG` (`[10]`, `version=1`, `kind=2`) i `TYPE_ID_TAG` (`[11]`), kod typu `30` (`DataType::Domain(u32)` / `ScalarType::Domain(u32)`). Wartości runtime i zapis w wierszu/kluczu/protokole używają typu bazowego (`storage_type()`; rozmiar `Value` nadal 32 B, `Bound` ≤ 40 B). Tablice domen (`posint[]`) działają; tablice domen nad tablicami zwracają `0A000`. Aktywna mapa domen leży w TLS (`domain::enter`/`replace`), dodatkowo w `RowsEnums`, `Rows` i `Description`. `check_database` weryfikuje referencje bazowe domen, domyślne, składnię `CHECK` (z `CatalogCollations`) i spójność `[10]`/`[11]`.
- **SQL (`ast.rs`, `parser.rs`, `expr.rs`, `exec.rs`, `exec/describe.rs`, `ddl.rs`, `routine.rs`, `plpgsql.rs`, `system.rs`):** `CREATE DOMAIN ... [AS] typ [COLLATE ...] [DEFAULT ...] [CONSTRAINT nazwa] [NOT NULL | NULL | CHECK (VALUE ...)]`, `ALTER DOMAIN` (`SET/DROP DEFAULT`, `SET/DROP NOT NULL`, `ADD [CONSTRAINT] CHECK [NOT VALID]`, `VALIDATE CONSTRAINT`, `DROP CONSTRAINT [IF EXISTS]`, `RENAME CONSTRAINT`, `RENAME TO`, `SET SCHEMA`), `DROP DOMAIN [IF EXISTS] [CASCADE | RESTRICT]` (oraz `ALTER/DROP TYPE` na domenach, `DROP SCHEMA` i `ALTER SCHEMA RENAME`). `Bound::DomainCheck` wiąże `VALUE` jako syntetyczną kolumnę `0` (nie dotykaną przez `children_mut`/`columns`). `exec.rs` sprawdza domeny w `default_expr`, `bind_checks`/`check_row_slice`/`Checks::check_domains` (w tym `ddl::rebuild`), `shared_insert`, `direct_insert_row` i wyłącza `patch` dla tabel z kolumnami domenowymi. `routine::implicit` rozpakowuje domeny (przy zachowaniu pierwszeństwa dokładnego dopasowania); PL/pgSQL stosuje `DEFAULT` i `NOT NULL` domeny przy wejściu do bloku. `information_schema` zyskało `domains`, `domain_constraints` i `column_domain_usage`; `columns` ma 35 kolumn (`domain_catalog`/`domain_schema`/`domain_name`, typ bazowy w `data_type`/`udt_*`); `check_constraints` zawiera też `CHECK` domen.
- **FFI, JDBC, Flyway:** `ffi/src/wire.rs` rozpakowuje `storage_type()` w `data_type_with` i `elem_kind` (bez podbijania protokołu 24). `JadeiteDatabaseMetaData`: `COLUMNS` zwraca `TYPE_NAME = COALESCE(domain_name, udt_name)` i `SOURCE_DATA_TYPE` przy zachowaniu `DATA_TYPE` jako bazowego typu JDBC; `getUDTs` obsługuje `Types.DISTINCT` (`2001`). `JadeiteConnection.createArrayOf` rozpoznaje domeny (tag `30`). `JadeiteSchema` (Flyway) sprawdza i czyści domeny przed enumami.
- **Testy i sonda PG:** `core/tests/domains.rs`, domeny w `core/tests/corruption.rs`, `DriverTest.domainTypesMetadataAndArrays`, `ServerTest.domainsOverTcp`, `FlywayTest.domainsMigrateAndClean`, `LiquibaseTest.domainTypeMigration` (`liquibase/domains.xml`), sonda `core/tests/data/postgres/domains.sql` (`-- mode: statements`). Pierwszy przebieg PG 19 (3 745/3 755) wykazał 3 różnice: `enum_first`/`enum_last`/`enum_range` nie przyjmują domeny nad enumem bez rzutowania (`42883`, naprawione w `expr.rs`), `information_schema.{domains,columns}` rozpakowują domenę o jeden poziom przez `d.base_type` (a `domains` zwraca np. `integer[]` dla tablic `pg_catalog`, naprawione w `system.rs`), oraz PG 19 odrzuca `ALTER DOMAIN` błędem `0A000` przy kolumnie `posint[]` – `d_arrs` przeniesione po `ALTER DOMAIN posint SET NOT NULL` (Jadeite nadal waliduje `posint[]`). Odświeżony `domains.expected` (92 instrukcje) przechodzi w pełni: **3 755/3 755** (0 różnic z PG 19).

## 22c: tabele tymczasowe (22 grudnia 2026)

`CREATE [LOCAL | GLOBAL] TEMP TABLE ... [ON COMMIT PRESERVE ROWS | DELETE ROWS | DROP]`, `CREATE [OR REPLACE] TEMP VIEW`, `CREATE TEMP SEQUENCE`. Format 26 i protokół 24 bez nowego numeru.

- **Pomysł (jak w PostgreSQL):** obiekty tymczasowe to zwykłe obiekty katalogu w ukrytym schemacie `pg_temp_N`, po jednym na sesję (N z licznika procesu). Dzięki temu indeksy, klucze obce, savepointy, rollback i odczyt ze snapshotu działają bez osobnego kodu. Odrzucona alternatywa: osobna baza w pamięci na sesję – jedna instrukcja musiałaby wtedy zatwierdzać dwie bazy naraz.
- **Widoczność:** `Settings::search_path` daje ścieżkę ze schematem tymczasowym dopiero, gdy sesja coś w nim ma, więc pozostałe sesje dalej dzielą pamięć planów. Cudze obiekty: `0A000` z tekstu instrukcji (`check_foreign`), ukryte w `information_schema`, `indexes()` i `search_path`.
- **Koniec transakcji (`temp::finish`):** po odłożonych sprawdzeniach, przed zapisem do WAL: `DELETE ROWS` (bez wyzwalaczy), `DROP ... CASCADE`, a pusty schemat znika. Działa w autocommit, `Transaction::commit` i `COMMIT` w PL/pgSQL.
- **Koniec sesji:** nazwa schematu trafia na listę (`Graves`); sprząta od razu, gdy pisarz jest wolny, inaczej następny pisarz. Po awarii i w kopii zapasowej robi to otwarcie bazy.
- **Pułapki:** `CREATE VIEW` planuje teraz zapytanie przed wyborem schematu, bo widok na tabeli tymczasowej sam staje się tymczasowy; usuwanie sekwencji tymczasowej nie może zdjąć `DEFAULT nextval('s')` ze zwykłej tabeli, gdy obie sekwencje mają tę samą nazwę; w `ffi` pole `Conn.db` musi być ostatnie (sesja kończy się przed bazą).
- **JDBC:** `getTables`/`getTableTypes` jak w pgjdbc (`TEMPORARY TABLE`, `TEMPORARY VIEW`).
- **Testy:** `core/tests/temp_tables.rs`, `temporary_tables_are_atomic_at_every_check` (przerwanie w każdym momencie), `TemporaryTableTest` (plik, `mem:`, TCP), sonda `temp_tables.sql`.
- **Pomiar (5 naprzemiennych przebiegów, baza w pamięci, stara → nowa wersja):** odczyt po kluczu 1,60 → 1,63 mln/s, JOIN 387 → 395 tys./s, UPDATE 485 → 480 tys./s, INSERT + DELETE 210 → 205 tys./s (szum). Otwarcie sesji z jednym odczytem 1,52 → 1,14 mln/s (+0,2 µs na sesję). `CREATE` + `DROP` tabeli tymczasowej: 92 tys. par/s.

## 22d: kolumny generowane (22 grudnia 2026)

`GENERATED ALWAYS AS (wyrażenie) STORED`, `ALTER COLUMN ... SET EXPRESSION AS (...)`, `DROP EXPRESSION [IF EXISTS]`. Format 26 (jeszcze niewydany) dostał flagę kolumny `64`; protokół 24 bez zmian.

- **Pomysł (jak `pg_attrdef` w PostgreSQL):** wyrażenie leży tam, gdzie DEFAULT, a flaga mówi, że to kolumna generowana. Dzięki temu zmiana nazwy typu i szukanie zależności działały prawie bez nowego kodu.
- **Liczenie (`exec::Generated`):** z gotowego wiersza, po wyzwalaczach `BEFORE`, we wszystkich drogach: INSERT (także z pamięci planów i wsad), UPDATE, `ON CONFLICT`, MERGE, kaskady kluczy obcych, przepisanie tabeli. UPDATE liczy tylko kolumny zależne od zmienianych. Droga `patch` jest wyłączona, gdy zmieniana kolumna ma zależne generowane.
- **Zmieniane kolumny (`Table::add_generated`):** lista jest uzupełniana o zależne generowane, więc indeksy, klucze obce i `UPDATE OF` reagują na zmianę kolumny podstawowej.
- **Zależności:** usunięcie kolumny, funkcji, typu albo sortowania użytego w wyrażeniu wymaga CASCADE i usuwa całą kolumnę generowaną.
- **Błąd z 22a znaleziony przy okazji:** CHECK, DEFAULT, WHEN i domeny szukały funkcji i typów według `search_path` sesji, więc zapis do `app.t` z sesji z domyślną ścieżką dawał 42883. Teraz najpierw schemat obiektu i `public` (`expr::stored_path`).
- **Testy:** `core/tests/generated_columns.rs` (w tym 1200 losowych zmian wszystkimi drogami), `corruption.rs`, `statements_are_atomic_at_every_check`, `DriverTest.generatedColumns`, `@GeneratedColumn` w `spring-test` (Hibernate 7 i 6.6, Flyway, Liquibase), sonda `generated.sql` (PG 19: 3 902/3 902, bez różnic za pierwszym razem).
- **Pomiar (5 naprzemiennych przebiegów, baza w pamięci, tabela bez kolumn generowanych, mediany stara → nowa, tys./s):** INSERT 4529 → 4524, INSERT z DEFAULT 1082 → 1069, UPDATE po kluczu 1151 → 1137, INSERT ... SELECT 2980 → 3116 (szum).

## 22e: komentarze (22 grudnia 2026)

`COMMENT ON` dla tabel, kolumn, widoków, indeksów, sekwencji, ograniczeń (także domen), wyzwalaczy, funkcji, procedur, schematów, typów, domen i sortowań. Format 26 (jeszcze niewydany) i protokół 24 bez nowego numeru.

- **Pomysł (inny niż `pg_description` w PostgreSQL):** komentarz leży w opisie swojego obiektu, a nie w osobnej tabeli. Zmiana nazwy, schematu i usunięcie obiektu działają wtedy bez dodatkowego kodu, a osieroconych komentarzy być nie może.
- **Odczyt:** ukryta tabela `information_schema.comments` widoczna tylko dla zapytań sterownika; `DatabaseMetaData` dołącza ją jako `REMARKS` (tabele, kolumny, funkcje, procedury, typy). `obj_description` nie ma, bo wymaga `pg_catalog` i typu `regclass`.
- **Liquibase 5:** `setTableRemarks` działa tam tylko dla klasy `PostgresDatabase` (kolumny i widoki dla całej rodziny), a `createTable` pomijał `remarks` tabeli bez ostrzeżenia. Dodany `JadeiteTableRemarksGenerator`.
- **Błąd z 22a znaleziony przy okazji:** pamięć schematu trzymała cały opis sekwencji pod jej numerem, więc po `SET SCHEMA` albo zmianie nazwy schematu `DROP SEQUENCE` i `DROP SCHEMA CASCADE` zostawiały sekwencję w pliku. Teraz wspólny jest tylko licznik (`moved_sequence_is_dropped_and_altered_where_it_is`).
- **Testy:** `core/tests/comments.rs`, `corruption.rs`, `statements_are_atomic_at_every_check`, `DriverTest.comments`, `LiquibaseTest`, `FlywayTest`, `@Comment` w `spring-test` (Hibernate, Flyway i Liquibase dają to samo), sonda `comments.sql` (PG 19: 4 010/4 010, bez różnic za pierwszym razem).

## 22f: `EXPLAIN ANALYZE`, `MERGE` po kluczu, indeksy częściowe (22 grudnia 2026)

Format 26 i protokół 24 bez zmian.

- **`EXPLAIN` dla zmian danych:** opis powstaje w `exec/describe.rs`, tą samą drogą co opis parametrów dla JDBC, więc nie potrzebuje pisarza i niczego nie wykonuje.
- **`EXPLAIN ANALYZE`:** instrukcja idzie zwykłą drogą, a `Recorder` w zmiennej wątku zbiera linie i pomiary według numeru węzła (`plan::new_ids`). Numer jest potrzebny, bo JOIN-y są układane od nowa przy każdym wykonaniu. Bez `EXPLAIN` zostaje jedno sprawdzenie flagi w `Cx`.
- **Wygląd jak w PostgreSQL 18:** średnie na jedno powtórzenie, `never executed`, `Rows Removed by Filter`. Dodatkowo `Tuples: inserted=.. updated=.. deleted=..` przy każdej zmianie danych i `Whole Table: cleared at once` dla `DELETE` bez `WHERE`.
- **`MERGE` po kluczu:** równości `cel = źródło` z `ON` dają po jednym wyszukaniu na każdy inny klucz ze źródła. Wybór: szacunek z kilku kluczy, a w trakcie licznik przeczytanych wierszy – gdy przekroczy koszt pełnego odczytu, `MERGE` wraca do niego.
- **Indeksy częściowe (`access::follows`):** `x > 10`, `x = 7`, `x IN (...)` i `BETWEEN` dowodzą `x > 5`. Dwie stałe są porównywane tylko, gdy wynik jest pewny także po zamianie na `double` (2^53 i 2^53 + 1 to dla `double` ta sama liczba).
- **Testy:** `core/tests/explain.rs`; w `differential.rs` każde losowe zapytanie idzie też przez `EXPLAIN` i `EXPLAIN ANALYZE` (to samo drzewo i liczba wierszy), co czwarta losowa zmiana jest wykonywana przez `EXPLAIN ANALYZE`, a `MERGE` po kluczu jest porównywany z pełnym odczytem;
  `statements_are_atomic_at_every_check`, `deepest_inputs_fit_on_a_small_stack`, `DriverTest.explainAnalyze`.
- **Pomiar `MERGE` (tabela 200 tys. wierszy w pamięci, najlepszy z 5):** źródło 1 wiersz 41,5 → 0,02 ms, 100 wierszy 40,7 → 0,12 ms, 10 tys. wierszy 49,2 → 10,8 ms.
- **Pomiar zwykłych zapytań (6 naprzemiennych przebiegów, mediany, czas stara → nowa):** `EXISTS` −0,2%, JOIN po kluczu −0,1%, `row_number()` +0,6%, odczyt przez indeks +1,6%, odczyt po kluczu +3,4%, `UNION` +4,0%, `ORDER BY ... DESC LIMIT` +5,2%.
  Pierwsza wersja spowalniała `generate_series` o 27%, bo kod pomiaru rozbił pętlę po wierszach na dwie funkcje. Dlatego pomiar jest w osobnych funkcjach `measured` (`#[cold]`), a `advance` ma `#[inline(always)]` – nie zmieniać bez pomiaru.

## 22g: drobne braki SQL i JDBC (23 grudnia 2026)

Format 26 (jeszcze niewydany) i protokół 24 bez nowego numeru.

- **Funkcje:** `stddev`/`variance` z odmianami, `md5`, `jsonb_set_lax`, `date + time`, `currval`, `lastval`, `version()`. `version()` daje `Jadeite 0.10.0`: nie udajemy PostgreSQL, więc narzędzie, które szuka tam numeru wersji PostgreSQL, go nie znajdzie.
- **`DISTINCT ON`:** klucze grupy stają się początkiem sortowania, więc wystarczy zostawić pierwszy wiersz z każdej grupy i pamiętać tylko ostatni klucz.
- **`CREATE TABLE AS`:** typy i sortowania kolumn z planu zapytania; wiersze policzone przed utworzeniem tabeli. Stary test `sees_transaction_and_schema_changes` zakładał, że ta instrukcja nie działa.
- **`PRIMARY KEY DEFERRABLE`:** indeks jak UNIQUE DEFERRABLE ze znacznikiem „klucz główny” w opisie tabeli, bo zwykły klucz jest ułożeniem samej tabeli.
- **`CREATE EXTENSION`:** `vector` i `plpgsql` są wbudowane, więc instrukcja nic nie robi; pozostałe → 0A000.
- **JDBC:** nazwy parametrów (`CallArguments`) są czytane z katalogu dopiero przy pierwszym użyciu nazwy; warianty o tej samej liczbie argumentów, w których nazwa stoi w innym miejscu → 42725. Przewijany wynik wczytuje wszystkie wiersze do pamięci.
- **Liquibase:** `createProcedure` działał od razu, brakowało tylko testu; `createTrigger` jest tylko w płatnej wersji.
- **Testy:** `core/tests/small_features.rs`, `DISTINCT ON` w `differential.rs`, `CREATE TABLE AS` i klucz odkładany w `statements_are_atomic_at_every_check`, `DriverTest.namedCallParameters` i `scrollableResults`, `ServerTest`, `LiquibaseTest.proceduresAndTriggers`, sondy `misc.sql` i `tables.sql`.
- **Pomiar zwykłych zapytań (5 naprzemiennych przebiegów, mediany, czas stara → nowa):** odczyt po kluczu +3,8%, przez indeks −5,4%, `ORDER BY ... DESC LIMIT` −4,8%, skan −7,1%, `generate_series` −1,8%, `DISTINCT` +3,0%, `GROUP BY` −3,1%, JOIN −0,7%, UPDATE +0,1% (w granicach szumu).
- **Sondy na PG 19:** 4 165/4 165 po czterech poprawkach: `date - time` i `timestamp ± time` działają (`time` staje się interwałem), `time + time` → 42725, `DISTINCT ON` z funkcją zwracającą wiersze i ORDER BY wybiera wiersze przed jej policzeniem,
  a `ADD PRIMARY KEY ... DEFERRABLE` zgłasza powtórzenia przed NULL-ami.

## 22h: próby z kolejnymi stosami Java (23 grudnia 2026)

Próby leżą poza repozytorium, w `~/jadeite-trials/stacks`. Wspólny schemat (`schema.sql`): dwa schematy, enum, domena, kolumna generowana, komentarze, wyzwalacze PL/pgSQL, funkcje i procedura. Format 26 i protokół 24 bez zmian.

| Stos | Wynik |
|---|---|
| Spring Data JDBC 4.2 (Boot 4.2) | nie wstawał („Cannot determine a dialect”); po dodaniu `JadeiteDialectProvider` wszystkie próby przechodzą |
| Quarkus 4.0 (Hibernate 8.0 CR) i 3.40 (Hibernate 7) | dialekt nie ładował się w Hibernate 8; po poprawce działa, wymaga `version-check.enabled=false` |
| Micronaut Data 5.2 | `saveAll` padał przez klucze wsadu; po poprawce działa |
| Jdbi 3.56 | działa; klucze z `prepareBatch` jak wyżej |
| jOOQ 3.21, dialekt POSTGRES | działa poza `WITH TIES`, `WITHIN GROUP`, `ROLLUP`, `row(...)` w liście SELECT i `meta()` (`pg_catalog`); generator z własną klasą `JadeiteDatabase`, patrz niżej |
| Pagila (schemat z `pg_dump`) | nie wczytuje się w całości, patrz niżej |

- **Błąd: klucze generowane z wsadu.** `executeBatch` oddawał tylko klucze ostatniego wiersza, bo każda następna instrukcja zamykała poprzedni wynik. `runBatch` zbiera je teraz w jeden wynik.
- **Kilka instrukcji w jednym wywołaniu** (`JadeiteStatement.runAll`): tekst dzieli sterownik (`SqlText.split`), bo rdzeń wykonuje zawsze jedną. W autocommit wspólna transakcja, jak w PostgreSQL. Wyniki są w pamięci, bo następna instrukcja
  mogłaby zmienić to, co pierwsza jeszcze czyta.
- **Hibernate 8** przeniósł `SqlAppender` do innego pakietu, a stoi on w sygnaturze `JdbcLiteralFormatter`. Dlatego `DurationJdbcType` tworzy formater przez `Proxy`. W testach repozytorium Hibernate 8 nie ma, bo nie jest jeszcze wydany.
- **Pagila:** dodane `'s'::regclass` w funkcjach sekwencji i `uuidv7()`. Zostają: partycje, `GIST`, kolumny `VIRTUAL`, `CREATE AGGREGATE`, `OPERATOR(pg_catalog.+)`, `REVOKE`, typy i klasy operatorów pgvector z nazwą schematu
  oraz ustawienia z początku zrzutu (`SET statement_timeout`, `client_encoding`, `check_function_bodies`...).
- **Generator jOOQ** (`jdbc/driver`, pakiet `jooq`): `JDBCDatabase` dawał `Object` dla `bigint` i `text` i pomijał enumy, sekwencje oraz funkcje, a `PostgresDatabase` czyta `pg_catalog`. Własna klasa bierze schemat z `information_schema`,
  a komentarze, widoki zmaterializowane i indeksy z metadanych JDBC. Listy oddawane jOOQ muszą być modyfikowalne, a `JadeiteRoutine` dziedziczy po `PostgresRoutineDefinition`, bo tylko po niej generator poznaje procedurę.
  Klasy wygenerowane ze schematu próbnego się kompilują i działają (24 z 25 prób; zapis do `bit(n)` odpada, bo jOOQ wiąże go jako tekst).
- **Testy:** `DriverTest.batchesReturnKeysOfEveryRow`, `severalStatementsInOneText`, `SpringDataTest`, `JooqGeneratorTest`, `small_features.rs::uuid_versions_and_regclass_names`.

## 22i: fuzzing i testy deterministyczne (23 grudnia 2026)

Trzy nowe rodzaje testów, bez nowych zależności, formatu i protokołu.

**1. Testy deterministyczne** (`sync.rs`, `sched_tests.rs`). Zwykły test z wieloma wątkami za każdym razem przebiega inaczej, więc rzadkiego błędu nie da się powtórzyć. Tu działa zawsze jeden wątek, a o tym, który ruszy następny, decyduje generator losowy przy każdej blokadzie,
liczniku i operacji na (symulowanym) dysku. Ziarno, które wykryło błąd, odtwarza go dokładnie. Zegar też jest udawany, więc czekanie nic nie trwa. Skuteczność sprawdzona pięcioma celowo wprowadzonymi błędami: wykryte wszystkie, najtrudniejszy po ok. 1000 przebiegów (stąd domyślnie 1500).

**2. Psucie tekstu** (`tests/fuzz.rs`). Instrukcje z naszych testów i plików zgodności są losowo psute i wykonywane. Test pilnuje: braku paniki, reakcji na przerwanie, poprawnej pozycji błędu, zgodności opisu kolumn z wynikiem, tego samego wyniku przez widok i całości bazy po serii.
Ponad milion instrukcji bez błędu po poprawkach.

**3. Psucie plików** (`fuzz_tests.rs`). WAL, nagłówek, blok klucza i segmenty archiwum, zwykłe i zaszyfrowane; surowo oraz z sumą kontrolną policzoną od nowa (wtedy treść wygląda na poprawną).

Znalezione i poprawione błędy silnika:
- **Widoczność commitów** (też w wydanych wersjach): przy kilku piszących wątkach w trybie `Full` commit mógł wrócić chwilę przed tym, jak jego zmiany stały się widoczne, a dwóch czytelników mogło zobaczyć dwa commity w różnej kolejności. `set_visible` bierze teraz wszystkie części stanu naraz,
  a `mark_durable` trzyma `sync_state` do końca publikacji.
- **Numer strony z uszkodzonego WAL-a** (też w wydanych wersjach): strona nr 2^40 z poprawną sumą robiła z bazy rzadki plik o deklarowanej wielkości petabajtów, przy otwarciu i przy `restore`. Nowe strony są zawsze dopisywane za końcem i każda ma ramkę, więc numer ponad
  „rozmiar pliku + liczba ramek” jest odrzucany. Liczniki ponad `i64::MAX` dają `Corruption`.
- **Nazwy w zapisanych wyrażeniach** (tylko nowości 0.10.0): indeks z funkcją z trzeciego schematu czynił tabelę nieczytelną, a `SET SCHEMA` i zmiana nazwy schematu lub typu psuły CHECK, DEFAULT, indeksy i wyzwalacze. Teraz schemat jest dopisywany przy tworzeniu, a zmiany nazw poprawiają wszystkie
  teksty (`names.rs`). Test `stored_expressions_survive_moving_what_they_use` sprawdza 14 miejsc × 12 zmian × 3 ścieżki.
- `check_integrity` zgłaszał fałszywy błąd warunku `WHEN` w tabelach poza `public`.

Uwaga na przyszłość: test psujący tekst potrafi ułożyć `BACKUP TO 'x'`, więc jego sesja ma katalog kopii ustawiony na nieistniejący (`confine_to`); wcześniej zostawiał pliki w `core/`.

## 22j: audyt, próba przejścia z 0.9.0 i przygotowanie wydania 0.10.0 (23 grudnia 2026)

**Znalezione i poprawione błędy** (oba z niewydanego 0.10.0 albo starsze, z testami regresji):
- `ALTER TYPE ... RENAME VALUE` nie poprawiało etykiety w zapisanych wyrażeniach (`DEFAULT`, `CHECK`, indeksy, `WHEN`, domeny, kolumny generowane), więc tabeli nie dało się potem otworzyć. Teraz teksty przepisuje
  `labels::renamed` w tej samej transakcji. Test `renamed_label_in_stored_expressions` (`tests/enums.rs`).
- Funkcje i klasy operatorów ze schematem (`public.lower(x)`, `public.vector_l2_ops`) nie działały w `CREATE INDEX` i `ON CONFLICT`. Test `qualified_functions_and_operator_classes_in_indexes` (`tests/schemas.rs`).
- Przegląd kodu JDBC i `ffi` nie znalazł innych błędów.

**Próba przejścia z 0.9.0** (JAR z Maven Central → nowy JAR; baza zwykła i zaszyfrowana, także z WAL-em bez checkpointu): wszystkie 1311 linii wyników takie same. Na starym pliku działają nowe funkcje, `REINDEX`, `VACUUM`
i odtwarzanie do punktu, numeru i ostatniej transakcji. Wersja 0.9.0 odrzuca plik w formacie 26 czytelnym błędem (`XX001 unsupported format version 26`), a niezgodne wersje serwera i sterownika dają `08001` w obie strony.

**Szybkość.** Porównanie z 0.9.0 pokazało, że schematy, `ENUM` i domeny spowolniły każdą instrukcję. Przyczyny i poprawki:
- szukanie tabeli tworzyło nowy klucz `(schemat, nazwa)`, czyli dwie alokacje na instrukcję → `catalog::NamePair` pyta mapę bez kopiowania, a skrót liczy krótkie FNV-1a;
- typy użytkownika były wczytywane dwa razy, a zmienne wątku ustawiane nawet bez typów → jedno `type_maps` i znacznik `USED`;
- `type_maps` brało wspólną blokadę `known`, co dławiło odczyty z 8 wątków → licznik `Objects::no_types_version` (baza bez typów nie dotyka blokady).
Wyniki i to, czego nie udało się odzyskać: `benchmarks.md`, sekcja 22j.

**Zależności:** `cipher` 0.5.3, reszta bez nowszych wersji; `cargo audit` bez uwag, `THIRD-PARTY-NOTICES` odświeżone.

## Audyt całego programu przed 0.10.0 (23 grudnia 2026)

Prośba właściciela: sprawdzić całość, nie tylko nowości, i dopisać testy. Osobnego audytu wersji 0.7–0.9 nie było, bo cały ich kod jest w obecnej. Format 26 i protokół 24 bez zmian.

**Nowe testy** (szukały błędów i zostają na stałe):
- `core/tests/schema_changes.rs`: losowe zmiany schematu na obiektach, które używają się nawzajem. Po każdej instrukcji wszystko musi dać się odczytać i zapisać, a nieudana niczego nie zmienia. Ten test znalazł najwięcej.
- `core/tests/logic.rs`: prawa logiki SQL na losowych zapytaniach (np. wiersze z `p`, `NOT p` i `p IS NULL` to razem wszystkie). Widzi błędy wspólne dla obu dróg, które porównuje `differential.rs`.
- `core/src/panic_tests.rs`: panika w środku instrukcji.
- `core/tests/audit.rs` i `AuditTest.java`: po jednym teście na znaleziony rodzaj błędu.
- `data/postgres/{queries,plpgsql,ddl,dependencies,format_numbers}.sql`: ok. 600 nowych prób porównywanych z PostgreSQL 19.

**Znalezione i poprawione, w skrócie:**
- *Zapisane wyrażenia i zależności* (prawie wszystko w nowościach 0.10.0): przeniesienie, zmiana nazwy albo usunięcie sortowania, schematu, domeny, funkcji lub sekwencji używanej w cudzym opisie mogło uczynić tabelę albo całą bazę nieczytelną. Opisy odwołują się do siebie nawzajem, więc
  wszystkie trzeba przeczytać, zanim ruszy się pierwszy. Zależności liczy teraz jedno miejsce, `names::dependents`.
- *`ALTER SCHEMA ... RENAME` a domena z `CHECK` wołającym funkcję*: `CatalogCollations` nie przełączało ścieżki nazw i bazy nie dało się otworzyć (ziarno 85).
- *Zaostrzenie domeny używanej w indeksie*: wpisu dla starego wiersza nie dało się już policzyć, więc wiersza nie można było usunąć (ziarno 50172). Takie indeksy powstają teraz od nowa (`routine::rebuild_domain_indexes`) i błąd jest od razu.
  Świadoma różnica: PostgreSQL to przyjmuje, bo przy usuwaniu nie liczy wyrażenia ponownie.
- *Panika w środku instrukcji*: warstwa JDBC ją łapie, ale transakcję dało się potem zatwierdzić ze zmianami do połowy. `Transaction::sql` i `run` ustawiają `failed` przed pracą i zdejmują po niej.
- *Funkcja użytkownika w `CHECK` domeny*: rzutowanie stałej wyglądało na stałą, więc funkcja była liczona przy wyborze indeksu i kończyło się paniką `RefCell`.
- *`to_char` liczb* napisane od nowa (`format/number.rs`), bo pojedyncze poprawki się nie sumowały.
- *JDBC i serwer*: klucze obce o tej samej nazwie mieszały się w metadanych, `isValid` i `setNetworkTimeout` nie działały po TCP, a przejściowy błąd `accept` kończył nasłuch. Pełna lista jest w `CHANGELOG.md`.

**Porównanie z PostgreSQL 19** (609 nowych prób z CI): 17 różnic. Siedem było naszych i są poprawione: `CASCADE` przy wartości domyślnej domeny usuwa całą domenę (z kolumnami), `VALUE` w `CHECK` domeny ma sortowanie typu bazowego, a nie jej własne, `to_char` zna `C`, przyjmuje `RN9`
i odrzuca `B` z `EEEE`, `LIKE` z samotnym ukośnikiem na końcu nie zawsze jest błędem, `jsonb_build_object(NULL, ...)` ma kod 22023. Reszta to znane braki (`*.differences` z powodami) i dwie próby `vector` w bazie bez rozszerzenia, które usunęliśmy. Przy okazji: usunięcie domeny razem z sekwencją może zabrać kolumny
także tabeli, którą instrukcja właśnie zmienia, więc `drop_owned_sequence` i `drop_tables` czytają potem jej opis od nowa.

**Sprawdzenia:** 601 testów Rusta w debug i release, clippy na trzech systemach, trzy zestawy Mavena (Spring Boot 4, 3 i 2.7; sterownik 180 testów), 1800 losowych rund zmian schematu z sześciu ziaren po ostatniej poprawce. Szybkość bez zmian (20 pomiarów SQL, stara i nowa wersja naprzemiennie
po 5 razy, różnice w granicach szumu).

**Znane drobiazgi, świadomie zostawione:** `prepareCall` nie przyjmuje kilku instrukcji w jednym tekście, hasło podane w `--password` widać na liście procesów, `LocalDateTime` w tablicy `timestamptz` jest brane jako UTC, a generator jOOQ bierze jeden z dwóch warunków CHECK o tej samej nazwie w różnych tabelach.

## 23a: szybsze `UPDATE ... FROM`, `DELETE ... USING` i `INSERT` (23 grudnia 2026)

- **Łączenie po wartości.** Cztery kopie podwójnej pętli (`update` i `delete`, z wyzwalaczami i bez) zastąpiło jedno `exec::Pairs`, z którego korzysta też `MERGE`. Wiersze źródła trafiają do tablicy skrótów według wartości z równości, a gdy źródło jest małe, wiersze celu są szukane po kluczu
  (`Target::paired`). Warunek dotyczący tylko źródła idzie do jego zapytania: może użyć indeksu, a `FROM a, b WHERE a.x = b.x` nie liczy już wszystkich par.
- **Błąd w `MERGE` od 0.6.0**, znaleziony pierwszym testem: `ON t.id = s.n` przy `int` i `numeric` nie łączyło równych liczb, bo tablica skrótów używała zapisu klucza, a ten zależy od typu. Teraz używa `bucket`, jak JOIN.
- **Przerywanie.** Pętla po parach nie wołała `interrupt::check()`, więc `cancel` i limit czasu nie działały w jej trakcie.
- **Plan `INSERT` z pamięci** obejmuje pominięte kolumny z `DEFAULT` i `IDENTITY`, słowo `DEFAULT` i `RETURNING`. Wcześniej taki `INSERT` był wiązany od nowa za każdym razem, a to najczęstszy zapis z Hibernate. `now()` w `DEFAULT`, funkcja użytkownika i wyzwalacz idą nadal zwykłą drogą.
- **5% z 0.10.0:** strata jest rozłożona na dziesiątki miejsc po ułamku procenta (profile 0.9.0 i bieżący obok siebie), więc nie ma czego poprawić w jednym miejscu. Zmierzone LTO odzyskuje większość (`docs/benchmarks.md`); decyzja należy do właściciela.
- Testy: `join_changes.rs` (losowe łączenia wobec `NOT (a <> b)`, które wymusza sprawdzenie każdej pary; wszystkie pary typów liczb, tekstów i dat), `insert_plans.rs` (ten sam ciąg instrukcji w bazie, która nie może użyć planu z pamięci; zmiany schematu między rundami).

## 23b: brakujące funkcje i blokady doradcze (23 grudnia 2026)

- **Tabela funkcji (`sql/builtin.rs`).** Dotąd każda funkcja miała własny kod wybierający wariant po typach argumentów. Nowe są wierszami tabeli (nazwa, typy, wynik), a wariant wybiera to samo `routine::narrow` co przy funkcjach użytkownika, czyli reguły PostgreSQL. Nazwy z tabeli nie są zajęte:
  własna `factorial(text)` działa dalej, a przy konflikcie wygrywa wariant lepiej pasujący.
- **Reguła wyboru wariantu** miała lukę: gdy wszystkie znane argumenty są jednego typu, literał bez typu też go dostaje, a zostają warianty, które taki typ przyjmą. Znalezione na `(date, NULL) OVERLAPS (date, date)`; poprawione też dla funkcji użytkownika.
- **`random()` po `setseed`** ma ten sam algorytm i ziarno co PostgreSQL (xoroshiro128**), stan w sesji. Bez `setseed` losowość jest z systemu, jak dotąd.
- **`to_number`** idzie po wzorcu znak po znaku jak PostgreSQL, z jego dziwactwami (litera we wzorcu przeskakuje dowolny znak tekstu).
- **Regresja (`corr`, `regr_*`)** liczona metodą Youngsa–Cramera w jednym przejściu; gdy wszystkie `x` albo `y` są równe, odchylenie to dokładnie 0, nie błąd zaokrągleń.
- **Blokady doradcze (`advisory.rs`)** leżą w pamięci bazy, a właścicielem jest sesja. Blokady `_xact_` kończą się z transakcją, a w autocommit z instrukcją; przy wyniku czytanym porcjami dopiero z ostatnim wierszem. Wynik czytany w środku funkcji nie kończy instrukcji, bo inaczej blokada znikałaby przed zapisem.
  `ROLLBACK TO` i blok `EXCEPTION` zwalniają blokady transakcji założone po nich, `COMMIT` w procedurze wszystkie.
- **Znalezione testami:** przepełnienie w `date_bin` przy skrajnych datach (test skrajnych wartości dla każdego wiersza tabeli) i `statement_timestamp()`, które dawało się włożyć do indeksu.
- **Zależności:** `sha2` (ta sama rodzina co `argon2` i `aes-gcm`) i `icu_normalizer` (był już pośrednio przez `icu_collator`). Biblioteka: 11,35 → 11,69 MB, a z LTO 8,4 MB.
- **LTO w CI** tylko dla bibliotek w zadaniu `native`. Sprawdzone lokalnie: trzy zestawy Mavena przeszły na bibliotece zbudowanej z tymi ustawieniami.

## 23c: raporty (24 grudnia 2026)

- **`ROLLUP`, `CUBE`, `GROUPING SETS`.** Parser zapisuje wszystkie wyrażenia w zwykłej liście `Select::group`, a układ zestawów osobno (`Grouping`), więc kod przeglądający zapytania (typy, sortowania, zależności) nie wymagał zmian. Planer rozwija układ do listy zestawów (`grouping_sets`, najwyżej 4096, `CUBE` do 12 elementów,
  jak w PostgreSQL), a `Query::group_by_sets` liczy wszystkie w jednym przejściu po wierszach. Klucz spoza zestawu jest NULL-em. Jeden zestaw idzie starą drogą, więc zwykłe grupowanie nie zwolniło.
- **`GROUPING(...)`** jest kolumną obok agregatów, bo jej wartość zależy tylko od zestawu. Samego `GROUP BY ALL` (bez listy) PostgreSQL 19 nie ma: było u nas przez pomyłkę, sonda w CI to wykryła i forma została usunięta.
- **Kolumny zależne od klucza głównego** wolno pominąć w GROUP BY tylko, gdy klucz jest w każdym zestawie.
- **`WITHIN GROUP` (`orderedset.rs`).** Argument w nawiasie (np. `0.5`) jest liczony raz na grupę, na wierszu z kluczami, tak jak HAVING. Dlatego może użyć kolumny z GROUP BY i przy zestawach widzi NULL. Nazwy `mode`, `percentile_cont` i `percentile_disc` nie są zajęte: własna funkcja `mode(int)` sprzed 0.11.0 działa dalej.
- **Stała jako klucz** (`SELECT 5, count(*) + 5 ... GROUP BY ROLLUP (1)`): NULL-em w podsumowaniu jest tylko cała kolumna, a `5` wewnątrz wyrażenia zostaje sobą (wykryte w CI).
- **`WITH TIES`**: po ostatnim wierszu z limitu zapytanie czyta dalej, dopóki wartości z ORDER BY są takie same. Sortowanie nie może wtedy obciąć wierszy do LIMIT-u.
- **`EXCLUDE`**: ramka ma dziurę w środku, więc agregat jest liczony dla każdego wiersza od nowa, jak w PostgreSQL (duża partycja z ramką na całość = koszt kwadratowy).
- **Okna oparte na innych** są składane przed wiązaniem (`window::inherited`), a reszta kodu widzi zwykłe okno.
- Testy: `tests/reports.rs` porównuje losowe zestawy z osobnymi `GROUP BY`, `EXCLUDE` z modelem w Ruście, `WITH TIES` z `rank()`, percentyle z `cume_dist()`; nowe rodzaje zapytań w `differential.rs`; `reportsInHql` w teście Spring Boot; sondy zgodności `reports.sql`.

## 23d: zmiany danych i tabele (24 grudnia 2026)

Format pliku 27 (zgoda właściciela), protokół 24 bez zmian.

- **`RETURNING old.*/new.*`.** `old` i `new` to dwie dodatkowe kopie wiersza celu za zwykłymi kolumnami. Widać je tylko pod nazwą (`Binder::versions`), więc `RETURNING *` i sama nazwa kolumny działają jak dotąd. Przy INSERT `old` ma same NULL-e, przy DELETE `new`. Gdy tabela w instrukcji sama nazywa się `old` albo `new`,
  wygrywa ona, jak w PostgreSQL. W funkcji wyzwalacza `old.x` jest dwuznaczne (42702, tak samo w PostgreSQL): trzeba `RETURNING WITH (OLD AS o)`. Instrukcje bez `old`/`new` nie kopiują nic więcej.
- **`SET (a, b) = ...`.** Lista wartości jest w parserze rozkładana na zwykłe przypisania. Podzapytanie jest liczone raz na zmieniany wiersz (niezależne od wiersza: raz na instrukcję), a przypisania biorą z niego kolumny (`SubqueryKind::Column`). UPDATE, `ON CONFLICT` i MERGE mają wspólne wiązanie (`bind_assignments`).
- **`CREATE TABLE (LIKE ...)` (`sql/like.rs`)** zamienia źródło na zwykły opis kolumn, ograniczeń i indeksów. Teksty wyrażeń dostają na nowo nazwy schematów (`names::reanchored`), bo kopia może leżeć w innym schemacie. `serial` w kopii używa sekwencji źródła, a IDENTITY dostaje własną.
- **`NULLS NOT DISTINCT` (`Index::nulls_equal`).** Wpis z NULL-em nie ma wtedy klucza wiersza na końcu, więc drugi taki sam jest powtórzeniem. Działa też z `DEFERRABLE` i `ON CONFLICT`.
- **Drobna składnia:** `BETWEEN SYMMETRIC` (bez indeksu), `TABLE nazwa`, liczby `0x1F`, `0o17`, `0b101`, `1_000`.
- **Znalezione testami:** nieskończona rekurencja przy zamianie na `numeric` tekstu z literą `x`, `o` albo `b` (`Numeric::from_str`), poprawiona, zanim trafiła do repozytorium.
- Testy: `tests/data_changes.rs` (model dla `NULLS NOT DISTINCT`, `old`/`new` wobec stanu tabeli, pliki w formacie 26 i 27), nowe rodzaje instrukcji w `differential.rs`, `schema_changes.rs` i teście przerwań; sondy zgodności `changes.sql`.

## 23e: wiersz jako wartość (24 grudnia 2026)

Format pliku bez zmian (wiersza nie można zapisać w kolumnie), protokół 25 (kolumna i element tablicy `record` = 29; wartość idzie jako tekst).

- **`Value::Record` i typ `record` (`sql/record.rs`).** Jeden typ dla wszystkich wierszy, a nazwy i typy pól (`Shape`) idą osobno, w tym samym miejscu co sortowanie tekstu (`Derivation::Fields`). Dzięki temu `Value`, `Bound` i zwykłe zapytania nie urosły, a kształt przechodzi przez podzapytania, WITH, agregaty i tablice:
  `(array_agg(t))[1].name` działa.
- **`(ROW(...)).pole` i `(t).pole`** są przy wiązaniu zamieniane na samo pole, więc działają na nich indeksy, a zapytanie czyta z tabeli tylko potrzebne kolumny.
- **Dwa rodzaje porównań**, jak w PostgreSQL: dwie krotki zapisane wprost porównuje się kolumnami (NULL daje NULL), a wiersze jako wartości w całości (NULL równy NULL).
- **Wiersz, którego nie ma:** tabela po stronie uzupełnianej NULL-ami daje NULL, a nie wiersz z samych NULL-i (`count(t)`, `t IS NULL`).
- **Funkcje z kilkoma kolumnami** w liście SELECT dają wiersz; `ROWS FROM` to kilka funkcji w jednym skanie, krótsza jest uzupełniana NULL-ami.
- **PL/pgSQL**: zmienna wierszowa jest wartością w każdym wyrażeniu, `RETURN`, `RETURN NEXT` i `:=` przyjmują wyrażenie dające wiersz, wyzwalacz może zwrócić `ROW(...)`.
- **Widoki** zapisują zależność od wszystkich kolumn wiersza. `RENAME COLUMN` nie umie poprawić `(q.r).nazwa`, więc odmawia (0A000), zamiast zepsuć widok.
- **Limit 24 poziomów** zagnieżdżenia: każdy poziom podwaja cudzysłowy w tekście, więc przy 100 poziomach samo wypisanie wartości zabrałoby całą pamięć. Znalezione przy pisaniu testu stosu.
- **Stary błąd znaleziony testem:** dwie kolumny o tej samej nazwie w podzapytaniu nie były zgłaszane jako niejednoznaczne, brana była pierwsza.
- Testy: `tests/records.rs`, Java `RecordTest`, nowe rodzaje zapytań w `differential.rs`, widoki i wyzwalacze z całym wierszem w `schema_changes.rs`, najgłębszy wiersz w teście stosu; sondy zgodności `records.sql`.
- **Porównanie z PostgreSQL 19:** 11 różnic w nowych sondach. Poprawione: alias po `(wiersz).*` jest pomijany (u nas był błąd), a `RETURN 5` i `r := 5` przy wierszu są błędem dopiero przy wykonaniu. Pozostałe sześć jest świadomych (`records.differences`): głównie napisy bez typu w wierszu, z którymi PostgreSQL sobie nie radzi.

## 23f: JSON ze standardu SQL (24 grudnia 2026)

Format pliku (27) i protokół (25) bez zmian.

- **Składnia (`sql/parser/json.rs`)** jest osobno, bo w nawiasach tych funkcji stoją słowa, a nie zwykłe argumenty. Każdy rodzaj funkcji ma własną funkcję parsera: razem zajmowały ponad 2 KB stosu na poziom i 98 zagnieżdżonych wywołań wywracało proces (znalazł to test stosu).
- **Wykonanie (`sql/sqljson.rs`)**: jeden węzeł `Bound::SqlJson` dla wszystkich funkcji. Wartość z dokumentu zamienia na typ SQL `Target` (typ i ewentualny warunek domeny), wspólny dla `RETURNING`, kolumn `JSON_TABLE`, `jsonb_to_record` i `jsonb_populate_record`.
- **Błędy dwojakie:** błąd danych (kody 22 i 23) wolno zastąpić przez `ON ERROR`, a twardy (brak zmiennej, przerwanie, uszkodzony plik) nigdy. `DEFAULT` jest liczony dopiero, gdy jest potrzebny.
- **`JSON_TABLE`** to jeden skan ze stosem poziomów: ścieżki obok siebie dają wiersze jedna po drugiej, a zagnieżdżone jak LEFT JOIN.
- **Rzutowanie na typ wiersza tabeli** (`ROW(...)::t`, `NULL::t`) daje zwykły `record`. Widok, który go używa, zależy od wszystkich kolumn tabeli.
- **Błędy znalezione testami losowymi**, część w wydanej 0.10.0: indeks na wyrażeniu z `ENUM` nie był budowany od nowa po zmianie etykiety; pozycje z tekstu warunku domeny psuły tekst widoku przy przenoszeniu funkcji; niejednoznaczny wariant funkcji był zgłaszany jako uszkodzony plik; `make_timestamptz` (23b, niewydane) panikowało przy strefie z literą spoza ASCII.
- Testy: `tests/sql_json.rs`, Java `SqlJsonTest`, nowe zapytania i indeksy w `differential.rs`, obiekty z JSON-em w `schema_changes.rs`, najgłębsze wejścia w teście stosu, dwa testy w `audit.rs`; sondy zgodności `sql_json.sql`.
- **Porównanie z PostgreSQL 19:** 6 różnic w nowych sondach. Poprawione: `JSON_ARRAY(SELECT ...)` bez wierszy daje `[]`, a ścieżka może mieć typ `text`. Cztery są świadome (`sql_json.differences`), jedna z nich to błąd samego PostgreSQL (`JSON_SERIALIZE(jsonb RETURNING varchar)`).

## 23g1: `COPY` (24 grudnia 2026)

Format pliku (27) i protokół (25) bez zmian.

- **Składnia (`sql/parser/copy.rs`)** ma nowy i stary zapis opcji oraz te same zakazy i kody błędów co PostgreSQL 19. Brakuje `FORMAT binary`, `PROGRAM` i kodowań innych niż UTF-8.
- **`COPY FROM` (`sql/exec/copy.rs`)** czyta źródło linia po linii i od razu zapisuje wiersze tą samą drogą co `INSERT` (wyzwalacze, kolumny generowane, CHECK, indeksy, klucze obce). `WHERE` działa przed wyzwalaczami, a numer `IDENTITY` zużywa też wiersz odrzucony, jak w PostgreSQL.
- **`COPY TO`** to zwykłe zapytanie, którego wiersze zamieniane są na tekst. Wynikiem `TO STDOUT` są dwie kolumny: `data bytea` (kawałki po ok. 64 KiB, zawsze całe wiersze) i `rows` (ile ich w kawałku).
  Dzięki temu nie trzeba było nic dodawać do protokołu, a `copyOut` działa też przez serwer. `FROM STDIN` bierze dane jako jedyny parametr `$1`, więc `copyIn` trzyma je w pamięci.
- **Pliki:** katalog serwera jest teraz w ustawieniach sesji (`Settings::directory`), bo `COPY` wykonuje się także w transakcji. Lokalnie istniejący plik jest zastępowany, jak w PostgreSQL, a na serwerze nigdy: klient z sieci mógłby zniszczyć cudzą bazę albo klucz TLS.
  Plików Jadeite (baza, WAL, archiwum) `COPY` nie czyta ani nie nadpisuje.
- **Błąd znaleziony testem losowym:** w CSV z `ESCAPE '\'` szybkie szukanie znaków specjalnych pomijało `\`, więc linia była ucinana w środku cudzysłowu.
- Testy: `tests/copy.rs` (w tym losowe teksty w obie strony i losowe bajty), Java `CopyTest` (w procesie i przez serwer), przerwanie `COPY` przy każdym sprawdzeniu w `interrupt.rs`; sondy zgodności `copy.sql`.
- **Porównanie z PostgreSQL 19:** wszystkie wyniki i dane takie same, 8 różnic tylko w kodach błędów opcji; poprawione, bez świadomych różnic.

## 23g2: składnia z plików `pg_dump` (24 grudnia 2026)

Numer formatu (27) i protokół (25) bez zmian. Opis tabeli ma wersję 12: na końcu lista ograniczeń `NOT VALID` (format 27 nie był jeszcze wydany).

- **Klauzule bez skutku** (`OWNER TO`, `TABLESPACE`, `fillfactor`, `CLUSTER ON`...) rozpoznaje parser i zapisuje przez `Parser::ignore`; ostrzeżenie wychodzi przy wykonaniu. Nazwy obiektów w nich są sprawdzane. To, co dotyczy uprawnień, zostaje błędem, bo ciche pominięcie udawałoby ochronę.
- **Ustawienia PostgreSQL** są w tabeli `settings::FIXED`: co u nas obowiązuje i co zrobić z inną wartością (ostrzec albo odmówić). `SHOW` pokazuje prawdę, a nie to, o co ktoś prosił.
- **Własne parametry** (`app.user`) i `set_config`/`current_setting` należą do sesji i cofają się z transakcją. Wyzwalacz może z nich odczytać, kto zmienia dane.
- **`OWNED BY`**: własność sekwencji leżała już w opisie kolumny (tak działa SERIAL), więc doszło tylko jej przenoszenie. Kolumna z własną sekwencją i bez zapisanego DEFAULT to SERIAL; „naprawdę bez wartości domyślnej” jest zapisane jako `NULL`.
- **`NOT VALID`**: pierwsza wersja nie zapisywała, które ograniczenia są niesprawdzone. Test losowy pokazał, że `check_integrity` uznaje wtedy stare wiersze za uszkodzenie bazy, a przepisanie tabeli by je odrzuciło, stąd zapis w pliku.
- **Treść funkcji bez napisu** (`RETURN`, `BEGIN ATOMIC`) jest zapisywana jako tekst, jak każda inna. Skrypty z taką treścią dzielą poprawnie `SqlText.split` i wtyczka Flyway (słowa `CASE` i `END` w środku).
- **`LIKE 'abc%'` z indeksu**: przy okazji `text_pattern_ops` wyszło, że Jadeite nigdy nie używał do tego indeksu. Teraz stały początek wzorca daje zakres kluczy.
- **Schemat Pagila** (przykładowa baza PostgreSQL): przechodzi wszystko poza partycjami, kolumną `VIRTUAL`, `CREATE AGGREGATE` i tym, co od nich zależy.
- Testy: `tests/dump_syntax.rs`, Java `DumpSyntaxTest`, funkcja `BEGIN ATOMIC` w migracji Flyway, `OWNED BY` i `NOT VALID` w `schema_changes.rs`, `LIKE` i nowe indeksy w `differential.rs`, plik `format27_not_valid.jdt`; sondy zgodności `dump.sql`.
- **Porównanie z PostgreSQL 19:** 3 różnice w nowych sondach. Poprawiony kod błędu podwójnej treści funkcji (42P13); dwie są świadome (`dump.differences`): błędny wzorzec `LIKE 'ab\'` i operator z nieistniejącego schematu.

## 23g3: wczytywanie plików `pg_dump` (24 grudnia 2026)

Numer formatu (27) i protokół (25) bez zmian: protokół 25 nie był jeszcze wydany, a doszła funkcja 20 w `jd_call` i komunikat TCP 18.

- **Jeden mechanizm (`core/src/script.rs`)** dla `RUNSCRIPT`, `importDump` i polecenia `JadeiteImport`. `Loader` dostaje plik kawałkami, które mogą się urwać w dowolnym miejscu, i wykonuje instrukcję, gdy tylko jest cała. Dzięki temu plik może czytać
  sterownik po stronie klienta i przesyłać go do serwera, a w pamięci jest najwyżej jedna instrukcja albo porcja danych.
- **Podział na instrukcje** jak w psql: napisy, `E'...'`, `$tag$`, zagnieżdżone komentarze, nawiasy, `BEGIN ATOMIC ... END` w treści funkcji.
- **Dane `COPY`** wchodzą porcjami po 16 MiB, każda jako osobne `COPY`. Tabela z wyzwalaczami albo z kluczem obcym do samej siebie dostaje wszystko naraz, bo wynik zależałby od podziału (`can_split` w `exec/copy.rs`).
- **Wszystko albo nic**: skrypt to jedna transakcja. Numer linii pliku jest w kontekście błędu (`script line 120`), także dla złej wartości w danych `COPY`. Plik urwany w środku danych jest błędem, choć psql przyjmuje go po cichu: połowa tabeli bez ostrzeżenia to utrata danych.
- **Pomijanie błędów**: savepoint co 256 instrukcji, a nie przy każdej, bo savepoint zapisuje zmienione strony do WAL. Po błędzie: powrót do savepointu i powtórzenie udanych instrukcji z tej serii. Test porównuje wynik z modelem na losowych skryptach.
- **Zawsze pomijane i wymieniane w raporcie**: uprawnienia, polityki, publikacje, statystyki planera. `\connect` i `CREATE DATABASE` są błędem, bo dotyczą kilku baz naraz.
- Ustawienia zmienione przez skrypt wracają na koniec (zrzut ustawia pusty `search_path`, więc bez tego sesja nie widziałaby żadnej tabeli).
- **Hasło w poleceniu** idzie przez zmienną środowiskową albo pytanie, nie przez argument, bo argumenty widać na liście procesów.
- **Pagila**: schemat i dane wczytują się w 0,3 s (121 209 wierszy). Pominięte są tylko partycje, kolumna `VIRTUAL`, `CREATE AGGREGATE` i to, co od nich zależy.
- Testy: `tests/script.rs` (cięcie zrzutu w każdym bajcie, numery linii, losowe skrypty z błędami, uszkodzone skrypty; dłużej: `JADEITE_SCRIPT_ROUNDS`), przerwanie `RUNSCRIPT` przy każdym sprawdzeniu w `interrupt.rs`, `script_comes_in_pieces` w `ffi`, Java `ImportTest` (w procesie, przez serwer, polecenie).

## 23h: drobne błędy sterownika i serwera (24 grudnia 2026)

Pięć drobiazgów znalezionych w audycie 0.10.0 (lista na końcu jego opisu). Bez zmiany formatu i numeru protokołu. Testy są w `AuditTest` i `JooqGeneratorTest`.

- **`prepareCall` z kilkoma instrukcjami**: podział robi teraz jedno miejsce (`SqlText.translateParts`), wspólne dla `prepareStatement` i `prepareCall`. Parametr `OUT` przy kilku instrukcjach daje `0A000`, bo nie wiadomo, której dotyczy.
- **Hasła serwera** z `JADEITE_SERVER_PASSWORD` i `JADEITE_TLS_PASSWORD`. Argumenty zostają, bo mogą ich używać istniejące skrypty.
- **`LocalDateTime` w tablicy `timestamptz`**: strefę sesji zna tylko silnik, więc tablica, w której choć jeden element nie ma strefy, idzie jako teksty (parametr 30, ten sam co dla enumów, z nazwą typu `timestamptz`). Zwykłe tablice chwil idą jak dotąd.
- **Generator jOOQ**: `check_constraints` nie mówi, której tabeli dotyczy warunek (tak samo w PostgreSQL). Nie dokładamy tam własnej kolumny; generator łączy n-te ograniczenie o danej nazwie z n-tym warunkiem, bo oba widoki powstają w tej samej pętli.
- **Pierwotny wyjątek**: nieudane sprzątanie po błędzie w `runAll` trafia do `getSuppressed()`.

## 23i: jeden piszący bez strat (24 grudnia 2026)

Najpierw pomiary i dokument z wariantami ([`writers.md`](writers.md)), potem decyzja właściciela: na razie wariant A. Bez zmiany formatu, protokołu i API. Kilku piszących naraz pomaga tylko transakcjom, które coś zapiszą
i czekają; przy samym zapisie H2 z ośmiu wątków zyskuje 18%.

- **WAL z zapasem miejsca**, bo na macOS wydłużanie pliku czeka na trwający fsync tego pliku.
- **Krótkie czekanie na commity innych** przed fsync, żeby jeden fsync obsłużył całą grupę.
- **Kolejka do pisarza** z przekazaniem do ręki temu, kto czeka ponad 2 ms, najwyżej raz na 1 ms.
- Wynik: 1,6–3,8 razy więcej trwałych commitów z wielu wątków przy krótkich transakcjach (przy trzymaniu pisarza 10 ms bez zmian), p99 czekania przy 16 wątkach z ok. 550 na 25–45 ms (pomiary w `benchmarks.md`).
- Testy: istniejące testy awarii i deterministyczne przechodzą nową drogą (12 000 ziaren na test), nowe w `pager::tests` (kolejka) i sprawdzenie zapasu w `tests/db.rs`.
- Pomiar dla Linuksa i Windowsa: `core/examples/commits.rs` i ręczny workflow `commits`.

## 23j: audyt, próba przejścia z 0.10.0 i przygotowanie wydania 0.11.0 (24 grudnia 2026)

**Nowe testy**, które zostają na stałe (to one znalazły większość błędów):
- `core/tests/write_paths.rs`: te same wiersze zapisane każdą drogą (INSERT zwykły i z pamięci planów, `COPY`, skrypt, `MERGE`, `ON CONFLICT`, `WITH`, widok, PL/pgSQL, `UPDATE ... FROM`...) muszą dać tę samą tabelę, dziennik wyzwalaczy i kod błędu.
- `core/tests/extreme_arguments.rs`: każda funkcja, operator i rzutowanie ze skrajnymi argumentami. Listę funkcji bierze z kodu silnika, więc nowa trafia tam sama.
- `core/tests/logic.rs`: nowe prawa dla funkcji z 0.11.0, np. wiersz zamieniony na tekst albo JSON i z powrotem, `CUBE` wobec czterech zwykłych zapytań, `WITH TIES` wobec `rank()`.

**Znalezione i poprawione błędy:**
- *Indeks niepasujący do tabeli* (od 0.10.0, najpoważniejszy). Dwie przyczyny. `CatalogCollations::functions` brało warianty funkcji tylko z pierwszego schematu na ścieżce, a zwykłe zapytanie ze wszystkich, więc nowy `s2.f(bigint)` zasłaniał `public.f(int)` w zapisanym indeksie. Poza tym `names::anchored`
  nie dopisywało schematu, gdy ścieżka sesji nie zawierała `public`: nazwa zostawała goła i przejmowała ją funkcja utworzona później w schemacie tabeli. Dla plików sprzed poprawki `CREATE FUNCTION` i `ALTER FUNCTION ... SET SCHEMA` odmawiają (`0A000`), gdy przejęłyby takie wywołanie.
  Znalazło to 3000 rund `schema_changes` (ziarno 700587); domyślne 200 rund za rzadko trafia na taki układ.
- *`SET SCHEMA` tabeli i widoku* nie sprawdzało, czy w nowym schemacie jest typ o tej nazwie, a widok z `NULL::s1.u` czytał potem nie ten typ (ziarno 700238). Teraz 42710, jak w PostgreSQL.
- *Domena sprawdzana za późno* w `INSERT ... SELECT` i `COPY`: dopiero przy zapisie wiersza, czyli po wyzwalaczu `BEFORE`, który mógł złą wartość podmienić.
- *`trunc(x, 2147483647)`* wypisywało dwa miliardy zer, a potem kończyło się paniką.
- *`7 @? 2`* było liczone jak reszta z dzielenia, bo ostatnia gałąź `binary` przyjmowała każdy nieznany operator, a `int_math` ostatnią gałąź bierze za `%`.
- Przegląd kodu `ffi`, sterownika, serwera, `script.rs`, `copy.rs`, `like.rs`, `orderedset.rs` i `advisory.rs` nie znalazł innych.

**Długie przebiegi losowe:** po poprawkach 6600 rund `schema_changes` i ok. 92 mln wywołań ze skrajnymi argumentami; w trakcie audytu, na kodzie sprzed ostatnich poprawek, 6000 `logic`, 20 000 `write_paths`, 150 000 `fuzz`, 3000 `corruption`, 3000 `script`, 150 `differential`, 20 000 psucia WAL i archiwum
oraz 30 000 `sched`. Wszystkie bez błędów.

**Próba przejścia z 0.10.0** (JAR z Maven Central → nowy; baza zwykła i zaszyfrowana, po zwykłym zamknięciu i skopiowana w trakcie pracy, czyli z WAL-em bez checkpointu): wszystkie 7272 linie wyników takie same. Na starym pliku działają nowe funkcje, `REINDEX`, `VACUUM` i odtwarzanie starej kopii ze starym
archiwum do punktu i do końca. 0.10.0 odrzuca format 27 błędem `XX001 unsupported format version 27`, a serwer i sterownik z różnych wersji dają `08001` w obie strony.

**Zależności:** Rust i Java bez nowszych wersji, poza H2 w benchmarku (2.6.260); `cargo audit` bez uwag. Szybkość: `benchmarks.md`, sekcja 23j.

## 24a: kolumny generowane `VIRTUAL` (24 grudnia 2026)

`GENERATED ALWAYS AS (...) VIRTUAL` albo bez słowa na końcu: wartości nie ma w pliku, liczy ją dopiero odczyt (format 28).

**Pomysł:** nazwa takiej kolumny jest przy wiązaniu zamieniana na jej wyrażenie, jak kolumna widoku. Dzięki temu nie płaci za nią nikt, kto jej nie czyta, błąd w wyrażeniu nie blokuje `DELETE`, a warunek na kolumnie sam trafia w indeks na tym samym wyrażeniu.
Wyjątkiem są miejsca, w których wiersza może nie być (`LEFT JOIN`, `old`/`new` w `RETURNING`): tam liczy odczyt wiersza, bo `coalesce(a, 0)` z brakującego wiersza dałoby 0 zamiast NULL.

**Ograniczenia jak w PostgreSQL:** bez typów i funkcji użytkownika, bez indeksów i kluczy na kolumnie, `DROP EXPRESSION` → 0A000, wyzwalacze widzą NULL. `SET EXPRESSION` i `ADD COLUMN` nie przepisują tabeli, tylko sprawdzają NOT NULL i CHECK.

**Znalezione w testach:**
- `DROP FUNCTION`, `DROP TYPE` i podobne czytały opisy tabel bez związanych kolumn wirtualnych, więc CHECK albo WHEN z taką kolumną dawał XX000 (`schema_changes`, ziarno 5158).
- Funkcja użytkownika utworzona później, o nazwie i typach pasujących lepiej niż wbudowana, przejmowała wywołanie w zapisanym wyrażeniu i blokowała zapis do tabeli.

**Testy:** `tests/virtual_columns.rs`, w tym losowe porównanie z tą samą tabelą `STORED` (6000 rund), kolumny wirtualne dołożone do `write_paths.rs` i `schema_changes.rs`, sonda `virtual.sql`. Szybkość zwykłych instrukcji bez zmian (`bench.rs`, 6 przebiegów na przemian).

Przy okazji podzapytanie może czytać wspólną kolumnę `FULL JOIN ... USING` z zapytania zewnętrznego (wcześniej 0A000).

## 24b: typy złożone w kolumnach (25 grudnia 2026, praca nocna)

`CREATE TYPE adres AS (ulica text, numer int)` i kolumny, tablice, domeny, argumenty i wyniki funkcji tego typu. Zachowanie jak w PostgreSQL, format 28 (nadal niewydany), protokół 26.

**Pomysł:** wartość to ten sam `Value::Record` co wiersz jako wartość (23e), tylko z dopisanym numerem typu. W pliku każdy atrybut ma stały numer, więc dodanie, usunięcie i zmiana nazwy atrybutu nie przepisują tabel (tak jak pola w Protocol Buffers).
Zmiana nazwy poprawia zapisane teksty (widoki, `CHECK`, indeksy) metodą z etykiet `ENUM` z 22j: znacznik w miejscu nazwy i sprawdzenie, czy wiązanie szuka go w tym typie.

**JDBC** (decyzja właściciela): `getString`/`getObject` dają tekst jak pgjdbc, a dodatkowo działa `java.sql.Struct` w obie strony; `getUDTs`, `getAttributes`.

**Znalezione w testach:**
- `RENAME ATTRIBUTE` odmawiał, gdy podzapytanie w widoku nazywało kolumnę od atrybutu; teraz dostaje ona `AS stara`, jak przy zmianie nazwy kolumny.
- `INSERT ... SELECT '(0,x)'` sprawdzał domenę wewnątrz typu dopiero po NOT NULL i po wyzwalaczach `BEFORE` (`write_paths`); to samo dotyczyło tablic domen.
- Typ z trzema atrybutami typu z trzema atrybutami typu... rośnie wykładniczo i zawieszał sprawdzanie; stąd limit 24 poziomów i 10 000 atrybutów.
- Parametr z typem złożonym (z JDBC albo z wcześniejszego wyniku) był odrzucany; teraz działa, a wartość sprzed zmiany atrybutów daje błąd zamiast złych danych.

**Testy:** `tests/composite_types.rs` (w tym losowe porównanie z tabelą o osobnych kolumnach i plik `format28_composites.jdt`), typy złożone w `schema_changes.rs`, `write_paths.rs` i `corruption.rs`, Java `StructTest` (lokalnie i po TCP), sonda `composite.sql`.

## 24c: zakresy i wielozakresy (25 grudnia 2026, praca nocna)

`int4range`, `int8range`, `numrange`, `tsrange`, `tstzrange`, `daterange` i ich odmiany `...multirange`: przedziały jako jedna wartość, np. `daterange('2026-12-24', '2026-12-27')`. Zachowanie jak w PostgreSQL, format 28 (niewydany), protokół 26 bez zmian.

**Pomysł:** zakres jest traktowany jak lista z najwyżej jednym elementem, a wielozakres jak lista uporządkowanych, rozłącznych zakresów. Dzięki temu oba mają te same funkcje porównujące (`@>`, `&&`, `<<`...), a `a <@ b` to po prostu `b @> a`.
Zakresy liczb całkowitych i dat są zawsze zapisywane jako `[a,b)`, więc równe zakresy mają równe bajty i mogą być kluczem.

**JDBC:** tekst jak pgjdbc, tą samą drogą co `ENUM` (tekst z nazwą typu), więc protokół się nie zmienił.

**Znalezione w testach:**
- Tekst `tstzrange` zależy od strefy sesji, więc indeks na `(okres::text)` musi być odrzucany (42P17).
- `RENAME VALUE` etykiety `ENUM` nie poprawiał jej w środku literału typu złożonego (`DEFAULT '(1,ok,x)'`), i tabeli nie dało się potem użyć (błąd z 24b, `schema_changes`, ziarno 144). Teraz typ każdego napisu mówi samo wiązanie (`enum_type::literals`), a znacznik sprawdza miejsce.
- `r := '(1,2)'` do zmiennej typu złożonego w PL/pgSQL jest w PostgreSQL błędem 42804 (sonda `composite.sql`); u nas działało.

**Testy:** `tests/ranges.rs`: każdy operator na losowych zakresach daje to samo co działanie na zbiorach punktów, kolejność w indeksie zgadza się z sortowaniem, plik `format28_ranges.jdt`; zakresy w `write_paths.rs`, `schema_changes.rs`, `differential.rs`, `corruption.rs`
i `extreme_arguments.rs`; Java `RangeTest` (lokalnie i po TCP); sonda `range.sql` (ok. 290 wyrażeń).

## 24d: `EXCLUDE` i indeks zakresów (25 grudnia 2026, praca nocna)

`EXCLUDE USING gist (pokoj WITH =, okres WITH &&)`: baza sama pilnuje, żeby dwie rezerwacje tego samego pokoju się nie nakładały. Do tego `CREATE INDEX ... USING gist (okres)` przyspiesza `&&`, `@>`, `<@`, `<<` i podobne. Format 28 (niewydany).

**Pomysł:** PostgreSQL ma do tego osobne drzewo GiST. U nas to zwykłe B+drzewo ze sprytnym kluczem. Sam początek zakresu nie wystarcza, bo długa rezerwacja mogła zacząć się dawno temu. Dlatego wpisy leżą w poziomach według długości (do 1, 2, 4, 8... jednostek),
a w poziomie według początku. Szukając czegoś, co zachodzi na 10–12 stycznia, w poziomie „do 8 dni” wystarczy zajrzeć do początków od 2 do 12 stycznia. Poziomy, których w indeksie nie ma, są przeskakiwane.
Dzięki temu WAL, rollback, `VACUUM` i sprawdzanie integralności działają bez nowego kodu.

Wpis ograniczenia ma w wartości wszystkie porównywane części, więc konflikt sprawdza się bez czytania wierszy. `DEFERRABLE` korzysta z kolejki z 20f, a plan zapytania z drogi indeksów GIN (`Bitmap Index Scan`).

**Znalezione w testach:** GIN na tablicy typów złożonych nie był budowany od nowa po `ADD`/`DROP ATTRIBUTE`, więc nie pasował do tabeli (błąd z 24b); brakowało funkcji `multirange(zakres)` (24c).

**Testy:** `tests/exclusion.rs`: na losowych wierszach ograniczenie odrzuca dokładnie to, co warunek policzony wprost na całej tabeli, a wszystkie operatory dają z indeksem to samo co bez niego (600 rund); plik `format28_exclusion.jdt`; indeksy i ograniczenia w `write_paths.rs`, `schema_changes.rs`,
`differential.rs` i `corruption.rs`; Java `ExclusionTest`; sonda `exclusion.sql`.

## 24e: `LISTEN` i `NOTIFY` (25 grudnia 2026, praca nocna)

Jedno połączenie mówi drugiemu „w kanale `zlecenia` coś się stało”, więc aplikacja nie musi co chwilę pytać tabeli. Bez zmiany formatu pliku: powiadomienia żyją tylko w pamięci procesu. W Javie `getNotifications(limit czasu)` jak w pgjdbc (decyzja właściciela), w procesie i po TCP.

**Zasady z PostgreSQL:** `NOTIFY` i `LISTEN` działają dopiero po commicie, a rollback, powrót do savepointu i złapany wyjątek w PL/pgSQL je cofają. To samo powiadomienie wysłane w transakcji dwa razy przychodzi raz. Sesja dostaje też własne, ale nigdy w trakcie swojej transakcji.

**Jak to działa (`src/notify.rs`):** sesja zbiera powiadomienia w `Notifier`. Przed commitem bierze „kolejkę do ogłaszania” (`Turn`), a oddaje ją po ogłoszeniu, więc kolejność powiadomień to kolejność commitów, a kto dostał powiadomienie o wierszu, ten już go widzi.
Zwykły commit sprawdza tylko jeden znacznik. `NOTIFY` bez zmian danych nie czeka na pisarza. `SELECT pg_notify(...)` jest liczone od razu w całości, bo inaczej nieprzeczytany wynik niczego by nie wysłał.

**Czekanie w Javie** idzie porcjami po 250 ms: dzięki temu zamknięcie połączenia i `Thread.interrupt()` je kończą, a po TCP nie wygląda ono na zerwane połączenie (`socketTimeout`). Obudzenie po powiadomieniu jest natychmiastowe.

**Testy:** `tests/notifications.rs` (m.in. cztery wątki piszące: komplet, kolejność i widoczność wierszy), Java `NotificationTest` (w procesie i przez serwer), sonda `notify.sql`.

## 24f: `inet`, `cidr` i `timetz` (25 grudnia 2026, praca nocna)

Trzy ostatnie zwykłe typy PostgreSQL, których może użyć aplikacja (poza `xml` i `money`). Format 28 (niewydany), protokół 26.

**Adresy (`net.rs`):** `inet` to adres z maską (`192.168.1.5/24`), `cidr` to sieć, czyli adres bez bitów za maską. Oba mają tę samą wartość `Inet` ze znacznikiem, więc porównanie i działania są wspólne. Adres trzymamy jako liczbę 128-bitową wyrównaną do najstarszego bitu,
dzięki czemu „czy adres leży w sieci” to jedno XOR i maska, tak samo dla IPv4 i IPv6. `inet::text` zawsze pokazuje maskę (`/32`), a zwykłe wypisanie nie, jak w PostgreSQL. Do Javy idą jak `ENUM`: tekst z nazwą typu, a dodatkowo działa `InetAddress`.

**`timetz` (`datetime::TimeTz`):** godzina na zegarze i przesunięcie strefy w sekundach. `10:00+02` i `08:00+00` to ta sama chwila doby, ale nie są równe: przy tej samej chwili pierwsza jest strefa bardziej na wschód, jak w PostgreSQL. Godzina bez strefy dostaje dzisiejsze przesunięcie strefy sesji,
więc takie rzutowanie i porównanie `time` z `timetz` nie może trafić do indeksu (`zone::depends_on_types`). `java.sql.Time` idzie do silnika razem z chwilą (jak `Timestamp`), dlatego w kolumnie `timetz` wraca ta sama wartość także przy innej strefie sesji.

**Znaleziony błąd z 24d:** wiersz z NULL-em w którejś części indeksu `gist` nie ma w nim wpisu, a planer i tak używał indeksu do warunku na samej drugiej części, więc gubił wiersze. Wykrył to `differential.rs`, gdy nowe kolumny zmieniły losowe zapytania. Teraz `access::never_null` wymaga,
żeby każda część była NOT NULL albo wynikało to z warunku.

**Hibernate:** `OffsetTime` domyślnie trafia do zwykłej kolumny `time` (w UTC), także dla PostgreSQL; `timetz` daje `@JdbcTypeCode(SqlTypes.TIME_WITH_TIMEZONE)`.

**Testy:** `tests/net_types.rs` (działania na sieciach wobec modelu na bitach, kolejność kluczy, strefa sesji, plik `format28_net.jdt`); nowe typy w `differential.rs`, `write_paths.rs`, `schema_changes.rs`, `corruption.rs` i `extreme_arguments.rs`; Java `NetTest` i encja `Event` w `spring-test`; sondy `net.sql` i `timetz.sql`.

## 24g: GIN na kilku kolumnach i `CREATE AGGREGATE` (25 grudnia 2026, praca nocna)

Format 28 (niewydany), protokół bez zmian.

**GIN na kilku kolumnach (`gin.rs`):** wyobraź sobie skorowidz na końcu książki. Dotąd każdy indeks GIN był skorowidzem jednej kolumny; teraz jeden indeks trzyma ich kilka, a wpis zaczyna się od numeru części. Części są niezależne, więc ich kolejność nie ma znaczenia (inaczej niż w zwykłym indeksie),
a warunek na dowolnej z nich korzysta z indeksu. Indeks z jedną częścią wygląda w pliku jak dotąd. Zwykłe typy (liczby, tekst, daty) mają wbudowaną klasę jak z rozszerzenia `btree_gin`, z zakresami i `LIKE 'abc%'`. `OR` używa indeksu, gdy każda gałąź potrafi, także między kolumnami.
Przy `AND` warunek pasujący do bardzo wielu wierszy jest pomijany: taniej sprawdzić go na wierszu, niż przeczytać całą jego listę.

**`CREATE AGGREGATE` (`aggregate.rs`):** agregat to stan, funkcja dokładająca wiersz do stanu i opcjonalna funkcja końcowa (w Javie: `Collector` z `supplier`, `accumulator` i `finisher`). W katalogu to zwykły opis funkcji z językiem `3`, a kroki są zapisane jako teksty wyrażeń (`lib.add($1, $2)`),
więc zmiany nazw, zależności i `CASCADE` obsługuje ten sam kod co przy `CHECK` czy indeksach. Nazwy funkcji wewnętrznych PostgreSQL (`int4pl`, `textcat`) zamieniamy na operatory.

**Znalezione przy okazji:**
- domyślna wartość parametru funkcji wołanej w widoku mieszała swoje pozycje w tekście z tekstem widoku, więc zmiana schematu mogła zepsuć widok;
- `string_agg(DISTINCT ...)` dawał wartości w kolejności wierszy, a PostgreSQL daje posortowane;
- porównanie z PostgreSQL pokazało cztery drobiazgi w `timetz` z 24f (`T10:00`, `timetz(0) '...'`, `timetz - time`, kod 22009).

Testy: `gin_columns.rs`, `user_aggregates.rs` (własny agregat musi dać to samo co wbudowany w losowych zapytaniach), nowe obiekty w `schema_changes.rs`, `corruption.rs`, `differential.rs` i `write_paths.rs`, sondy `gin_columns.sql` i `aggregate.sql`.

## 24h: próby z aplikacjami, audyt i próba przejścia z 0.11.0 (25 grudnia 2026, praca nocna)

**Próba przejścia:** bazy utworzone JAR-em 0.11.0 z Maven Central (zwykła, zaszyfrowana i „po awarii”, czyli z niezapisanym do końca WAL-em) otwarte w nowej wersji dały te same 7392 linie wyników. Nowe funkcje, `REINDEX`, `VACUUM` i odtwarzanie ze starej kopii z archiwum działają.
Wersja 0.11.0 odmawia otwarcia formatu 28, a niezgodne wersje serwera i sterownika dają czytelny błąd `08001`.

**Aplikacje:** KZ-Stargard 392/392, RealWorld 68/68, JPetStore 98/98, Quarkus 3 i 4, Micronaut, Spring Data JDBC, Jdbi i jOOQ bez nowych problemów. Pagila (`pg_dump`): 319 instrukcji i 122 209 wierszy; pominięte zostały partycje (`payment` i widoki na niej), indeks GiST na `tsvector`,
`tsvector_update_trigger` i uprawnienia. `@Struct` z Hibernate działa na kolumnie typu złożonego bez zmian w dialekcie (Boot 3 i 4); test został w `spring-test`.

**Audyt, znalezione i poprawione:**
- przeglądanie tabeli porcjami (budowa indeksu, sprawdzanie ograniczeń) kręciło się bez końca, gdy w uszkodzonym drzewie klucze się cofały, a powtórzony wiersz wywoływał panikę; teraz oba przypadki to zgłoszone uszkodzenie (`sql::next_rows`, `ddl::fill_index`);
- w PL/pgSQL `e.x` przy zmiennej typu `ENUM` znaczyło samą zmienną `e`, więc `SELECT e.x FROM t e` po cichu dawało złą wartość, a `e.x := ...` zmieniało `e`. Przy czytaniu treści funkcji nie wiadomo jeszcze, czym jest typ użytkownika, i nikt nie sprawdzał tego później;
- `NEW.adres.ulica := ...` (przypisanie w głąb zmiennej) było błędem składni;
- klucz obcy między domeną nad zakresem albo tablicą a jej typem bazowym był odrzucany (przy `ENUM` PostgreSQL też odrzuca, więc tak zostaje);
- komunikaty pisały `enum`, `domain` i `composite` zamiast nazwy typu, a `<< ANY (...)` dawało błąd składni zamiast `0A000`.

Długie przebiegi testów losowych (uszkodzone pliki, fuzzing, losowe zmiany schematu, porównanie dostępów, wykluczenia, zakresy, kolejność wątków) po poprawkach przechodzą. Zależności Rusta bez nowszych wersji, `cargo audit` bez uwag.

## Po 24h: trzy uzupełnienia po przeglądzie decyzji (25 grudnia 2026)

Właściciel przejrzał siedem decyzji z nocy, zatwierdził je i kazał dorobić trzy braki:

- **`INSERT INTO osoba (adres.miasto, adres.numer)`**: części jednej kolumny składają się w jedną wartość, zaczynając od NULL (nie od `DEFAULT`), jak w PostgreSQL. Działa też dla elementów tablic, w `MERGE`, `INSERT ... SELECT`, przez widoki i z parametrami. Przy okazji: przypisanie kilku pól
  w głębi (`SET a.b.x = nextval('s'), a.b.y = 2`) liczyło pierwsze wyrażenie kilka razy, bo stara wartość była kopiowana do następnego przypisania; teraz wędruje do niego (`record::take_field`).
- **Dowolny operator z `ANY`/`ALL`**: `LIKE ANY`, `~ ANY`, `@> ANY`, `<< ANY`... z tablicą i podzapytaniem. Typ elementów literału bez typu (`ip << ANY ('{10.0.0.0/8}')`) wynika z operatora: próbne wiązanie z nieznanym argumentem mówi, jakiego typu operator oczekuje (`describe::expected_type`).
  Doszły operatory `~~`, `!~~`, `~~*`, `!~~*`, którymi `pg_dump` zapisuje `LIKE`.
- **`ALTER FUNCTION | PROCEDURE | ROUTINE | AGGREGATE ... RENAME TO`**: tą samą drogą co `SET SCHEMA`. Widok zachowuje nazwy kolumn, bo stara nazwa funkcji zostaje w nim jako alias. Odrzucane tylko, gdy widok używa funkcji w `ROWS FROM`.

Testy: `tests/quantified.rs` (także losowe porównanie z warunkami zapisanymi osobno), `parts_of_a_column_are_inserted`, `renamed_function_is_followed`, `renaming`, nowe instrukcje w `schema_changes.rs` (6 ziaren po 900 rund).

## Przygotowanie wydania 0.12.0 (25 grudnia 2026)

Próba przejścia z 0.11.0 powtórzona na końcowym kodzie: 7392 linie wyników takie same (baza zwykła, zaszyfrowana i „po awarii”), odtwarzanie z kopii i archiwum działa, a 0.11.0 odrzuca format 28 czytelnym błędem. Zależności: tylko `cc` (narzędzie budowania), `cargo audit` bez uwag.
Pomiary znalazły jedno zwolnienie (dwa rzadkie słowa w GIN, poprawione; test `rare_and_common_words_together`). Liczby: koniec `benchmarks.md`.

## 25a1: role i członkostwo (25 grudnia 2026)

Pierwszy z pięciu kroków uprawnień. Decyzje właściciela: role leżą w pliku bazy, połączenie bez serwera to administrator (uprawnienia włącza `SET ROLE`), po TCP hasło serwera daje pełne prawa, a zakres jest pełny jak w PostgreSQL.

- `CREATE`/`ALTER`/`DROP ROLE | USER | GROUP`, `GRANT rola TO rola` z opcjami `ADMIN`, `INHERIT`, `SET` i `GRANTED BY`, `REVOKE` (także samej opcji, `CASCADE`), `COMMENT ON ROLE`; reguły z PostgreSQL 16+ (`CREATEROLE` nie wystarcza, potrzebne jest `ADMIN` na danej roli).
- `SET [LOCAL] ROLE`, `SET SESSION AUTHORIZATION`, `RESET`, `SHOW role | session_authorization | is_superuser`; cofają się z transakcją i savepointem. `current_user`, `session_user`, `pg_has_role`, trzy widoki `information_schema`, `"$user"` na ścieżce.
- Format 29: dwa nowe rodzaje wpisów w katalogu. Hasła jako Argon2id, sprawdzać będzie je dopiero logowanie (25a5).
- Znalezione przy okazji: wczytywanie skryptów pomijało każde `GRANT`, więc `GRANT rola TO rola` zniknęłoby po cichu; teraz pomijane jest tylko `GRANT ... ON`.
- Testy: model losowego członkostwa, wspólne plany z dwóch sesji z różnymi rolami, plik `format29_roles.jdt`, psucie stron, przerywanie instrukcji, JDBC. Sonda `roles.sql` ma dyrektywę `-- role: nazwa`, bo każda linia to osobne połączenie.

## 25a2: właściciele i uprawnienia (25 grudnia 2026)

- `GRANT`/`REVOKE` na tabelach, kolumnach, sekwencjach, funkcjach, typach, schematach, bazie i `ALL ... IN SCHEMA`, z `WITH GRANT OPTION`, `GRANTED BY`, `CASCADE` i `PUBLIC`; `OWNER TO` i `CREATE SCHEMA ... AUTHORIZATION`; `has_*_privilege`; dziesięć widoków `information_schema`, a pozostałe pokazują roli tylko jej obiekty.
- Uprawnienia są sprawdzane przy wiązaniu instrukcji, dla roli, która działa. Widok czyta tabele jako jego właściciel, funkcja działa jako wołający, a praca silnika (klucze obce, przebudowy, zapisane wyrażenia) nie pyta o nic.
- Zapis w pliku: jeden rodzaj wpisu w katalogu (format 29, niewydany), tylko dla obiektów z innym właścicielem albo zmienionymi uprawnieniami, więc stare pliki i bazy bez ról nic nie tracą.
- `OWNER TO postgres` w bazie bez ról zostaje ostrzeżeniem, żeby migracje i zrzuty dalej się wczytywały; skrypty wykonują `GRANT` dla znanych ról, resztę pomijają z informacją.
- Pliki po stronie bazy (`COPY`, `BACKUP TO`, `RUNSCRIPT`) i punkty przywracania tylko dla administratorów. `DatabaseMetaData.getTablePrivileges` i `getColumnPrivileges` oddają nadania (wcześniej pusto).
- Znalezione testem losowym: sprzątanie wpisów po `DROP` czytało opis tabeli bez typów użytkownika, więc tabela z kolumną `ENUM` i uprawnieniami wyglądała na uszkodzoną.
- Testy: losowe nadania wobec modelu (ponad milion instrukcji), losowe zmiany schematu jako zwykły właściciel, wspólne plany z kilku ról, plik `format29_privileges.jdt`, psucie stron, JDBC w procesie i przez TCP; jednorazowo cały zestaw testów z wyłączonym skrótem dla administratora.

## 25a3: domyślne uprawnienia, prawa właściciela i `DROP OWNED` (25 grudnia 2026)

- **`ALTER DEFAULT PRIVILEGES`**: wpis dla całej bazy zastępuje zwykłe uprawnienia domyślne, wpis dla schematu do nich dokłada; oba liczą się tylko przy tworzeniu obiektu. Osobny rodzaj wpisu w katalogu (format 29).
- **`SECURITY DEFINER`**: na czas wywołania zmienia się rola w zmiennej wątku i ustawienia (`"$user"` znaczy schemat właściciela), `COMMIT` w takiej procedurze daje 2D000. Doszło `ALTER FUNCTION ... SECURITY | STRICT | IMMUTABLE...`.
- **`security_invoker`**: osobna osłona `Guard::Invoker`; pod innym widokiem też liczy się pytający. Doszło `ALTER VIEW ... SET/RESET (...)`.
- **`REASSIGN OWNED`, `DROP OWNED`**: `DROP OWNED` zawsze usuwa tak jak `CASCADE`, a bez tego słowa porównuje potem katalog i cofa się, gdy ucierpiało coś cudzego. Dzięki temu kolejność obiektów nie ma znaczenia.
- Znalezione testem losowym (błędy także w 0.12.0): `DROP TABLE a, b` przy wspólnej sekwencji, usuwanie typów złożonych w złej kolejności, przeniesiony wariant agregatu tracił swoje funkcje. Długi test uszkodzeń znalazł panikę przy pustym kluczu wpisów ról i uprawnień.
- Testy: model losowych `ALTER DEFAULT PRIVILEGES`, widok `security_invoker` w modelu uprawnień, na koniec każdej rundy `schema_changes.rs` przekazanie i usunięcie wszystkiego razem z rolami, plik `format29_defaults.jdt`, sonda `default_privileges.sql`.

## 25a4: polityki wierszy, RLS (25 grudnia 2026)

- **Zapis**: polityka to widok z dwiema kolumnami (`USING`, `WITH CHECK`) pod własnym kluczem katalogu, więc zależności, zmiana nazw i `CASCADE` działają tym samym kodem co dla widoków. Włączenie i `FORCE` to bajt flag w opisie tabeli (wersja 14).
- **Odczyt**: warunki polityk są dokładane przed warunki zapytania przy wiązaniu, osobno dla każdej tabeli w FROM. Kolejność ma znaczenie: funkcja użytkownika w `WHERE` nie może zobaczyć ukrytego wiersza.
- **Zapis wierszy**: `RowChecks` w `exec.rs` sprawdza nowy i stary wiersz po wyzwalaczach `BEFORE`, a przed ograniczeniami tabeli. Czy liczą się też polityki `SELECT`, zależy od tego, czy instrukcja czyta kolumny celu (`Denied::read`). Szybkie drogi zapisu są wtedy pomijane.
- **Sprawdzenie z PostgreSQL**: jego własny zestaw testów RLS (1 300 instrukcji, uruchomiony jednorazowo, z komunikatami `NOTICE` z każdej polityki) daje te same wyniki poza rzeczami, których nie mamy (dziedziczenie, partycje, `DO SELECT`, kursory SQL). Znalazł dwa błędy: warunek `ON CONFLICT ... WHERE`
  był liczony przed politykami, a `ON CONFLICT ON CONSTRAINT` nie liczyło się jako odczyt.
- Decyzja: polityka dla nieznanej roli w zrzucie jest pomijana z informacją, a tabela zostaje zabezpieczona (nikt poza właścicielem nic nie widzi).
- Testy: `tests/row_security.rs` (losowe polityki i instrukcje wobec reguł policzonych drugi raz, 120 tys. rund), polityki w `schema_changes.rs` i `corruption.rs`, plik `format29_policies.jdt`, długi łańcuch polityk na małym stosie, sonda `row_security.sql`, JDBC.

## 25a5: logowanie rolą (25 grudnia 2026)

- **Rdzeń**: `Db::login(rola, hasło)` daje sesję roli. Kolejność sprawdzeń jak w PostgreSQL (hasło, `LOGIN`, limit połączeń, `CONNECT`), a nieznana rola liczy ten sam skrót co znana, więc czas odpowiedzi nie zdradza, które role istnieją. Hasła sprawdza się po jednym, bo każde zajmuje 64 MiB.
- **Hasła z PostgreSQL**: `SCRAM-SHA-256$...` jest przyjmowany i zapisywany (drugi rodzaj skrótu w opisie roli), więc role z `pg_dumpall --globals-only` zachowują hasła. MD5 nadal `0A000`. W skrypcie `GRANTED BY postgres` znaczy naszego administratora.
- **Serwer**: bez `serverPassword`, a z `user`, klient loguje się rolą przy otwieraniu bazy. Przed zalogowaniem wolno mu wysłać tylko tę jedną, małą ramkę, a zła próba kończy połączenie i opóźnia następne. Rola nie tworzy baz i nie zmienia ustawień wspólnych.
- Decyzje (Claude, do przejrzenia): hasło szyfrowania przy logowaniu rolą ma nowy klucz `databasePassword`; na serwerze bez hasła podanie istniejącej roli wymaga jej hasła, a każda inna nazwa (np. `sa` ze Springa) daje administratora jak dotąd; `backupTo`, `changePassword`, `checkpoint` i `stopKeepAlive` po `SET ROLE` też wymagają administratora.
- Testy: `tests/roles.rs`, `tests/script.rs` (`pg_dumpall`), Java `RoleLoginTest` (także podrobiony klient), a testy Springa `TcpLiquibaseTest` i `TcpHibernateDdlTest` działają teraz na zwykłej roli.

## 25b: partycje (25 grudnia 2026)

- **Zapis**: każda partycja to zwykła tabela z własnym drzewem i indeksami; tabela główna trzyma tylko definicje i listę partycji z granicami. Dzięki temu `DETACH` i `ATTACH` nie przepisują danych, a usunięcie starego miesiąca to `DROP TABLE` (opis tabeli w wersji 15, format 29).
- **Odczyt**: zapytanie czyta tylko partycje, które mogą mieć pasujące wiersze (`chosen_leaves`, też dla `IN` i `OR`), wybrane przy każdym wykonaniu, więc plan z pamięci dalej działa. W każdej partycji osobno wybierany jest indeks.
- **Zapis wierszy**: `exec/spots.rs` znajduje partycję, a przy `UPDATE` klucza przenosi wiersz. Kolejność wyzwalaczy, warunków i kody błędów jak w PostgreSQL.
- **Zmiany tabeli głównej** (`ALTER TABLE`, indeksy, wyzwalacze, klucze obce) idą przez całą rodzinę, a przy każdej rzeczy zapisane jest, czy pochodzi z góry; dlatego partycji nie można zabrać odziedziczonej kolumny, a po `DETACH` zostaje kompletną tabelą.
- Znalezione testami losowymi: klucz partycji z typem złożonym zapisywał uszkodzony wpis katalogu (teraz 0A000), `DROP OWNED` potykał się o polityki czytające inną usuwaną tabelę, `EXPLAIN` pokazywał `rows=-0`.
- Narzędzia: Flyway `clean` usuwa wszystkie tabele jedną instrukcją, Liquibase `dropAll` najpierw tabele partycjonowane razem z partycjami (inaczej próbował usunąć partycję, której już nie było).
- Testy: `tests/partitions.rs` (tabela partycjonowana wobec zwykłej z tymi samymi danymi), losowe partycje w `write_paths.rs`, `differential.rs` i `schema_changes.rs`, psucie stron, plik `format29_partitions.jdt`, sonda `partitions.sql`, wczytanie zrzutu z partycjami, Java `PartitionTest`.

## 25c: `pg_catalog` (25 grudnia 2026)

- **Skąd dane**: ok. 150 katalogów i widoków PostgreSQL 19 liczonych z naszego katalogu przy zapytaniu. Spis obiektów powstaje raz na wersję schematu, więc kolejne zapytania narzędzia (zwykle kilkanaście pod rząd) są szybkie. Wbudowane typy i funkcje mają prawdziwe numery z PostgreSQL, bo pytają o nie sterowniki.
- **Numery obiektów**: najpierw skrót nazwy zamiast licznika w pliku; zmienione 26 grudnia 2026, patrz „Po krokach 25”. Obiekty `information_schema` mają numery poniżej 16384, bo narzędzia odróżniają tak obiekty użytkownika.
- **Typy**: `oid` jest zwykłym typem (także w kolumnie i tablicy), `regclass` i podobne istnieją tylko w zapytaniach i kolumnach widoków.
- **Zapisane wyrażenia nie czytają katalogu**: inaczej `CHECK` albo indeks zmieniałby wynik po cudzym `RENAME`. Widoki mogą, bez stałych nazywających obiekty użytkownika.
- Przy okazji: `UNIQUE (...) INCLUDE (...)`, `tableoid`, prawdziwe `TG_RELID`, zakaz nazw kolumn systemowych, `regtype` z `pg_typeof`.
- Sprawdzenie: 133 zapytania porównane z PostgreSQL 19 i zapytania wysyłane przez psql, pgjdbc i DBeavera. Losowe zmiany schematu sprawdzają, czy katalogi zgadzają się ze sobą; znalazły brakujące klasy GIN dla `cidr` i `varchar`, numery typów wektorowych po usunięciu schematu `public` i pomylone numery, gdy typ i indeks mają tę samą nazwę.
- Testy: `tests/pg_catalog.rs`, `check_catalog` w `schema_changes.rs`, `oid` w testach skrajnych argumentów i psucia stron, plik `format29_oids.jdt`, Java `CatalogTest`, sonda `pg_catalog.sql`.

## 25d: kilku piszących naraz (26 grudnia 2026)

- **Pomysł i wyniki**: [`writers.md`](writers.md), „Jak zostało zrobione B”. Przełącznik `concurrentWrites=true`, domyślnie wyłączony; bez zmiany formatu i protokołu.
- **Budowa**: `core/src/draft.rs` (lista zmian drzew), `WriteView::{park, resume, settle_draft}` w `pager.rs`, blokady kluczy i wartości oraz „bramka” dla tych, którzy potrzebują bazy dla siebie, w `rowlock.rs`.
- Znalezione testami: blokady oddawane przed fsync gubiły zmiany (następna transakcja czytała stan sprzed commitu); nieudany `INSERT` istniejącego klucza zostawiał blokadę na cudzym wierszu; zmiana schematu czekała na transakcję, która miała tylko `FOR UPDATE`, co zatrzymywało migrację czekającą sama na siebie (wzór z Keycloaka).
- Testy: `tests/concurrent_writes.rs` (przeplatane transakcje wobec modelu, przelewy z wielu wątków), testy deterministyczne w `sched_tests.rs` (60 tys. rund z awariami), jednorazowo cały zestaw testów z opcją włączoną na stałe, Java `ConcurrentWritesTest` (także po TCP), Spring `ConcurrentWritesAppTest`.

## 25e: `money` i `xml` (26 grudnia 2026)

- **`money`**: liczba groszy w `i64`, więc dodawanie i sumy są dokładne. Tekst, zaokrąglenia i kody błędów jak w PostgreSQL z ustawieniem `en_US`. Działa w kluczach, indeksach (też GIN i `gist`), partycjach i tablicach.
- **`xml`**: typ jak `json` (sprawdzony tekst, bez równości i kolejności). Własny parser buduje drzewo dopiero, gdy ktoś o nie pyta, a własny XPath 1.0 ma wszystkie osie i funkcje standardu. Bez nowej zależności (decyzja właściciela).
- **Składnia**: `XMLELEMENT`, `XMLATTRIBUTES`, `XMLFOREST`, `XMLCONCAT`, `XMLAGG`, `XMLPI`, `XMLROOT`, `XMLPARSE`, `XMLSERIALIZE`, `IS DOCUMENT`, `XMLEXISTS`, `XMLTABLE`; funkcje `xpath`, `xpath_exists`, `xml_is_well_formed*`, `xmlcomment`, `xmltext`.
- **Java**: `java.sql.SQLXML` w obie strony, z DOM, SAX, StAX i strumieniami; dokument z bazy nie może wczytać pliku ani adresu przez zewnętrzną encję.
- Znalezione testami losowymi: brak klasy `money_ops` w `pg_opclass`. Przy okazji z wyników PostgreSQL dla 25c: typ kolumny w indeksie GIN na tablicy i `relpages` w `pg_class`.
- Testy: `tests/money_xml.rs` (model kwot, losowe drzewa XML, psucie dokumentów i ścieżek), nowe typy w testach skrajnych argumentów, psucia stron, `differential.rs`, `write_paths.rs`, `schema_changes.rs` i małego stosu, plik `format29_money_xml.jdt`, Java `MoneyXmlTest`, sondy `money.sql` i `xml.sql`.

## Po krokach 25: zmiany po przeglądzie właściciela (26 grudnia 2026)

- **Numery obiektów w pliku**: każdy obiekt dostaje numer z licznika przy utworzeniu, jak `id` z sekwencji, i zatrzymuje go po `RENAME`, `SET SCHEMA` i `CREATE OR REPLACE`. Leży w opisie obiektu obok komentarza, więc przenosi się razem z nim. Obiekty ze starszych plików zachowują numer wyliczony z nazwy. Bez numeru
  zostają ograniczenia NOT NULL (nie mają u nas nazwy): po `RENAME COLUMN` ich numer się zmienia.
- Znalezione testami: sekwencja ze starego pliku gubiła numer przy zmianie nazwy schematu (jej opis był kopiowany bez czytania); typy wektorów zmieniały numer po `DROP SCHEMA public`.
- **Klucze partycji z typów złożonych, tablic własnych typów, własnych sortowań i funkcji**: `PARTITION BY LIST (region(kod))` działa jak w PostgreSQL. Usunięcie funkcji, typu albo sortowania wymaga `CASCADE` i zabiera całą tabelę, a zmiana nazwy poprawia zapisany klucz. Podmiana funkcji sprawdza wszystkie wiersze: gdyby któryś
  należał teraz do innej partycji, instrukcja jest odrzucana (PostgreSQL pozwala, a potem nie znajduje takich wierszy). Skrót tablic i typów złożonych w `HASH` liczony jak w PostgreSQL, żeby dało się wczytać zrzut.
- Znalezione testami: `check_integrity` czytał opisy tabel, zanim znał typy użytkownika. Testy: `keys_from_user_objects` w `tests/partitions.rs`, nowe tabele w `schema_changes.rs`, sonda `partitions.sql`.
- **Tabele i zapytania jako XML**: `table_to_xml`, `query_to_xml`, `schema_to_xml`, `database_to_xml` i ich odmiany z opisem XML Schema, z wynikiem jak w PostgreSQL co do pustych linii. Zapytanie podane tekstem tylko czyta i działa z prawami i politykami tego, kto woła. Przestrzeń nazw
  z cudzysłowem jest u nas zapisana poprawnie, a PostgreSQL wkleja ją bez zmian i psuje dokument. Test `tables_as_xml` w `tests/money_xml.rs`, sonda `xml.sql`.
- **Waluty (`lc_monetary`)**: w pliku jest dalej sama liczba groszy, a `SET lc_monetary = 'pl_PL'` zmienia tylko tekst (`1 234,56 zł`) i sposób jego czytania. Ustawienie jedzie razem ze strefą sesji (`SessionZone`), bo jest potrzebne w tych samych miejscach. Zapisane wyrażenia
  czytają kwoty zawsze w dolarach, a literał, który znaczyłby co innego, jest odrzucany (0A000); indeks na zamianie kwoty na tekst albo liczbę → 42P17, jak w PostgreSQL. Do Javy idą grosze i tekst (wartość 32), więc `getBigDecimal` nie zależy od waluty. Testy: `tests/money_xml.rs`, Java `MoneyXmlTest`, sonda `money.sql`.

## 25f: audyt przed 0.13.0 (26 grudnia 2026)

**Próba przejścia:** bazy utworzone JAR-em 0.12.0 z Maven Central (zwykła, zaszyfrowana i „po awarii”), tym razem także z typami złożonymi, zakresami, `EXCLUDE`, `inet`, `timetz`, GIN na kilku kolumnach, kolumnami wirtualnymi i własnym agregatem, dały w nowej wersji te same 8432 linie wyników. Role, polityki
wierszy, partycje, `money`, `xml`, `pg_catalog`, `REINDEX`, `VACUUM` i odtwarzanie ze starej kopii z archiwum działają na nich od razu. 0.12.0 odmawia otwarcia formatu 29, a niezgodne wersje serwera i sterownika dają `08001`.

**Aplikacje:** KZ-Stargard 392/392, RealWorld 68/68, JPetStore 98/98, Quarkus 3 i 4, Micronaut, Spring Data JDBC, Jdbi i jOOQ bez nowych problemów. Dzięki `pg_catalog` działa też `meta()` w jOOQ. Pagila (`pg_dump`): 480 z 482 instrukcji i 122 209 wierszy, razem z partycjami (w 0.12.0 było 319);
brakuje indeksu GiST na `tsvector` i `tsvector_update_trigger`. Oryginalny generator jOOQ dla PostgreSQL potrzebuje jeszcze `information_schema._pg_truetypid`, ale mamy własny.

**Audyt:** próby obejścia uprawnień i polityk (partycje wprost, widoki, `SECURITY DEFINER`, `COPY`, `query_to_xml`, `MERGE`, `ON CONFLICT`, `EXPLAIN`, funkcja w warunku) oraz mieszanki nowych funkcji na tabeli z podpartycjami nie znalazły błędów. Długie przebiegi losowe z nowymi ziarnami (26 zestawów: uszkodzone
strony i pliki, fuzzing, zmiany schematu, partycje, uprawnienia, RLS, kilku piszących, planista 60 tys. rund) też są czyste.

**Szybkość:** proste zmiany danych wróciły do poziomu 0.12.0; pomiary i wyjaśnienie reszty na końcu `benchmarks.md`.

**Zależności:** `lz4_flex` 1.0 (bez `unsafe`, szybszy; stare pliki czytają się bez zmian), `proc-macro2`, `cargo audit` bez uwag. `mimalloc` zostaje przy 0.1.52: w 3.7.3 nie da się już wybrać wersji 2, a wersja 3 wywracała proces Javy.

## Przygotowanie wydania 0.13.0 (26 grudnia 2026)

Kod taki sam jak po 25f, więc jego próby są ważne. Nowe porównanie z H2 i SQLite (koniec `benchmarks.md`), wersja w README i na stronie. Suma plików opublikowanych w grudniu to 284,5 MB z 300 MB, a 0.13.0 zajmie ok. 45 MB. Najpierw publikacja miała z tego powodu czekać na styczeń, ale właściciel postanowił wydać ją 26 grudnia.

## 26a: braki z Pagili (26 grudnia 2026)

Zrzut bazy Pagila wczytywał się w 25f bez dwóch instrukcji z 482. Obie dotyczyły pełnego tekstu.

- **`tsvector_update_trigger(kolumna, konfiguracja, teksty...)`** to gotowa funkcja wyzwalacza z PostgreSQL: przy każdym `INSERT` i przy `UPDATE`, który ustawia któryś z tekstów, wpisuje do wiersza ich wektor. Teksty są dzielone osobno, a numery pozycji biegną przez wszystkie
  (stop-słowo na końcu tytułu też zajmuje miejsce, więc to nie to samo co `||` dwóch wektorów). Funkcja jest w silniku, nie w katalogu; w opisie wyzwalacza ma schemat `pg_catalog`, więc format pliku się nie zmienił. Wersja 0.13.0 otworzy taki plik, ale zapis do tej tabeli da w niej błąd 42883.
- **`USING gist` na `tsvector`** buduje GIN i ostrzega, tak jak `USING hash` buduje B+drzewo. GiST w PostgreSQL trzyma skrót słów i odsiewa pomyłki na wierszu, GIN trzyma same słowa: wynik zapytań jest ten sam, a osobna budowa indeksu nic by aplikacji nie dała. `pg_get_indexdef` pokazuje prawdę, czyli `USING gin`.
- `tsvector_update_trigger_column` → 0A000: nazwę konfiguracji bierze z kolumny typu `regconfig`, a takich kolumn nie mamy.
- Testy: `tests/tsvector_trigger.rs` (losowe zmiany w zwykłej i partycjonowanej tabeli wobec wektora liczonego osobno), tabela z tym wyzwalaczem w `schema_changes.rs`, sonda `tsvector_trigger.sql`.

## 26b: drobne instrukcje i oryginalny generator jOOQ (26 grudnia 2026)

- **`PREPARE` i `EXECUTE`**: sesja pamięta tekst instrukcji i typy parametrów, a `EXECUTE` zamienia się w tę instrukcję z podstawionymi wartościami i idzie zwykłą drogą. Dzięki temu plany z pamięci, blokady i wyniki porcjami działają bez osobnego kodu.
- **`LOCK TABLE`**: u nas pisze jedna transakcja naraz, więc blokadą jest sam pisarz trzymany do końca transakcji. Mocne tryby czekają jeszcze na tych, którzy zajęli wiersze przez `FOR UPDATE`. Czytelnicy nigdy nie czekają, w PostgreSQL przy `ACCESS EXCLUSIVE` tak.
- **`TABLESAMPLE`**: o tym, czy wiersz jest w próbie, decyduje skrót jego klucza i ziarna, jak losowanie przypisane do wiersza na stałe. Próba jest więc ta sama przez indeks, w JOIN-ie i przy pełnym odczycie.
- **`ON CONFLICT DO SELECT`** (nowość PostgreSQL 19), `DISCARD`, `SHOW ALL`, `ANALYZE` bez skutku, ok. 25 funkcji. Numer z `txid_current` to numer commitu, którym transakcja się stanie, dlatego funkcja potrzebuje pisarza. `erf` i `gamma` liczy crate `libm`, bo wynik ma być ten sam na każdym systemie.
- **Oryginalny generator jOOQ** (`PostgresDatabase`) po dodaniu `_pg_truetypid` kończył się bez błędu, ale bez enumów, domen i funkcji: błędy zapytań tylko loguje, a możliwości bazy sprawdza w `information_schema.tables`. Podsłuchanie zapytań pośrednikiem na połączeniu pokazało, czego brakuje: tabel systemowych
  w `tables` i `columns`, `specific_name` z numerem funkcji, `nameconcatoid` i pustych kolumn długości w `routines` i `parameters`. Teraz daje te same klasy co nasz.
- Znalezione przy okazji: `json::regtype` wypisywał się w cudzysłowie, a `'left(text,int)'::regprocedure` było błędem składni.
- Testy: `tests/prepared.rs`, `EXECUTE` w `write_paths.rs`, `DO SELECT` w `differential.rs`, Java `PrepareTest` i `JooqGeneratorTest`, sonda `prepared.sql`.

## 26c: nieskończone daty, `NaN` i daty pisane po ludzku (26 grudnia 2026, format 30)

- **`infinity`** to skrajna liczba, która mieści się w typie: w dacie największy `i32`, w chwili największy `i64`, w interwale wszystkie trzy pola naraz (`-infinity` = najmniejsze). Zapis w wierszu i w kluczu został więc ten sam, a kolejność w indeksie wychodzi sama. Każde działanie na dacie pyta najpierw `is_finite`.
- **`numeric`** nie ma takiego miejsca na skraju, bo może być dowolnie duży. Trzy wartości specjalne mają niemożliwą skalę (`2^20` i dalej), a w kluczu bajty, które ustawiają je za wszystkimi liczbami; `NaN` jest największy i równy sobie, jak w PostgreSQL.
- **Format 30**: taki wiersz może dopisać zwykły `INSERT`, bez żadnej zmiany schematu. Wersja 0.13.0 wzięłaby go za uszkodzony, dlatego numer 30 dostaje plik przy pierwszym commicie, a nie dopiero przy `CREATE` albo `ALTER`.
- **Daty**: najpierw działa dotychczasowy szybki czytnik ISO, a dopiero gdy odrzuci tekst, nasz ogólny (`datetime/words.rs`): dzieli tekst na pola i nadaje im znaczenie po kolei, zależnie od tego, co już wiadomo. `1/8/1999` to 8 stycznia, bo PostgreSQL domyślnie czyta miesiąc jako pierwszy.
- **`today` i `now`** znaczą początek transakcji. Instrukcja z takim słowem nie zapamiętuje planu, bo jutro znaczyłaby co innego. W `DEFAULT`, `CHECK`, widoku i indeksie PostgreSQL zamienia `'today'` na stałą z dnia utworzenia, co prawie zawsze jest błędem autora; my zgłaszamy `0A000` z podpowiedzią `current_date`.
- **Rzutowanie tekstu na datę** nie jest już niezmienne, bo tekst z kolumny może być słowem `today`: nowy indeks na `s::date` → 42P17, jak w PostgreSQL. Stare indeksy działają dalej.
- **JDBC** jak w pgjdbc: `LocalDate.MAX`, `OffsetDateTime.MIN` itd. w obie strony, umówione stałe w `java.sql.Date` i `Timestamp`, `NaN` z `numeric` jako `Double`. Protokół bez zmian, bo liczby są te same.
- Testy: `tests/special_values.rs` (losowe daty w 13 zapisach, `JADEITE_DATES_ROUNDS`/`SEED`; plik `format30.jdt`), nowe wartości w `differential.rs` i `extreme_arguments.rs`, losowe sklejki słów w `datetime/words.rs`, Java `InfinityTest`, sondy `infinity.sql` i `date_input.sql`.

## 26d: kursory poza funkcją i `refcursor` (26 grudnia 2026)

- **Kursor to gotowa lista wierszy z zakładką.** `DECLARE` liczy całe zapytanie i odkłada wiersze w sesji, a `FETCH` tylko przesuwa zakładkę. Kursor widzi więc zawsze stan z chwili otwarcia, a `FETCH`, `MOVE` i `CLOSE` nie dotykają bazy i nie czekają na pisarza. Cena: cały wynik leży w pamięci.
- **Jedno miejsce dla SQL i PL/pgSQL.** Zmienna `refcursor` to zwykły tekst z nazwą kursora, dlatego można ją przekazać do innej funkcji albo zwrócić. Bez sesji (`Db::query`) kursory leżą w zmiennej wątku i znikają z końcem najbardziej zewnętrznej funkcji.
- **Poruszanie się** (`cursor::Walk`) odtwarza PostgreSQL krok po kroku, bo od drogi zależy, kiedy `NO SCROLL` zgłosi błąd: `FETCH LAST` idzie na koniec i cofa się o wiersz, więc jest błędem, a `ABSOLUTE 4` z wiersza drugiego nie.
- **`WHERE CURRENT OF`**: zapytanie kursora dostaje ukrytą ostatnią kolumnę z kluczami głównymi swoich tabel, a warunek zamienia się w zwykłe `klucz = wartość`. PostgreSQL pamięta położenie wiersza w pliku i przy złączeniach oraz sortowaniu wymaga `FOR UPDATE`; u nas nie trzeba.
- **Protokół bez zmian**: `refcursor` idzie do Javy jak `ENUM`, czyli tekst z nazwą typu, a `getObject` wysyła `FETCH ALL IN "nazwa"`, tak jak pgjdbc.
- Poprawione przy okazji: `FOR r IN kursor` zakłada własną zmienną `r`, a `MOVE FORWARD 0` na wierszu daje `ROW_COUNT` 1. Nasz test z 0.9.0 oczekiwał zera, bo nikt tego nie sprawdził z PostgreSQL.
- Testy: `tests/cursors.rs` (losowe przejścia wobec modelu, `JADEITE_CURSOR_ROUNDS`/`SEED`), Java `CursorTest`, sonda `cursors.sql`.

## 26e: klucze z okresem ważności (26 grudnia 2026)

- **Po co**: cennik, w którym jeden towar ma wiele cen, ale w każdym dniu tylko jedną. `PRIMARY KEY (item, valid WITHOUT OVERLAPS)` pilnuje, żeby okresy na siebie nie zachodziły, a `FOREIGN KEY (item, PERIOD during)`, żeby sprzedaż miała cenę przez cały swój okres (może ją złożyć z kilku wierszy cennika).
- **Klucz to `EXCLUDE` pod inną nazwą**: ten sam indeks zakresów, `=` na zwykłych kolumnach i `&&` na okresie, ze znacznikiem `Index::period`. Klucz główny ma dodatkowo `Index::primary`, a wiersze leżą według ukrytych numerów, jak przy `PRIMARY KEY DEFERRABLE`, bo okres nie jest równością i nie może układać tabeli.
- **Klucz obcy** zbiera wiersze tabeli wskazywanej, które zachodzą na okres, i sprawdza, czy ich suma go zawiera. Przy zmianie wiersza wskazywanego liczy się tylko część wspólna starego okresu i okresu wiersza wskazującego: ona musi dalej być pokryta. Skrócenie okresu wiersza wskazującego niczego nie sprawdza, więc można go nawet opróżnić; tak działa PostgreSQL.
- **Pusty okres** jest zawsze błędem (23514), także gdy przez NULL w innej kolumnie wiersz nie ma wpisu w indeksie. To jedyny błąd, który wyłapało dopiero uruchomienie testu regresji PostgreSQL (`without_overlaps.sql`) na naszej bazie; reszta komunikatów i wyników zgodziła się, poza partycjami (PostgreSQL podaje w błędzie nazwę partycji) i rzeczami, których jeszcze nie ma (`INHERITS`, własne zakresy, `USING INDEX`).
- `GROUP BY item, valid` pozwala czytać pozostałe kolumny, jak przy zwykłym kluczu głównym (`Table::determining_key`).
- Bez zmiany protokołu; w pliku dwa nowe rodzaje indeksu zakresów i lista kluczy obcych z okresem (format 30, niewydany).
- Znalezione przy okazji, do 26h: `DROP CONSTRAINT` klucza głównego nie zauważa widoku, który przez `GROUP BY` na nim polega; taki widok potem daje błąd 42803 (PostgreSQL odmawia albo usuwa widok przy `CASCADE`).
- Testy: `tests/periods.rs` (losowe zmiany wobec modelu na zbiorach dni, `JADEITE_PERIOD_ROUNDS`/`SEED`), Java `PeriodTest`, sonda `periods.sql`, plik `format30_periods.jdt`.

## 26f1: `macaddr`, braki widoków i `USING INDEX` (26 grudnia 2026)

- **`macaddr` i `macaddr8`** (`sql/mac.rs`): 6 albo 8 bajtów, tekst w siedmiu zapisach jak w PostgreSQL, do Javy jako tekst. Kody 42 i 43 w katalogu, format 30 bez podbijania.
- **Widok ma znaczyć zawsze to samo.** Dotąd zapisany tekst `a NATURAL JOIN b` albo `USING (x)` zaczynał znaczyć co innego, gdy ktoś dodał do tabeli kolumnę o pasującej nazwie: pierwszy widok po cichu dawał inne wiersze, drugi przestawał działać. PostgreSQL pamięta w widoku numery kolumn, my tekst, więc tekst musi być jednoznaczny:
  `NATURAL` jest zapisywane jako `USING`, gołe nazwy dostają nazwę tabeli, a przed dodaniem kolumny, która by się pomyliła, tabela w widoku dostaje listę własnych nazw: `public.b AS b(x, q)`. To zwykła składnia SQL (`FROM t AS k(one, two)`), którą przy okazji trzeba było obsłużyć dla tabel. Ta sama lista pozwoliła na `RENAME COLUMN` kolumny z `USING`.
- **Wartości domyślne kolumn widoku** leżą w opisie widoku (wersja 6). Przy zapisie przez kilka widoków wygrywa wartość z widoku najbardziej zewnętrznego, dopiero na końcu ta z tabeli.
- **`CREATE RECURSIVE VIEW`** zamienia parser na zwykły widok z `WITH RECURSIVE`.
- **`USING INDEX`**: dla `UNIQUE` wystarczy zmienić znacznik w opisie indeksu. Klucz główny układa u nas wiersze tabeli, więc tabela jest przepisywana, a indeks znika.
- **`ALTER SEQUENCE ... RENAME TO`**, którego brakowało, razem z poprawianiem tekstów i kolumny SERIAL.
- Testy: `tests/view_columns.rs`, nowa zasada w `schema_changes.rs` (dodanie kolumny, zmiana nazwy ani schematu nie zmienia kolumn ani wierszy żadnego widoku), nowe typy w `net_types.rs`, `write_paths.rs`, `differential.rs` i `corruption.rs`, Java `NetTest`, sondy `macaddr.sql` i `view_columns.sql`.

## 26f3: własne operatory (27 grudnia 2026)

- **`CREATE OPERATOR === (LEFTARG = int, RIGHTARG = int, FUNCTION = near)`** daje funkcji znak. `a === b` to potem zwykłe wywołanie `near(a, b)`, więc prawa zapisu, blokady i błędy działają jak przy funkcji. Znak może już istnieć: `+` dla własnego typu złożonego. Są też operatory przedrostkowe, `ALTER`/`DROP OPERATOR`, komentarze, właściciele i `SET SCHEMA`.
- **Wybór operatora** jak w PostgreSQL potrzebuje listy operatorów wbudowanych, a u nas żyły one tylko w kodzie. Powstała tabela 629 operatorów z numerami PostgreSQL (`pg/operators.rs`); przy okazji wypełnia widok `pg_operator`, dotąd pusty. Test sprawdza każdy jej wiersz z tym, co naprawdę liczy silnik.
- **Zapisane teksty**: w CHECK-ach, widokach i indeksach operator użytkownika jest zawsze zapisany ze schematem, a bez schematu znaczy wbudowany. Dzięki temu nowy operator nie zmieni działania starych widoków, a stare bazy nie wymagają żadnej konwersji. Zapis `OPERATOR(...)` ma inną siłę wiązania niż `*`, więc widok z `a * 2 + 1` i własnym `*` prosi o nawiasy,
  zamiast po cichu policzyć co innego.
- **Miejsca bez zapisanego operatora** (`IN`, `CASE x WHEN`, `BETWEEN`...) znają tylko operatory wbudowane; gdyby miał tam zadziałać własny, jest błąd 0A000.
- **Szybkość**: baza bez własnych operatorów sprawdza jedną liczbę, pomiar prostych zapytań bez zmian.
- **Format 30**: w katalogu klucz ze znacznikiem 18.
- Testy: `tests/operators.rs`, operatory w `schema_changes.rs` (180 rund) i `corruption.rs`, plik wzorcowy `format30_operators.jdt`, zapis z `pg_dump`, Java `FlywayTest`, sonda `user_operators.sql`. Zniknęła jedna świadoma różnica: nieistniejący schemat w `OPERATOR(app.+)` daje teraz 3F000, jak w PostgreSQL.

## 26f2: własne typy zakresów (27 grudnia 2026)

- **`CREATE TYPE span AS RANGE (subtype = time)`** tworzy od razu dwa typy: zakres `span` i wielozakres `span_multirange`. Mają jedną definicję i jeden numer (`RangeKind::User`), więc cały kod sześciu wbudowanych zakresów (działania na listach, klucze, `gist`, `EXCLUDE`, agregaty) działa bez kopii. Końcem może być każdy typ, który da się posortować,
  także `ENUM`, domena, typ złożony, tablica i inny zakres.
- **Bez postaci kanonicznej**: `[1,5)` i `[1,4]` są przy własnym typie różne, bo tylko autor typu wiedziałby, że to to samo (w PostgreSQL służy do tego funkcja `canonical` w C, której nie da się u nas wczytać).
- **Konstruktor** `span('8:00', '16:00')` nie jest osobną funkcją, tylko wynika z nazwy typu, więc działa też po jej zmianie. Ceną jest zasada, że funkcja i zakres nie mogą się w jednym schemacie nazywać tak samo.
- **`gist` dla dowolnych końców**: położenie to pierwsze 8 bajtów klucza końca, więc indeks jest nadzbiorem, a wiersz i tak sprawdza cały WHERE.
- **Format 30**: w katalogu osobny wpis zakresu (rodzaj 4) i krótki wpis wielozakresu (rodzaj 5), kody typów 44 i 45.
- Znalezione po drodze: zmiana etykiety `ENUM` psuła CHECK z zakresem etykiet w tekście, indeks gubił wiersze przy zakresie zakresów, a sterownik pokazywał `range` zamiast nazwy typu parametru.
- Testy: `tests/user_ranges.rs` (11 rodzajów końców wobec modelu zbiorów punktów), własne zakresy w `schema_changes.rs`, `write_paths.rs`, `differential.rs`, `corruption.rs`, plik wzorcowy `format30_user_ranges.jdt`, Java `RangeTest`, `FlywayTest`, `JooqGeneratorTest`, sonda `user_ranges.sql`.

## 26g1: własne konfiguracje pełnego tekstu (27 grudnia 2026)

- **Po co**: `to_tsvector('english', ...)` ma z góry ustalone słowa pomijane i stemmer. Teraz można dodać swoje: `CREATE TEXT SEARCH DICTIONARY` mówi, co zrobić ze słowem (pominąć, zamienić na synonim, zamienić całe wyrażenie, uciąć końcówkę), a `CREATE TEXT SEARCH CONFIGURATION`, przez które słowniki i w jakiej kolejności idą słowa.
- **Skąd lista słów** (decyzja właściciela): z pliku w `tsearch_data/` obok bazy, jak w PostgreSQL, albo wprost w SQL (`StopWordList = 'i, oraz'`), bo baza wbudowana nie zawsze ma swój katalog. Treść jest czytana raz i leży w pliku bazy, więc kopia zapasowa jest kompletna, a zniknięcie pliku niczego nie psuje.
- **`regconfig` w kolumnie**: każdy wiersz może mieć własny język. Wartość to numer konfiguracji, więc zmiana nazwy nic nie psuje. Jest też `tsvector_update_trigger_column` i ustawienie `default_text_search_config`.
- **Funkcje do zaglądania do środka**: `ts_debug`, `ts_parse`, `ts_token_type`, `ts_lexize`, `ts_stat`, a także `ts_rewrite`, `json(b)_to_tsvector` i `ts_headline` dla JSON-a (iteracyjnie, więc głęboki dokument nie wyczerpie stosu).
- **Zapisane teksty**: nazwa konfiguracji to zwykły napis w wywołaniu funkcji, więc trzeba go rozpoznać, dopisać schemat i poprawiać przy `RENAME`, także w samym `DEFAULT 'nazwa'`.
- **Indeks a usunięta konfiguracja**: PostgreSQL pozwala usunąć konfigurację, której numer leży w wierszach, a potem indeks `to_tsvector(lang, body)` daje błędy. U nas `DROP` odmawia (2BP01).
- **Znalezione przez losowy test schematu**: brak `regdictionary` w `pg_type` i brak klasy operatorów dla indeksu na `regconfig` w `pg_index`.
- **Znalezione przy sprawdzaniu**: `tsquery` budowane w pętli przepełniało stos wątku Javy (błąd od 8c1). Odczyt drzewa jest teraz bez rekurencji, a nowe zapytanie ma do 500 poziomów (zapisane do 1000 dalej się czytają); pilnuje tego `deepest_inputs_fit_on_a_small_stack`.
- **Format 30**: znaczniki katalogu 19, 20 i 21. Protokół bez zmian (do Javy tekst, jak `regclass`).
- Testy: `tests/text_search_config.rs` (losowe listy słów wobec modelu), `schema_changes.rs`, `corruption.rs`, plik wzorcowy `format30_text_search.jdt`, Java `CatalogTest` i `FlywayTest`, sonda `text_search_config.sql`.

## 26g2: słowniki `ispell` (27 grudnia 2026)

- **Po co**: stemmer ucina końcówki według ogólnych zasad, a `ispell` zna prawdziwe słowa. Lista ma słowa podstawowe z oznaczeniami (`sky/A`), a reguły mówią, co znaczy oznaczenie („po spółgłosce `y` zmienia się w `ies`”), więc `skies` wraca dokładnie do `sky`. Czego słownik nie zna, to dostaje następny z listy konfiguracji.
- **Jakie pliki**: Ispell (dawny zapis), MySpell i Hunspell, z oznaczeniami jednoznakowymi, dwuznakowymi i liczbowymi, skrótami `AF` i wyrazami złożonymi (`footballklubber` → `foot`, `ball`, `klubber`). Można je też podać wprost w SQL (`DictList`, `AffList`). Gotowych słowników nie dołączamy, bo mają własne licencje.
- **Budowa nasza, wyniki jak w PostgreSQL** (także ich kolejność, bo widać ją w `ts_lexize`): zamiast drzewa z liter posortowana lista słów w jednym tekście, reguły w tablicy skrótów według końcówki, a dzielenie wyrazów złożonych bez rekurencji i z limitem kroków, bo liczba podziałów może rosnąć wykładniczo (w PostgreSQL bez limitu).
- **Szybkość** (235 tys. słów, 4,4 tys. reguł): budowa słownika ok. 60 ms, raz na proces; jedno słowo tekstu ok. 3 µs (`simple`: 0,25 µs). Transakcja zmieniająca schemat czyta opisy słowników przy każdej instrukcji, więc gotowe słowniki z ostatniego wczytania zostają w pamięci (`tsobject::RECENT`); bez tego 20 instrukcji DDL trwało 1,4 s, teraz 70 ms.
- **Świadoma różnica**: błędne oznaczenia na liście słów są zgłaszane od razu przy `CREATE`; PostgreSQL bez wyrazów złożonych zgłasza je dopiero przy szukaniu takiego słowa.
- **Przy okazji** poprawione z 26g1: nazwa opcji w cudzysłowie zachowuje wielkość liter, więc `"DictFile"` jest odrzucana (22023), jak w PostgreSQL.
- **Format 30**: rodzaj słownika `4`, treść plików pod numerami 4 (`.dict`) i 5 (`.affix`).
- Testy: `tests/ispell.rs` (losowe reguły wobec modelu, który odmienia słowa w przód; zepsute pliki), `schema_changes.rs`, `corruption.rs`, plik wzorcowy `format30_ispell.jdt`, sonda `ispell.sql` z własnymi plikami w `tests/data/postgres/tsearch_data/`. Wszystkie przykłady `ispell` z testów PostgreSQL dają te same wyniki.

## 26h: audyt i próby przed 0.14.0 (27 grudnia 2026)

- **Znaleziony i poprawiony błąd**: `SELECT id, name FROM t GROUP BY id` wolno napisać tylko dlatego, że `id` jest kluczem głównym (jeden `id` = jedna nazwa). Widok z takim zapytaniem zależy więc od klucza, a `DROP CONSTRAINT` tego nie widział i zostawiał widok, który przestawał działać. Teraz odmawia (2BP01) albo z `CASCADE` usuwa też widok. Tak samo z politykami wierszy, widokami zmaterializowanymi, partycjami i kluczem z okresem.
- **Próba przejścia z 0.13.0**: baza utworzona opublikowanym JAR-em (zwykła, zaszyfrowana i zamknięta czysto), otwarta w 0.14.0: 3077 linii wyników identycznych w każdej z trzech. Na starym pliku działają nowości 0.14.0, `REINDEX`, `VACUUM` i odtworzenie ze starej kopii z archiwum WAL. Wersja 0.13.0 odmawia otwarcia formatu 30 z czytelnym błędem.
- **Aplikacje**: KZ-Stargard 392/392, JPetStore 98/98, RealWorld, Quarkus 3 i 4, Micronaut, Spring Data JDBC, Jdbi i jOOQ (znany wyjątek: wiązanie `bit`). Pagila: 482 instrukcje i 122 209 wierszy, nic nie pominięte. Zrzut w stylu `pg_dump` ze wszystkimi nowymi obiektami: 34 instrukcje, nic nie pominięte.
- **Sprawdzone ręcznie**: kursory z partycjami i politykami, `ON CONFLICT DO SELECT` z politykami, klucze z okresem z `MERGE`, własne operatory i zakresy po zmianach nazw i schematów, próby obejścia uprawnień nowymi funkcjami. Zostały dwie drobne różnice: `DROP TABLE` przy otwartym kursorze jest dozwolone (PostgreSQL 55006), a `EXECUTE` po `ADD COLUMN` oddaje nową kolumnę (PostgreSQL 0A000).
- **Obciążenie z wielu wątków** (kursory, `LOCK TABLE`, `EXECUTE`, klucze z okresem, savepointy; w pamięci, w pliku i po TCP, z `concurrentWrites` i bez): sumy dokładne, bez zawieszeń.
- **30 długich przebiegów losowych** z nowymi ziarnami: bez błędów. `write_paths.rs` ma nową drogę: kursor z `WHERE CURRENT OF`, a `schema_changes.rs` usuwa klucze główne i tworzy widoki, które od nich zależą.
- **Szybkość**: praktycznie bez zmian wobec 0.13.0; wyjątki opisuje `docs/benchmarks.md`. **Zależności**: `lz4_flex` 1.0.1; reszta była najnowsza, `cargo audit` bez uwag.

## Przygotowanie wydania 0.14.0 (27 grudnia 2026)

Kod taki sam jak po 26h, więc jego próby są ważne. Nowe porównanie z H2 i SQLite (koniec `benchmarks.md`), wersja w README i na stronie. Przy okazji wyjaśnione, czemu „join + group by” skacze między przebiegami: zależy od ułożenia pamięci procesu, w obu wersjach.
Decyzje właściciela: generator jOOQ ma w 0.15.0 sam dopisywać rzutowanie (`bit`, `vector`, `tsvector`), a usuwanie tabeli z otwartym kursorem i `EXECUTE` po `ADD COLUMN` zostają dozwolone, bo nic nie psują.

## 27a: typy geometryczne (27 grudnia 2026)

- **Typy**: `point`, `line`, `lseg`, `box`, `path`, `polygon`, `circle` i ich tablice (w `box[]` elementy rozdziela średnik), 157 operatorów i 78 funkcji z PostgreSQL. Osobny kod (`geo.rs`), napisany według zachowania PostgreSQL, nie skopiowany. Porównanie z wynikami testów regresji PostgreSQL: 384 zgodne, 2 różne, obie przez wewnętrzną funkcję `poly_center`, której nie mamy.
- **Tolerancja**: współrzędne różniące się najwyżej o 0,000001 są „równe”, a `=` dla `box`, `path` i `circle` porównuje tylko pole albo liczbę punktów. Dlatego te typy nie mają kolejności ani kluczy, jak w PostgreSQL.
- **Operatory z jednej tabeli**: `pg/operators.rs` zasila i `pg_operator`, i wybór wariantu, więc katalog nie może się rozjechać z tym, co działa.
- **Znaleziony problem z aktualizacją**: plik z 0.14.0, w którym ktoś miał własny typ `point`, `path` albo `box`, nie dawał się odczytać, bo nazwa zaczęła znaczyć typ wbudowany. Teraz w takiej bazie nazwa bez schematu dalej znaczy typ użytkownika (także w funkcjach i zapytaniach aplikacji), a typ wbudowany to `pg_catalog.point`. Nowych typów o tych nazwach utworzyć się nie da.
- **Przy okazji** poprawiony starszy błąd: po `ALTER TYPE mood RENAME` albo `SET SCHEMA` zapisane wyrażenia z typem przed literałem (`mood 'ok'`) przestawały działać (42704), a `DROP TYPE` ich nie widział.
- **Błąd z 26g1**, znaleziony przez losowe testy: `x::regconfig` w widoku nie znajdował własnej konfiguracji podanej bez schematu (42704). Teraz szuka jej na ścieżce sesji, która czyta widok, jak PostgreSQL (`Literals::View`); w opisach tabel i domen bez zmian.
- **Java**: `getString` i `getObject` dają tekst PostgreSQL; protokół bez zmian (jak `ENUM`: nazwa typu i tekst).
- Testy: `tests/geometry.rs`, `schemas.rs`, nowe typy w `schema_changes.rs`, `write_paths.rs`, `corruption.rs` i `extreme_arguments.rs`, `GeometryTest`, sondy `geometry.sql` i `geometry_tables.sql`, pliki `format31_geometry.jdt` i `format30_user_types.jdt` (zapisany przez 0.14.0).
- **Wyniki PostgreSQL z CI** (11 165): poprawione cztery ostatnie cyfry odległości (własny `hypot`, dokładniejszy niż w `libm` i taki sam na każdym systemie) i porównanie krotek z figurami (0A000). Została jedna różnica: ostatnia cyfra sinusa w `circle::polygon` (`geometry.differences`).

## 27b: indeks na figurach, najbliższe miejsca, `EXCLUDE` (27 grudnia 2026)

- **Pomysł**: zwykłe B+drzewo układa rzeczy w jednej linii, a figury leżą na płaszczyźnie. Każda figura dostaje więc prostokąt, w którym się mieści, a jego lewy dolny róg numer na „krzywej Z” (na zmianę bit x i bit y): miejsca bliskie na mapie mają zwykle bliskie numery, trochę jak kody pocztowe. Figury są jeszcze podzielone na poziomy według rozmiaru, żeby jedna ogromna nie psuła szukania małych.
- **Dlaczego nie drzewo jak w PostgreSQL** (R-drzewo): WAL, MVCC, `VACUUM`, sprawdzanie pliku i `concurrentWrites` działają na zwykłym drzewie bez żadnej zmiany. Tak samo zrobiony jest indeks zakresów (24d).
- **Szukanie w oknie**: odczyt po kolei według numerów, a po 16 nietrafionych wpisach z rzędu skok do następnego numeru, który leży w oknie.
- **Najbliższe**: kolejka części płaszczyzny ułożona według najmniejszej możliwej odległości. Najbliższa część jest dzielona na pół, aż zostaną wiersze, więc `LIMIT 10` kończy pracę po kilkudziesięciu wpisach. Wiersze bez wartości są na końcu, jak w PostgreSQL.
- **`EXCLUDE`**: `&&` dla `box`, `polygon` i `circle`, `~=` dla wszystkich czterech, także razem z zakresami i zwykłymi kolumnami.
- **Błędy znalezione po drodze**: `&&` maleńkich wielokątów nie jest symetryczne (tolerancja), więc konflikt liczy się w tej samej kolejności co w PostgreSQL, a kontrola pliku wymaga konfliktu w obie strony; najbliższe prostokąty przy punkcie podanym parametrem dawały fałszywe „uszkodzenie indeksu” (wykrył to dopiero pomiar szybkości, teraz ma test).
- Testy: `tests/geometry_index.rs` (losowo wobec pełnego skanu, ponad 600 tys. zapytań w długim przebiegu), figury w `write_paths.rs`, `schema_changes.rs`, `corruption.rs` i `concurrent_writes.rs`, Java `GeometryTest`, plik `format31_geometry_index.jdt`, sonda `geometry_index.sql`.
- **Wyniki PostgreSQL z CI** (11 241): pięć różnic, wszystkie w tabeli z figurami, które mają NaN albo nieskończoność. Indeks w PostgreSQL gubi wtedy wiersze (`DELETE` zostawił punkty leżące w prostokącie) albo daje XX000; u nas wynik jest taki jak bez indeksu.
  Które wiersze PostgreSQL zgubi, zależy od przebiegu (remisy przy wstawianiu do `gist` rozstrzyga losowo), więc zadanie CI `postgres` bywało czerwone. Od 28 grudnia 2026 takie figury są w `geometry_index.sql` w osobnej tabeli bez indeksu, a plik `.differences` zniknął.
- **Krótsze CI** (decyzja właściciela): `schema_changes.rs` zajmował 30 z 52 minut na `ubuntu-latest`, więc ma domyślnie 50 rund (debug 8), a długi przebieg z nowymi ziarnami robi się u siebie po każdym kroku zmieniającym schemat.

## 27c: dziedziczenie tabel, `INHERITS` i `ONLY` (28 grudnia 2026)

- **Co to jest**: jak `extends` w Javie. `car INHERITS (vehicle)` ma kolumny rodzica i własne, a `SELECT * FROM vehicle` pokazuje też wiersze z `car`. Inaczej niż przy partycjach rodzic ma własne wiersze, a dziecko może mieć dodatkowe kolumny, inną ich kolejność i kilku rodziców.
- **Pomysł**: opis tabeli w katalogu dotyczy tylko jej samej, więc klucze obce, indeksy i DDL nie wymagały zmian. Gdy instrukcja wymienia tabelę bez `ONLY`, dostaje „tabelę rodzinną”, której liśćmi są ona i wszyscy potomkowie. Odczyt i zapis idą więc drogami partycji, a po drodze wiersz dziecka jest przycinany do kolumn rodzica i z powrotem składany.
- **Skąd kolumna pochodzi**: dziecko zapamiętuje tylko, czy ma ją wyłącznie po rodzicach. Ilu ich jest (`attinhcount`), wynika z opisów rodziców, więc nie ma licznika, który mógłby się rozjechać.
- **Zmiany schematu** schodzą na dzieci według reguł PostgreSQL (`ONLY` przy tym, co musi objąć dzieci, → 42P16). `DROP COLUMN` zabiera kolumnę dziecku tylko, gdy nie ma jej ono po nikim innym ani własnej.
- **Błędy znalezione przez testy**: warunek na `tableoid` trafiał w indeks na pierwszej własnej kolumnie dziecka (ta sama liczba porządkowa) i gubił wiersze; `ADD COLUMN ... NOT NULL` nie dochodził do wnuka, który miał już taką kolumnę bez NOT NULL; ten sam `CHECK` zapisany w dwóch schematach (`f(id)` i `public.f(id)`) był uznawany za inny, także przy `ATTACH PARTITION`.
- Pierwsza wersja testu losowego nie wykrywała błędu z `tableoid`, gdy wprowadzić go celowo, więc dostała warunki na samym `tableoid` i indeksy na własnych kolumnach dzieci.
- Test `schema_changes.rs` nie dopuszczał udokumentowanej odmowy przy `DROP OWNED ... CASCADE` (konfiguracja pełnego tekstu używana przez indeks); poprawiony test, nie baza.
- Testy: `tests/inheritance.rs` (losowo: zmiana całej rodziny wobec `ONLY` na każdej tabeli osobno w drugiej bazie), rodziny w `differential.rs`, `schema_changes.rs` i `corruption.rs`, Java `InheritanceTest`, plik `format31_inherits.jdt`, sonda `inheritance.sql`.
- Długi przebieg `schema_changes.rs`: 4 × 50 rund, ziarna 271000, 271100, 271200 i 271300, bez błędów.
- Szybkość wobec wersji sprzed kroku (`jdbc/benchmark` i `bench.rs`, 5 przebiegów na zmianę, mediany): bez zmian, wszystko w granicach ±4%.

## 27d1: rozszerzenia, `uuid-ossp` i `fuzzystrmatch` (28 grudnia 2026)

- **Co to jest**: jak zależność w Mavenie, tylko dodawana do bazy. `CREATE EXTENSION fuzzystrmatch` włącza zestaw gotowych funkcji, a `DROP EXTENSION` go wyłącza.
- **Pomysł**: kod rozszerzeń jest w bibliotece zawsze, ale jego funkcje trafiają do katalogu dopiero przy `CREATE EXTENSION`, i to jako zwykłe funkcje użytkownika. Zamiast treści mają nazwę funkcji w Ruście (`fuzzystrmatch/soundex`), jak metoda `native` w Javie. Dzięki temu uprawnienia, schematy, zależności widoków i indeksów działają bez osobnego kodu.
- **Szybkość**: wywołanie nie przechodzi przez drogę funkcji użytkownika (bez osobnego kontekstu i planu treści), tylko działa jak funkcja wbudowana (`Scalar::Native`), więc jest też liczone przy wyborze indeksu.
- **Własność**: jak w PostgreSQL funkcje należą do administratora, a samo rozszerzenie do roli, która je włączyła. Dlatego zwykła rola może usunąć całe rozszerzenie, ale nie zmieni jednej jego funkcji.
- **Algorytmy** są napisane od nowa według reguł, bez kopiowania kodu PostgreSQL. `uuid_generate_v1` używa losowego numeru zamiast adresu karty sieciowej (nie zdradza komputera). Nowa zależność: `sha1` (dla `uuid_generate_v5`), z tej samej rodziny co `sha2`.
- **Świadoma różnica**: w zapisanych wyrażeniach jest sama nazwa funkcji, więc gdy użytkownik ma już własną funkcję o tej samej nazwie i używa jej w zapisanym wyrażeniu, `CREATE EXTENSION` albo `SET SCHEMA`, które zmieniłyby jego sens, dają 0A000.
- **Błąd znaleziony przez testy losowe**: `pg_extension` wskazywało schemat `public` dla wbudowanego `vector` także po usunięciu tego schematu.
- Testy: `tests/extensions.rs`, rozszerzenia w `schema_changes.rs`, `corruption.rs` i `extreme_arguments.rs`, Java `FlywayTest`, plik `format31_extensions.jdt`, sonda `extensions.sql`.
- **Wyniki PostgreSQL z CI** (11 541): wszystkie kody słów i odległości zgodne; dwie różnice poprawione (brak `uuid_send`, kolejność sprawdzania przy `SET SCHEMA`: najpierw 42723).
- Długi przebieg `schema_changes.rs`: 4 × 50 rund, ziarna 274100, 274200, 274300 i 274400, bez błędów.

## 27d2: rozszerzenia `unaccent` i `tablefunc` (28 grudnia 2026)

- **`tablefunc`**: `crosstab` zamienia wiersze na kolumny (tabela przestawna, jak w Excelu), `connectby` czyta drzewo, `normal_rand` losuje liczby o rozkładzie normalnym. Pierwsze dwie dostają zapytanie jako tekst, a kolumny wyniku podaje wołający: `FROM crosstab('...') AS c(kto text, styczen int)`.
- **`unaccent`**: usuwa znaki diakrytyczne, jako funkcja i jako słownik pełnego tekstu, który nie kończy szukania, tylko podaje zmienione słowo następnemu (jak filtr w łańcuchu serwletów).
- **Skąd reguły**: pliku `unaccent.rules` nie skopiowaliśmy, bo to dane PostgreSQL. Większość reguł liczymy z rozkładu Unicode (`icu_normalizer`, już używany), a resztę (`ß` na `ss`, `ł` na `l`) bierzemy z tabeli Latin-ASCII projektu Unicode CLDR (`scripts/latin-ascii.py`, 726 linii, licencja Unicode-3.0, wpis w `NOTICE`). Wynik ma te same 2662 reguły co PostgreSQL 19 (kilka nowych liter może dojść z nowszym Unicode).
- **Do rozszerzenia należą teraz nie tylko funkcje**: także typy złożone (`tablefunc_crosstab_2`) i słowniki. Nie da się ich usunąć osobno, a `SET SCHEMA` i `DROP EXTENSION` obejmują wszystko.
- **Funkcja rozszerzenia może czytać bazę**: dostaje do ręki tylko „wykonaj zapytanie do odczytu”, w roli wołającego. `connectby` ma własny stos zamiast rekurencji, więc głębokie drzewo nie przepełni stosu wątku.
- **Błąd znaleziony przez sondę**: `connectby` z zapytaniem, które daje jedną kolumnę, kończyło się paniką; teraz 22023, jak w PostgreSQL.
- Szybkość: `unaccent` ok. 1 µs na krótki tekst, `crosstab` z miliona wierszy 0,25 s.
- Testy: `tests/extensions.rs`, rozszerzenia w `schema_changes.rs`, `corruption.rs` i `extreme_arguments.rs`, Java `FlywayTest`, plik `format31_extensions.jdt` (od nowa, format 31 nie był wydany), sondy `tablefunc.sql` i `unaccent.sql`.
- **Wyniki PostgreSQL z CI**: obie sondy (221 instrukcji) zgodne od razu, bez żadnej różnicy, także skróty MD5 z zamian `unaccent` w 22 zakresach znaków Unicode.
- Długi przebieg `schema_changes.rs`: 4 × 50 rund, ziarna 275100, 275200, 275300 i 275400; trzy zgłoszenia dotyczyły testu, nie bazy (typy i słownik rozszerzenia należą do administratora, więc zwykły właściciel słusznie dostaje 42501).

## 27d3: rozszerzenie `pgcrypto` (28 grudnia 2026)

- **Co daje**: skróty haseł (`crypt`, `gen_salt`), skróty danych (`digest`, `hmac`), szyfrowanie pojedynczych wartości (`encrypt`, `decrypt`) i wiadomości OpenPGP szyfrowane hasłem albo kluczem publicznym (`pgp_sym_encrypt`, `pgp_pub_encrypt`).
- **Podział pracy**: skróty, szyfry blokowe i arytmetyka na wielkich liczbach pochodzą z crate-ów RustCrypto (jak `MessageDigest` i `Cipher` w Javie), a formaty zbudowane na nich (tryby szyfrowania, zapis haseł, pakiety OpenPGP) są nasze. Nowe zależności: `aes` i `blake2` (były już pośrednio), `blowfish`, `cast5`, `des`, `ripemd`, `sha3`, `crypto-bigint`, `miniz_oxide`.
- **Czego nie daje się sprawdzić w CI**: szyfrów `bf`, `des` i `cast5`, bo PostgreSQL z OpenSSL 3 zwykle ich nie ma. Sprawdzają je opublikowane wektory testowe i próbki z GnuPG.
- **Sprawdzenie w obie strony z GnuPG 2.5**: 14 wiadomości utworzonych przez GnuPG (sześć szyfrów, trzy sposoby liczenia klucza z hasła, RSA, ElGamal, klucz z hasłem, ukryty odbiorca) czytamy my, a dziewięć naszych przeczytał GnuPG. Testy pgcrypto z PostgreSQL uruchomione poza repozytorium: różnice tylko w opcji `debug` i w ustawieniu `pgcrypto.builtin_crypto_enabled`.
- **Znaleziona przy okazji luka**: napisów oddzielonych nową linią (`'abc'`, nowa linia, `'def'`) nie łączyliśmy w jeden, choć każe tak standard SQL. Poprawione w lekserze, przy wczytywaniu skryptów i w sterowniku Javy.
- **Nowy rodzaj wyniku funkcji rozszerzenia**: `SETOF record` ze stałymi kolumnami (`pgp_armor_headers`).
- Szybkość (1 MiB na wartość, M-seria): `digest` SHA-256 1900 MB/s, `encrypt` AES 1200 MB/s, `pgp_sym_encrypt` 560 MB/s, `pgp_sym_decrypt` 760 MB/s.
- Testy: `tests/pgcrypto.rs` (także losowe psucie wiadomości, kluczy i pancerza oraz przerywanie długiego liczenia), rozszerzenie w `schema_changes.rs`, `corruption.rs` i `extreme_arguments.rs`, Java `FlywayTest`, plik `format31_extensions.jdt` (od nowa), sonda `pgcrypto.sql`.
- Długi przebieg `schema_changes.rs`: 4 × 50 rund, ziarna 276100, 276200, 276300 i 276400, bez uwag.
- Rozmiar: biblioteka dla macOS arm64 13,5 → 13,9 MB, po spakowaniu +170 KB, więc cały JAR z ośmioma bibliotekami urośnie o ok. 1,4 MB.
- **Wyniki PostgreSQL z CI**: ze 128 instrukcji sondy różniły się trzy, poprawione: `gen_salt('des' | 'md5', n)` przyjmuje tylko własną stałą liczbę powtórzeń (25 i 1000), a `gen_random_uuid` jako jedyna funkcja rozszerzenia nie jest `STRICT`.

## 27e1: rozszerzenie `citext` (28 grudnia 2026)

- **Co daje**: typ tekstowy, który przy każdym porównaniu pomija wielkość liter, a zapisany tekst oddaje bez zmian. Typowe użycie: `email citext UNIQUE`.
- **Pierwszy typ, który istnieje dopiero po `CREATE EXTENSION`.** Zachowuje się jak wbudowany, ale nazwę i schemat ma w katalogu, więc baza bez rozszerzenia go nie zna, a typ użytkownika o tej nazwie działa dalej.
- **Jak działa**: porównywanie to nowe sortowanie (`Collation::fold`), więc indeksy, klucze, `GROUP BY`, JOIN-y, partycje i `citext[]` w GIN dostały je bez osobnego kodu. W Javie odpowiednikiem byłby `String.CASE_INSENSITIVE_ORDER` podany do `TreeMap`.
- **Funkcje o nazwach wbudowanych** (`replace`, `split_part`, `regexp_*`...): wybór wariantu zależy od typu argumentu, nie od ścieżki sesji.
- **Pułapka jak w PostgreSQL**: `citext = varchar` rozróżnia wielkość liter, a `setString` wysyła `varchar`. Opisane na stronie.
- **Znalezione testami**: parametr bez typu (`setObject(.., Types.OTHER)`) i `PREPARE p(citext)` gubiły typ, kolumna `VIRTUAL` po cichu przyjmowała `citext`, a widok używający dwóch funkcji rozszerzenia przestawał działać po `ALTER EXTENSION ... SET SCHEMA` (to ostatnie dotyczyło już 27d1).
- Testy: `citext_*` w `tests/extensions.rs` (losowo wobec kolumny z `lower()`, z indeksami, GIN i kluczem obcym), rozszerzenie w `schema_changes.rs`, `corruption.rs` i `extreme_arguments.rs`, Java `CitextTest` (lokalnie i po TCP) i `FlywayTest`, plik `format31_extensions.jdt` (od nowa), sonda `citext.sql`.
- Długi przebieg `schema_changes.rs`: 4 × 50 rund, ziarna 277100, 277200, 277300 i 277400, bez uwag.
- **Wyniki PostgreSQL z CI**: poprawione `citext COLLATE "C"` (działa, bo nic nie zmienia), kolejność w `string_agg(citext, ... ORDER BY ten sam argument)` (PostgreSQL układa go już jako tekst) i wyrażenia regularne: silnik ARE znał litery tylko z ASCII, także poza `citext` (`'Żółw' ~* 'żółw'` było fałszem). `ALTER TYPE citext RENAME` zostaje błędem (PostgreSQL pozwala), więc zniknęło z sondy. Nowa sonda `regex_unicode.sql`: jedna różnica, `[[:blank:]]` to tylko spacja i tabulator. Świadoma różnica: w PostgreSQL `citext` porównuje jak zwykły tekst, gdy schematu rozszerzenia nie ma na `search_path`, u nas nigdy (`citext.differences`).

## 27e2: rozszerzenie `pg_trgm` (28 grudnia 2026)

- **Co daje**: szukanie podobnych tekstów (literówki, odmiana nazwisk) i indeks dla `LIKE '%abc%'`, `ILIKE` i wyrażeń regularnych. Zwykły indeks pomaga tylko przy `LIKE 'abc%'`, bo jest jak alfabetyczny spis: znajdzie początek słowa, ale nie środek.
- **Jak działa**: tekst jest dzielony na trójki liter (`kot` → `"  k"`, `" ko"`, `kot`, `"ot "`). Podobieństwo to liczba wspólnych trójek przez liczbę wszystkich, a indeks to nasz GIN z trójkami zamiast słów.
- **Pierwsze rozszerzenie z operatorami** (`%`, `<->`, `<%`...). To zwykłe wpisy operatorów z 26f3, tyle że należą do rozszerzenia.
- **Nowy plan GIN „co najmniej n z listy”** (`AtLeast`): czyta najkrótsze listy, a długich nie, bo taniej sprawdzić same wiersze.
- **Z wyrażenia regularnego** wyliczane są trójki, które na pewno są w pasującym tekście: `(quick|slow) fox` daje „`quick` albo `slow`, i `fox`”. Gdy nic nie wynika, indeks nie jest używany.
- **Przy okazji**: UPDATE poprawia w każdym indeksie GIN tylko wpisy, które się zmieniły (1000 zmian tekstu po 80 znaków: 0,68 → 0,034 s).
- Szybkość (100 tys. wierszy po 80 znaków, bez indeksu → z indeksem): `LIKE '%abc12%'` 24 → 0,23 ms, `ILIKE` 39 → 0,24 ms, `~ 'abc[12]f'` 210 → 0,8 ms, `'fe4dabc' <% w` 431 → 0,5 ms; budowa indeksu 2,75 s. Gdy szukany tekst składa się z trójek, które ma każdy wiersz, planer czyta tabelę (250 ms).
- Testy: `tests/trigrams.rs` (losowo ta sama tabela z indeksem i bez niego, 4 × 1200 rund z ziarnami 11–14 bez różnic), indeksy trójek w `differential.rs`, `schema_changes.rs` i `corruption.rs`, operatory w `extreme_arguments.rs`, Java `FlywayTest`, plik `format31_extensions.jdt` (od nowa), sonda `pg_trgm.sql`.
- Długi przebieg `schema_changes.rs`: po 50 rund, ziarna 278100, 278200, 278300 i 278400, po poprawce testu jeszcze 278300 i 278500; jedyne zgłoszenie dotyczyło testu, nie bazy (operatory rozszerzenia należą do administratora, więc zwykły właściciel słusznie dostaje 42501).
- **Wyniki PostgreSQL z CI**: sonda `pg_trgm.sql` zgodna od razu, poza jedną świadomą różnicą (`show_trgm` spoza ASCII).

## 27e3: rozszerzenie `hstore` (28 grudnia 2026)

Format pliku **31** (bez podbijania, niewydany), protokół Rust ↔ Java **27** (bez zmian).

- **Typ i zapis (`hstore.rs`, `base_type.rs`, `types.rs`, `codec.rs`, `array.rs`, `json.rs`, `catalog.rs`, `ffi/src/wire.rs`):** `BaseKind::Hstore = 2` (kod typu `47`, parametr `2`) oraz `Value::Hstore(Box<Hstore>)` (rozmiar `Value` nadal 32 B). Pary trzymane w kolejności kanonicznej PostgreSQL `(długość, bajty)`, natomiast `Ord` i klucz B+drzewa odpowiadają `hstore_cmp` (najpierw liczba par, potem bajty UTF-8 klucza i wartości z `NULL` przed wartością tekstową; zapis `[n u32 BE]` × `[klucz + 0][0 | 1 + wartość + 0]`). Parser `hstore_in` obsługuje cytowanie, ucieczki `\`, `NULL` vs `"NULL"` (`\NULL` daje SQL `NULL`), `,` w niecytowanym kluczu, przecinek na końcu, duplikaty (pierwsza wartość wygrywa, `||` nadpisuje prawą stroną) oraz błędy składni kodem `42601`. Operatory `<`/`<=`/`>`/`>=` (i `BETWEEN`) zwracają `42883` jak w PostgreSQL (`expr::comparable`). Dodany kod typu `48` dla `DataType::Record` w katalogu (tylko parametry/wyniki funkcji i operatorów rozszerzeń, nigdy kolumny tabel – wcześniej zapisywał się jako `6`, co złapało `Def::fits`). Rzutowania `hstore::json` / `hstore::jsonb`, `to_json`/`to_jsonb` i `hstore_to_json_loose` używają formatowania ze spacjami `": "` i `", "` jak PostgreSQL. W protokole `Value::Hstore` idzie znacznikiem `27` (tekst) jak zakresy i geometria.
- **Rozszerzenie, operatory i wiązanie (`extension.rs`, `extension/hstore.rs`, `operator.rs`, `func.rs`, `expr.rs`, `names.rs`, `routine.rs`, `sqljson.rs`, `arrayfn.rs`, `srf.rs`, `exec.rs`, `plpgsql.rs`):** uogólnione `Def.strict` (z wczesnym przejściem w `func.rs` dla nieścisłych `Scalar::Native`), `Sign` (`left: Option<DataType>`, `right`, `function` po `Def::id`, `commutator`/`negator`/`restrict`/`join`) oraz `operator::set_schema_batch` (przenoszenie przeciążonych `->` i `-` naraz). 32 funkcje i 14 operatorów (`->`, `||`, `?`, `?|`, `?&`, `@>`, `<@`, `-`, `%%`, `%#`, `#=`); `=`/`<>`/`<`/`<=`/`>`/`>=` zostają wbudowane. Rzutowanie jednowymiarowe `name(x)` ograniczone do `citext` (nie przechwytuje `hstore(text[])`/`hstore(record)`). `Composite -> Record` dozwolone w `routine::implicit`. `populate_record` (w zapytaniu i w `FROM`) i `#=` przechwytuje `sqljson::populate_hstore` (zachowuje kształt rekordu i sprawdza domeny). Indeksowanie `h['k']` i `SET h['k'] = ...` działa w zapytaniach, `INSERT`, `UPDATE` i PL/pgSQL.
- **Indeksy i katalog (`gin.rs`, `access.rs`, `ddl.rs`, `parser.rs`, `pg/rows.rs`, `pg/mod.rs`):** `Ops::Hstore` (kod `7`, `gin_hstore_ops`, termy `13` klucz i `14` 9-bajtowy skrót FNV-1a 64 pary), `access::hstore_plan` (`?`, `?|`, `?&`, `@>`, `<@`, `=`), `btree_hstore_ops`, `gist_hstore_ops(siglen = ...)` (alias do GIN z ostrzeżeniem; `EXCLUDE USING gist (h WITH =)` poprawione w `ddl::gist_ops`, żeby nie robiło hybrydowego GIN+GiST). `pg_opclass`/`pg_opfamily` uogólnione na klasy z `pg_trgm` i `hstore`; `pg::own_reg` zwraca prawdziwy `oid` dla `DataType::Base`.
- **Testy i sonda PG:** `core/tests/hstore.rs` (4 testy, w tym losowy model wobec `BTreeMap`), `hstore` w `corruption.rs`, `differential.rs`, `extreme_arguments.rs` i `schema_changes.rs` (200 rund z ziarnem `270301`: 199/200 od razu, jedyne zgłoszenie w `270348` dotyczyło filtra właściciela operatorów rozszerzenia w teście – dopisane i zweryfikowane), Java `HstoreTest` (lokalnie i po TCP) oraz `FlywayTest`, `core/tests/data/postgres/hstore.sql` + `hstore.expected` (`-- mode: statements`, 12 248 / 12 248 zgodne z PG 19 po poprawieniu 17 różnic z 6 przyczyn: `42601`, `,` w kluczu i `\NULL`, pierwsza wartość przy duplikacie klucza, brak `<`/`<=`/`>`/`>=` z `42883`, porządek `hstore_cmp` + `push_key` oraz spacje `": "`/`", "` w JSON).

## 27e4: rozszerzenie `ltree` (28 grudnia 2026)

Format pliku **31** (bez podbijania, niewydany), protokół Rust ↔ Java **27** (bez zmian).

- **Typy i zapis (`ltree.rs`, `base_type.rs`, `types.rs`, `codec.rs`, `array.rs`, `ffi/src/wire.rs`):** `BaseKind::Ltree = 3`, `Lquery = 4`, `Ltxtquery = 5` (kod typu `47`, parametry `3`/`4`/`5`) oraz `Value::Ltree`, `Value::Lquery`, `Value::Ltxtquery` w `Box` (rozmiar `Value` nadal 32 B). Reguły PostgreSQL 16–19: etykiety alfanumeryczne Unicode + `_` + `-`, limit 1000 znaków na etykietę (`42622`) i 65 535 poziomów (`54000`). `Ltree` trzyma etykiety (`Ord` i klucz B+drzewa `[etykieta + 0]...[0]` zgodne z `ltree_compare`), `Lquery` dopasowuje iteracyjnym DP (`*`, `@`, `%`, `%*`, `!`, `|`, `{n,m}` z zachowanym jawnym `{1}` i kolejnością flag `%@*`, przepełnienie kwantyfikatora → `54000`), `Ltxtquery` ma parser rekurencyjny z limitem głębokości 256 (`&`, `|`, `!`, nawiasy ze spacjami `( ... )`, modyfikatory `%@*`; puste zapytanie → `42601`). `lquery` i `ltxtquery` nie mają `=` ani `ORDER BY` (`42883`). W protokole wszystkie trzy idą znacznikiem `27` (tekst).
- **Rozszerzenie, operatory i indeksy (`extension.rs`, `extension/ltree.rs`, `gin.rs`, `access.rs`, `ddl.rs`, `parser.rs`, `pg/rows.rs`):** 41 funkcji (`nlevel`, `subltree`, `subpath`, `index`, `lca` 2–8 argumentów i `ltree[]`, `text2ltree`, `ltree2text`, funkcje operatorów i `_ltree*`) i 25 operatorów (`@>`, `<@`, `~`, `?`, `@`, `||`, warianty `ltree[]`, `?@>`, `?<@`, `?~`, `?@`). Klasy indeksów `ltree_ops` (B-drzewo), `gist_ltree_ops` (`gin::Ops::Ltree`, kod `8`) i `gist__ltree_ops` (`Ops::LtreeArray`, kod `9`) z termami `15` (etykieta), `16` (9 B skrótu FNV-1a 64 prefiksu) i `17` (9 B skrótu całej ścieżki); `USING gist` powstaje jako GIN z ostrzeżeniem (`EXCLUDE USING gist (p WITH =)` zostaje zwykłym `gist`), a `USING gin (p)` daje `42704` jak w PostgreSQL. `pg_opclass`/`pg_opfamily` wystawiają wszystkie trzy klasy w schemacie rozszerzenia; `parser.rs` przyjmuje `(siglen = ...)` dla `gist_ltree_ops` i `gist__ltree_ops`.
- **Testy i sonda PG:** `core/tests/ltree.rs` (4 testy, w tym losowy model wobec `BTreeMap`), `ltree` w `corruption.rs`, `differential.rs`, `extreme_arguments.rs` i `schema_changes.rs` (200 rund z ziarnem `270401`: 200/200), Java `LtreeTest` (lokalnie i po TCP) oraz `FlywayTest`, `core/tests/data/postgres/ltree.sql` + `ltree.expected` + `ltree.differences` (`-- mode: statements`, 12 355 / 12 355 zgodne z PG 19 po poprawieniu 15 różnic: kolejność flag `%@*`, jawne `{1}`, spacje `( ... )` w `ltxtquery`, kod `42622` dla etykiety > 1000 znaków, `54000` dla przepełnienia kwantyfikatora, `subpath` z `offset >= n` → `22023`, `NULL` w tablicach `ltree[]`/`lquery[]` → `22004`; 1 różnica w `ltree.differences`: błąd PG 19 przy `DROP EXTENSION ltree CASCADE` z indeksem z `(siglen = 32)` → `22023`).

## 27f: automatyczne rzutowania w generatorze jOOQ (28 grudnia 2026)

Bez zmiany formatu pliku (31) ani protokołu (27).

- **`CastBinding` (`jdbc/driver/.../jooq/CastBinding.java`):** bazowa klasa `Binding<T, String>` dopisująca `cast(? as <typ>)` (lub `cast('<literał>' as <typ>)` dla `ParamType.INLINED`) dla typów wbudowanych i pgvector (`bit`/`varbit` rzutowane na `varbit`, `vector`, `halfvec`, `sparsevec`, `tsvector`, `tsquery`, `point`, `line`, `lseg`, `box`, `path`, `polygon`, `circle`, `inet`, `cidr`, `macaddr`, `macaddr8`, `money`, `jsonpath`, 6 zakresów i 6 wielozakresów) oraz wariant `CastBinding.Untyped` wysyłający `Types.OTHER` dla typów rozszerzeń (`citext`, `hstore`, `ltree`, `lquery`, `ltxtquery`) i zakresów/wielozakresów użytkownika (niezależnie od schematu i `search_path`).
- **Generator (`JadeiteDatabase.java`, `JadeiteTable.java`):** leniwy odczyt typów rozszerzeń i zakresów z `pg_type`/`pg_namespace`; przypisanie wiązania w `type(...)` (dla kolumn niebędących tablicą i niebędących domeną, bo domena dziedziczy je przez `getDomains0()`) oraz w `materialized(...)` (przez 12-argumentowy konstruktor `DefaultDataTypeDefinition` wspólny dla jOOQ 3.19 i 3.21).
- **Testy i decyzje:** `JooqGeneratorTest` sprawdza zarówno `JadeiteDatabase`, jak i `PostgresDatabase`, a nowy test `generatedCastBindingsReadAndWriteTextTypes` uruchamia prawdziwe `INSERT` (parametryzowane, `NULL` i `INLINED`), `UPDATE`, `SELECT ... WHERE` (w tym `citext` bez wielkości liter), `REFRESH MATERIALIZED VIEW`, wywołanie funkcji z `bit(4)` i błąd `22026` dla złej długości `bit(4)`. Świadomie zostają bez zmian: `DROP TABLE` przy otwartym kursorze i `EXECUTE` po `ADD COLUMN` działają, choć PostgreSQL zgłasza błąd.

## 27g: audyt, próba przejścia z 0.14.0 i dokumenty do wydania (28 grudnia 2026)

Bez zmiany formatu pliku (31) ani protokołu (27).

- **Poprawki z audytu zmian od `v0.14.0`:**
  - **Dziedziczenie + kolumny `VIRTUAL`** (`core/src/sql/inherit.rs`, `core/src/sql/exec/spots.rs`, `core/src/sql/exec.rs`): `inherit::arranged` nadpisywało wyrażenia wirtualne potomków wyrażeniem rodzica, a własne kolumny wirtualne potomka mogły zostać wyliczone przy odczycie przez rodzica. `family` zachowuje teraz wyrażenia potomków, filtruje kolumny spoza szerokości rodzica, ustawia `computes = true` (z liśćmi), `Spots::put` zeruje pola wirtualne przed sprawdzeniem `NOT NULL`, `Spots::seen` wylicza kolumny wirtualne w układzie rodzica, `Spots::row_by_row` obejmuje wszystkie kolumny generowane (także `VIRTUAL`), a `Returning::beside` nie nadpisuje obliczonych już wartości wirtualnych dla `old`/`new`. Test regresji: `virtual_columns_use_child_expressions` w `core/tests/inheritance.rs`.
  - **`gin_trgm_ops` + wieloznakowe `ESCAPE` w `LIKE`** (`core/src/sql/access.rs`): `trigram_plan` ucinał `ESCAPE` do pierwszego znaku (`e.chars().next()`), więc `ESCAPE 'ab'` cicho zwracało 0 wierszy zamiast `22019` (`invalid escape string`). Teraz wieloznakowy `ESCAPE` omija indeks i oddaje obsługę błędu do `expr::like`. Test regresji: `like_escape_and_citext_fold_with_index` w `core/tests/trigrams.rs` (w tym sprawdzenie, że `c = 'aİb'` znajduje `'aİb'` i `'ai\u{307}b'` przez indeks, a `LIKE` daje ten sam wynik co odczyt bez indeksu).
  - **`pgcrypto` – zdegenerowany moduł MPI** (`core/src/sql/extension/pgcrypto/key.rs`): pusty MPI (`Mpi::number`) daje teraz `BoxedUint::zero()`, a `Modulus::new` odrzuca moduł o szerokości < 2 bitów (`Failure::Math`, `39000`). Test regresji: `degenerate_mpi_modulus_errors_cleanly` w `core/tests/pgcrypto.rs`.
  - **`tablefunc::normal_rand` – limit wierszy** (`core/src/sql/extension/tablefunc.rs`): licznik > `1_000_000` zwraca `54000` (`normal_rand row count exceeds limit`) zamiast wyczerpać pamięć. Test regresji: `normal_rand_row_limit` w `core/tests/extensions.rs`.
- **Zależności i bezpieczeństwo:** `cargo audit` – 0 luk w 97 crate'ach; `python3 scripts/third-party.py --check` – OK; `cargo update --dry-run --verbose` pokazał tylko drobne aktualizacje przejściowych `proc-macro2` (`1.0.112 -> 1.0.113`) i `syn` (`3.0.11 -> 3.0.12`) oraz celowo przypięty `mimalloc v0.1.52` (`Cargo.lock` bez zmian).
- **Próba przejścia `0.14.0 → 0.15.0`:** bazy utworzone z kodu tagu `v0.14.0` (format 30: `plain.jdt` z kopią i archiwum WAL, `encrypted.jdt`, `wal_dirty_snap.jdt` z nieprzeniesionym WAL-em) z `ENUM`, domeną, własnym typem `point` i operatorem `===`, konfiguracją wyszukiwania z `ispell`, `WITHOUT OVERLAPS`/`PERIOD`, partycjami, wyzwalaczami, widokami, widokiem zmaterializowanym, rolami/RLS, GIN/GiST/HNSW, `macaddr`, `money`, `xml`, `infinity`/`NaN`. Otwarcie do odczytu w `0.15.0` zostawiło `plain.jdt` w formacie 30 i dało zgodne wyniki (w `pg_type` oba typy `point` i `public.point`, przy czym nazwa bez schematu nadal oznacza typ użytkownika, a `pg_catalog.point` wbudowany typ geometryczny). Uruchomienie wszystkich 9 rozszerzeń, geometrii + GiST/KNN/`EXCLUDE`, `INHERITS`, `VACUUM` i `REINDEX` podbiło `plain.jdt` i `encrypted.jdt` do formatu 31 i przeszło `check_integrity()`. `wal_dirty_snap.jdt` odzyskała WAL, odtworzenie PITR z kopii i archiwum `0.14.0` (`commit=36 applied=1`) dało zgodne wyniki, a `0.14.0` czysto odrzuciło plik w formacie 31 (`database corruption: unsupported format version 31`).
- **Testy i dokumenty:**
  - `cargo clippy --workspace --all-targets -- -D warnings` – OK; `cargo test --workspace --release` – OK (wszystkie testy `core`, `ffi` i doc-testy).
  - Testy docelowe debug (`inheritance`, `trigrams`, `pgcrypto`, `extensions`, `geometry`, `geometry_index`, `hstore`, `ltree`, `postgres`) – OK.
  - Losowe testy release ze świeżym ziarnem `271`: `schema_changes` (150 rund, 94,72 s), `differential` (1,98 s), `trigrams` (200 rund, 17,13 s), `extreme_arguments` (2,34 s), `concurrent_writes` (2,88 s), `corruption` (26,88 s), `geometry_index` (0,42 s), `hstore` (0,70 s), `inheritance` (10,51 s), `ltree` (0,83 s), `write_paths` (4,19 s) – wszystkie OK.
  - Java: `jdbc/mvnw -q -f jdbc/pom.xml test` (`driver`, `spring-test`, `spring2-test`), `jdbc/mvnw -q -f jdbc/driver/pom.xml test -Pboot3 -Dtest=JooqGeneratorTest` oraz `jdbc/mvnw -q -f jdbc/driver/pom.xml javadoc:javadoc -Djadeite.native.skip=true` – OK.
  - Dokumenty: `CHANGELOG.md` (dopisane poprawki z 27g pod `[0.15.0] – unreleased`), `site/docs/features.md` (uzupełniona lista typów rozszerzeń o `hstore`, `ltree`, `lquery`, `ltxtquery`), `CLAUDE.md` (punkt `27g` ✅).

## 28a: sortowanie i duże wyniki na dysku (28 grudnia 2026)

Bez zmiany formatu pliku (31) ani protokołu (27), bez nowych zależności.

- **Ustawienia (`core/src/sql/settings.rs`, `core/tests/dump_syntax.rs`):** `work_mem` (domyślnie `4MB`, min `64kB`) i `maintenance_work_mem` (domyślnie `64MB`, min `1MB`) przeniesione z `FIXED` do `NAMES` jako aktywne parametry sesji (parsowanie `kB`/`MB`/`GB` lub liczby w kB, formatowanie jak w PostgreSQL, błędy zakresu/składni `22023`, `ALTER ROLE ... SET`, `pg_settings` z `context = 'user'`).
- **Szyfrowanie plików tymczasowych (`core/src/crypto.rs`, `core/src/pager.rs`, `core/src/btree.rs`):** `Cipher::seal_chunk`/`open_chunk` z losowym kluczem sesyjnym XAES-256-GCM na blok oraz `PageRead::is_encrypted()` na `View`, `ReadSnapshot`, `WriteView` i `btree::Source`.
- **Rdzeń (`core/src/sql/spill.rs`, pomocniki w `array.rs` i `range.rs`):** bezstratna serializacja i szacowanie pamięci wszystkich 43 wariantów `Value` (z zachowaniem bitów `NaN`/`-0.0`, zagnieżdżonych `Record`/`Enum`/`Range`/`Multirange`, `Range::coll`, `RangeKind::User` i `Array::is_spaced`), plik tymczasowy RAII (`TempFile` usuwany przy `Drop`/błędzie/przerwaniu), `SpillList`/`SpillListReader`, `IndexedSpill` (dostęp swobodny z 1-blokowym cache i ogonem `tail` dla leniwych `CteRows`), `ExternalSorter`/`SortStream`/`MergeStream` (Top-N hint i wieloprzebiegowe scalanie k-drogowe), `EntrySorter`/`EntryStream` (budowa indeksów), `SpillPartitions`/`PartitionReader` z ziarnem FNV-1a 64.
- **Integracja z operatorami (`ddl.rs`, `cursor.rs`, `plpgsql.rs`, `mod.rs`, `exec.rs`, `run.rs`):**
  - `ddl::fill_index` używa `EntrySorter` z limitem `maintenance_work_mem` (klucz wiersza przechowywany tylko dla `UNIQUE`, duplikat dekodowany z drzewa dopiero przy `23505`).
  - `cursor::Content` używa `IndexedSpill`; `exec::Rows` ma wariant `State::Spilled`, a `SELECT` w transakcji zapisu i `Returning` korzystają ze `SpillList`.
  - `run.rs`: `Cx::is_encrypted`, `CteRows` na `IndexedSpill`, `RowStream` (z pomiarem strumieniowego `GROUP BY` dla `EXPLAIN ANALYZE`), `Query::sort` na `ExternalSorter`, hybrydowe `Query::group` i `Query::group_by_sets` (`GroupStream` z prefiksem zestawu w kluczu), `DistinctState` (strumieniowe do `work_mem`, po przelaniu partycjonowanie bez `ORDER BY` lub deduplikacja + `ExternalSorter` po numerze `seq` z zachowaniem `ORDER BY` i `WITH TIES`), `SetState` dla `UNION`, `INTERSECT [ALL]` i `EXCEPT [ALL]`, oraz `JoinState` (Grace Hash Join dla `INNER`/`LEFT`/`RIGHT`/`FULL` z osobnymi listami NULL-i i rekurencyjnym podziałem do `MAX_SPILL_DEPTH = 4`, plus przelany Nested Loop dla złączeń bez równości).
- **Testy i sprawdzenia:**
  - Nowy zestaw `core/tests/spill.rs` (9 testów różnicowych `64kB` vs `64MB`: ustawienia, wieloprzebiegowy `ORDER BY` z `LIMIT`/`OFFSET`/`WITH TIES`/kolacjami/typami złożonymi, `GROUP BY`/`HAVING`/`COUNT(DISTINCT)`/`array_agg(... ORDER BY ...)`/`ROLLUP`/`CUBE`/`GROUPING SETS`, `DISTINCT`, `UNION`/`INTERSECT [ALL]`/`EXCEPT [ALL]`, Grace Hash Join ze skosem i Nested Loop, `WITH MATERIALIZED`, kursory `SCROLL WITH HOLD` i `WHERE CURRENT OF`, duży `SELECT` w transakcji zapisu, `RETURNING`, budowa indeksów B-tree/`UNIQUE`/`23505`/`GIN`/`GiST`/`REINDEX`, szyfrowana baza z weryfikacją braku resztkowych plików `jadeite-spill-*`, przerywanie `Interrupt`).
  - `cargo clippy --workspace --all-targets -- -D warnings` – OK (0 ostrzeżeń).
  - Testy debug (`spill` 9/9, `cursors` 9/9, `dump_syntax` 10/10, `explain` 7/7, `postgres`) – OK.
  - `cargo test --workspace --release` – OK (wszystkie testy `core`, `ffi` i doc-testy).
  - Java: `jdbc/mvnw -q -f jdbc/driver/pom.xml test -Dtest=JdbcTest,CursorTest` – OK.

## 28b: szybsza budowa indeksów HNSW (29 grudnia 2026)

Bez zmiany formatu pliku (31) ani protokołu (27), bez nowych zależności.

- **Przekazywanie przerwań między wątkami (`core/src/interrupt.rs`):** `interrupt::Token` (`current`, `is_stepped`, `check`) przekazuje stan `Interrupt` i termin do wątków roboczych; w testach krokowych (`stop_at`) budowa działa jednowątkowo, zachowując deterministyczną numerację sprawdzeń.
- **Szybsze odległości i ponowne użycie bufora (`core/src/sql/hnsw.rs`, `core/src/sql/exec.rs`):** w `distance()` usunięto alokacje `Vec` dla `sparsevec` (`as_chunks::<4>()`) i przyspieszono `bit` (8-bajtowe `u64` POPCNT); `Graph::insert` rozbity na `insert_with(..., visited, save_meta)` dla taniej ścieżki po przelewie; `exec::entries_of` zmienione na `pub(super)`.
- **Równoległy budowniczy w pamięci (`core/src/sql/hnsw/build.rs`, podpięty w `core/src/sql/ddl.rs`):**
  - Płaski magazyn `Vectors` (`DenseF32`, `DenseF16`, `Sparse` CSR, `Bits`) bez osobnych alokacji na węzeł, z 8-torowymi pętlami odległości i bezpośrednią serializacją przy zapisie na strony.
  - Budowa równoległa (`MemGraph`, ściśle na `crate::sync`) dla `n >= 256` z rozgrzaniem 64 pierwszych węzłów, pobieraniem paczek po 64 węzły (`AtomicUsize`), blokadami podzielonymi na 64–2048 wycinków (`Shard`), opcjonalną pamięcią podręczną odległości `dists0` (gdy mieści się w `maintenance_work_mem`) i buforem odwiedzonych `Vec<u16>` z licznikiem epoki.
  - Zachowana heurystyka `20j` (`select`, `connect`, `link`, `swap_spare`, `hang`, `squeeze_in`); poprawiono nadpisywanie `sc.nbrs` przez `swap_spare` w `hang()`, a po zakończeniu wątków dodano jednoprzebiegowe `repair_layer0()`, które usuwa ewentualne rozspójnienia spowodowane wyścigiem sprawdzenie→zapis w równoległym `leads_in_two`.
  - Jednoprzebiegowy zapis stron (`flush_to_disk`: najpierw łańcuchy przepełnienia, potem wyznaczenie układu i pojedynczy `overwrite` każdej strony `HnswNodes`, mapa klucz→węzeł i jednokrotny zapis strony głównej); po przekroczeniu `maintenance_work_mem` bieżąca porcja jest budowana równolegle i spłukiwana na dysk, a reszta dopisywana przez `DiskTail`.
- **Pomiary (macOS arm64, `release`, `m = 16`, `ef_construction = 64`):** `skupiska 20 tys. × 64` → **177 181 wierszy/s** (0,113 s, 13,8× szybciej niż `20j`, recall@10 0,995 / 0,995); `losowe 20 tys. × 64` → **61 069 wierszy/s** (0,328 s, 10,9× szybciej, recall@10 0,697 / 0,867); `losowe 100 tys. × 128` przy `64MB` → **17 742 wierszy/s** (5,64 s, 8,8× szybciej niż `20j` i **17,4×** szybciej niż ścieżka dyskowa `1MB` na tej samej maszynie: 98,09 s / 1 019 wierszy/s; recall@10 0,268 / 0,632 vs 0,261 / 0,614; `q/s` bez regresji: 1 103 / 281 vs 1 141 / 296). Przy `128MB` (włączone `dists0`): **19 252 wierszy/s** (5,19 s). Szczegóły w `docs/benchmarks.md`.
- **Testy i sprawdzenia:**
  - Nowe testy jednostkowe w `core/src/sql/hnsw.rs`: `parallel_build_distant_groups_stay_reachable` (30 układów jak `distant_groups_stay_reachable`) i `parallel_build_all_families_overflow_and_spill` (`Vector`, `Half`, `Sparse`, `Bit`, `MAX_NNZ`, `vector(2000)` overflow, przelew `8KB`).
  - Nowy plik integracyjny `core/tests/hnsw_build.rs` (3 testy: równoległa budowa/`REINDEX`/`VACUUM`/częściowe/na wyrażeniu/przelew `1MB`, overflow + baza szyfrowana, przerywanie `Interrupt` `57014`).
  - `cargo clippy --workspace --all-targets -- -D warnings` – OK (0 ostrzeżeń).
  - Testy debug (`sql::hnsw` + `interrupt::tests` 11/11, `concurrent_writes` 13/13, `corruption` 3/3, `hnsw_build` 3/3, `sql` 153/153) – OK.
  - `cargo test --workspace --release` – OK (153 testy jednostkowe `core`, wszystkie testy integracyjne, 18 testów `ffi`, 12 doc-testów).

## 28c: skompresowane listy kluczy w GIN (29 grudnia 2026)

Format pliku podniesiony z `31` do `32`, protokół bez zmian (`27`), bez nowych zależności.

- **Układ porcji (`core/src/sql/gin/postings.rs`, reeksport w `core/src/sql/gin.rs`):** dla nowych indeksów GIN (`ix.compact == true`, flaga `COMPACT = 128` w opisie indeksu) zamiast powtarzać `[term][klucz wiersza]` w każdym wpisie B+drzewa, posortowane klucze wierszy jednego termu są pakowane w porcje inline (cel `CHUNK_TARGET = 700 B`, limit `INLINE_CAP = 960 B`, pod `btree::INLINE_LIMIT = 1000`):
  - klucz B+drzewa: `[numer_części?][term][k0]` (`k0` = pierwszy klucz wiersza w porcji);
  - wartość: pusta (`&[]`) dla singletonu `[k0]`, `MODE_DELTA = 1` (delta-varint `val_i - val_{i-1} - 1`) dla kluczy 4 B (`u32` BE) albo 8 B (`u64` BE), oraz `MODE_PREFIX = 2` (front-coding) dla dowolnych innych kluczy (`TEXT`, `UUID`, złożonych).
  - `posting_count` odczytuje liczbę kluczy z samego nagłówka porcji bez dekompresji (skrócone szacowanie `estimate` oraz szybkie przerwanie przy `LIMIT` w `fetch_term`).
  - `build_compact` buduje indeks strumieniowo z `EntryStream`, `insert_posting` dzieli porcje 100/0 przy dopisywaniu na końcu i 50/50 w środku (z łączeniem przy dopisaniu na początku), `compact` scala rzadkie sąsiednie porcje przy `VACUUM`, a `check` weryfikuje kolejność, poprawność dekodowania i dokładną zgodność 1:1 ze spodziewanymi wpisami.
- **Zgodność z `concurrent_writes = true` (`core/src/pager.rs`, `core/src/draft.rs`):** surowa zamiana skompresowanych porcji B+drzewa nie jest przemienna między współbieżnymi transakcjami współdzielącymi ten sam term. Dodano `PageWrite::note_gin`, opakowanie `NoLog` w `pager.rs` oraz logiczne wpisy `GIN_ADD`/`GIN_DEL` w `draft::Log`, które podczas odtwarzania wywołują `insert_posting_raw`/`delete_posting_raw`.
- **Integracja i zgodność wsteczna (`catalog.rs`, `ddl.rs`, `access.rs`, `exec.rs`):** flaga `COMPACT` została dopuszczona na indeksach GIN (nadal zabroniona na HNSW i GiST); starsze indeksy GIN (format ≤ 31, `ix.compact == false`) działają bez zmian (odczyt, zapis, `check_database`) i przechodzą na skompresowane listy po `REINDEX`.
- **Pomiary (macOS arm64, `release`, 100 tys. dokumentów × 10 słów `tsvector`, PK `INT`):** rozmiar indeksu **489 stron (1,91 MiB)** vs ~5 556 stron (21,70 MiB) bez kompresji (**~11,4× mniejszy**); `CREATE INDEX ... USING gin` **0,431 s (232 105 dokumentów/s)**; `@@` jedno słowo (~209 trafień, 5000 zapytań) **5 163 zapytań/s** (1,08 mln trafień/s); `@@` dwa słowa `AND` (~241 trafień, 2000 zapytań) **3 126 zapytań/s**; `INSERT` 10 tys. dokumentów z GIN (1 transakcja) **29 648 dokumentów/s** (0,337 s).
- **Testy i poprawki:**
  - Nowe testy jednostkowe w `core/src/sql/gin/postings.rs` (`encode_decode_delta_prefix_and_corruption`, `insert_split_prepend_delete_and_compact`).
  - Nowy plik integracyjny `core/tests/gin_postings.rs` (4 testy: wszystkie 9 klas operatorów i indeksy wielokolumnowe z `UPDATE`/`DELETE`/`VACUUM`/`REINDEX`, różne typy klucza głównego i kolejność budowy, 4 wątki z `concurrent_writes = true`, zgodność wsteczna `format14.jdt` + `REINDEX` + rozmiar `< 120` stron dla 10 tys. dokumentów).
  - Zaktualizowane asercje wersji formatu (`31 → 32`) w `core/tests/special_values.rs` i `core/tests/sql.rs`.
  - Przy okazji naprawiono rzadki błąd harmonogramu w `28b` (`sql::hnsw::tests::parallel_build_distant_groups_stay_reachable`, `repair_layer0` w `core/src/sql/hnsw/build.rs` łączy teraz nieosiągalny węzeł z maksymalnie `min(m, 4)` najbliższymi osiągalnymi sąsiadami, a test sprawdza 100% osiągalności i przybliżony recall ≥ 90%).

## 28d: strumieniowe BLOB-y (29 grudnia 2026)

Protokół podniesiony z `27` do `28`, format pliku bez zmian (`32`), bez nowych zależności.

- **Prymitywy strumieniowe w rdzeniu (`core/src/overflow.rs`, `compress.rs`, `btree.rs`, `blob.rs`, `pager.rs`, `lib.rs`):**
  - `overflow::{ChunkRead, Reader, Writer}` — strumieniowy odczyt (`skip`, weryfikacja długości i łańcucha) oraz zapis stron przepełnienia strona po stronie.
  - `compress::{StreamDecoder, pack_chunked}` — strumieniowe kodowanie i dekodowanie bloków LZ4 po `256 KiB` bez trzymania całej wartości w pamięci.
  - `btree::{ValueReader, BTree::get_reader, BTree::insert_from}` — strumieniowy odczyt i zapis wpisów w B+drzewie (wspólny pomocnik `place_and_split` z `insert_with`).
  - `core/src/blob.rs` (`BlobBuffer`, próg `SPILL_THRESHOLD = 2 MiB`): w pamięci do 2 MiB, powyżej plik tymczasowy `jadeite-blob-*` w blokach `64 KiB` (dla bazy szyfrowanej `XAES-256-GCM` ze świeżym nonce przy każdym zapisie bloku), obsługa zapisu/odczytu pod dowolnym offsetem, `truncate`, `Drop` usuwający plik tymczasowy.
- **FFI i protokół 28 (`ffi/src/lib.rs`, `wire.rs`, `conn.rs`):**
  - `Handle::Blob(Arc<Mutex<BlobEntry>>)` śledzony w `Running::blobs` (sprawdzanie właściciela połączenia, automatyczne sprzątanie przy `jd_close`).
  - Tag `33`: w wynikach `bytea >= 256 KiB` (`STREAM_BLOB_MIN`) zwracane jako `[33][handle u64][len u64]` bez kopiowania do bufora odpowiedzi; w parametrach `[33][handle u64]` (`In::params_with` / `In::params_into_with`; `jd_describe` sprawdza sam uchwyt w O(1)).
  - 5 nowych funkcji FFI (`jd_blob_create`, `jd_blob_read`, `jd_blob_write`, `jd_blob_truncate`, `jd_blob_close`, `jd_call` `22..=26`, komunikaty TCP `20..=24`, maks. porcja odczytu `4 MiB`).
- **JDBC i serwer (`Engine.java`, `Native.java`, `LocalEngine.java`, `RemoteEngine.java`, `JadeiteServer.java`, `Wire.java`, `StreamBlob.java`, `JadeiteBlob.java`, `JadeiteConnection.java`, `JadeiteResultSet.java`, `JadeitePreparedStatement.java`):**
  - `StreamBlob` (licznik odwołań + `Cleaner`, porcje `256 KiB`, leniwy `ChunkInputStream` z O(1) `skip`, pętla odczytu powyżej `4 MiB`, `upload`, `copyTo`).
  - `JadeiteBlob` automatycznie awansuje z pamięci do `StreamBlob` powyżej `256 KiB`, buforuje zapis w `setBinaryStream`, szuka wzorca (`position`) porcjami i wykonuje copy-on-write przy modyfikacji read-only uchwytu z wyniku.
  - `JadeiteResultSet` strumieniuje `getBinaryStream` i `getBlob`, zwalnia porcję uchwytów w `next()`/`finish()`/`close()` (bez psucia `makeScrollable()`/`loadAll()`), obsługuje `getObject(i, InputStream.class)`.
  - `JadeitePreparedStatement` przesyła strumienie ≥ `256 KiB` przez `StreamBlob.upload` i zwalnia uchwyty w `set`/`clearParameters`/`clearBatch`/`executeLargeBatch`/`close`.
- **Testy:**
  - Nowe testy jednostkowe: `overflow::tests::streaming_writer_and_reader_match_bulk`, `compress::tests::stream_encoder_and_decoder_roundtrip`, `btree::tests::stream_insert_and_get_reader_roundtrip`, `blob::tests::*`, `ffi::tests::streamed_blobs_round_trip_and_cleanup` (razem 18/18 `core` + 19/19 `ffi`).
  - Rozszerzony `LobTest.java`: `streamingEmbedded`, `streamingEncrypted`, `streamingOverTcp`, `tcpDisconnectCleansUpBlobs` (5 MiB+, `skip`, wycinki, `position`, copy-on-write, batch, `TYPE_SCROLL_INSENSITIVE`, sprawdzenie braku resztkowych plików tymczasowych `jadeite-blob-*`).

## 28e: CREATE/DROP INDEX CONCURRENTLY (29 grudnia 2026)

Bez zmiany formatu pliku (`32`) ani protokołu (`28`), bez nowych zależności.

- **Składnia i reguły transakcji (`ast.rs`, `parser.rs`, `sql/mod.rs`, `exec.rs`, `session.rs`, `lib.rs`):** pole `concurrently: bool` w `Statement::CreateIndex` i `Statement::DropIndex`; `DROP INDEX CONCURRENTLY` odrzuca wiele indeksów naraz (`0A000`), a `DROP SEQUENCE CONCURRENTLY` nadal jest odrzucane. W bloku transakcji (`Transaction::execute`, `Session`, PL/pgSQL `DO`, JDBC `setAutoCommit(false)`) obie instrukcje zwracają `25001`.
- **Obserwator korzeni i widoczność snapshotu (`core/src/pager.rs`):** `Pager::watch_root(root) -> RootWatch` (zerowy narzut przy braku obserwatorów dzięki `AtomicUsize`), rejestrowanie mutowanych kluczy w `WriteView::note_change` i powiadamianie w `WriteView::commit_inner` (z flagą `rescan` przy zmianach destrukcyjnych / DDL) oraz `Pager::ensure_visible(lsn)` i `WriteView::base_lsn()`.
- **Budowa poza blokadą pisarza (`exec.rs`, `gin/postings.rs`, `gin.rs`, `hnsw.rs`, `hnsw/build.rs`, `sync.rs`, `sql/ddl/concurrent.rs`):**
  - `exec::entries_of`/`checked_entries` i `sql::next_rows` przyjmują `&mut dyn PageRead`, dzięki czemu działają bezpośrednio na `Snapshot::view()`.
  - `gin::build_compact_filtered` pomija klucze z `skip_keys` przy składaniu porcji GIN.
  - `hnsw::delete_if_present` oraz `Builder::try_push_staged` / `build_staged` / `StagedGraph::flush_to_disk` (wspólny pomocnik `flush_built` przez `BuiltShards` i `RwLock::into_inner` w `sync.rs`).
  - `ddl/concurrent.rs` realizuje 3 fazy `CREATE INDEX CONCURRENTLY` (krótka walidacja + obserwator pod pisarzem → ciężkie skanowanie/sortowanie/budowa HNSW na `Snapshot` bez pisarza → `writer_alone`, ponowna walidacja, dołączenie gotowego indeksu z pominięciem `dirty_keys` i nadrobienie bieżących wersji tych wierszy; bezpieczny fallback do pełnej budowy przy `rescan`/zmianie korzenia) oraz 2 fazy `DROP INDEX CONCURRENTLY` (wstępne sprawdzenie na `Snapshot` bez pisarza → atomowe usunięcie pod `writer_alone`).
  - Indeksy na tabelach partycjonowanych odrzucają `CONCURRENTLY` (`0A000`), jak w PostgreSQL.
- **Testy:**
  - Nowy plik integracyjny `core/tests/concurrent_index.rs` (4 testy: składnia/błędy/`25001`/wszystkie metody indeksowania, wielowątkowe `INSERT`/`UPDATE`/`DELETE` podczas budowy B-tree/`UNIQUE`/`GIN`/`GiST`/`HNSW` dla wszystkich 4 kombinacji `concurrent_writes` × `SyncMode`, naruszenie `23505`, `DROP INDEX CONCURRENTLY` przy aktywnym czytelniku, równoległy `ALTER TABLE`/`TRUNCATE`, `Interrupt` `57014`).
  - Nowy test `createAndDropIndexConcurrently` w `ConcurrentWritesTest.java` (tryb wbudowany, TCP i `25001` przy `setAutoCommit(false)`).

## 28f: audyt, benchmarki dużych danych, próba przejścia z 0.15.0 i dokumenty do wydania (29 grudnia 2026)

Bez zmiany formatu pliku (`32`) ani protokołu (`28`), bez nowych zależności.

- **Poprawki z audytu zmian `0.16.0` (28a–28e):**
  - **28a (spill / kryptografia)** (`core/src/sql/exec.rs`, `core/src/sql/spill.rs`, `core/src/sql/run.rs`):
    - `Rows::into_ready()` przenosi warianty `State::Ready`/`Spilled`/`Done` wprost bez ponownego przelewania w postaci niezaszyfrowanej (np. `DECLARE CURSOR` w transakcji zapisu na bazie szyfrowanej);
    - `spill.rs` używa `crate::sync`, tworzy pliki tymczasowe z uprawnieniami `0o600` (Unix), sprawdza granice `offset + 12 + len <= self.len` przed alokacją w `read_block`, wiąże AAD szyfrowanych bloków z `offset` (ochrona przed zamianą bloków), ogranicza `Vec::with_capacity` w dekoderach oraz dodaje `interrupt::check()?` w `SpillListReader::next_row` i `EntryStream::Memory`;
    - `run.rs`: dodane `interrupt::check()?` w pętlach `GraceJoin` i `finish_row`, usunięte zbędne drugie wywołanie `self.left.next()` dla pustej lewej strony `RIGHT`/`FULL`, strażniki niepustości przy rekurencyjnym podziale (`next_dedup`, `SetOpSpilled`, `GraceJoin`) oraz usunięty martwy wariant `RowStream::Spill`.
  - **28b/28c (HNSW / GIN)** (`core/src/sql/gin/postings.rs`, `core/src/sql/gin.rs`, `core/src/sql/ddl/partitions.rs`, `core/src/sql/like.rs`, `core/src/sql/hnsw/build.rs`, `core/src/sql/hnsw.rs`):
    - `posting_count` i `decode_chunk` sprawdzają tryb i górną granicę liczby wpisów względem długości porcji przed alokacją; `compact` i `insert_posting_raw` odrzucają nakładające się / nieposortowane porcje jako `Error::Corruption`; `fetch_term` poprawione z `>= limit` na `> limit`;
    - `partitions.rs` i `like.rs` ustawiają `compact: ix.is_btree() || !ix.gin.is_empty()` (nowe indeksy GIN na partycjach i z `LIKE ... INCLUDING INDEXES` używają formatu `32`);
    - `Vectors::push` odrzuca puste `Vector`/`Half`; `hnsw::sparse_parts` używa arytmetyki z `checked_mul`/`checked_add`.
    - Dodany fixture `core/tests/data/format32_gin_postings.jdt` z testami `write_format32_gin_postings` (`#[ignore]`) i `format32_file_opens` w `core/tests/gin_postings.rs`.
  - **28d (strumieniowe BLOB-y / FFI / TCP / JDBC)** (`core/src/blob.rs`, `core/src/overflow.rs`, `core/src/btree.rs`, `ffi/src/lib.rs`, `JadeiteCallableStatement.java`, `StreamBlob.java`, `JadeiteBlob.java`, `JadeiteResultSet.java`, `JadeiteStatement.java`, `JadeitePreparedStatement.java`, `JadeiteServer.java`):
    - `blob.rs`: `crate::sync::atomic` i niedestrukcyjne `spill()`; `overflow.rs`: sprawdzenie `remaining == used && next != 0` przed odjęciem; `btree.rs`: strażnik narzutu nagłówków LZ4 w `insert_from` i `note_watched`;
    - `ffi/src/lib.rs`: `Running.blobs` jako `Mutex<Option<HashSet<u64>>>`, limit `MAX_BLOBS_PER_CONN = 4096` (`53200`), czekanie na `lock(&c)` przed `close_blobs()`, `Handle::Blob(owner, ...)` (brak blokowania sharda `HANDLES` podczas I/O w `jd_blob_close`), odrzucanie `jd_blob_write` > 4 MiB (`22023`), podniesiony `created` w `fetch_rows`, oraz pewne wyłączanie `conn.set_batch(false)` przy błędzie `read_blob_param` w `jd_execute_batch` (z zachowaniem zwrotu `Err("08P01")` dla uszkodzonego bufora);
    - Java: `retain()` na `StreamBlob` w `JadeiteCallableStatement` (parametry `OUT`/`RETURN`), copy-on-write na współdzielonym zapisywalnym `StreamBlob` (`isShared()`), pominięcie kopii przy `setBytesRaw` z `len == 0`, zwalnianie uchwytów przy błędach i `maxRows` w `makeScrollable`/`loadAll`/`runBatch`, `checkOpen()` przed czytaniem strumieni w `PreparedStatement`, zamykanie kursorów w `JadeiteServer` przy `CLOSE` oraz walidacja `BLOB_READ` (`len < 0`) i `BLOB_WRITE` (> 4 MiB) kodem `22023`.
  - **28e (`CREATE/DROP INDEX CONCURRENTLY`)** (`core/src/draft.rs`, `core/src/pager.rs`, `core/src/lib.rs`, `core/src/sql/catalog.rs`, `core/src/sql/privileges/ddl.rs`, `core/src/sql/mod.rs`, `core/src/sql/ddl/concurrent.rs`):
    - faza 1 używa `writer_alone`, a `WriteView::commit_inner` dodatkowo przekazuje klucze z `draft::Log::visit_keys` dla obserwowanych korzeni (ochrona przed pominięciem wierszy z wcześniejszych brudnopisów `concurrent_writes`);
    - szybka ścieżka `watch_single_root` + `is_root_watched` i `drop(watch)` przed fazą 3 eliminują nadmiarowe klonowanie kluczy;
    - `privileges::ddl::check_drop_index` (z `resolve_table`/`resolve_view`/`table_in`/`view_in` na `&mut dyn PageRead`) w fazie 1 `DROP INDEX CONCURRENTLY` (`42501`), `temp::check_foreign` (`0A000`) na wszystkich ścieżkach `concurrent_*`, strażnik `operator::forget_path()` w `with_env_write`/`with_env_read`, oraz wyciszanie duplikowanego ostrzeżenia `USING gist` w fazie 3.
  - **Znaleziska `schema_changes` (200 rund, ziarno `281`):**
    - `core/src/sql/pg/rows.rs` (ziarna `428`, `449`): dodane `citext_ops` do `extension_classes`, `default_class` przeszukuje także `extension_classes`, a `part_class` mapuje indeksy GIN na `ltree`/`ltree[]` do `gist_ltree_ops`/`gist__ltree_ops` w `pg_opclass`; test `extension_index_opclasses_exist_in_pg_opclass` w `core/tests/extensions.rs`;
    - `core/src/sql/ddl.rs` + `core/src/sql/ddl/partitions.rs` (ziarno `429`): `before_drop_column_family` sprawdza zależności i aktualizuje widoki całej rodziny partycji przed rozpoczęciem usuwania kolumn, a `drop_column_family` usuwa bez `join_family` w połowie drogi (z `catalog::save_table`); test `drop_column_on_nested_partitioned_table_with_views` w `core/tests/partitions.rs`;
    - `core/tests/schema_changes.rs` (ziarno `455`): fałszywy alarm testu dla runtime'owego `42601` wewnątrz widoków wołających `crosstab*(b)` na losowych tekstach z tabeli.
- **Zależności i bezpieczeństwo:** `cargo audit` – 0 luk (97 zależności, 1701 ostrzeżeń); `python3 scripts/third-party.py --check` – OK (`Cargo.lock` bez zmian).
- **Próba przejścia `0.15.0 → 0.16.0`:** bazy utworzone z archiwum tagu `v0.15.0` (format `31`: `plain.jdt` z kopią i archiwum WAL, `encrypted.jdt`, `wal_dirty_copy.jdt` z niezcheckpointowanym WAL-em) ze starymi nieskompresowanymi indeksami GIN, HNSW, GiST geometrii, `INHERITS`, partycjami, rozszerzeniami, dużymi `bytea`, widokami, wyzwalaczami i rolami/RLS. Otwarcie do odczytu w `0.16.0` zachowało format `31` i dało zgodne wyniki (w tym stare indeksy GIN). Po operacjach `0.16.0` (`work_mem = '64kB'`, `CREATE/DROP INDEX CONCURRENTLY`, `REINDEX`, > 2 MiB `bytea`, `VACUUM`) `plain.jdt` i `encrypted.jdt` przeszły na format `32` i przeszły `check_integrity()`. `wal_dirty_copy.jdt` odzyskał WAL, PITR z kopii/archiwum `0.15.0` (`commit=35 applied=1`) dał zgodny stan, a `0.15.0` czysto odrzucił format `32` (`unsupported format version 32`).
- **Pomiary (`docs/benchmarks.md`):** duże dane `28a` (`ORDER BY`/`GROUP BY`/`JOIN` przy `64kB` vs `64MB`, zwykła i szyfrowana), `28d` (`BlobBuffer` 10/50 MiB, zwykła i szyfrowana), `28e` (`CREATE INDEX CONCURRENTLY` B-tree 200 tys. i HNSW 20 tys. × 64 z równoległym pisarzem) oraz kontrolny `examples/bench.rs` z pełnym LTO (brak regresji).
- **Testy i dokumenty:**
  - `cargo clippy --workspace --all-targets -- -D warnings` – OK (0 ostrzeżeń).
  - `JADEITE_DDL_ROUNDS=200 JADEITE_DDL_SEED=281 cargo test -p jadeite --release --test schema_changes` – OK (396,11 s).
  - `cargo test --workspace` (debug) oraz `cargo test --workspace --release` – OK (161 testów jednostkowych `core`, wszystkie integracyjne, 20 `jadeite-ffi`, 12 doc-testów).
  - Testy regresji: `spill` (9/9 + testy uszkodzonych bloków i dekoderów), `gin_postings` (5/5 z `format32_file_opens`), `concurrent_index` (5/5), `extensions` (22/22), `partitions` (12/12), `hnsw_build` (3/3), `LobTest` (`audit28fStreamingBlobEdgeCases`).
  - Java (na przebudowanej `libjadeite_native.dylib`): `jdbc/mvnw -q -f jdbc/pom.xml test -Djadeite.native.skip=true` (`driver` 266/266, `spring-test`, `spring2-test`), `jdbc/mvnw -q -f jdbc/driver/pom.xml test -Pboot3 -Dtest=JooqGeneratorTest -Djadeite.native.skip=true` oraz `jdbc/mvnw -q -f jdbc/driver/pom.xml javadoc:javadoc -Djadeite.native.skip=true` – OK.
  - Dokumenty: `CLAUDE.md`, `CHANGELOG.md`, `README.md`, `docs/benchmarks.md`, `docs/history.md`, `site/docs/{features,limitations,comparison}.md`.

## 29a: Przegląd i stabilizacja publicznego API przed 1.0 (Rust i Java)

- **Decyzje właściciela (`A1`–`A4`):** `#[non_exhaustive]` + płynne buildery na `Options`, `BackupOptions`, `RestoreOptions` (pola zostają `pub`); dodane `JadeiteDataSource`, `JadeiteServer.builder(port, dir)` (zamiast konstruktora 6-arg) i `JadeiteConnection.importDump(InputStream)`; publiczny rustdoc i Javadoc po angielsku (wewnętrzne komentarze i `docs/*.md` zostają po polsku); awans `Interrupt`, `Notice`, `collect_notices` i `Db::is_encrypted` do publicznego API oraz wydzielenie reeksportów wewnętrznych FFI do `#[doc(hidden)] pub mod __ffi`.
- **Rust (`core/`, `ffi/`, `core/examples/`, `core/tests/`):**
  - Ukrycie wyciekniętych metod/pól wewnętrznych (`pub` → `pub(crate)` w `vector`, `bits`, `record`, `xml`, `money`, `catalog`, `oid`, `types`, `hstore`, `ltree`, `base_type`, `enum_type`, `geo`), usunięcie 3 martwych metod `#[doc(hidden)]` (`Session::writes_concurrently`, `Rows::wire_type_name`, `Description::wire_type_name`), dodanie `EnumLabel::label()`.
  - Reeksport `BaseKind`, `EnumLabel`, `Hstore`, `Ltree`, `Lquery`, `Ltxtquery` w korzeniu crate-a; wydzielenie `#[doc(hidden)] pub mod __ffi`; rozdzielenie `StatementInfo` (pola użytkownika `pub`, 8 pól routingowych `pub(crate)` z `#[doc(hidden)]` getterami); przemianowanie `ReadTransaction::describe`/`Transaction::describe` na `describe_for_ffi`.
  - `#[non_exhaustive]` na `Options`, `BackupOptions`, `RestoreOptions`, `ImportOptions`, `Imported`, `Skipped`, `StatementInfo`, `IndexInfo`, `IndexMethod`, `IndexPart`, `ColumnInfo`, `TreeStats`, `Restored`, `Notice`, `Error`, `SyncMode`, `Encryption`, `Until`, `RangeKind`, `RegKind`, `BaseKind`; płynne buildery na `Options`, `BackupOptions`, `RestoreOptions` (i aktualizacja wywołań w `ffi/`, `examples/`, `tests/` oraz doc-testach).
  - `prune_archive` przyjmuje teraz `Option<Password>` zamiast `Option<&Password>`.
  - Ergonomia i cechy: `Debug` na `Db`, `Session`, `ReadTransaction`, `Transaction`, `Rows`, `Iter`, `BlobBuffer`, `Loader`, `Mailbox`, `Prepared`, `RowsEnums`; `Eq`, `Display`, `std::error::Error` na `SqlError` (`Error::source()`); bitowe `PartialEq` na `Point`, `Rect`, `Line`, `Circle` i `Display` na `Rect`, `Line`, `Circle`; `From<f32>`, `From<Record>`, `From<Reg>` i `pub fn data_type()` na `Value`; `FromStr` na `Xml`, `BitString`, `Money`, `Vector`, `HalfVec`, `SparseVec`; `Default` na `Until` i `Money`; `Hash` na typach wartości i metadanych (ręczny `Hash` + `Eq` na `Reg`); `#[must_use]` na `Transaction`, `Db::{read, session, iter, range, prefix}`, `Session::read`, `ImportOptions::continue_on_error`; `Session::indexes()`, `Row::{len, is_empty}`, `Array::len`, `TimeTz::new`, `Password::new`; rozszerzone asercje `Send`/`Sync`.
  - Cały publiczny rustdoc przetłumaczony na angielski (skan wygenerowanego HTML: 0 polskich bloków; `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps -p jadeite` – 0 ostrzeżeń). Nowy test regresji `api_29a_surface` w `core/tests/db.rs`.
- **Java (`jdbc/driver/`):**
  - Nowe API: `JadeiteDataSource` (`javax.sql.DataSource` z wszystkimi 15 kluczami `JadeiteDriver`), `JadeiteServer.builder(port, dir)`, `JadeiteServer.{maxConnections(), isRunning()}`, `--help` w `JadeiteServer.main`, 1-argumentowe `JadeiteConnection.importDump(InputStream)`.
  - Poprawki błędów: `JadeiteImport.run` odrzuca nieznaną flagę `--*` kodem `2` (bez tworzenia bazy o nazwie flagi) i obsługuje `jdbc:jadeite:` bez wrażliwości na wielkość liter; `RestoreTarget.toString()` nie przepełnia `long` dla odległych dat + dodane `equals`/`hashCode`; `JadeiteConnection.copyOut` sprawdza `out != null` przed wykonaniem SQL; `JadeiteServer` ma `volatile serverSocket`, walidację portu `0..65535` i odrzuca puste hasło poza loopbackiem; `Engine.readNotifications` zwraca listę niemodyfikowalną; `ImportResult.Skipped.isError()` odporne na `sqlState == null`; bezpieczne na `null` `unwrap`/`isWrapperFor` w 6 klasach JDBC `Wrapper`; `flyway.JadeiteDatabaseType.handlesJDBCUrl` bezpieczne na `null` i wielkość liter; `liquibase.JadeiteDatabase.PRODUCT_NAME` zmienione na package-private, a 9 liściowych klas SPI Liquibase oznaczonych `final`.
  - `package-info.java` we wszystkich 7 publicznych pakietach, pełny angielski Javadoc (bez uszkodzonych `{@link}` i nieaktualnych opisów) oraz dołączenie `src/main/hibernate5` i `src/main/java22` (`META-INF/versions/22`) do `sources.jar` w profilu `release`.
  - Nowe testy regresji: `DataSourceTest`, `ServerSecurityTest.nonLoopbackRejectsEmptyPasswordAndInvalidPort`, rozszerzone `ImportTest.terminalCommand` oraz `DriverTest.api29aRegressions`.
- **Dokumenty:** zaktualizowane `site/docs/rust.md`, `site/docs/getting-started.md`, `CHANGELOG.md` (`[0.17.0] – unreleased`), `CLAUDE.md`, `docs/history.md`.

## 29b: Decyzja o domyślnym `concurrentWrites` (29 grudnia 2026)

- **Pomiary porównawcze na `0.17.0`** (JDBC, 50 tys. wierszy, macOS arm64 M5, mediana z 3 rund × 700 ms; GIN: 10 tys. dokumentów; pełna tabela w `docs/benchmarks.md`, sekcja `29b`):
  - Zysk tylko przy „pisze → czeka → pisze” (16 wątków): 1 ms → **15,5×** w `normal` (11 759 vs 760 tx/s) i **2,7×** w `full` (1 999 vs 739); 10 ms → **12,7×** / **8,6×**.
  - „Czyta → czeka 1 ms → pisze” (typowy Hibernate): bez zysku (−0,6% / +0,1%).
  - Koszty: gorący wiersz (`id=1`) w domyślnym `sync=full` **3,4–8,2× wolniej** (273 vs 2 226 tx/s przy 0 ms, 221 vs 741 przy 1 ms — blokada trzyma się do `fsync`), `UPDATE` 1 000 wierszy **−28,8–36,8%** (`normal`), jednowątkowy `UPDATE` skompresowanego GIN **−19,6%**, 1× `UPDATE` po PK **−4,2–5,7%** (`normal`).
  - Próba TCP nie przeszła w sandboxie (`SocketException: Operation not permitted`).
- **Analiza ryzyka:** przy domyślnym `true` doszłyby błędy zakleszczeń `40P01`, widoczność cudzych commitów po pierwszym zapisie w transakcji oraz ekspozycja najbardziej złożonej ścieżki silnika (`draft.rs`, `WriteView::resume`, limity blokad i dziennika) dla aplikacji, które tego nie potrzebują.
- **Decyzja właściciela:** domyślne `concurrentWrites` zostaje **`false`** w `0.17.0` i `1.0.0` (świadomy opt-in dla obciążeń „pisze → czeka → pisze”). Bez zmian w kodzie; zaktualizowane `docs/benchmarks.md`, `docs/writers.md`, `site/docs/limitations.md`, `CLAUDE.md` i `docs/history.md`.

## 29c: Długi fuzzing i testy odporności (29 grudnia 2026)

Bez zmian w kodzie produkcyjnym, formacie pliku (`32`), protokole (`28`) ani zależnościach. Rozszerzono pokrycie fuzzingu i testów odporności we wszystkich 5 obszarach oraz uruchomiono długie kampanie w trybie `release` ze świeżym ziarnem `2901`. **Nie znaleziono żadnego błędu silnika.**

- **Nowe i rozszerzone testy:**
  1. **Parser i wykonanie SQL (`core/tests/fuzz.rs`):** rozszerzona lista `WORDS` o konstrukcje `0.15`–`0.16` (`CONCURRENTLY`, `INHERITS`, `NO INHERIT`, `WITHOUT OVERLAPS`, `PERIOD`, `USING gin/gist/hnsw`, `SET work_mem = '64kB'`, `REFRESH MATERIALIZED VIEW CONCURRENTLY`, `VACUUM`, `REINDEX`, `OPERATOR(public.&&)` oraz rzutowania nowych typów).
  2. **Format pliku `32` i skompresowany GIN (`core/src/sql/gin/postings.rs`, `core/tests/corruption.rs`):**
     - `fuzz_posting_chunks_and_mutations` (`JADEITE_POSTINGS_ROUNDS`/`SEED`): losowe i zmutowane porcje dla `posting_count`/`decode_chunk`, model-checked (`BTreeSet`) sekwencje `insert_posting_raw`/`delete_posting_raw`/`compact`/`check` dla kluczy `u32` i zmiennej długości (`TEXT`) oraz odporność na uszkodzone/nakładające się porcje bezpośrednio w B+drzewie GIN;
     - `core/tests/corruption.rs`: wzbogacone `build()` o wieloporcjowe skompresowane listy postowań `MODE_DELTA` (`doc` ze wspólnym słowem `common` + 320 wierszy) i `MODE_PREFIX` (`text_gin` z `TEXT PRIMARY KEY` + 350 wierszy) oraz zapytania/zapisy obejmujące GIN, `pg_trgm`, `hstore`, `ltree` i `VACUUM`.
  3. **Pliki `spill` i szyfrowany `BlobBuffer` (`core/src/sql/spill.rs`, `core/src/blob.rs`):**
     - `fuzz_spill_decode_and_file_corruption` (`JADEITE_SPILL_ROUNDS`/`SEED`): zmutowane/losowe bufory dla `decode_row`/`decode_value` (puste i pełne `SpillMeta`) oraz uszkodzenia nagłówków, długości, bajtów i obcięcia w jawnym i szyfrowanym `SpillFile` z asercją `Error::Corruption` przy modyfikacji szyfrogramu i usunięcia pliku po `Drop`;
     - `fuzz_blob_buffer_and_encrypted_corruption` (`JADEITE_BLOB_ROUNDS`/`SEED`): model-checked losowe `write_at`/`read_at`/`truncate`/`read_all` przez próg przelewu i granicę bloków `64 KiB` (jawny i szyfrowany) oraz uszkodzenia szyfrowanego pliku tymczasowego z kontrolą braku wycieku po `Drop`.
  4. **FFI i protokół TCP `28` (`ffi/src/lib.rs`, `jdbc/driver/src/test/java/io/github/ashkanpotasu/jadeite/ServerTest.java`):**
     - `fuzz_jd_call_and_wire_protocol` (`JADEITE_FFI_ROUNDS`/`SEED`): fuzzowanie dekodera `wire` (`In::value`/`In::params_with`) oraz wszystkich kodów operacji `jd_call` `0..=27` i `u32::MAX` (w tym uchwytów strumieniowych BLOB-ów `22..=26`), z ograniczeniem operacji plikowych do katalogu tymczasowego, ograniczonymi timeoutami i sprzątaniem uchwytów;
     - `ServerTest.fuzzRandomMalformedTcpFramesServerSurvives` (`jadeite.tcp.fuzz.rounds`, domyślnie `150`): losowe, obcięte, ujemne i ogromne ramki TCP przed i po handshake (z `raw.shutdownOutput()` dla szybkiej obsługi obciętych ramek) oraz sprawdzenie sprawności serwera po ataku.
  5. **Deterministyczny planista `sched` (`core/src/sched_tests.rs`):** nowy scenariusz `gin_and_concurrent_indexes_under_crash` łączący `concurrent_writes = true`/`false`, skompresowany GIN (`tsvector` + `text[]`), `VACUUM`, `REINDEX`, `CREATE/DROP INDEX CONCURRENTLY`, awarie `SimDisk`, weryfikację zgodności wyników indeksów GIN ze skanem tabeli na spójnym snapshocie oraz test determinizmu dla ziaren `0..6`.
- **Kampanie `release` (ziarno `2901`):**
  - SQL: `fuzz` (`15 000` rund → `237 446` instrukcji, `52 328` poprawnych, `16,16 s`), `schema_changes` (`200` rund, `402,06 s`), `write_paths` (`100` rund, `0,86 s`), `concurrent_writes` (`100` rund, `2,53 s`), `gin_columns` (`5 000` rund, `3,12 s`; wstępne uruchomienie z `200` rundami nie przeszło asercji testu `by_index > 100` przy `72` trafieniach, bo `200 < 1500` domyślnych), oraz 12 losowych zestawów funkcji (`trigrams`, `pgcrypto`, `script`, `copy`, `money_xml`, `geometry_index`, `inheritance`, `hstore`, `ranges`, `exclusion`, `row_security`, `roles`) — wszystkie OK.
  - Format `32` i GIN: `fuzz_tests` (`1 000` rund, `47,24 s`), `gin::postings` (`5 000` rund, `0,05 s`), `corruption` (`1 000` rund, `118,56 s`) — wszystkie OK.
  - `spill` i `BlobBuffer`: `sql::spill` (`2 000` rund, `0,89 s`), `blob::tests` (`1 000` rund, `0,23 s`), `tests/spill.rs` (`9/9`, `4,79 s`) — wszystkie OK.
  - FFI i TCP `28`: `jadeite-ffi` (`5 000` rund, `1,89 s`, `21/21`), `ServerTest` (`500` rund TCP fuzzingu, `38/38`, `14,12 s`) — wszystkie OK.
  - `sched_tests`: `JADEITE_SCHED_ROUNDS=3000` (`13,64 s`, `40 440` przelewów, `2 460` odmów, w tym `gin_and_concurrent_indexes_under_crash` i test determinizmu) — wszystkie OK.
- **Weryfikacja końcowa:**
  - `cargo clippy --workspace --all-targets -- -D warnings` (poprawiony `collapsible_if` w `sched_tests.rs:542`) – 0 ostrzeżeń;
  - `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps -p jadeite` – 0 ostrzeżeń;
  - `cargo test --workspace` (debug: `165` testów jednostkowych `core`, wszystkie integracyjne, `21` `jadeite-ffi`, `12` doc-testów) – OK;
  - `cargo test --workspace --release` (`165` + wszystkie integracyjne + `21` + `12`) – OK;
  - `jdbc/mvnw -f jdbc/pom.xml test -Djadeite.native.skip=true -Djadeite.tcp.fuzz.rounds=500` (na przebudowanej `libjadeite_native.dylib`, wszystkie 5 modułów Maven) – OK (`1 min 17 s`).
  - Bez zmian w `CHANGELOG.md` (dodano wyłącznie testy, bez poprawek w silniku/sterowniku).

## 29d: Naprawianie uszkodzonych plików (29 grudnia 2026)

Bez zmiany formatu pliku (`32`) ani nowych zależności; wewnętrzny protokół FFI/TCP podbity z `28` do **`29`** (nowa funkcja `jd_recover`, kod operacji `27` w `jd_call`).

- **Decyzje właściciela (`A1`–`A3`):**
  - `A1`: pełne publiczne API w Rust (`jadeite::recover`, `RecoverOptions`, `Recovered`), Javie (`JadeiteDriver.recover`, `RecoverResult`) i CLI (`JadeiteRecover`), protokół `28 → 29`.
  - `A2`: dwustopniowe odzyskiwanie katalogu SQL — odporne przejście `catalog_root` ze strony `0` + awaryjny skan wszystkich zdrowych stron liści niebędących na liście wolnych (gdy strona `0` jest zniszczona, `catalog_root == 0` albo etap 1 trafił na uszkodzenie).
  - `A3`: domyślne szyfrowanie celu to `Encryption::Same` (zachowuje szyfrowanie i hasło źródła), z opcjonalnym nadpisaniem przez `RecoverOptions::encryption(...)` w Rust.
- **Odporne prymitywy niskiego poziomu (`core/src/`):**
  - `wal.rs`: `pub(crate) parse_header` i tylko-do-odczytu `scan_committed(file, expected_page_len)` zbierający poprawne zatwierdzone ramki aż do pierwszego błędu (z pominięciem zerowego zapasu `RESERVE_MIN`).
  - `pager.rs`: `pub(crate) read_key_block` (redundantna kopia 0/1 bloku klucza szyfrowania).
  - `overflow.rs`: `read_tolerant` z ochroną przed cyklami, ścisłą kontrolą `used`/`next` i przyrostową alokacją (limit początkowy 64 KiB przeciw OOM).
  - `btree.rs`: `extract_leaf_entries` i `walk_tolerant` (jawny stos z limitem `MAX_DEPTH`, wykrywaniem cykli, pomijaniem uszkodzonych komórek i zerwanych łańcuchów `overflow`).
- **Silnik odzyskiwania (`core/src/recover.rs`, `core/src/sql/recover.rs`):**
  - Plik źródłowy i `<source>-wal` otwierane wyłącznie do odczytu; cel powstaje atomowo w `<target>-partial`, przechodzi `Db::check_integrity()`, usuwa pusty `<partial>-wal` i dopiero wtedy jest zmieniany na `target` (istniejący cel → `AlreadyExists`).
  - `SourceImage` weryfikuje sumę kontrolną `page::verify(dst, id)` zarówno na ścieżce nakładki WAL, jak i odczytu głównego pliku (`Layout::Plain::read` nie sprawdza CRC32C samodzielnie). Skan awaryjny etapu 2 używa `scan_page_ids()` opartego wyłącznie na stronach fizycznych i WAL (nigdy na potencjalnie uszkodzonym `h.page_count`).
  - Ścisła walidacja każdej komórki liścia kandydującego w etapie 2 (`is_valid_catalog_entry`), czyszczenie niespójnych schematów/ról/typów/funkcji/operatorów/sekwencji/widoków/uprawnień/polityk/wyzwalaczy, odbudowa indeksu odwrotnego typów (`TYPE_ID_TAG`), promocja osieroconych partycji do samodzielnych tabel, bezpieczne ładowanie wierszy z `pending_indexes` (bez zapisywania `ix.root = 0` do katalogu), wiązanie wyrażeń (`bind_indexes`) i odbudowa wszystkich indeksów wtórnych od zera (B-tree, `UNIQUE`, GIN `32`, GiST, HNSW) oraz oznaczanie zerwanych kluczy obcych jako `NOT VALID` z zachowaniem wszystkich wierszy dziecka.
  - Drobne zmiany widoczności `pub(super)` / `pub(in crate::sql)` w `catalog.rs`, `ddl.rs`, `roles.rs`, `privileges.rs`, `privileges/defaults.rs`, `tsobject.rs`, `operator.rs`, `extension.rs`.
- **FFI i Java:**
  - `ffi/src/lib.rs`: `PROTOCOL = 29`, `jd_recover` (kod operacji `27` w `jd_call`), test `recover_over_ffi`, zaktualizowane `one_entry_reaches_every_function` i `fuzz_jd_call_and_wire_protocol`.
  - `jdbc/driver/`: `Engine.PROTOCOL = 29` (domyślna metoda `recover` rzuca `0A000` po TCP), `Native.recover`, `LocalEngine.recover`, rekord `RecoverResult`, przeciążenia `JadeiteDriver.recover(Path, Path)` i `recover(Path, Path, String)` oraz klasa CLI `JadeiteRecover` (kody wyjścia `0` czysty odzysk, `1` błąd, `2` złe argumenty, `3` odzysk ze stratami/ostrzeżeniami).
- **Testy i weryfikacja:**
  - `core/tests/recover.rs` (9 testów: zdrowa pełna baza z `schema`/enum/domain/sequence/GIN/HNSW/view/KV, uszkodzone indeksy wtórne bez utraty wierszy, uszkodzona strona `overflow`, wyzerowana strona `0` i uszkodzony korzeń katalogu z odzyskiem przez etap 2, uszkodzony ogon WAL, szyfrowanie `Same`/`None`/`Password` + zapasowa kopia bloku klucza, zerwany klucz obcy → `NOT VALID`, odmowa nadpisania celu, losowe uszkodzenia także z poprawnym CRC32C — w `release` `JADEITE_RECOVER_ROUNDS=150` przeszło w `8,72 s`).
  - `jdbc/driver/src/test/java/io/github/ashkanpotasu/jadeite/RecoverTest.java` (3 testy: baza jawna i szyfrowana, wyzerowana strona `0`, kody wyjścia CLI `JadeiteRecover`).
  - `cargo clippy --workspace --all-targets -- -D warnings` – 0 ostrzeżeń; `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps -p jadeite` – 0 ostrzeżeń; `cargo test --workspace` (debug: `165` `core` + wszystkie integracyjne + `22` `jadeite-ffi` + `12` doc-testów) – OK; `cargo test --workspace --release` – OK; `jdbc/mvnw -f jdbc/pom.xml test -Djadeite.native.skip=true` (wszystkie 5 modułów, przebudowana `libjadeite_native.dylib`) oraz `javadoc:javadoc` (0 ostrzeżeń na nowym API) – OK.

## 29e: Audyt końcowy, dokumentacja, gwarancje 1.x i próba przejścia z 0.16.0 (29 grudnia 2026)

Bez zmiany formatu pliku (`32`), protokołu (`29`) ani nowych zależności.

- **Poprawki z audytu kodu i bezpieczeństwa (17 punktów):**
  - `core/src/wal.rs` (`scan_key_block`) + `core/src/recover.rs`: tylko-do-odczytu skan zatwierdzonej ramki `KEY_PAGE` w WAL-u (działa też po zniszczeniu obu kopii bloku klucza w pliku głównym po `change_password`); błąd `Error::Corruption` przy `SEALED_PAGE` bez bloku klucza i `Error::NotEncrypted`, gdy podano hasło do niezaszyfrowanej bazy.
  - `core/src/recover.rs`: unikalna ścieżka pliku tymczasowego `unique_temp_path` (`<target>-recover-<pid>-<seq>.tmp` z kontrolą braku kolizji ze źródłem i jego WAL-em) zamiast stałego `<target>-partial`; limit bajtów `BATCH_BYTES = 16 MiB` obok `KV_BATCH` / `ROW_BATCH`.
  - `core/src/btree.rs` (`leaf_keys_match`) + `core/src/sql/recover.rs`: szybki filtr surowych kluczy katalogu przed czytaniem łańcuchów `overflow` w skanie awaryjnym etapu 2; strukturalny fallback `is_structurally_valid_table_blob` (z użyciem `catalog::{HAS_DEFAULT, HAS_SEQUENCE, HAS_COLLATION}` oraz kontrolą `pk_name`/`primary_key`) dla tabel z ENUM-em lub własnym sortowaniem.
  - `core/src/sql/recover.rs` (+ drobne `pub(super)` w `catalog.rs`, `extension.rs`, `operator.rs`, `privileges.rs`, `trigger.rs`, `tsobject.rs`): wstępne wyznaczenie `NEXT_OID`/`NEXT_ID` przed `create_schema`; deduplikacja `id` typów, czyszczenie domen (`sanitize_domains`) i indywidualna weryfikacja par zakres ↔ wielozakres + sprzątanie sierot; ładowanie i walidacja funkcji **przed** operatorami (z iteracyjnym odrzucaniem jednostronnych łączy komutatora/zaprzeczenia); pełna kontrola rozszerzeń (`expected_member_counts`) i klas operatorów indeksów (`index_extension_present`); sanityzacja dziedziczenia (`sanitize_inheritance`); indywidualna walidacja widoków, polityk RLS, uprawnień i wyzwalaczy (osobno dla tabel i widoków przez `trigger::check_list`), degradacja widoku zmaterializowanego bez zapytania do zwykłej tabeli; read-only `run::Cx` dla partycji z funkcjami SQL (`partition::calls`); osobna transakcja na każdy odbudowywany indeks + czyszczenie `ix.parent`; przeładowanie tabel i `join_family` po odbudowie indeksów przed weryfikacją FK (`Err` → `NOT VALID`).
  - `jdbc/driver/…/{JadeiteRecover,JadeiteImport}.java`: zerowanie `char[] typed` w `finally` oraz spójna obsługa pustego hasła.
  - `core/src/script.rs`, `core/src/lib.rs`, `ffi/src/lib.rs`: poprawki angielskiego rustdoc i komentarza `jd_recover`.
  - `core/tests/recover.rs`: dodane 5 testów regresyjnych (łącznie **14/14**): złożony schemat (rozszerzenia, operatory, 2 zakresy, partycje z funkcją SQL, dziedziczenie, RLS, widok zmaterializowany, `CREATE SCHEMA` po odzysku), skan awaryjny z ENUM i sortowaniem ICU, odzyskiwanie z pliku `*-partial`, `KEY_PAGE` w WAL-u po zmianie hasła + `NotEncrypted` dla jawnej bazy, dziedziczenie i wyzwalacze na tabeli i widoku.
- **Dokumentacja i gwarancje stabilności `1.x`:**
  - `site/docs/comparison.md`: nowa sekcja `Compatibility and stability` (wsteczna zgodność formatu `.jdt` od wersji `3` w ramach `1.x`, SemVer dla publicznego API Rusta i Javy, jawny wykaz rzeczy nieobjętych gwarancją: `jadeite-ffi`, protokół `29`, `#[doc(hidden)] pub mod __ffi`, klasy package-private w Javie, treść komunikatów błędów, układ tekstu `EXPLAIN`).
  - `README.md`, `site/docs/{index,getting-started,rust,features,limitations}.md`, `CLAUDE.md`: opis `JadeiteDataSource` (15 właściwości), `JadeiteServer.builder`, `importDump(InputStream)`, `JadeiteDriver.recover` / `JadeiteRecover` (`--password`, `--help`, `JADEITE_PASSWORD`), `Options`/`BackupOptions`/`RestoreOptions`/`RecoverOptions` z builderami, `Db::is_encrypted()`, `Interrupt`, `Notice`/`collect_notices`, parametry `SET` (`check_function_bodies`, `row_security`, `pg_trgm.*`), uaktualnienie `CLAUDE.md` (format `32; 3–31`, protokół `29`, lista klas Javy). Snippety zależności zostają na `0.16.0` do czasu tagu `v0.17.0`.
- **Próba przejścia i dwukierunkowej zgodności `0.16.0 ↔ 0.17.0`:**
  - W izolowanym `/tmp/jadeite-016-trial` (usuniętym po zakończeniu): `v0.16.0` utworzył `plain.jdt` (schemat, enum, domain, sequence, PK, B-tree, GIN, HNSW, BLOB `300 KB`, view, matview, trigger, KV), kopię online + archiwum WAL z transakcją po kopii, `encrypted.jdt`, `wal_dirty.jdt` i `damaged_016.jdt` (wyzerowana strona `0`).
  - `0.17.0` otworzył i zweryfikował (`check_integrity()`) wszystkie pliki, odtworzył `restored.jdt` z archiwum WAL, odzyskał `damaged_016.jdt` (`3` tabele, `32` wiersze, BLOB `300 KB`) i zapisał nowe dane do `plain.jdt`.
  - `v0.16.0` ponownie otworzył zmodyfikowany `plain.jdt` i `recovered.jdt` i przeszedł `check_integrity()` oraz odczyt wszystkich wierszy zapisanych przez `0.17.0`.
- **Końcowa weryfikacja:**
  - `python3 scripts/third-party.py --check` – OK (`cargo-audit` nie jest zainstalowany w tym środowisku);
  - `cargo clippy --workspace --all-targets -- -D warnings` – OK (po 3 drobnych poprawkach w `wal.rs` i `sql/recover.rs`);
  - `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps -p jadeite` – OK;
  - `JADEITE_RECOVER_ROUNDS=150 cargo test -p jadeite --release --test recover` – `14/14` OK (`9,51 s`);
  - `cargo test --workspace` (debug: `165` `core` + wszystkie integracyjne + `22` `jadeite-ffi` + `12` doc-testów) – OK;
  - `cargo test --workspace --release` – OK;
  - przebudowa `libjadeite_native.dylib` i kopia do sterownika JDBC;
  - `jdbc/mvnw -f jdbc/pom.xml test -Djadeite.native.skip=true` – `BUILD SUCCESS` (wszystkie 5 modułów);
  - `jdbc/mvnw -f jdbc/driver/pom.xml test -Pboot3 -Dtest=JooqGeneratorTest -Djadeite.native.skip=true` – `3/3`, `BUILD SUCCESS`;
  - `jdbc/mvnw -f jdbc/driver/pom.xml javadoc:javadoc -Djadeite.native.skip=true` – `BUILD SUCCESS`.

## 30a: Niezależny audyt 0.16.0 i 0.17.0 (30 grudnia 2026, Claude)

Bez zmiany formatu pliku (`32`) i protokołu (`29`). Przegląd kodu z kroków 28a–29e i próby na żywym silniku.

- **Błąd w wydanych 0.16.0 i 0.17.0: zła kolejność `ORDER BY` przy JOIN-ie.** Planer pomija sortowanie, gdy kolejność daje pierwsza tabela (18s), a złączenie przelane na dysk
  (Grace Hash Join, 28a) miesza wiersze między partycjami. Bez `LIMIT` wiersze były pomieszane, z `LIMIT` wracały nie te. Teraz `Query::start` woła `State::keep_order`, a takie
  złączenie numeruje lewe wiersze i na końcu układa wynik według numerów (`GraceJoin::sorted`, `Right::Sorted`). Testy 28a porównywały wyniki JOIN-ów po posortowaniu, więc tego nie widziały.
  Test: `joins_keep_the_order_of_the_first_table` (na starym kodzie pada od razu).
- **`recover` gubił zdrowe strony pod uszkodzonym węzłem.** Próba: uszkodzona po kolei każda strona pliku z dwiema tabelami po 20 000 wierszy; utrata korzenia tabeli kosztowała 20 000 wierszy, strony 0 –
  wszystkie wpisy klucz–wartość. Nowy moduł `sql/recover/orphans.rs`: po przejściu drzew przegląda cały plik, a zdrowy liść bez drogi oddaje tabeli, do której pasuje jako jedynej (każdy wpis jest jej
  poprawnym wierszem, a klucze trafiają w przerwę między już odzyskanymi). Wpisy klucz–wartość tylko, gdy nic innego nie może być ich właścicielem. Po zmianie jedna strona kosztuje najwyżej to, co na niej leżało.
  Skan nie wychodzi już za `page_count` z nagłówka, gdzie mogą leżeć strony niezatwierdzonej transakcji (17c). Testy: `damaged_tree_nodes_lose_no_rows`, `rows_of_look_alike_tables_are_never_mixed`.
- **Pliki tymczasowe** (`scratch.rs`, wspólne dla `spill.rs` i `blob.rs`) kasuje system, także po zabiciu procesu (Unix: plik od razu traci nazwę; Windows: `FILE_FLAG_DELETE_ON_CLOSE`).
- **Bez uwag:** listy GIN, `CREATE INDEX CONCURRENTLY` (ok. 2000 budów przy 2 mln transakcji z 4 wątków, z `concurrentWrites` i bez), HNSW (trafność 0,976 w pamięci i z przelewem), strumieniowe BLOB-y, API Rusta i Javy.
- **Nowy rodzaj próby:** cały zestaw testów na kopii repozytorium z `work_mem = 64kB` i `maintenance_work_mem = 1MB` jako wartościami domyślnymi (poza testem samych wartości domyślnych padły tylko dwa, oba przez błąd z kolejnością),
  i drugi z `concurrent_writes` włączonym domyślnie (padły tylko dwa testy, które sprawdzają zachowanie bez tej opcji).
- **Aplikacje** (pierwsza taka próba od 0.14.0; 0.15.0–0.17.0 jej nie miały): KZ-Stargard 392/392, JPetStore 98/98 (z wyłączonym strażnikiem Javy 8), RealWorld 68/68, Quarkus 3 i 4, Micronaut, Spring Data JDBC, Jdbi i jOOQ (znany wyjątek po stronie jOOQ: `Duration`). Pagila: 482 instrukcje
  i 122 209 wierszy, nic nie pominięte. JAR 0.17.0 z Maven Central pokazał na niej błąd z kolejnością (przy `work_mem = 64kB` lista płatności nieposortowana, a z `LIMIT 200` inne wiersze), nowa wersja nie. Pliki 0.17.0 i nowej wersji otwierają się w obie strony.
- **Ziarna**: `schema_changes` 301100, 301200, 301300, 301400 (po 50 rund), `differential` 301500 (400 rund), `corruption` 301600, `recover` 1500 rund.
- **Poprawiony test `schema_changes.rs`**: ziarna 301103 i 301242 wstawiły do widoku `pgp_sym_encrypt`, która szyfruje za każdym razem inaczej (losowa sól), a test porównuje dwa odczyty widoku. Losowane są teraz tylko funkcje rozszerzeń, które nie są `VOLATILE`; wszystkie cztery ziarna przechodzą.

## 30b: Wydanie 0.17.1, pomiary i przegląd przed 1.0.0 (30 grudnia 2026, Claude)

- **0.17.1** = 0.17.0 z poprawkami z 30a. Pierwszy tag powstał po podbiciu crate-ów do `1.0.0`, więc `SELECT version()` w JAR-ze dałoby „Jadeite 1.0.0”; tag przesunięty przed publikacją, zasada w `RELEASING.md`.
- **Pomiary** wobec 0.15.0 i 0.17.0: `docs/benchmarks.md`, 30b. Poprawka `ORDER BY` kosztuje tylko złączenia przelane na dysk.
- **Przegląd tego, czego po 1.0 nie zmienimy** (klucze adresu JDBC, wartości domyślne, publiczne klasy Javy): bez zmian w kodzie. Rekordy wyników w Javie mogą w 1.x dostać nowe pola, co zapisane jest w gwarancjach (`site/docs/comparison.md`).
- **Dokumentacja:** `Db::login` w `rust.md`, czas życia i limit dużych `Blob`-ów w `limitations.md` (sprawdzone próbą na 4200 wartościach: `53200` także dla przewijanego wyniku, `55000` po zamknięciu połączenia).

## 30c: Dwa sprawdzenia w CI i wolniejsze `WITH RECURSIVE` (30 grudnia 2026, Claude)

- **CI, zadanie `low-memory`**: cały zestaw testów Rusta z domyślnym `work_mem` = 64 kB i `maintenance_work_mem` = 1 MB (`sed` na `MemoryLimits::default`, bez testu samych wartości domyślnych). Wydanie na nie czeka. Wcześniej był to ręczny krok przed wydaniem.
- **CI, wersja a tag**: przy tagu zadanie `rust` na Linuksie x64 zaczyna od porównania wersji w `core/Cargo.toml` i `ffi/Cargo.toml` z tagiem (pomyłka z pierwszego tagu 0.17.1).
- **`WITH RECURSIVE` wolniejsze o 10% od 0.15.0** to nie błąd: wynik (300 tys. wierszy) przekracza 4 MB i od 0.16.0 jest przelewany na dysk; przy `work_mem = 1GB` różnica spada do ok. 4%. Wyniesienie rzadkich gałęzi `DISTINCT` z `Query::advance` nic nie dało, więc zostało cofnięte.
- **`DISTINCT` w pamięci** szuka klucza raz, nie dwa razy (ok. 7% szybciej). Pomiary: `docs/benchmarks.md`, 30b.

## 30d: Testy przy innych ustawieniach domyślnych (30 grudnia 2026, Claude)

Cały zestaw testów na kopiach repozytorium ze zmienioną jedną wartością domyślną. Sposób: brak hasła = hasło domyślne (`Pager::open`, `Cipher::unlock`), `cache_pages` zawsze 8, `MemoryLimits` 64 kB i 1 MB, `concurrent_writes` włączone.

- **Szyfrowanie wszędzie**: padło 27 testów i wszystkie z powodu samej próby: psują albo czytają surowe bajty stron (`corruption`, `recover`, `db`, `format_3`), sprawdzają bazę bez hasła albo rozmiar pliku w stronach po 4096 B.
- **Cache 8 stron**: padł tylko `interleaved_transactions_match_model`. To zasada z 25d: transakcja, która zmieniła więcej stron, niż mieści cache, trzyma bazę do końca, więc inna dostaje `Busy`. Dopisane do ograniczeń na stronie.
- **Wszystko naraz** (z `concurrent_writes` i małą pamięcią): poza powyższymi tylko dwa znane testy zachowania bez tej opcji, test samych wartości domyślnych i `keys_going_backwards_end_a_table_scan` (szuka strony w surowych bajtach).
- **Luka w testach**: odzyskiwanie uszkodzonych plików zaszyfrowanych prawie nie było sprawdzane. Nowy test `encrypted_files_lose_no_more_than_plain_ones` psuje tę samą stronę w zwykłym i zaszyfrowanym pliku i wymaga tego samego wyniku; błędów nie znalazł.
- **Java** (sterownik, Spring Boot 4 i 2.7) z cache 8 stron i małą pamięcią: 274 + 54 + 22 testy, wszystkie przeszły.

## 30e: Sześć godzin pod obciążeniem z zabijaniem procesu (30 grudnia 2026, Claude)

- **Próba** (`core/examples/soak.rs`): pięć baz naraz przez 6 godzin, ziarna 41–45. W każdej kilka wątków robi przelewy między kontami, czyta, robi kopie i `VACUUM`, a proces jest zabijany w losowej chwili. Po każdym zabiciu: spójność pliku i indeksów, każda potwierdzona transakcja musi być w bazie i żadna w połowie,
  a przy archiwum WAL odtworzenie z kopii musi dać ten sam stan.
- **Wynik: bez jednego błędu.** Bazy leżały na dysku w RAM, żeby nie zużywać SSD.

| Przebieg | Zabicia | Przelewy |
|---|---:|---:|
| zwykły | 6 887 | 36,6 mln |
| szyfrowany, `concurrentWrites`, cache 1 MiB | 6 598 | 34,7 mln |
| archiwum WAL, cache 1 MiB | 12 303 | 32,3 mln |
| szyfrowany, archiwum WAL, `concurrentWrites` | 9 929 | 25,0 mln |
| `concurrentWrites`, robotnik żyje po kilka minut | 72 | 42,3 mln |

- **Pamięć i plik nie rosną**: robotnik najwyżej 72 MiB (pierwsza godzina taka sama jak ostatnia), plik 1–4 MiB.
- **Czego to nie sprawdza**: utraty zasilania, bo zabity proces nie gubi tego, co system ma w buforze. To robią testy na symulowanym dysku (`crash_tests.rs`).
- **Drobiazg**: zostało 866 plików `jadeite-*.tmp`, wszystkie puste (0 B). Powstają, gdy zabicie trafi między utworzenie pliku a skasowanie jego nazwy (`scratch.rs`); danych w nich nie ma.

## 30f: Pliki wszystkich wydanych wersji (30 grudnia 2026, Claude)

- **Próba**: każdy z 18 JAR-ów z Maven Central (0.1.0–0.17.1) tworzy bazę zwykłą, zaszyfrowaną i „po awarii” (z WAL-em bez checkpointu) oraz kopię z archiwum WAL, ze wszystkim, co już umiał (28 grup: typy, klucze, wszystkie rodzaje indeksów, widoki, funkcje, wyzwalacze, partycje, role, rozszerzenia...).
  Nowa wersja musi: odczytać to samo, odtworzyć to samo z kopii i archiwum, dać to samo z `recover`, `REINDEX` i `VACUUM`, a po tych samych zmianach mieć ten sam stan co baza zrobiona nową wersją od zera. Potem dostaje na starym pliku wszystkie nowsze funkcje. **Bez jednej różnicy**; 200 plików przeszło też `check_integrity`.
- **Łańcuch**: jeden plik otwarty i zmieniony po kolei przez wszystkie 18 wersji i nową, co drugi raz jako kopia „po awarii”; za każdym razem te same dane.
- Wersje do 0.15.0 odmawiają otwarcia pliku zmienionego przez nową czytelnym błędem (`unsupported format version 32`), a 0.16.0–0.17.1 go otwierają.
- **Znaleziony błąd w `recover`** (0.17.0 i 0.17.1): wpisy właścicieli i uprawnień były czytane z kluczem o jeden bajt za długim, więc każdy wyglądał na uszkodzony i znikał bez ostrzeżenia. Obiekty przechodziły na administratora, a cofnięte prawa wracały. Test `owners_and_privileges_survive_recovery` porównuje wszystkie tabele `pg_catalog` i `information_schema` przed i po.
- **Narzędzie zostaje** w `scripts/compat/` i zastępuje pisaną za każdym razem od nowa próbę przejścia przed wydaniem.

## 30h: Ta sama aplikacja na H2 i na Jadeite (30 grudnia 2026, Claude)

- **Próba**: dwie kopie KZ-Stargard (Spring Boot, Hibernate, Flyway) z wymyślonymi danymi, jedna na H2, druga na Jadeite, ze wspólnym zegarem i powtarzalnymi tokenami. Automat klika w obu to samo (siedem osób o różnych uprawnieniach, trudne teksty, stare formularze, pliki, trzy języki; ogłoszenia
  z zatwierdzaniem, zapisy z listą rezerwową, reset hasła, logowanie dwuetapowe, kazania z RSS, nocne zadania) i porównuje kod, przekierowanie, treść strony, maile i zrzut wszystkich tabel.
- **Wynik**: w ośmiu przebiegach ok. 37 700 żądań, 1590 maili i 272 porównania całej bazy, ze zwykłym restartem i zabijaniem procesów między przebiegami. **Żadnej różnicy w danych.** Kolejność różni się tylko tam, gdzie zapytanie jej nie ustala (remisy w `ORDER BY`, kolekcje Hibernate, `HashSet` w Javie).
- **Po `kill -9`** obie bazy mają te same dane, ale H2 przeskakuje numery IDENTITY (z 17 na 42, bo gubi zapas z pamięci), a Jadeite nie. W próbie trzeba było wyrównać liczniki.
- **16 osób naraz**: żaden potwierdzony zapis nie zginął. Osiem równoczesnych logowań na jedno konto daje w aplikacji błąd `@Version` na obu bazach, na Jadeite częściej (28 i 34 na 96, H2 5–18), bo domyślne `sync=full` czeka na dysk; przy `sync=normal` 22 i 8, czyli podobnie do H2.
- **Testy samej aplikacji** na Jadeite: 392, padły 4 i żaden przez bazę (strażnik niezmienianych migracji, dwa testy kopii pliku H2, licznik administratorów przy wspólnej bazie; osobno przechodzi). `@DataJpaTest` sam podmienia bazę na H2, więc potrzebuje `spring.test.database.replace: none`.
- **Zmiany w aplikacji**: 5 migracji (`CLOB` → `TEXT`, `BLOB` → `BYTEA`, `CHAR(10)` → `chr(10)`, `'$1'` → `'\1'` i flaga `'g'` w `REGEXP_REPLACE`), `locate(a, b)` → `position(a in b)`, nazwa bazy przy kopii zapasowej. To samo byłoby potrzebne przy PostgreSQL.
- Narzędzia próby leżą poza repozytorium (`~/jadeite-trials/kz-tools`, kopie `kz-h2` i `kz-jdt`), bo aplikacja jest prywatna.

## 30g: Porównanie z H2 i SQLite (31 grudnia 2026, Claude)

- **Nowe liczby** na stronie i w README, z obecnego kodu; pełna tabela w `docs/benchmarks.md`. Obraz jest ten sam: Jadeite wygrywa wszędzie poza pojedynczymi commitami bez czekania na dysk (H2) i rozmiarem pliku (SQLite).
- **Znalezione spowolnienie z 0.16.0** (28d): czytanie całej tabeli przez JDBC było o 13% wolniejsze niż w 0.15.0, krótkie zapytania o 4–5%. `fetch_rows` ustawiało strefę sesji przy każdej wartości, a sterownik sprawdzał każdą wartość dwa razy, czy nie jest uchwytem BLOB-a.
  Teraz strefa jest ustawiana raz na wiersz, a o uchwytach mówi `Reader.sawBlob` i `JadeiteResultSet.hasBlobs`. `jd_execute` bierze też blokadę połączenia raz, nie dwa razy.
- **Test** `handlesOfALongResultAreReleased` (`LobTest`): 4400 dużych wartości w jednym wyniku, więcej niż limit otwartych uchwytów (4096); bez zwalniania porcji pada (sprawdzone).
- **Dlaczego nikt tego nie zauważył**: przy 0.16.0 i 0.17.x mierzony był tylko silnik w Ruście (`bench.rs`), a nie droga przez JDBC. Zasada dopisana w `CLAUDE.md`.
- Wobec 0.14.0 pełny odczyt jest nadal o 7% wolniejszy (ok. 3–4% przyszło z 0.15.0). Nieszukane dalej.

## 30i: Wydanie 0.17.2 (31 grudnia 2026, Claude)

- **0.17.2** = 0.17.1 z poprawkami z 30c (`DISTINCT`), 30f (`recover` gubiło właścicieli i uprawnienia) i 30g (wolniejsze czytanie przez JDBC). Zgodnie z planem do 1.0.0: poważny błąd idzie najpierw do 0.17.x.
- **Sprawdzone**: Rust 1145 testów w release i w debug, clippy na trzech systemach bez ostrzeżeń, Java 275 + 54 + 22 (Spring Boot 4), to samo z `-Dboot3`, 275 z `-Dboot2`, Flyway 8.0; `schema_changes` 200 rund (ziarna 302100, 302200, 302300, 302400); `scripts/compat/run.sh` dla 18 wersji bez różnic.
- **Zależności**: tylko `proc-macro2` i `syn` (używane przy kompilacji), `cargo audit` bez uwag, dane stref bez zmian.

## 30j: Krótsza powtórka prób przed 1.0.0 (31 grudnia 2026, Claude)

Na kodzie wydanym jako 0.17.2 (różni się tylko numer wersji), bo `recover` (30f) i droga wyników do Javy (30g) zmieniły się już po próbach 30d i 30e. **Bez błędów bazy.**

- **30d, szyfrowanie wszędzie**: padły tylko testy, które psują albo czytają surowe bajty stron lub wymagają bazy bez hasła. Domyślne hasło wolno w tej próbie dać tylko nowym bazom (`fresh` w `Pager::open`), `Cipher::unlock` i `recover`; inaczej stare pliki testowe dają `NotEncrypted`, a `recover` w ogóle nie jest sprawdzane.
- **30d, cache 8 stron, mała pamięć i `concurrent_writes`**: 4 testy: trzy sprawdzają same wartości domyślne albo zachowanie bez tej opcji, a `interleaved_transactions_match_model` trafia na zasadę z 25d (transakcja większa niż cache trzyma bazę).
- **30d, Java** z cache 8 stron i małą pamięcią: 275 + 54 + 22 testy, wszystkie przeszły.
- **30e**: pięć baz przez godzinę (ziarna 51–55): 5 854 rundy, prawie każda z zabiciem procesu, 22,3 mln przelewów, robotnik najwyżej 69 MiB, plik 1–3 MiB. Zostało 158 pustych plików `jadeite-*.tmp`, jak w 30e.
- **30f**: 19 wydań (już z 0.17.2) i łańcuch: 0 różnic.
- **30h**: trzy przebiegi KZ-Stargard (ziarna 121–123, dwa zabicia procesów między nimi): 14 188 żądań, 89 porównań całej bazy, 0 różnic. 16 osób naraz: 504 zapisy na Jadeite, żaden nie zginął.
- **30g** niepowtarzane: od pomiaru kod się nie zmienił.

## 31a: Szybszy odczyt dużych wyników (1 stycznia 2027, Claude)

- **Przyczyna spowolnienia od 0.14.0**: nie jedna zmiana, tylko kilka miejsc na drodze każdego wiersza, które urosły po 1–3 ns przy nowych funkcjach (rozszerzenia w 0.15.0, przelewanie na dysk i BLOB-y w 0.16.0), razem ok. 12 ns na wiersz. Java nie miała w tym udziału.
  Fałszywy trop z profilu: `gettimeofday` (18% próbek) to uśpiony wątek samej JVM, nie nasz kod.
- **Poprawka**: `Query::is_plain` rozstrzyga raz na zapytanie, czy wiersz wymaga czegoś poza listą SELECT, `LIMIT` i `OFFSET`; `Reader::value_with` i `varint` obsługują najczęstsze typy i krótkie liczby od razu, a resztę osobno; w `fetch_rows` duże BLOB-y mają własną funkcję (`put_blob`).
- **Pierwszy wariant** nie obejmował `LIMIT` i `bench.rs` pokazał, że `ORDER BY ... DESC LIMIT 20` zwolniło o 8%. Dlatego krótka droga obsługuje też `LIMIT` i `OFFSET`.
- **Nieruszane**: ustawianie strefy, roli i pamięci sesji przy każdym wierszu (`Rows::next`), jeszcze ok. 2–3%; zbyt ryzykowne przed 1.0.0.
- **Test**: `plain_queries_match_the_general_path` (`tests/sql.rs`). Dłuższe przebiegi losowe: `differential` (ziarno 3101) i `logic` (3102) po 400 rund, `corruption` (3103) 300 rund. Pomiary w `docs/benchmarks.md`.

## 31b: puste pliki tymczasowe po zabitych procesach (2 stycznia 2027, Claude)

- **Skąd się brały**: na Uniksie `scratch::create` tworzy plik i zaraz kasuje jego nazwę. Zabicie dokładnie pomiędzy tymi krokami zostawiało pusty plik (866 w 30e, 158 w 30j). Danych w nich nie ma.
- **Dlaczego sprzątanie, a nie plik bez nazwy**: `O_TMPFILE` jest tylko na Linuksie i nie na każdym systemie plików, więc i tak trzeba by zachować dawną drogę.
- **Sprzątanie** (`scratch::sweep`): raz na proces, przed pierwszym plikiem tymczasowym, więc baza, która niczego nie przelewa na dysk, nic nie płaci. Usuwa tylko zwykłe, puste pliki o nazwie `jadeite-<spill|blob>-<pid>-<numer>.tmp` starsze niż godzina; błędy pomija.
  Inny działający proces jest bezpieczny: jego pliki nie mają już nazwy, a nawet skasowanie nazwy otwartego pliku na Uniksie mu nie przeszkadza. Na Windowsie plik kasuje system, więc sprzątania nie ma.
- Pliki **z danymi** zostawione przez zabite procesy w wersjach 0.16.0 i 0.17.0 nie są ruszane, bo mógłby ich używać działający proces tamtej wersji.

## 31c: Powtórka prób i wydanie 0.17.3 (2 stycznia 2027, Claude)

- **Znaleziony błąd (od 0.14.0)**: `ADD COLUMN` na tabeli partycjonowanej zgłaszało „database corruption”, gdy widok albo polityka czytały ją razem z jej własną partycją. `view::before_add_column` było wołane dla każdej tabeli tuż przed jej zmianą, więc przy partycji czytało widok z rodziną zmienioną do połowy.
  Instrukcja się wycofywała, dane były całe. Poprawka w `ddl::add_column`: widoki całej rodziny najpierw, a partycja (kolumny dostaje tylko od tabeli głównej) już nie pyta. Pozostałe odmiany `ALTER TABLE` i dziedziczenie sprawdzone tymi samymi widokami: bez błędu. Test `add_column_with_a_view_over_table_and_its_partition` (`tests/audit.rs`).
  Znalazło go `schema_changes`, ziarno 313401.
- **Próby na kodzie sprzed tej poprawki** (poza nią ten sam kod): 30d szyfrowanie wszędzie: 23 spodziewane błędy testów, te same co w 30j; 30d cache 8 stron, mała pamięć i `concurrent_writes`: 4 te same; Java z małą pamięcią 275 + 54 + 22; 30e pięć baz po 40 minut (ziarna 61–65): 3783 rundy, 12,8 mln przelewów, bez błędów, 90 pustych plików tymczasowych młodszych niż godzina;
  30h trzy przebiegi KZ-Stargard (ziarna 131–133, dwa zabicia procesów): 89 porównań całej bazy, 0 różnic, a przy 16 osobach naraz żaden zapis nie zginął.
- **Narzędzie `bot.py`** miało wpisaną na sztywno datę migracji (30–31 grudnia) i najpierw pokazało fałszywą różnicę w każdym porównaniu; teraz bierze bieżącą datę.
- **Po poprawce**: Rust 1149 testów w release i w debug, clippy na trzech systemach bez ostrzeżeń, `schema_changes` 8 × 50 rund (ziarna 313100, 313200, 313300, 313400, 314100, 314200, 314300, 314400), Java 275 + 54 + 22 na Spring Boot 4 i 3, 275 na 2.7, Flyway 8.0, 30f zgodność plików ze wszystkimi wydaniami i łańcuch: 0 różnic.
- **Zależności**: `jiff-tzdb` 1.0.1 (dane stref bez zmian, 2026f), `smallvec` i narzędzia kompilacji; `cargo audit` bez uwag.

## 31d: testy regresji PostgreSQL uruchomione na Jadeite (2 stycznia 2027, Claude)

- **Pomysł**: dotychczasowe testy sprawdzały to, o czym sami pomyśleliśmy. Tym razem źródłem były testy regresji PostgreSQL 19 (`src/test/regress` i `test_regex`), uruchamiane instrukcja po instrukcji i porównywane z ich wynikami. Tylko lokalnie; w repozytorium są własne, małe testy, nie pliki PostgreSQL.
- **Najpoważniejsze błędy** (ciche, bez komunikatu): pominięty `CHECK` domeny przy jawnym rzutowaniu w przypisaniu i w `jsonb_populate_record`; `WITH` z kolumną zewnętrzną czytane z głębszego podzapytania brało zły wiersz; `RETURNING INTO` z kilkoma wierszami; `WITH RECURSIVE ... FOR UPDATE` bez końca.
- **Wyrażenia regularne**: dawny silnik wybierał najdłuższe dopasowanie także przy leniwych kwantyfikatorach i dzielił je inaczej niż PostgreSQL. Nowy (`regex/matcher.rs`) najpierw ustala zbiór możliwych końców, a potem dzieli tekst na części. 433 przypadki `test_regex`: zostały tylko znane braki (`(?b)`, `(?e)`, nazwane elementy) i różnice w wypisywaniu znaków sterujących.
- **Poprawka po wynikach z CI**: w `(\w+?)*` długość jednego powtórzenia wyznacza część powtarzana, nie gwiazdka za nawiasem (`{o}`, nie `{foo}`). Po niej sonda `regexp` zgadza się w całości.
- **Reszta**: `regexp_split`, nowe warianty `regexp_replace` i `regexp_substr`, wagi w `tsquery`, `covar`, `log`, `decode`, `array_sample`, `array_agg`, `#-`, zaokrąglanie nanosekund w JDBC.
- **Zmienione własne testy**: `audit_050_fixes` miał w kilku miejscach zapisane błędne oczekiwania (grupy w podglądach, `(a\1)`), a `(a+)+b` daje teraz wynik zamiast 54000.
- **Testy**: `tests/audit.rs` (4 nowe), `random_patterns_match_the_definition` i `hard_patterns_are_quick` w `matcher.rs`, `nanosecondsAreRounded` w Javie, ok. 75 linii w `regexp.sql`. Dłuższe przebiegi: wyrażenia regularne 3 mln rund (ziarno 3209), `trigrams` 400 (3209), `schema_changes` 4 × 50 (ziarna 320100, 320200, 320300, 320400).
- **Nienaprawione, opisane na stronie** (`limitations.md`): m.in. `MATCH FULL`, nazwane `NOT NULL`, agregat z kolumn zewnętrznego zapytania, `SELECT FROM t`, `j['a']`, część opcji `ALTER SEQUENCE`. Wszystkie dają błąd, nie zły wynik.
