# Jadeite – kontekst projektu dla Claude

Ten plik opisuje ustalenia, stan i zasady pracy nad projektem. Czytaj go przed każdą zmianą
i aktualizuj, gdy zapadnie nowa decyzja albo zakończy się faza.

## Właściciel i sposób współpracy

- Właściciel pisze po polsku – odpowiadaj po polsku. Kod, nazwy i identyfikatory po angielsku,
  komentarze i dokumentacja w kodzie po polsku (tak jak w istniejących plikach).
- Właściciel na co dzień programuje w **Javie**, Rusta się uczy. Projekt jest też projektem do nauki.
  Tłumacz decyzje prosto, bez zakładania znajomości wnętrza baz danych; używaj analogii.
- Przy decyzjach, których trudno się wycofać (format pliku, publiczne API), najpierw zapytaj.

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
  Licencję i groupId ustalić z właścicielem przed fazą 9.

## Podjęte decyzje

| Temat | Decyzja |
|---|---|
| Nazwa | **Jadeite** (crate `jadeite`; marka opcjonalnie „JadeiteDB”). Nie „Jade” – koliduje z frameworkiem JADE w Javie i zajętym crate `jade`. |
| Język rdzenia | **Rust** (wydajność C + bezpieczeństwo pamięci), edition 2024 |
| Dostęp z Javy | Sterownik **JDBC** w Javie wywołujący rdzeń przez **Foreign Function & Memory API** (Java 22+). JNI tylko, jeśli trzeba wspierać starsze Javy. Natywne biblioteki dla Linux/macOS/Windows (x64, arm64) spakowane w jednym JAR (model `sqlite-jdbc`). |
| URL JDBC | `jdbc:jadeite:<ścieżka>` |
| Typ obciążenia | **OLTP** (aplikacje: dużo małych odczytów/zapisów), docelowo hybryda z naciskiem na OLTP |
| Rozszerzenie pliku | `.jdt` |
| Sygnatura pliku | `b"JADEITE\0"` (8 bajtów, offset 8 w nagłówku) |
| Zależności | Minimalne. Obecnie tylko `crc32c`. Każdą nową zależność uzasadnij. **Zawsze najnowsza wersja** (sprawdź `cargo search <nazwa>`; przy dodawaniu `cargo add`, przy okazji `cargo update`). Dotyczy też Javy (faza 9). |
| IDE | Rust: VS Code + rust-analyzer lub RustRover. Część Java (faza 9): IntelliJ IDEA. |

Docelowy układ repozytorium (od fazy 9; teraz projekt Rust jest w katalogu głównym):
```
jadeite/
├── core/   ← Rust
└── jdbc/   ← Java (Maven/Gradle)
```

## Plan (9 faz)

1. ✅ Pager, strony, sumy kontrolne, buffer pool
2. ✅ B+drzewo (insert/get/delete, zakresy, prefiksy)
3. ✅ WAL, odtwarzanie po awarii, transakcje ACID (grudzień 2026)
4. ✅ MVCC i współbieżność (grudzień 2026) (czytelnicy nie blokują piszących)
5. ⏭ Parser SQL, katalog (schemat), executor
6. Planer kosztowy ze statystykami, indeksy wtórne, JOIN-y
7. Szyfrowanie (AES-256-GCM na stronę, klucz z hasła przez Argon2; szyfrowany też WAL i pliki tymczasowe) i kompresja (LZ4 / Zstd)
8. JSON z indeksowaniem, wyszukiwanie pełnotekstowe, wyszukiwanie wektorowe (HNSW), backup online, point-in-time recovery
9. Sterownik JDBC (FFM) + tryb serwerowy (opcjonalny, jak w H2)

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
5. **Faza 5: SQL** – parser (dialekt PostgreSQL), katalog, executor. Przed startem ustalić
   z właścicielem zakres pierwszego kroku (np. CREATE TABLE / INSERT / SELECT z WHERE).
6. (opcjonalnie) Szybszy odczyt po fazie 4: pojedynczy get ~15% wolniejszy niż w fazie 3
   (Arc + blokada odczytu cache + hash na każdą stronę), get 64 KiB ~4× wolniejszy (16 → 3,5 GiB/s,
   kopia każdej strony łańcucha przez cache). Pomysły: mały cache górnych poziomów drzewa per
   widok, czytanie łańcucha przepełnienia z pominięciem cache.
