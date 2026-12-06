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
| Zależności | Minimalne. Obecnie tylko `crc32c`. Każdą nową zależność uzasadnij. |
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
3. ⏭ WAL, odtwarzanie po awarii, transakcje ACID
4. MVCC i współbieżność (czytelnicy nie blokują piszących)
5. Parser SQL, katalog (schemat), executor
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
2. **Strony przepełnienia (overflow)** dla dużych wartości (dziś klucz+wartość ≤ 1000 B).
3. **Faza 3: WAL.** Bajty 8..16 nagłówka każdej strony są już zarezerwowane na LSN.
4. (opcjonalnie) Iterator bez dekodowania całego liścia – pełny skan jest ~10% wolniejszy niż
   przed slotami, bo `Node::decode` idzie przez sloty.

## Stan obecny (fazy 1–2)

### Moduły
| Plik | Odpowiedzialność |
|---|---|
| `src/lib.rs` | Publiczne API: `Db`, `Options` |
| `src/error.rs` | `Error` (`Io`, `Corruption`, `KeyTooLarge`, `EntryTooLarge`, `Locked`), `Result` |
| `src/page.rs` | Stałe stron, typy stron, CRC32C, helpery odczytu/zapisu liczb (little-endian) |
| `src/pager.rs` | Plik + nagłówek + buffer pool (CLOCK) + lista wolnych stron + blokada pliku |
| `src/btree.rs` | B+drzewo, iterator zakresowy, sprawdzanie integralności |
| `tests/db.rs` | Testy integracyjne |
| `examples/bench.rs` | Benchmark na 1 mln kluczy |

### Publiczne API
```rust
Db::open(path) / Db::open_with(path, Options { cache_pages })   // domyślnie 4096 stron = 16 MiB
db.put(key, value) / db.get(key) / db.delete(key) -> bool
db.range(Bound<&[u8]>, Bound<&[u8]>) / db.iter() / db.prefix(p)  // -> Iter: Result<(Vec<u8>, Vec<u8>)>
db.flush()            // punkt trwałości (fsync)
db.close()            // flush ze zwróceniem błędu; Drop też robi flush, ale ignoruje błąd
db.check_integrity()  // -> TreeStats; odpowiednik PRAGMA integrity_check
```
Limity: `PAGE_SIZE = 4096`, `MAX_KEY_SIZE = 512`, `MAX_ENTRY_SIZE = 1000` (klucz + wartość).
API przyjmuje `&mut self` (jeden wątek) – zmieni się w fazie 4.

### Format pliku (wersja formatu 2)
Każda strona: bajty `0..4` = CRC32C liczona z **numeru strony + bajtów 4..4096**
(wykrywa przekłamania i strony zapisane pod złym adresem), bajt `4` = typ strony
(`Header=1, Leaf=2, Internal=3, FreeList=4`). Liczby w little-endian.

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
Węzeł wewnętrzny: `24` dziecko_0 u64, sloty od `32`, komórka `[len_klucza u16][dziecko u64][klucz]`.
Dziecko `i` trzyma klucze z `[klucz[i-1], klucz[i])`.
Strona wolna: `8` następna wolna u64.

**Każda zmiana formatu = podbicie `FORMAT_VERSION` w `pager.rs` i aktualizacja tej sekcji.**

### Ważne cechy implementacji
- Zero-copy przy schodzeniu po drzewie (`descend`, `raw_child`, `raw_leaf_get`) z wyszukiwaniem
  binarnym po slotach. To dało ~6× przyspieszenie; nie cofać.
- Insert/nadpisanie/usunięcie w liściu robione **w miejscu** (`leaf_insert_in_place`, `delete`):
  nowa komórka do wolnej przerwy + przesunięcie slotów. Dopiero gdy brak ciągłego miejsca,
  węzeł jest dekodowany i przebudowany (kompaktowanie dziur) albo dzielony. Węzły wewnętrzne
  zawsze przez decode/encode (zmieniają się rzadko). `encode` daje zwartą stronę bez dziur.
- Usuwane/nadpisywane komórki są zerowane w miejscu (test `deleted_and_overwritten_values_do_not_remain_in_file`).
- `check_integrity` sprawdza też układ stron (`check_layout`): komórki bez nakładania się,
  zgodny licznik dziur.
- Suffix truncation: separator w rodzicu = najkrótszy prefiks rozdzielający liście.
- Dopisywanie rosnących kluczy do skrajnie prawego liścia → podział 100/0 (99% wypełnienia).
- Brak wskaźników między liśćmi; iterator używa stosu ścieżki (ułatwia zwalnianie stron i przyszłe MVCC/COW).
- Usuwanie zwalnia puste liście i węzły, zwija korzeń z jednym dzieckiem. Niedopełnione strony nie są scalane.
- Zwalniane strony są zerowane (usunięte dane nie zostają w pliku).
- `flush()`: brudne strony posortowane po numerze → `fsync` → nagłówek (licznik zmian +1) → `fsync`.
- Wyłączna blokada pliku (`File::try_lock`) → `Error::Locked` przy drugim otwarciu.

### Znane ograniczenia
- **Brak WAL**: awaria w trakcie `flush()` może uszkodzić plik (wykryte przez sumy kontrolne, nie naprawione).
- Jeden wątek; brak transakcji.
- Brak stron przepełnienia; brak scalania stron; iterator dekoduje cały liść naraz.

### Wyniki (`cargo run --release --example bench`; 1 mln kluczy 8 B, wartości 100 B, cache 128 MiB)
Maszyna: MacBook Air właściciela (Apple Silicon). Wyniki są zaszumione (±10%) – porównania
„przed/po” rób naprzemiennymi przebiegami obu wersji, po 5 razy, i bierz medianę.

| Operacja | format 1 (liniowo) | format 2 (sloty) |
|---|---|---|
| insert sekwencyjny (+flush) | ~680 000 | ~2 300 000 |
| insert losowy (+flush) | ~520 000 | ~700 000 |
| get losowy | ~1 270 000 | ~1 450 000 |
| pełny skan | ~18 500 000 | ~16 600 000 |

Plik po 1 mln losowych kluczy: 156 → 161 MiB (+3%, koszt slotów 2 B/wpis).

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