7. (opcjonalnie) Iterator bez dekodowania całego liścia – pełny skan jest ~10% wolniejszy niż
   przed slotami, bo `Node::decode` idzie przez sloty.
8. (opcjonalnie) Checkpoint przyrostowy / większy próg dla dużych transakcji – dziś duża
   transakcja zapisuje dane dwa razy (WAL + plik bazy), stąd ~−25% przy masowym insercie.

## Stan obecny (fazy 1–4)

### Moduły
| Plik | Odpowiedzialność |
|---|---|
| `src/lib.rs` | Publiczne API: `Db`, `ReadTransaction`, `Transaction`, `Options`, `SyncMode` |
| `src/error.rs` | `Error` (`Io`, `Corruption`, `KeyTooLarge`, `ValueTooLarge`, `Locked`, `TransactionAborted`, `Busy`), `Result` |
| `src/cache.rs` | Współdzielony cache niezmiennych wersji stron: klucz (strona, LSN), 16 części z `RwLock`, CLOCK |
| `src/storage.rs` | Trait `Storage` (plik o dostępie swobodnym), `FileStorage` (prawdziwy plik + blokada + fsync katalogu), `sim::SimDisk` (symulowany dysk z awariami, tylko testy) |
| `src/wal.rs` | Plik WAL: ramki z sumą łańcuchową, commit, rollback, odtwarzanie, reset po checkpoincie |
| `src/crash_tests.rs` | Testy awarii przy każdej operacji zapisu (oba tryby `SyncMode`) + awaria w trakcie odtwarzania |
| `src/page.rs` | Stałe stron, typy stron, CRC32C, helpery odczytu/zapisu liczb (little-endian) |
| `src/pager.rs` | Nagłówek, indeks wersji stron (MVCC), snapshoty (`Snapshot`/`View`), pisarz (`WriteView`), commit/rollback, group commit, checkpoint; traity `PageRead`/`PageWrite` |
| `src/btree.rs` | B+drzewo, iterator zakresowy, sprawdzanie integralności |
| `src/overflow.rs` | Łańcuchy stron przepełnienia dla dużych wartości (zapis, odczyt, zwalnianie, walidacja) |
| `tests/db.rs` | Testy integracyjne |
| `examples/bench.rs` | Benchmark na 1 mln kluczy |

### Publiczne API
```rust
Db::open(path) / Db::open_with(path, Options { cache_pages, sync, busy_timeout })
                                              // 4096 stron = 16 MiB, SyncMode::Full, 10 s
// Db: Send + Sync, wszystkie metody przez &self – współdzielenie przez Arc<Db>
db.put(key, value) / db.delete(key) -> bool   // autocommit: każde wywołanie = osobna transakcja
db.get(key) / db.range(Bound, Bound) / db.iter() / db.prefix(p)   // -> Iter: Result<(Vec<u8>, Vec<u8>)>
                                              // (każde wywołanie = własny snapshot)
let r = db.read();                             // ReadTransaction: spójny snapshot, nigdy nie czeka
r.get / r.range / r.iter / r.prefix / r.check_integrity
let mut tx = db.begin()?;                      // Transaction; drugi pisarz czeka do busy_timeout → Error::Busy
tx.put / tx.get / tx.delete / tx.range / tx.iter / tx.prefix   // widzi własne zmiany
tx.commit()? / tx.rollback() / drop(tx) = rollback
db.checkpoint()       // WAL -> plik bazy; w trybie Normal także punkt trwałości
db.close()            // checkpoint ze zwróceniem błędu; Drop robi to samo, ale ignoruje błąd
db.check_integrity()  // -> TreeStats; odpowiednik PRAGMA integrity_check
```
Limity: `PAGE_SIZE = 4096`, `MAX_KEY_SIZE = 512`, `MAX_VALUE_SIZE = 1 GiB` (jak SQLite; decyzja
właściciela, grudzień 2026). Pole długości to `u32`, więc limit można podnieść do 4 GiB bez zmiany formatu.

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

### Format pliku (wersja formatu 3)
Każda strona: bajty `0..4` = CRC32C liczona z **numeru strony + bajtów 4..4096**
(wykrywa przekłamania i strony zapisane pod złym adresem), bajt `4` = typ strony
(`Header=1, Leaf=2, Internal=3, FreeList=4, Overflow=5`). Liczby w little-endian.

Strona 0 – nagłówek:
```
8  magic "JADEITE\0" | 16 wersja u32 | 20 rozmiar strony u32 | 24 liczba stron u64
32 głowa listy wolnych u64 (0 = brak) | 40 korzeń u64 (0 = puste) | 48 licznik zmian u64
```
Węzły to **strony slotowe**. Wspólny nagłówek węzła: `6` liczba komórek u16, `8..16` LSN
(zarezerwowane), `16` początek obszaru komórek u16, `18` bajty w dziurach u16, `20..24` zarezerwowane.
Za nagłówkiem tablica slotów (offsety komórek u16, posortowane wg kluczy); komórki leżą na końcu
strony i rosną w dół, ku slotom. Suma rozmiarów komórek + dziury = `4096 − początek obszaru`.
Liść: sloty od `24`, komórka `[len_klucza u16][len_wartości u16][klucz][wartość]`.
Gdy klucz + wartość > 1000 B (`INLINE_LIMIT`), wartość idzie do łańcucha przepełnienia, a komórka
ma postać `[len_klucza u16][0x8000 | 12][klucz][długość wartości u32][pierwsza strona u64]`
(najwyższy bit pola długości = odwołanie).
Węzeł wewnętrzny: `24` dziecko_0 u64, sloty od `32`, komórka `[len_klucza u16][dziecko u64][klucz]`.
Dziecko `i` trzyma klucze z `[klucz[i-1], klucz[i])`.
Strona przepełnienia: `6` bajty danych na stronie u16, `8..16` LSN, `16` następna strona u64
(0 = koniec), od `24` dane (do 4072 B). Wszystkie strony łańcucha poza ostatnią są pełne.
Strona wolna: `8` następna wolna u64.

**Każda zmiana formatu = podbicie `FORMAT_VERSION` w `pager.rs` i aktualizacja tej sekcji.**

### Format WAL (plik `<baza>-wal`, wersja 1)
```
nagłówek (32 B): magic "JDTWAL\0\0" | 8 wersja u32 | 12 rozmiar strony u32 | 16 sól u64
                 | 24 CRC32C bajtów 0..24 | 28 zarezerwowane
ramka (24 B + 4096 B): 0 numer strony u64 | 8 flagi u32 (1 = commit) | 12 suma u32 | 16 sól u64 | 24 strona
```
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
- Wyłączna blokada pliku (`File::try_lock`) → `Error::Locked` przy drugim otwarciu.

### Znane ograniczenia
- Jedna transakcja pisząca naraz (model A); czytelników dowolnie wielu.
- Odczyt jednowątkowy ~15% wolniejszy niż w fazie 3, duże wartości ~4× wolniej (patrz zadanie 6).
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
| get 64 KiB | ~3,5 GiB/s (faza 3: ~16 GiB/s – patrz zadanie 6) |
| autocommit put, `SyncMode::Full` | ~253 |
| autocommit put, `SyncMode::Full`, 8 wątków (group commit) | ~1 020 |
| autocommit put, `SyncMode::Normal` | ~46 000 |

Optymalizacje wydajności zawsze mierz i zapisuj nowe wyniki tutaj i w README.

## Zasady pracy

- Przed zakończeniem zadania: `cargo clippy --all-targets` **bez ostrzeżeń**, `cargo test --release`
  i `cargo test` (debug – włącza `debug_assert!`) **zielone**.
- **Uszkodzone dane nigdy nie mogą wywołać paniki** – tylko `Error::Corruption`. Każdy odczyt
  z bufora strony sprawdza granice.
- Testy modelowe: losowe operacje porównywane z `std::collections::BTreeMap`, z małym cache
  (wymusza wyrzucanie stron) i ponownym otwieraniem pliku w trakcie. Nowe funkcje dostają taki test.
- Generator losowy w testach jest deterministyczny (xorshift) – testy muszą być powtarzalne.
- Po każdej zmianie struktury uruchamiaj `check_integrity()` w testach.
- Aktualizuj `README.md` i ten plik po zakończeniu fazy lub zmianie decyzji.
