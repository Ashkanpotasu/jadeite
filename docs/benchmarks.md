# Wyniki wydajności

Historia pomiarów przeniesiona z `CLAUDE.md` 15 grudnia 2026; nie trzeba jej czytać na starcie. Nowe sesje dopisuj na końcu, a aktualne
liczby silnika w tabeli poniżej i na stronie (`site/docs/features.md`, `site/docs/comparison.md`). „Zadanie 9/10” w opisach to numery z [`history.md`](history.md).

Polecenie: `cargo run --release --example bench` (1 mln kluczy 8 B, wartości 100 B, cache 128 MiB).

Maszyna: MacBook Air właściciela (Apple Silicon). Wyniki są zaszumione (±10%) – porównania
„przed/po” rób naprzemiennymi przebiegami obu wersji, po 5 razy, i bierz medianę.

## Aktualne wyniki silnika

Tabela przeniesiona z `README.md` 22 grudnia 2026. Liczby pochodzą z różnych sesji (najstarsze sprzed 0.6.0), więc do porównań „przed/po” służą sesje niżej, nie ta tabela.

| Operacja | op/s |
|---|---|
| insert sekwencyjny (1 transakcja) | ~3 170 000 |
| insert losowy (1 transakcja) | ~1 370 000 |
| get losowy, 1 wątek | ~1 410 000 |
| get losowy, 8 wątków | ~3 660 000 |
| pełny skan | ~18 100 000 |
| autocommit, `SyncMode::Full` (fsync przy każdym commicie) | ~250 |
| autocommit, `SyncMode::Full`, 8 wątków (group commit) | ~1 000 |
| autocommit (klucz–wartość), `SyncMode::Normal` | ~118 000 |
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
| SQL: UPDATE po kluczu głównym (1 transakcja) | ~1 220 000 |
| SQL: GROUP BY, 100 grup | ~10 400 000 wierszy/s |
| SQL: JOIN 1 mln × 1 mln wierszy (po kluczu / tablica skrótów) | ~1 250 000 / ~1 070 000 wierszy/s |
| SQL: UNION 2 × 1 mln wierszy | ~3 930 000 wierszy/s |
| SQL: `row_number()` w 100 grupach | ~1 960 000 wierszy/s |
| SQL: `generate_series` | ~30 100 000 wierszy/s |
| SQL: LATERAL `jsonb_array_elements_text` | ~14 100 000 elementów/s |
| SQL: SELECT przez indeks na wyrażeniu `(body->>'email')` | ~605 000 |
| SQL: `CREATE INDEX ... USING gin` na `tsvector` (100 tys. dokumentów po 10 słów, format 32) | ~232 000 dokumentów/s (489 stron / 1,91 MiB, ~11,4× mniejszy) |
| SQL: `v @@ 'słowo'` przez indeks GIN (~209 trafień/zapytanie, format 32) | ~5 160 zapytań/s (~1,08 mln trafień/s) |
| SQL: INSERT `vector(128)` (1 transakcja) | ~585 000 |
| SQL: `ORDER BY v <-> $1 LIMIT 10` bez indeksu, 128 wymiarów | ~2 990 000 wierszy/s |
| SQL: `CREATE INDEX ... USING hnsw` (100 tys. × `vector(128)`, `m = 16`, `ef_construction = 64`) | ~17 700 wierszy/s (~5,6 s; równolegle w pamięci) |
| SQL: `ORDER BY v <-> $1 LIMIT 10` przez HNSW, `ef_search` 40 / 200 | ~4 000 / ~1 060 zapytań/s |
| SQL: INSERT / DELETE `vector(128)` z indeksem HNSW | ~1 200 / ~500 |
| SQL autocommit INSERT: baza w pamięci / plik `Normal` / plik `Full` | ~580 000 / ~139 000 / ~260 |

Liczby przez JDBC: tabela z ostatniego wydania na końcu pliku i `site/docs/comparison.md`.

## Historia pomiarów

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

Trzydziesta piąta sesja – 0.6.0, krok 18r (17 grudnia 2026): porównanie z H2 2.5.252 i SQLite (sqlite-jdbc 3.55.0.0) przez JDBC, moduł `jdbc/benchmark`.
MacBook Air M5, Java 25, 1 mln wierszy, 2 indeksy, cache 128 MiB, 5 rund na zmianę, mediana (w nawiasie rozrzut max–min):

| Operacja | Jadeite | H2 | SQLite |
|---|---|---|---|
| zapis masowy, 2 indeksy (z zamknięciem) | 347 853/s (5%) | 117 547/s (13%) | 587 539/s (2%) |
| plik po zapisie | 208 MiB | 1860 MiB | 136 MiB |
| select po kluczu | 511 171/s (4%) | 560 614/s (57%) | 508 924/s (3%) |
| select po indeksie UNIQUE (tekst) | 335 402/s (5%) | 272 536/s (8%) | 368 129/s (4%) |
| zakres indeksu, 20 wierszy + JOIN | 954/s (2%) | 1 377/s (4%) | 75 486/s (2%) |
| odczyt wszystkich wierszy | 2 692 252/s (6%) | 2 286 456/s (4%) | 2 380 249/s (1%) |
| GROUP BY, 1000 grup | 4 937 096/s (1%) | 4 717 918/s (14%) | 2 779 775/s (2%) |
| JOIN + GROUP BY | 1 458 768/s (2%) | 5 071 279/s (3%) | 2 733 444/s (1%) |
| select po kluczu, 8 wątków | 811 954/s (3%) | 1 604 959/s (2%) | 895 409/s (2%) |
| update po kluczu, 1 transakcja | 409 083/s (1%) | 164 159/s (23%) | 956 013/s (1%) |
| delete po kluczu, 1 transakcja | 139 911/s (2%) | 57 429/s (11%) | 232 808/s (3%) |
| insert, commit co wiersz | 29 298/s (4%) | 106 981/s (16%) | 24 054/s (4%) |
| insert, trwały commit co wiersz | 250/s (3%) | – | 254/s (2%) |

Wnioski do optymalizacji: „zakres + JOIN” sortuje wszystkie ~1000 pasujących wierszy po złączeniu (`EXPLAIN`: `Sort` nad `Nested Loop`), choć indeks daje
kolejność; bez JOIN-a czytane jest tylko 20. Dalej: JOIN + GROUP BY (3,5× za H2), odczyty z 8 wątków (2× za H2), update (2,3× za SQLite) – przyczyn
tych trzech jeszcze nie badano. Plik H2 po `SHUTDOWN COMPACT` (osobna próba): 85 MiB.

Trzydziesta szósta sesja – 0.6.0, krok 18s (17 grudnia 2026): `ORDER BY ... LIMIT` z kolejności indeksu przy JOIN-ie. Ten sam benchmark co w sesji 35:
„zakres indeksu, 20 wierszy + JOIN” 954 → 33 767/s (35×; H2 1 386, SQLite 75 213), pozostałe wyniki Jadeite bez zmian (do 4%). Pełna tabela: `site/docs/comparison.md`.
`examples/bench.rs` wobec `df803ea` (mediana z 5, na przemian): bez regresji, mediana zmian ok. 0%.

Trzydziesta siódma sesja – 0.6.0, krok 18t (17 grudnia 2026): szacowanie wierszy na klucz, pamięć wierszy w JOIN-ie, tylko potrzebne kolumny.
Benchmark z sesji 35: JOIN + GROUP BY 1,44 → 5,33 mln/s (H2 5,02, SQLite 2,74), GROUP BY 4,91 → 8,36 mln/s, „20 wierszy + JOIN” 33,8 → 41,0 tys./s.
`examples/bench.rs` wobec `0234237` (mediana z 5, na przemian): mediana zmian −0,2%, GROUP BY +64%, UNION +8%. Koszt: wyznaczanie kolumn przy każdym
zapytaniu spowalnia krótkie wyszukiwania przez indeks o 2–4% (na wyrażeniu: 568 → 546 tys./s). „select po kluczu” −4,8%, ale w osobnej pętli
(3 pary) −0,5%; ta droga kolumn nie wyznacza.

Trzydziesta ósma sesja – 0.6.0, krok 18u (17 grudnia 2026): UPDATE po kluczu – pamięć planów, zapis prosto w liść odczytanego wiersza, pomijanie
niezależnych indeksów. Benchmark z sesji 35: update 400 → 550 tys./s (H2 145, SQLite 953), delete 139 → 149 tys./s, reszta bez zmian (do 4%).
Sam silnik na tej samej tabeli (cache 128 MiB, `Full`): update 475 → 700 tys./s, bez commitu 570 → 935 tys./s. Zostało: czytanie strony wiersza
z pamięci (ok. połowa) i commit z checkpointem (25%). DELETE ogranicza wypychanie losowych stron indeksów do WAL (`spill_pages`) i czytanie ich z powrotem.
`examples/bench.rs` wobec `3078bf6` (mediana z 5, na przemian, 61 operacji): mediana zmian −0,2%, `SQL update po kluczu` +24% (520 → 647 tys./s).
`insert 2000 B / 65536 B bez kompresji` −6%, ale w osobnej pętli w pamięci (bez dysku, 5 par) −0,5% i 0%; `get spoza cache 65536 B` z kompresją −9%
(ścieżka nietknięta, znany skok między kompilacjami).

Trzydziesta dziewiąta sesja – 0.6.0, krok 18v (17 grudnia 2026): odczyty z wielu wątków przez JDBC. Benchmark z sesji 35 (mediana z 5 rund): select po kluczu
z 8 wątków 781 tys. → 2,10 mln/s (H2 1,63 mln, SQLite 890 tys.), z jednego 504 → 655 tys./s, odczyt wszystkich wierszy 2,55 → 3,99 mln/s. Ta sesja była zaszumiona:
rundy Jadeite z 8 wątkami od 1,21 do 2,48 mln/s. Osobny pomiar na przemian (6 par, 8 wątków, inna tabela bez indeksów): 829 tys. → 1,80 mln/s (rozrzut 1,65–1,92),
jeden wątek 574 → 745 tys./s, H2 1,29 mln/s. Co pomogło, mierzone bez Javy (`jd_execute`, 8 wątków): wspólne blokady i liczniki 816 tys. → 1,72 mln/s, mniej alokacji
(29 → 12 na zapytanie) → 2,12 mln/s. Zostało: systemowy `malloc` na macOS. Same alokacje na 2 wątkach są wolniejsze niż na jednym (2,65 → 1,03 mln pętli/s);
z `mimalloc` (tylko próba) przez JDBC 2,95 mln/s. `examples/bench.rs` wobec `4a9ca22` (mediana z 5, na przemian, 58 operacji): mediana zmian +0,3%, pełny skan z filtrem +34%,
UNION +17%, SELECT po kluczu +10% (1,12 → 1,24 mln/s); najgorzej KNN bez indeksu −5% (nie sprawdzane osobno).

Czterdziesta sesja – 0.6.0, krok 18w (17 grudnia 2026): wypychanie stron dużej transakcji. Benchmark z sesji 35 (mediana z 5 rund): delete po kluczu 148 → 192 tys./s
(H2 55, SQLite 234), update 565 → 584 tys./s, zapis masowy bez zmian (362 tys./s); pozostałe różnice w granicach szumu. Sam silnik, bez commitu (5 par na przemian):
100 tys. usunięć 0,63 → 0,48 s, 400 tys. 2,07 → 1,44 s. `examples/bench.rs` wobec `5c46d02` (mediana z 5, na przemian, 59 operacji): mediana zmian +0,8%, losowy insert +18%
(1,16 → 1,37 mln/s), UPDATE po kluczu +7%, sekwencyjny insert +7%; najgorzej GROUP BY −3% (ścieżka nietknięta). Zostało w DELETE: pierwsze wczytanie stron indeksów z pliku, zapis
wypychanych stron do WAL i ich sumy kontrolne.

Czterdziesta pierwsza sesja – 0.7.0, krok 19b (17 grudnia 2026): `mimalloc` 0.1.52 wobec systemowego `malloc`, `scripts/bench-allocator.py`. macOS arm64, 200 tys. wierszy,
3 rundy na przemian: odczyt po kluczu z 8 wątków +87% (1,81 → 3,38 mln/s), zapis masowy +20%, pojedyncze odczyty i skan +12–13%, GROUP BY +4%, UPDATE +5%, DELETE +7%, commit
co wiersz bez zmian; szczyt pamięci −2%.

Czterdziesta druga sesja – to samo na Linuksie w CI (17 grudnia 2026, commit `458efd8`, tam też skrypt; 4 CPU, 1 mln wierszy, 5 rund). Zmiana z `mimalloc`:

| Operacja | glibc x64 | glibc arm64 | musl x64 | musl arm64 |
|---|---|---|---|---|
| odczyt po kluczu, 8 wątków | +2% (1,14 mln/s) | −1% (1,40 mln/s) | +154% (180 → 456 tys./s) | +307% (149 → 607 tys./s) |
| odczyt po kluczu | −2% | +1% | +8% | +16% |
| zapis masowy | +10% | +14% | +25% | +25% |
| odczyt wszystkich wierszy | −6% | +2% | +37% | +26% |
| GROUP BY | −7% | +3% | +23% | +25% |
| UPDATE | +7% | +3% | +16% | +20% |
| szczyt pamięci (z 1 GiB sterty Javy) | +101 MiB | +101 MiB | +67 MiB | +66 MiB |

Decyzja właściciela: `mimalloc` tylko na macOS i musl. Na glibc różnice mieszczą się w szumie poza zapisem masowym, a pamięci idzie więcej. Windows niemierzony.
Powyższe liczby są z mimalloc 3 (domyślny w bibliotece Rusta), który wywracał Javę (`docs/history.md`, 19b). Używamy mimalloc 2: na macOS tak samo szybki
(8 wątków +95%, 1,79 → 3,49 mln/s; zapis masowy +16%), na musl też (sesja 45).

Czterdziesta trzecia sesja – mimalloc 3 wobec 2 na macOS (17 grudnia 2026, 1 mln wierszy, 3 rundy na przemian, zmiana wobec systemowego): odczyt z 8 wątków +93% / +93%
(1,68 → 3,25 / 3,24 mln/s), zapis masowy +19% / +16%, odczyt po kluczu +12% / +11%, GROUP BY +5% / +7%, UPDATE +7% / +7%, DELETE +5% / +4%, pamięć −5% / −5%. Czyli to samo.

Czterdziesta czwarta sesja – `jsonpath` po przebudowie (19c, 17 grudnia 2026, macOS, 50 tys. dokumentów, najlepszy z 7, dwie rundy na przemian, przed → po):
`@? '$.a.b'` 53 → 46 ms, `$.items[*] ? (@.p > 30)` 155 → 115 ms, `@@ '$.a.b > 25000'` 101 → 76 ms, `like_regex` 122 → 86 ms, `$.**` 209 → 214 ms,
`$.items[*].p` 79 → 75 ms.

Czterdziesta piąta sesja – mimalloc 3 wobec 2 na Linuksie w CI (17 grudnia 2026, 4 CPU, 1 mln wierszy, 5 rund na zmianę; zmiana wobec systemowego, v3 / v2):

| Operacja | musl x64 | musl arm64 | glibc x64 | glibc arm64 |
|---|---|---|---|---|
| odczyt po kluczu, 8 wątków | +249% / +257% | +302% / +304% | −4% / −5% | −1% / +1% |
| odczyt po kluczu | +12% / +12% | +13% / +11% | −3% / 0% | 0% / 0% |
| zapis masowy | +24% / +27% | +28% / +25% | +13% / +9% | +21% / +20% |
| odczyt wszystkich wierszy | +29% / +33% | +37% / +37% | +4% / +1% | 0% / +2% |
| GROUP BY | +21% / +20% | +23% / +26% | −6% / −3% | +2% / +6% |
| UPDATE | +22% / +22% | +12% / +12% | −4% / −3% | +7% / +5% |
| szczyt pamięci | +5% / +4% | +5% / +5% | +7% / +7% | +7% / +7% |

Obie wersje są równie szybkie, więc `v2` nic nie kosztuje. Decyzja o glibc bez zmian.

## 19f: blokady wierszy a zapisy bez blokad (18 grudnia 2026, macOS arm64)

Każdy zapis sprawdza teraz, czy ktoś trzyma blokady wierszy (jeden licznik). Program pomocniczy (poza repozytorium): baza w pamięci, 200 tys. operacji,
wersja sprzed zmiany i nowa na zmianę, po 5 przebiegów, mediany:

| Operacja | przed | po | różnica |
|---|---|---|---|
| INSERT w autocommit | 587,6 tys./s | 584,2 tys./s | −0,6% |
| UPDATE po kluczu w autocommit | 395,1 tys./s | 392,7 tys./s | −0,6% |
| UPDATE po kluczu w jednej transakcji | 1476 tys./s | 1456 tys./s | −1,4% |

Różnice mieszczą się w szumie pomiaru.

## 19h: JNI a FFM (18 grudnia 2026, macOS arm64)

Baza w pamięci, jeden wątek, najlepszy z 3–4 przebiegów, dwie rundy na zmianę. „Przed” = osobna funkcja FFM dla każdego wywołania (Java 25), „FFM” i „JNI” = wspólne `jd_call`.

| Operacja | Przed | FFM, Java 25 | JNI, Java 25 | JNI, Java 17 |
|---|---|---|---|---|
| najmniejsze wywołanie (`setReadOnly`) | 62 ns | 70 ns | 136 ns | 140 ns |
| SELECT po kluczu, 100 B | 0,88 µs | 0,89 µs | 1,03 µs | 1,02 µs |
| zakres 1000 wierszy | 139 µs | 138 µs | 139 µs | 144 µs |
| tekst 1 MB | 104 µs | 105 µs | 104 µs | 103 µs |

Pierwsza wersja JNI pytała JVM o długość tablic i kopiowała też puste: najmniejsze wywołanie 235 ns. Teraz długości podaje Java.

## 19i: parametr `java.sql.Timestamp` (18 grudnia 2026, macOS arm64)

Typ takiego parametru wyznacza instrukcja, więc rdzeń musi ją najpierw opisać. Połączenie pamięta typy ostatniej instrukcji.

| Operacja z parametrem `Timestamp` | Przed (czas lokalny) | Opis za każdym razem | Z pamięcią typów |
|---|---|---|---|
| SELECT po kluczu | 0,62 µs | 1,25 µs | 0,76 µs |
| UPDATE po kluczu | 1,66 µs | 2,0–2,3 µs | 1,74 µs |

Instrukcje bez takich parametrów nie płacą nic.

## 19j: checkpoint, wyszukiwanie klucza, szacunki (18 grudnia 2026, macOS arm64)

`jdbc/benchmark`, ten sam dzień; „przed” = 3 rundy, „po” = 5 rund, mediany:

| Operacja | Przed | Po | H2 | SQLite |
|---|---|---|---|---|
| zapis masowy, 2 indeksy | 396 486/s | 462 467/s | 118 817/s | 586 049/s |
| select po kluczu | 646 598/s | 707 271/s | 554 653/s | 509 320/s |
| select po indeksie UNIQUE (tekst) | 386 055/s | 442 005/s | 285 822/s | 368 161/s |
| zakres indeksu, 20 wierszy + JOIN | 50 304/s | 61 418/s | 1 396/s | 74 857/s |
| odczyt wszystkich wierszy | 4 290 467/s | 4 486 022/s | 2 319 548/s | 2 383 484/s |
| GROUP BY, 1000 grup | 8 123 704/s | 8 327 673/s | 4 848 338/s | 2 803 013/s |
| JOIN + GROUP BY | 5 348 352/s | 5 541 123/s | 5 063 236/s | 2 754 840/s |
| select po kluczu, 8 wątków | 3 139 041/s | 3 325 230/s | 1 606 577/s | 890 888/s |
| update po kluczu, 1 transakcja | 596 793/s | 775 523/s | 161 374/s | 953 374/s |
| delete po kluczu, 1 transakcja | 182 808/s | 198 753/s | 58 245/s | 231 751/s |
| insert, commit co wiersz | 29 735/s | 83 492/s | 114 061/s | 23 911/s |

H2 i SQLite też wyszły w drugiej sesji o kilka procent szybciej, więc małe różnice Jadeite są częściowo szumem. Osobna sonda na przemian (stara i nowa biblioteka, 3 rundy): sam checkpoint –
commit co wiersz 28,7 → 68,3 tys./s (60 tys. commitów, więc kilka checkpointów; benchmark ma ich 20 tys. i trafia najwyżej na jeden), UPDATE 560 → 669 tys./s; szacunki – zakres z JOIN-em 49,4 → 54,6 tys./s;
wyszukiwanie klucza – indeks tekstowy +10%, zakres z JOIN-em +5%, reszta +2–3%.

Koszt dłuższego WAL-a (43 tys. commitów): najdłuższa przerwa 34 → 63 ms, ale przerw ponad 5 ms jest 4 zamiast 34; otwarcie po awarii 119 → 152 ms. `F_BARRIERFSYNC` zamiast pełnego fsync: +5%, pominięte.

Rozmiary (1 mln wierszy, Jadeite / SQLite): sama tabela 96 / 91 MiB, indeks `code` 52 / 28 MiB, indeks `(category_id, id)` 60 / 16 MiB. Większe indeksy to więcej stron do odczytu i zmiany – główny
pozostały powód przewagi SQLite w zapisie masowym i DELETE.

## 19k: krótkie klucze indeksów (18 grudnia 2026, macOS arm64)

`jdbc/benchmark`, 5 rund, mediany; „przed” = 19j tego samego dnia:

| Operacja | Przed | Po | H2 | SQLite |
|---|---|---|---|---|
| zapis masowy, 2 indeksy | 462 467/s | 485 844/s | 118 905/s | 587 841/s |
| rozmiar pliku | 208 MiB | 151 MiB | 1861 MiB | 136 MiB |
| select po kluczu | 707 271/s | 713 107/s | 540 736/s | 510 867/s |
| select po indeksie UNIQUE (tekst) | 442 005/s | 509 367/s | 317 574/s | 371 965/s |
| zakres indeksu, 20 wierszy + JOIN | 61 418/s | 62 881/s | 1 377/s | 74 597/s |
| odczyt wszystkich wierszy | 4 486 022/s | 4 314 909/s | 2 284 138/s | 2 371 890/s |
| GROUP BY, 1000 grup | 8 327 673/s | 8 227 009/s | 4 769 363/s | 2 790 466/s |
| JOIN + GROUP BY | 5 541 123/s | 5 578 050/s | 5 033 878/s | 2 748 150/s |
| select po kluczu, 8 wątków | 3 325 230/s | 3 300 995/s | 1 631 170/s | 882 602/s |
| update po kluczu, 1 transakcja | 775 523/s | 770 085/s | 154 872/s | 936 037/s |
| delete po kluczu, 1 transakcja | 198 753/s | 278 943/s | 58 302/s | 232 188/s |
| insert, commit co wiersz | 83 492/s | 90 995/s | 115 309/s | 23 792/s |

Osobna sonda na przemian (stara i nowa biblioteka, 3 rundy, środkowy wynik): DELETE 212 → 291 tys./s, indeks tekstowy 517 → 569, zapis masowy 414 → 433, UPDATE 764 → 773, zakres z JOIN-em 60,7 → 61,4.

Rozmiary (1 mln wierszy, z różnicy plików, przed / po / SQLite): indeks `code` 52 / 33 / 28 MiB, indeks `(category_id, id)` 60 / 22 / 16 MiB; sama tabela bez zmian (96 / 91 w SQLite).

## 20c: `COLLATE` (18 grudnia 2026, macOS arm64)

Sonda na 200 tys. wierszy, 20b i 20c na przemian, 5 rund, mediany; dwie ostatnie kolumny (3 rundy) to te same operacje z sortowaniem na kolumnach tekstowych:

| Operacja (wiersze lub zapytania/s) | 20b | 20c, zwykły tekst | bez wielkości liter | `pl-x-icu` |
|---|---|---|---|---|
| INSERT z tekstowym UNIQUE | 760 tys. | 739 tys. | 616 tys. | 576 tys. |
| SELECT po tekście UNIQUE | 912 tys. | 911 tys. | 707 tys. | 643 tys. |
| GROUP BY po tekście | 8,7 mln | 8,3 mln | 3,4 mln | 8,1 mln |
| filtr `=` bez indeksu | 12,4 mln | 12,5 mln | 7,5 mln | 7,2 mln |
| ORDER BY po tekście, LIMIT 10 | 6,5 mln | 6,4 mln | 3,2 mln | 3,2 mln |
| JOIN po tekście | 3,9 mln | 3,8 mln | 2,2 mln | 3,8 mln |
| `LIKE '%999%'` | 7,5 mln | 7,7 mln | 0,19 mln | 7,8 mln |

Zwykły tekst bez zmian (±4% to szum). Biblioteka natywna (bez symboli): 5,59 → 7,22 MB, po gzip 2,39 → 3,02 MB.

## 20h: zapis masowy, UPDATE, wsad jednym wywołaniem (19 grudnia 2026, macOS arm64)

`jdbc/benchmark` (1 mln wierszy, 5 rund na przemian, mediany, w nawiasie rozrzut), przed = `9c06562`, wszystkie cztery warianty w tym samym przebiegu, sumy kontrolne równe:

| Operacja | Przed | Po | Zmiana | H2 | SQLite |
|---|---|---|---|---|---|
| zapis masowy, 2 indeksy | 482 717/s (12%) | 570 037/s (2%) | +18% | 117 632/s | 589 165/s |
| rozmiar pliku | 151 MiB | 151 MiB | | 1853 MiB | 136 MiB |
| select po kluczu | 713 622/s (15%) | 774 190/s (7%) | +8% | 523 099/s | 508 593/s |
| select po indeksie UNIQUE (tekst) | 504 667/s (6%) | 472 187/s (8%) | −6% | 269 788/s | 369 621/s |
| zakres indeksu, 20 wierszy + JOIN | 62 632/s (2%) | 56 229/s (9%) | −10% | 1 385/s | 75 395/s |
| odczyt wszystkich wierszy | 4 462 440/s (9%) | 4 654 258/s (12%) | +4% | 2 326 100/s | 2 380 267/s |
| GROUP BY, 1000 grup | 8 123 789/s | 8 105 806/s | 0% | 4 800 846/s | 2 795 786/s |
| JOIN + GROUP BY | 5 596 911/s | 5 607 672/s | 0% | 5 066 408/s | 2 745 048/s |
| select po kluczu, 8 wątków | 3 294 699/s (5%) | 3 195 639/s (8%) | −3% | 1 621 736/s | 896 628/s |
| update po kluczu, 1 transakcja | 775 764/s (2%) | 828 898/s (3%) | +7% | 167 235/s | 961 345/s |
| delete po kluczu, 1 transakcja | 277 515/s | 280 313/s | +1% | 56 618/s | 233 218/s |
| insert, commit co wiersz | 90 691/s | 91 018/s | 0% | 114 037/s | 23 880/s |
| insert, trwały commit co wiersz | 250/s | 250/s | 0% | – | 253/s |

**Różnice w odczytach (+8%, −6%, −10%) to rozgrzewka Javy, nie silnik.** Benchmark rozgrzewa JVM tylko 3 małymi rundami. Stary zapis masowy szedł tą samą drogą `execute` co odczyty, więc
przy okazji ją rozgrzewał; nowy idzie przez `jd_execute_batch`. Kopia benchmarku z odczytami powtórzonymi 8 razy (1 mln wierszy, 5 rund): nowa wersja traci ok. 7% tylko w pierwszym przebiegu,
potem różnica jest w granicach 1–2%. Z rozgrzewką wydłużoną do 15 rund (cały benchmark, 5 rund, po/przed): zapis masowy 1,20, UPDATE 1,07, DELETE 1,02, select po kluczu 1,01, indeks tekstowy 1,00,
zakres + JOIN 1,01, pozostałe 1,00–1,02. Prawdziwy zysk 20h to więc zapis masowy i UPDATE; odczyty się nie zmieniły.

## 20i: krótki zakres z JOIN-em (19 grudnia 2026, macOS arm64)

`jdbc/benchmark` (1 mln wierszy, 5 rund na przemian, mediany, w nawiasie rozrzut), przed = `37d4c1c`, wszystkie cztery warianty w tym samym przebiegu, sumy kontrolne równe. **Rozgrzewka 15 rund zamiast 3**, więc
liczb nie można wprost porównywać z wcześniejszymi tabelami:

| Operacja | Przed | Po | Zmiana | H2 | SQLite |
|---|---|---|---|---|---|
| zapis masowy, 2 indeksy | 592 816/s (4%) | 584 791/s (4%) | −1% | 124 176/s (20%) | 596 556/s (2%) |
| rozmiar pliku | 151 MiB | 151 MiB | | 1874 MiB | 136 MiB |
| select po kluczu | 819 237/s (2%) | 814 395/s (2%) | −1% | 452 978/s (49%) | 511 152/s (2%) |
| select po indeksie UNIQUE (tekst) | 515 577/s (5%) | 510 586/s (6%) | −1% | 269 683/s (28%) | 370 791/s (2%) |
| zakres indeksu, 20 wierszy + JOIN | 62 472/s (1%) | 77 853/s (2%) | **+25%** | 1 364/s (5%) | 76 332/s (2%) |
| odczyt wszystkich wierszy | 4 620 316/s (1%) | 4 658 718/s (1%) | +1% | 2 296 233/s (15%) | 2 461 216/s (4%) |
| GROUP BY, 1000 grup | 8 076 148/s (2%) | 8 120 457/s (3%) | +1% | 4 552 035/s (18%) | 2 788 440/s (1%) |
| JOIN + GROUP BY | 5 512 531/s (2%) | 6 061 701/s (2%) | +10% | 4 956 771/s (2%) | 2 730 492/s (1%) |
| select po kluczu, 8 wątków | 3 285 615/s (7%) | 3 345 001/s (6%) | +2% | 1 574 108/s (4%) | 885 014/s (2%) |
| update po kluczu, 1 transakcja | 822 418/s (5%) | 820 826/s (2%) | 0% | 161 377/s (13%) | 967 257/s (2%) |
| delete po kluczu, 1 transakcja | 282 416/s (12%) | 283 368/s (2%) | 0% | 57 566/s (3%) | 234 321/s (2%) |
| insert, commit co wiersz | 91 439/s (25%) | 90 984/s (1%) | 0% | 116 317/s (8%) | 24 025/s (5%) |
| insert, trwały commit co wiersz | 251/s (16%) | 250/s (2%) | 0% | – | 253/s (1%) |

## 20j: HNSW bez nieosiągalnych wierszy (19 grudnia 2026, macOS arm64)

Przed = `834ed2e`. Baza w pamięci, `m = 16`, `ef_construction = 64`, `LIMIT 10`; „skupiska” = 100 grup po ok. 200 wektorów, „losowe” = rozkład jednostajny (najtrudniejszy dla HNSW, rzadki w praktyce).
Wartości z jednego przebiegu, powtórzenia różniły się o kilka procent.

| Dane | Operacja | Przed | Po |
|---|---|---|---|
| skupiska, 20 tys. × 64 | budowa (wiersze/s) | 14 645 | 12 826 |
| | trafność, `ef_search` 40 / 100 | 0,858 / 0,884 | **0,992 / 0,996** |
| | DELETE (wiersze/s) | 9 518 | 3 816 |
| losowe, 20 tys. × 64 | budowa | 8 483 | 5 598 |
| | trafność, `ef_search` 40 / 100 | 0,675 / 0,858 | 0,700 / 0,876 |
| | DELETE | 5 447 | 1 825 |
| losowe, 100 tys. × 128 | budowa | 4 692 | 2 016 |
| | trafność, `ef_search` 40 / 200 | 0,283 / 0,591 | 0,239 / 0,606 |
| | zapytania/s, `ef_search` 40 / 200 | 4 595 / 1 246 | 3 961 / 1 058 |
| | INSERT | 2 720 | 1 219 |
| | DELETE | 4 638 | 500 |

Grupa 1–200 (prawie) jednakowych wektorów daleko od reszty, 180 układów po 2000 wierszy, `m = 16`: nieosiągalnych węzłów 0 (także po usunięciu 25% wierszy); szukanie z `ef_search` 40 nie trafia
w grupę w 9 układach, a po usuwaniu w żadnym. Dawna reguła (pomiar na 3000 wierszy): 154 układy ze 180 i 8290 nieosiągalnych węzłów.

Co kosztowało najwięcej: odległości każdej pary sąsiadów przy pełnej liście (ok. 240 na dołączenie; teraz tylko pary z nowym węzłem i dwa najdalsze) i pytanie o drogę przez dwa węzły
(ok. 1000 odczytów list; teraz ok. 64). Wybór zbędnego sąsiada z samych połączeń, bez odległości, był wolniejszy i gubił więcej grup.

## 20k: UPDATE po kluczu (19 grudnia 2026, macOS arm64)

`jdbc/benchmark` (1 mln wierszy, 5 rund na przemian, mediany, w nawiasie rozrzut), przed = `8c3db00`, sumy kontrolne równe, bez H2:

| Operacja | Przed | Po | Zmiana | SQLite |
|---|---|---|---|---|
| zapis masowy, 2 indeksy | 554 953/s (1%) | 551 090/s (1%) | −1% | 561 909/s (3%) |
| select po kluczu | 764 858/s (2%) | 816 286/s (3%) | +7% | 486 039/s (1%) |
| select po indeksie UNIQUE (tekst) | 468 168/s (3%) | 488 609/s (5%) | +4% | 346 839/s (3%) |
| zakres indeksu, 20 wierszy + JOIN | 75 901/s (4%) | 79 572/s (4%) | +5% | 74 515/s (4%) |
| odczyt wszystkich wierszy | 4 585 231/s (1%) | 4 789 485/s (2%) | +4% | 2 403 951/s (4%) |
| GROUP BY, 1000 grup | 7 915 601/s (2%) | 8 594 298/s (4%) | +9% | 2 440 201/s (2%) |
| JOIN + GROUP BY | 5 977 861/s (1%) | 6 283 770/s (2%) | +5% | 2 418 613/s (2%) |
| select po kluczu, 8 wątków | 3 239 990/s (3%) | 3 311 239/s (4%) | +2% | 891 862/s (1%) |
| update po kluczu, 1 transakcja | 783 872/s (1%) | 852 196/s (7%) | **+9%** | 908 937/s (4%) |
| delete po kluczu, 1 transakcja | 272 909/s (3%) | 277 081/s (2%) | +2% | 220 983/s (2%) |
| insert, commit co wiersz | 88 780/s (2%) | 88 633/s (1%) | 0% | 23 047/s (4%) |
| insert, trwały commit co wiersz | 250/s (1%) | 252/s (1%) | +1% | 255/s (1%) |

Osobny pomiar samych UPDATE-ów (300 tys. na transakcję, 10 powtórzeń w jednym procesie): 1,37 → 1,27 µs z commitem, SQLite 0,96 µs, więc tam strata jest większa niż w benchmarku.

## 20l: 0.8.0 wobec H2 i SQLite (19 grudnia 2026, macOS arm64)

`jdbc/benchmark` (1 mln wierszy, 5 rund na przemian, mediany, w nawiasie rozrzut), sumy kontrolne równe; tabela na stronie `comparison.md`:

| Operacja | Jadeite 0.8.0 | H2 2.5.252 | SQLite 3.55.0.0 |
|---|---|---|---|
| zapis masowy, 2 indeksy | 587 705/s (2%) | 131 279/s (18%) | 599 637/s (2%) |
| select po kluczu | 855 809/s (3%) | 410 121/s (45%) | 504 339/s (15%) |
| select po indeksie UNIQUE (tekst) | 524 427/s (3%) | 269 188/s (25%) | 367 442/s (3%) |
| zakres indeksu, 20 wierszy + JOIN | 82 648/s (1%) | 1 379/s (11%) | 76 458/s (2%) |
| odczyt wszystkich wierszy | 4 852 814/s (1%) | 2 163 427/s (12%) | 2 401 903/s (3%) |
| GROUP BY, 1000 grup | 8 729 939/s (2%) | 4 271 177/s (22%) | 2 782 350/s (1%) |
| JOIN + GROUP BY | 6 424 922/s (0%) | 4 988 512/s (4%) | 2 740 943/s (0%) |
| select po kluczu, 8 wątków | 3 427 056/s (3%) | 1 583 199/s (6%) | 908 584/s (2%) |
| update po kluczu, 1 transakcja | 886 717/s (9%) | 161 303/s (11%) | 978 574/s (2%) |
| delete po kluczu, 1 transakcja | 285 195/s (2%) | 58 648/s (9%) | 234 769/s (1%) |
| insert, commit co wiersz | 90 493/s (7%) | 116 065/s (16%) | 24 017/s (4%) |
| insert, trwały commit co wiersz | 251/s (8%) | – | 253/s (1%) |
| rozmiar pliku | 151 MiB | 1 875 MiB | 136 MiB |

Select po kluczu w H2 zależy od procesu: w 7 dodatkowych rundach samego H2 wyszło od 371 do 596 tys./s, razem z tabelą od 371 do 698 tys./s.

Silnik (`core/examples/bench.rs`, 5 przebiegów na przemian, mediany) 0.7.0 → 0.8.0 przed poprawką `Near`: INSERT 1,60 → 1,70 mln/s, SELECT po kluczu 1,21 → 1,29 mln/s, UPDATE 763 → 894 tys./s, JOIN po kluczu 1,06 → 1,15 mln/s,
`CREATE INDEX` GIN 280 → 367 tys./s; wolniej: `ORDER BY k DESC LIMIT 20` 169 → 138 tys./s, okno przesuwne −8%, `WITH RECURSIVE` −10%, GIN z AND −10%, HNSW (losowe 100 tys. × 128) budowa 4 925 → 2 079/s,
INSERT 3 190 → 1 323/s, DELETE 5 266 → 492/s, szukanie −15%.

Poprawka `Near`, osobna sonda (µs na zapytanie, 0.7.0 / przed / po): `ORDER BY k DESC LIMIT 20` 5,7 / 7,0 / 6,5; zakres 20 wierszy przez indeks 6,2 / 7,3 / 6,8. `jdbc/benchmark` przed i po: wszystkie operacje w granicach ±1%.

### PL/pgSQL (21d, 19 grudnia 2026)

Release, Mac, baza w pamięci. Na wiersz: samo wyrażenie 67 ns, to samo w funkcji SQL 184 ns, w PL/pgSQL 238 ns, z `IF` 366 ns. Na obrót pętli: `FOR` z `s := s + i` 56 ns, `WHILE` 103 ns, `FOR` po zapytaniu 120 ns,
`SELECT INTO` po kluczu 383 ns, `IF EXISTS (SELECT ...)` 1 115 ns (plan z podzapytaniem powstaje za każdym razem od nowa; do poprawy w 21i).

Zwykłe zapytania przed krokiem i po nim (5 przebiegów na przemian, mediany): od −2% do +4%, czyli w granicach szumu (najwięcej select po kluczu 489 → 510 ns i JOIN +4%).

## 21i: 0.9.0 po funkcjach i wyzwalaczach (20 grudnia 2026, macOS arm64)

`jdbc/benchmark` (1 mln wierszy, 5 rund na przemian, mediany, w nawiasie rozrzut), sumy kontrolne równe. Pierwszy przebieg 21i wykazał regresję na krótkich odczytach (np. `select by primary key, 8 threads`: 2,86 mln/s, −16,5% wobec 0.8.0). Po poprawkach gorących ścieżek (`Objects::no_writing_version`, jeden snapshot w `Db::query_prepared`, szybkie `collect_notices` bez `RefCell`, raz na `jd_execute`):

| Operacja | 21i (przed poprawką) | 21i (po poprawce) | H2 2.5.252 | SQLite 3.55.0.0 |
|---|---|---|---|---|
| zapis masowy, 2 indeksy | 503 215/s (8%) | 508 859/s (5%) | 119 826/s (18%) | 572 831/s (2%) |
| select po kluczu | 783 307/s (12%) | 801 158/s (5%) | 449 866/s (40%) | 488 142/s (1%) |
| select po indeksie UNIQUE (tekst) | 466 615/s (4%) | 487 285/s (5%) | 255 031/s (26%) | 355 816/s (4%) |
| zakres indeksu, 20 wierszy + JOIN | 78 396/s (1%) | 79 761/s (7%) | 1 238/s (7%) | 74 657/s (2%) |
| odczyt wszystkich wierszy | 4 684 611/s (5%) | 4 736 613/s (2%) | 2 083 366/s (10%) | 2 368 194/s (2%) |
| GROUP BY, 1000 grup | 8 474 856/s (2%) | 8 482 384/s (1%) | 4 171 449/s (24%) | 2 499 105/s (3%) |
| JOIN + GROUP BY | 6 314 287/s (1%) | 6 282 462/s (1%) | 4 630 276/s (2%) | 2 517 248/s (6%) |
| select po kluczu, 8 wątków | 2 862 744/s (4%) | **3 247 685/s (7%)** | 1 562 166/s (8%) | 889 942/s (1%) |
| update po kluczu, 1 transakcja | 825 740/s (3%) | 830 043/s (5%) | 160 409/s (10%) | 906 426/s (8%) |
| delete po kluczu, 1 transakcja | 270 884/s (6%) | 280 340/s (5%) | 56 059/s (3%) | 220 262/s (4%) |
| insert, commit co wiersz | 85 976/s (3%) | 86 931/s (1%) | 104 299/s (8%) | 22 993/s (3%) |
| insert, trwały commit co wiersz | 250/s (15%) | 250/s (1%) | – | 254/s (1%) |
| rozmiar pliku | 151 MiB | 151 MiB | 1869 MiB | 136 MiB |

W tej samej sesji SQLite był o 2–8% wolniejszy niż w 20l (np. `bulk insert` 599 → 573 tys./s, `update` 979 → 906 tys./s). Po poprawkach odczyty, `GROUP BY`, `JOIN`, `UPDATE`, `DELETE` i commity są względem SQLite w granicach −4%…+8% wobec 0.8.0; zapis masowy 509 tys./s (wobec 588 tys./s w 0.8.0; w 0.9.0 po dodaniu wyzwalaczy i funkcji w `exec::insert`).

`core/examples/bench.rs` (przed poprawkami zamykającymi `has_triggers`, release): `insert sekwencyjny` 4,08 mln/s, `insert losowy` 1,40 mln/s, `get losowy` 1,48 mln/s (8 wątków 3,67 mln/s), `SQL insert sekwencyjny` 1,87 mln/s (0.8.0: ~1,70 mln), `SQL select po kluczu` 1,26 mln/s, `SQL update` 884 tys./s, `SQL JOIN po kluczu` 1,21 mln/s, `SQL ORDER BY k DESC LIMIT 20` 154 tys./s, `CREATE INDEX USING gin` 411 tys./s, HNSW budowa 2 091/s i DELETE 498/s.

Mikrobenchmark PL/pgSQL i wyzwalaczy (baza w pamięci, release, mediana z 5):
- `IF EXISTS (SELECT 1 FROM t WHERE id = i)` w pętli (po zapamiętaniu planu `ReadyPlan::Exists`): **336 ns/obrót** (w 21d: 1 115 ns — **3,3× szybciej**).
- 50 tys. wierszy w jednej transakcji:

| Tabela | INSERT | UPDATE |
|---|---|---|
| bez wyzwalaczy | 2 716 961 op/s | 2 134 832 op/s |
| `BEFORE ROW` (`NEW.v := NEW.v + 1; RETURN NEW`) | 1 123 178 op/s | 700 521 op/s |
| `AFTER ROW` (`INSERT INTO audit ...`) | 634 286 op/s | 480 089 op/s |

## 21j: optymalizacja `UPDATE` po PK i prostego `INSERT` (20 grudnia 2026, macOS arm64)

`jdbc/benchmark` (Java 25.0.5.1, 1 mln wierszy, 5 rund na przemian, mediany, w nawiasie rozrzut), sumy kontrolne równe. Bazowy pomiar 3 rund na tej samej maszynie przed zmianą: `bulk insert, 2 indexes` 511 044/s (1%) vs SQLite 571 603/s (2%), `update by primary key, 1 transaction` 823 924/s (2%) vs SQLite 906 178/s (3%).

| Operacja | 21j (po optymalizacji) | H2 2.5.252 | SQLite 3.55.0.0 |
|---|---|---|---|
| zapis masowy, 2 indeksy | 522 781/s (4%) | 131 852/s (11%) | 571 893/s (2%) |
| rozmiar pliku | 151 MiB | 1868 MiB | 136 MiB |
| select po kluczu | 800 875/s (2%) | 404 632/s (40%) | 491 128/s (3%) |
| select po indeksie UNIQUE (tekst) | 483 620/s (6%) | 250 711/s (22%) | 351 406/s (5%) |
| zakres indeksu, 20 wierszy + JOIN | 78 138/s (1%) | 1 205/s (10%) | 74 779/s (5%) |
| odczyt wszystkich wierszy | 4 639 671/s (5%) | 2 130 509/s (10%) | 2 354 926/s (9%) |
| GROUP BY, 1000 grup | 8 072 554/s (1%) | 3 891 190/s (18%) | 2 565 259/s (6%) |
| JOIN + GROUP BY | 6 106 750/s (1%) | 4 420 230/s (7%) | 2 463 083/s (4%) |
| select po kluczu, 8 wątków | 3 262 365/s (2%) | 1 558 900/s (5%) | 897 310/s (2%) |
| update po kluczu, 1 transakcja | **1 036 315/s (7%)** | 147 880/s (11%) | 925 252/s (5%) |
| delete po kluczu, 1 transakcja | 270 932/s (9%) | 55 753/s (6%) | 221 361/s (5%) |
| insert, commit co wiersz | 84 562/s (2%) | 108 202/s (15%) | 22 521/s (2%) |
| insert, trwały commit co wiersz | 251/s (1%) | – | 253/s (0%) |

`update by primary key` przyspieszył z 824 tys./s do **1,04 mln/s (+25,8%)** i wyprzedził SQLite o **12%**. `bulk insert, 2 indexes` wzrósł z 511 do **523 tys./s (+2,3%, 91% SQLite)**. `core/examples/bench.rs` (pośredni krok z `SharedInsert` + `index_entry_into` przed `direct_row` i `BTree::get_with`): `SQL insert sekwencyjny` 1,91 mln/s (21i: 1,87 mln/s), `SQL update po kluczu` 912 tys./s (21i: 884 tys./s).

## 21k: optymalizacja zapisu masowego i pomiar przed wydaniem 0.9.0 (21 grudnia 2026, macOS arm64)

Profilowanie `/usr/bin/sample` wykazało, że `"values"` znajdowało się w `NOT_REUSABLE` w `core/src/sql/parser.rs`, przez co `parse_within` ustawiało `reusable = false` dla każdego `INSERT ... VALUES (...)` i 100% wierszy omijało `ChangeKind::Insert` / `insert_cached` / `direct_row` (~33% narzutu CPU). Usunięto `"values"` z `NOT_REUSABLE` i zliczono wystąpienia w `parse_within` (zapis masowy: 523 → **813 tys./s** przed audytem).

Końcowy pomiar po audycie 0.9.0 (`validate_params` w `execute_prepared`) i aktualizacji `libc 0.2.192` (`jdbc/benchmark`, Java 25.0.5.1+2-LTS, Mac OS X aarch64, 1 mln wierszy, 5 rund na przemian, mediany, w nawiasie rozrzut):

| Operacja | Jadeite 0.9.0 | H2 2.5.252 | SQLite 3.55.0.0 |
|---|---|---|---|
| zapis masowy, 2 indeksy | **791 680/s (4%)** | 131 075/s (18%) | 566 621/s (3%) |
| rozmiar pliku | 151 MiB | 1874 MiB | 136 MiB |
| select po kluczu | 782 193/s (3%) | 520 507/s (55%) | 489 602/s (2%) |
| select po indeksie UNIQUE (tekst) | 486 200/s (7%) | 267 762/s (24%) | 352 631/s (4%) |
| zakres indeksu, 20 wierszy + JOIN | 78 550/s (2%) | 1 246/s (10%) | 74 387/s (3%) |
| odczyt wszystkich wierszy | 4 662 486/s (1%) | 2 083 335/s (13%) | 2 360 805/s (3%) |
| GROUP BY, 1000 grup | 8 080 487/s (2%) | 4 068 290/s (23%) | 2 500 221/s (6%) |
| JOIN + GROUP BY | 6 081 365/s (2%) | 4 574 507/s (8%) | 2 474 451/s (9%) |
| select po kluczu, 8 wątków | 3 166 645/s (4%) | 1 580 174/s (8%) | 889 341/s (3%) |
| update po kluczu, 1 transakcja | **1 033 510/s (5%)** | 159 316/s (14%) | 903 147/s (3%) |
| delete po kluczu, 1 transakcja | 277 425/s (8%) | 55 394/s (14%) | 219 745/s (5%) |
| insert, commit co wiersz | 93 619/s (6%) | 109 269/s (8%) | 22 521/s (3%) |
| insert, trwały commit co wiersz | 250/s (2%) | – | 254/s (1%) |

Jadeite wyprzedza SQLite w zapisie masowym o **39,7%** (1,40×) i w `update by primary key` o **14,4%** (1,14×). Brak regresji po audycie (w pomiarze przed audytem: 813 420/s vs SQLite 575 483/s = 1,41×; update 1 040 438/s vs 908 097/s = 1,15×).

## Sprawdzenie liczb ze strony (22 grudnia 2026, macOS arm64)

Kod 0.10.0-SNAPSHOT po 22a. Liczby na stronie dla UPDATE i autocommitu były sprzed 19j i 21j, przez co Rust wypadał wolniej niż JDBC w porównaniu 0.9.0. Osobna pętla przez API Rusta, 5 rund, mediany (w nawiasie najgorsza i najlepsza);
tabela `t (id BIGINT PRIMARY KEY, v TEXT)` z tekstem 100 B:

| Operacja | op/s |
|---|---|
| SELECT po kluczu głównym, 1 mln wierszy | 1 232 000 (1 226 000–1 239 000) |
| UPDATE po kluczu głównym, 1 transakcja, 1 mln wierszy | 1 219 000 (1 179 000–1 229 000) |
| INSERT autocommit, baza w pamięci | 580 000 (578 000–587 000) |
| INSERT autocommit, plik, `Normal` | 139 000 (136 000–142 000) |
| INSERT autocommit, plik, `Full` | 264 (264–285) |

## 22j: pomiar przed wydaniem 0.10.0 (23 grudnia 2026, macOS arm64)

`jdbc/benchmark` (Java 25.0.5.1+2-LTS, 1 mln wierszy, 5 rund na przemian, mediany, w nawiasie rozrzut):

| Operacja | Jadeite 0.10.0 | H2 2.5.252 | SQLite 3.55.0.0 |
|---|---|---|---|
| zapis masowy, 2 indeksy | **828 212/s (2%)** | 123 957/s (18%) | 605 577/s (1%) |
| rozmiar pliku | 151 MiB | 1875 MiB | **136 MiB** |
| select po kluczu | **790 152/s (1%)** | 463 571/s (49%) | 513 614/s (1%) |
| select po indeksie UNIQUE (tekst) | **499 485/s (2%)** | 298 750/s (28%) | 378 596/s (2%) |
| zakres indeksu, 20 wierszy + JOIN | **79 206/s (1%)** | 1 359/s (9%) | 76 588/s (2%) |
| odczyt wszystkich wierszy | **4 533 050/s (1%)** | 2 284 544/s (15%) | 2 387 010/s (3%) |
| GROUP BY, 1000 grup | **8 093 582/s (3%)** | 4 656 742/s (23%) | 2 804 262/s (2%) |
| JOIN + GROUP BY | **5 861 757/s (4%)** | 5 009 217/s (5%) | 2 759 506/s (2%) |
| select po kluczu, 8 wątków | **3 159 591/s (2%)** | 1 637 188/s (7%) | 896 712/s (3%) |
| update po kluczu, 1 transakcja | **1 030 865/s (3%)** | 154 927/s (18%) | 975 898/s (1%) |
| delete po kluczu, 1 transakcja | **281 170/s (1%)** | 56 968/s (11%) | 233 800/s (3%) |
| insert, commit co wiersz | 96 469/s (2%) | **116 773/s (13%)** | 24 084/s (5%) |
| insert, trwały commit co wiersz | 250/s (1%) | – | 254/s (0%) |

**Wobec 0.9.0** (ta sama maszyna, wersje na przemian) prawie każda instrukcja SQL jest trochę wolniejsza, bo zna schematy, `ENUM` i domeny. JDBC: JAR 0.9.0 z Maven Central i nowy, po 6 przebiegów, o ile dłuższy czas:
select po kluczu 5,0%, JOIN + GROUP BY 5,1%, select z 8 wątków 4,7%, odczyt wszystkich wierszy 3,6%, update 3,1%, UNIQUE 2,3%, reszta do 1,6%.

Silnik (`examples/bench.rs`, 5 przebiegów na przemian, zmiana liczby operacji/s), przed poprawkami z 22j i po nich:

| Operacja | przed | po |
|---|---|---|
| SQL INSERT z `IDENTITY` i `UNIQUE` | −12,9% | −6,0% |
| SQL SELECT po kluczu głównym | −7,8% | −6,6% |
| SQL INSERT sekwencyjny | −7,1% | −3,6% |
| SQL UPDATE po kluczu głównym | – | −2,6% |

Pozostałe operacje różnią się najwyżej o 4%, w obie strony (dwie wypadły lepiej o 5–7%). Przynajmniej jeden przebieg nowej wersji zakłóciło coś w tle (najgorsze wyniki bywały o połowę niższe), więc spadki mogą być trochę zawyżone.

JOIN + GROUP BY w poprzedniej kompilacji raz trwał 513, a raz 640 ms, zależnie od procesu Javy; w obecnej stale 510–519 ms. Przyczyny nie znaleziono: przez API Rusta obie wersje są równe (52 ms), więc to raczej ułożenie kodu w pamięci niż plan zapytania.

## 23a: `UPDATE ... FROM`, `INSERT` z `IDENTITY` i LTO (23 grudnia 2026, macOS arm64)

Osobny program przez API Rusta (baza w pamięci, 200 tys. wierszy, 0.9.0 i bieżący kod na przemian, 5 przebiegów, mediana). Zmiana liczby operacji/s wobec 0.9.0:

| Operacja | 0.9.0 | zmiana |
|---|---|---|
| INSERT z `IDENTITY` i `UNIQUE` | 1 026 000/s | **+66,8%** (przed 23a −5,5%) |
| to samo z `RETURNING id` | 877 000/s | **+64,8%** |
| `UPDATE t SET ... FROM src WHERE t.id = src.k`, 2 tys. z 200 tys. wierszy | ok. 8 s na instrukcję | **ok. 2 ms** |
| SELECT po kluczu, po UNIQUE, zakres z JOIN-em, UPDATE po kluczu | – | od −2,9% do +0,1% |
| INSERT z samymi parametrami | 5 879 000/s | −3,3% |

Ustawienia kompilatora, ten sam kod (bez zmian w `INSERT`), wobec 0.9.0:

| Operacja | bez ustawień | `codegen-units = 1` | thin LTO | fat LTO + `codegen-units = 1` |
|---|---|---|---|---|
| SELECT po kluczu | −2,5% | −2,7% | −2,9% | −0,3% |
| SELECT po UNIQUE | −1,6% | −1,7% | −1,6% | +1,5% |
| zakres 20 wierszy z JOIN-em | +0,8% | +2,9% | +2,1% | +4,1% |
| INSERT z samymi parametrami | −6,2% | −4,6% | −3,1% | −2,9% |
| GROUP BY | +1,2% | +0,8% | +1,5% | +5,3% |
| JOIN + GROUP BY | +6,5% | +6,4% | +5,8% | +9,1% |
| odczyt wszystkich wierszy | −4,7% | +1,3% | −3,3% | +6,1% |

Fat LTO wydłuża budowanie jednego programu z ok. 30 do 66 s, więc od 23b mają je tylko biblioteki budowane w CI do wydania (zadanie `native`), nie testy. Lokalne pomiary są bez LTO.

23b (90 nowych funkcji) wobec 23a: 12 pomiarów tym samym programem, różnice od −0,2% do +2,3%, a pełny skan −4,2%, czyli w granicach szumu między kompilacjami.

23d (`RETURNING old/new`, `NULLS NOT DISTINCT`, format 27) wobec 23c: 21 pomiarów SQL, stara i nowa wersja naprzemiennie po 5 razy, różnice od −3,6% do +4,0% (największa: UPDATE po kluczu z `RETURNING`, w powtórzeniu +2,2%). `bench.rs` bez zmian.
23e (wiersz jako wartość) wobec 23d: 21 pomiarów SQL, stara i nowa wersja naprzemiennie po 5 razy, różnice od −1,7% do +3,1% (największa: grupowanie po liczbie). `bench.rs` nie był uruchamiany.

23f (SQL/JSON) wobec 23e: 21 pomiarów SQL, stara i nowa wersja naprzemiennie po 5 razy, różnice od −2,1% do +2,0%, a sortowanie z LIMIT +5,4% (czas; niepowtórzone). `bench.rs` nie był uruchamiany.
Nowe funkcje na 100 tys. dokumentów po dwa obiekty (200 tys. wierszy; mediana z 9): `jsonb_array_elements` z `->>` 100 ms, `jsonb_to_recordset` 99 ms, `JSON_TABLE` 206 ms (każda kolumna to osobna ścieżka); jedna wartość z dokumentu: `->>` 45 ms, `JSON_VALUE` 66 ms.

23g1 (`COPY`): 1 mln wierszy po 5 kolumn (61 MB tekstu, plik na dysku, jeden przebieg): zapis `COPY TO` 0,59 s, wczytanie `COPY FROM` 0,55 s, CSV tak samo; dla porównania `INSERT ... SELECT` tych samych wierszy 1,1 s (razem z ich policzeniem).
Zwykłe zapytania wobec 23f: 21 pomiarów, stara i nowa wersja naprzemiennie po 5 razy, różnice czasu od −4,2% do +1,8%. `bench.rs` nie był uruchamiany.

23g2 (składnia `pg_dump`, `LIKE 'abc%'` z indeksu): tabela 500 tys. wierszy, `LIKE 'name 1234%'` znajduje 111 wierszy: z indeksem 0,11 ms, pełny skan 66,5 ms (jeden przebieg).
Zwykłe zapytania wobec 23g1: 21 pomiarów, stara i nowa wersja naprzemiennie po 5 razy, różnice czasu od −2,4% do +1,1%. `bench.rs` nie był uruchamiany.

23g3 (skrypty): plik z 2 mln wierszy w `COPY`, kluczem głównym i indeksem wczytuje się w 2,3 s (ok. 330 MB pamięci w szczycie); 500 tys. osobnych `INSERT` w 1,3–1,4 s, z pomijaniem błędów tak samo szybko (po jednym przebiegu, plik na dysku).
Zwykłe zapytania wobec 23g2: 21 pomiarów, stara i nowa wersja naprzemiennie po 5 razy, różnice czasu od −1,5% do +3,8%. Najwięcej straciły `INSERT ... SELECT` (+3,8%) i `ON CONFLICT DO UPDATE` (+3,6%); w powtórkach było to od +1,7% do +3,8%, więc drobna strata może być prawdziwa.
Po drodze wyszło, że drugi rzadki warunek w `Transaction::execute` zwalnia `UPDATE` po kluczu o 9% (0,280 → 0,306 µs), choć sam nic nie kosztuje: kompilator inaczej układa resztę funkcji. Dlatego `SAVEPOINT` i `RUNSCRIPT` mają jeden wspólny warunek (`Prepared::drives_transaction`). `bench.rs` nie był uruchamiany.

## 23i: kilku piszących naraz (24 grudnia 2026, macOS arm64)

Wnioski i warianty: [`writers.md`](writers.md). MacBook z M5 (10 rdzeni), JDBC, 100 tys. wierszy, 3 rundy po 1,5 s, mediana, transakcje/s. „Trwały” = `sync=full`, „normal” = bez czekania na dysk
(H2 2.6.260 też na niego nie czeka). „Próba” = kopia kodu z WAL-em wydłużanym z góry i czekaniem do 0,4 ms na innych przed fsync; nie ma jej w repozytorium.

| Transakcja | Wątki | trwały | próba, trwały | normal | próba, normal | H2 |
|---|---:|---:|---:|---:|---:|---:|
| `UPDATE` w autocommit | 1 | 251 | 250 | 127 501 | 123 513 | 413 925 |
| | 2 | 253 | 494 | 109 825 | 100 638 | 459 223 |
| | 8 | 967 | 1 614 | 101 372 | 87 925 | 486 821 |
| | 32 | 1 060 | 2 784 | 101 109 | 71 807 | 403 161 |
| `UPDATE`, 1 ms, `INSERT` | 1 | 199 | 195 | 621 | 618 | 638 |
| | 4 | 258 | 486 | 619 | 621 | 2 593 |
| | 16 | 250 | 559 | 617 | 617 | 10 661 |
| `UPDATE`, 10 ms, `INSERT` | 16 | 72 | 71 | 73 | 74 | 1 183 |
| `SELECT`, 1 ms, `UPDATE`, `INSERT` | 16 | 775 | 1 897 | 8 795 | 8 617 | 10 534 |
| `SELECT`, 10 ms, `UPDATE`, `INSERT` | 16 | 666 | 840 | 1 165 | 1 170 | 1 181 |
| `UPDATE` 1000 wierszy | 1 | 208 | 199 | 3 738 | 3 725 | 1 684 |
| | 8 | 282 | 953 | 3 818 | 3 814 | 1 481 |

- Kolumna „próba, normal” jest bardzo rozrzucona (np. 52 855–94 702 przy 32 wątkach), więc nie wiadomo, czy próba tam naprawdę zwalnia.
- Czekanie na pisarza (p99, normal, `UPDATE`, 1 ms, `INSERT`, 16 wątków): 310–780 ms, w H2 1,7 ms.
- Jeden gorący wiersz (`UPDATE`, 1 ms, `INSERT`; wcześniejsza seria), 1/4/16 wątków: 749/745/749, H2 774/774/786.
- Sprawiedliwa kolejka w próbie: p99 z 510 na 28–37 ms, ale autocommit normal z 8 wątków 100 tys. → 42–44 tys. Z progiem 2 ms: 8 wątków 94 tys., 32 wątki 3,4 tys. (z 100 tys.).
- APFS: zapis wydłużający plik w trakcie fsync tego pliku trwa 2,7 ms, zapis w zarezerwowane miejsce 0,015–0,019 ms. Linuksa i Windowsa nie mierzono.

### Po wykonaniu wariantu A (24 grudnia 2026)

Stary kod (`5834465`) i nowy na zmianę, po dwa przebiegi (3 rundy po 0,8 s), JDBC, mediany z obu przebiegów, transakcje/s; w nawiasie p99 w ms.

| Transakcja | Wątki | trwały, przed | trwały, po | normal, przed | normal, po |
|---|---:|---:|---:|---:|---:|
| `UPDATE` w autocommit | 1 | 251 / 251 | 250 / 249 | 128 074 / 123 338 | 121 801 / 118 951 |
| | 2 | 253 / 256 | 499 / 501 | 110 684 / 106 068 | 106 913 / 107 388 |
| | 8 | 945 / 980 | 1 496 / 1 546 | 102 343 / 99 501 | 105 003 / 106 091 |
| | 32 | 1 031 / 1 074 | 2 699 / 2 940 | 101 126 / 98 355 | 102 393 / 103 461 |
| `UPDATE`, 1 ms, `INSERT` | 1 | 199 / 199 | 195 / 199 | 718 / 739 | 738 / 741 |
| | 4 | 250 / 251 | 491 / 491 | 739 (109) / 740 (106) | 729 (7) / 716 (6) |
| | 16 | 249 (296) / 253 (235) | 636 (30) / 644 (40) | 716 (606) / 718 (524) | 704 (45) / 721 (24) |
| `UPDATE`, 10 ms, `INSERT` | 16 | 80 (680) / 81 (975) | 79 (206) / 79 (209) | 81 (685) / 81 (993) | 81 (202) / 81 (201) |
| `SELECT`, 1 ms, `UPDATE`, `INSERT` | 16 | 795 / 809 | 1 906 / 1 910 | 10 169 / 10 341 | 10 475 / 10 274 |
| `UPDATE` 1000 wierszy | 8 | 250 / 255 | 956 / 959 | 3 778 / 3 850 | 3 610 / 3 713 |

`UPDATE` 1000 wierszy w trybie normal wyszedł o 4% wolniej (cena przekazywania pisarza co 1 ms), a jeden wątek w autocommit o 4–5% wolniej, w granicach rozrzutu rund (95–135 tys.).

## 23j: pomiar przed wydaniem 0.11.0 (24 grudnia 2026)

**Silnik wobec 0.10.0** (`examples/bench.rs`, macOS arm64, 5 przebiegów na przemian, mediany; obie wersje zbudowane jak wydane biblioteki, czyli 0.10.0 bez LTO, a 0.11.0 z LTO):

| Operacja | 0.10.0 | 0.11.0 | zmiana |
|---|---:|---:|---:|
| SQL INSERT z `IDENTITY` i `UNIQUE` | 911 935 | 1 623 285 | +78% |
| odczyt skompresowanych wartości 64 KiB spoza cache | 50 782 | 69 835 | +38% (skacze między kompilacjami) |
| trwały zapis klucz–wartość, 8 wątków | 1 023 | 1 336 | +31% |
| `ORDER BY` bez indeksu (wiersze/s) | 7 048 713 | 8 254 435 | +17% |
| UNION 2 × 1 mln | 4 051 023 | 4 419 249 | +9% |
| GROUP BY, 100 grup | 9 448 797 | 10 125 728 | +7% |
| SELECT po indeksie | 1 000 952 | 1 068 887 | +7% |
| SELECT po kluczu głównym | 1 166 414 | 1 202 316 | +3% |
| UPDATE po kluczu głównym | 1 106 045 | 1 063 663 | −4% |
| okno przesuwne 1000 wierszy | 1 517 507 | 1 431 983 | −6% |

Pozostałe ok. 45 operacji mieści się między −3,4% a +6,6%, poza odczytem skompresowanych wartości 2000 B (+14%).

**Commity na maszynach GitHuba** (workflow `commits`, 0.10.0 / 0.11.0, po dwa przebiegi, commity/s, w nawiasie p99 w ms). „Trzymane” = transakcja trzyma pisarza 1 ms:

| System | Tryb, obciążenie | Wątki | 0.10.0 | 0.11.0 |
|---|---|---:|---:|---:|
| Linux | trwałe, krótkie | 8 | 11 716 (3,0) / 12 350 (2,9) | 12 578 (2,9) / 12 747 (2,8) |
| | trwałe, krótkie | 32 | 12 087 (12) / 12 049 (12) | 12 977 (11) / 12 541 (12) |
| | normal, krótkie | 2 | 69 340 (0,04) / 72 081 (0,04) | 62 389 (0,28) / 65 813 (0,26) |
| | normal, krótkie | 8 | 56 063 (3,3) / 57 983 (3,2) | 64 001 (4,1) / 64 106 (4,0) |
| | normal, trzymane | 32 | 924 (2 010) / 926 (2 015) | 913 (35) / 912 (35) |
| Windows | trwałe, krótkie | 8 | 5 678 (1,7) / 5 587 (1,9) | 5 596 (1,9) / 5 613 (1,8) |
| | normal, krótkie | 8 | 29 907 (4,5) / 29 977 (4,7) | 26 810 (3,4) / 32 453 (0,8) |
| | normal, trzymane | 8 | 640 (454) / 639 (330) | 639 (13) / 642 (13) |
| | normal, trzymane | 32 | 639 (2 023) / 640 (2 024) | 640 (56) / 638 (58) |

Wyniki macOS z GitHuba różnią się między przebiegami nawet 3-krotnie, więc liczą się tylko te z Maca właściciela (sekcja 23i). Jedyne wolniejsze miejsce to dwa wątki w trybie normal na Linuksie (−10%).

**Przez JDBC wobec 0.10.0** (JAR z Maven Central i nowy, po 5 przebiegów na przemian, mediany): 0.11.0 jest szybsze o 1,5–3,8% we wszystkich operacjach poza JOIN + GROUP BY i trwałym commitem, które są bez zmian. Główna podejrzana przyczyna to LTO (JAR 0.10.0 go nie miał), ale osobno tego nie mierzyliśmy.

`jdbc/benchmark` (Java 25.0.5.1+2-LTS, 1 mln wierszy, 5 rund na przemian, mediany, w nawiasie rozrzut). Wszystkie trzy bazy, także niezmieniony SQLite, wyszły w większości operacji o kilka procent wolniej niż w 22j (inny dzień), więc nie porównuj tych tabel ze sobą.

| Operacja | Jadeite 0.11.0 | H2 2.6.260 | SQLite 3.55.0.0 |
|---|---|---|---|
| zapis masowy, 2 indeksy | **762 121/s (1%)** | 128 738/s (7%) | 563 656/s (1%) |
| rozmiar pliku | 151 MiB | 1876 MiB | **136 MiB** |
| select po kluczu | **726 796/s (7%)** | 394 572/s (44%) | 483 779/s (3%) |
| select po indeksie UNIQUE (tekst) | **467 238/s (1%)** | 257 987/s (22%) | 349 248/s (1%) |
| zakres indeksu, 20 wierszy + JOIN | **82 741/s (4%)** | 1 168/s (7%) | 74 873/s (1%) |
| odczyt wszystkich wierszy | **5 211 422/s (2%)** | 2 008 478/s (39%) | 2 375 618/s (2%) |
| GROUP BY, 1000 grup | **8 181 544/s (2%)** | 3 760 315/s (51%) | 2 415 166/s (1%) |
| JOIN + GROUP BY | **5 881 307/s (1%)** | 4 409 586/s (7%) | 2 378 038/s (1%) |
| select po kluczu, 8 wątków | **3 165 016/s (1%)** | 1 482 497/s (7%) | 887 558/s (2%) |
| update po kluczu, 1 transakcja | **991 721/s (2%)** | 156 204/s (6%) | 898 819/s (3%) |
| delete po kluczu, 1 transakcja | **257 575/s (7%)** | 54 850/s (8%) | 219 950/s (3%) |
| insert, commit co wiersz | 91 906/s (1%) | **114 581/s (17%)** | 22 822/s (3%) |
| insert, trwały commit co wiersz | 249/s (1%) | – | 254/s (1%) |

## Pomiar przed wydaniem 0.12.0 (25 grudnia 2026)

**Silnik wobec 0.11.0** (`examples/bench.rs`, macOS arm64, 5 przebiegów na przemian, mediany, obie wersje z LTO): ok. 50 operacji mieści się między −5% a +4%. Dwie sprawdzone w dłuższej pętli: GROUP BY na 100 grupach jest wolniejsze o ok. 3%, JOIN przez tablicę skrótów bez zmian.

Prawdziwe zwolnienie było jedno: dwa rzadkie słowa w indeksie GIN (`v @@ 'a & b'`), 7,8 → 9,0 µs na zapytanie. Od 24g odczyt szacował najpierw każdą listę, żeby zacząć od najrzadszej, a szacunek kosztuje tyle co przeczytanie krótkiej listy. Teraz listy do 256 wpisów są czytane od razu (`gin::SHORT_LIST`), a szacowane
tylko dłuższe: 8,0 µs.

**Przez JDBC wobec 0.11.0** (JAR z Maven Central i nowy, na przemian, mediany z 3 przebiegów): różnice do ok. 2%, JOIN + GROUP BY szybsze o 5%.

**Pułapka:** sterownik uruchomiony z katalogu `target/classes` zamiast z JAR-a idzie przez JNI, bo Java czyta `META-INF/versions/22` (FFM) tylko z JAR-a. Wygląda to jak zwolnienie o 5–10% (ok. 0,1 µs na instrukcję). Mierz zawsze na JAR-ze.

`jdbc/benchmark` (Java 25.0.5.1+2-LTS, 1 mln wierszy, 5 rund na przemian, mediany, w nawiasie rozrzut):

| Operacja | Jadeite 0.12.0 | H2 2.6.260 | SQLite 3.55.0.0 |
|---|---|---|---|
| zapis masowy, 2 indeksy | 813 817/s (1%) | 133 647/s (12%) | 590 000/s (2%) |
| rozmiar pliku | 151 MiB | 1876 MiB | 136 MiB |
| select po kluczu | 758 829/s (3%) | 438 587/s (20%) | 501 138/s (2%) |
| select po indeksie UNIQUE (tekst) | 494 728/s (2%) | 266 609/s (9%) | 365 748/s (1%) |
| zakres indeksu, 20 wierszy + JOIN | 83 452/s (4%) | 1 318/s (7%) | 76 498/s (1%) |
| odczyt wszystkich wierszy | 5 206 496/s (1%) | 2 109 914/s (14%) | 2 429 804/s (2%) |
| GROUP BY, 1000 grup | 8 157 940/s (3%) | 4 478 779/s (25%) | 2 704 567/s (1%) |
| JOIN + GROUP BY | 6 229 316/s (1%) | 4 816 378/s (6%) | 2 665 606/s (0%) |
| select po kluczu, 8 wątków | 3 253 784/s (2%) | 1 517 587/s (5%) | 897 573/s (2%) |
| update po kluczu, 1 transakcja | 1 020 084/s (5%) | 161 110/s (13%) | 953 793/s (1%) |
| delete po kluczu, 1 transakcja | 278 596/s (2%) | 57 061/s (5%) | 232 077/s (4%) |
| insert, commit co wiersz | 93 903/s (2%) | 113 934/s (12%) | 23 537/s (1%) |
| insert, trwały commit co wiersz | 250/s (1%) | – | 255/s (1%) |

## 25d: kilku piszących naraz, wariant B (26 grudnia 2026, macOS arm64)

Tabela „wyłączone / włączone” i wnioski: [`writers.md`](writers.md), „Jak zostało zrobione B”. Koszt przy wyłączonej opcji (`core/examples/bench.rs`, commit sprzed 25d i nowy kod na przemian, oba z LTO, mediany z 5 przebiegów): żaden,
różnice do 2% w obie strony, a pełny skan do −6%, czyli tyle, ile zwykle skacze między kompilacjami.

Ten sam program wobec 0.12.0 pokazuje, że kroki 25a–25d razem zwolniły proste instrukcje o 3–5% (select po kluczu 1 211 → 1 165 tys./s, insert 3 292 → 3 112 tys./s, update 1 080 → 1 052 tys./s). Wyjaśnione niżej (25f).

## 25f: 0.13.0 wobec 0.12.0 (26 grudnia 2026, macOS arm64)

Nowe w każdej instrukcji są role, uprawnienia i partycje. Trzy poprawki odzyskały większość straty: plan zmiany danych z pamięci jest sprawdzany przed wielką funkcją `perform`, stan blokad wierszy leży w jednej zmiennej wątku zamiast czterech, a kolejka
odłożonych sprawdzeń powstaje tylko w autocommit.

Silnik (`core/examples/bench.rs`, oba z LTO, na przemian, mediany z 5 przebiegów); nie wymienione operacje mieszczą się w ±5%, a „–” znaczy, że osobnej liczby sprzed poprawek nie zapisano:

| Operacja | 0.12.0 | przed poprawkami | po |
|---|---|---|---|
| SQL insert sekwencyjny | 3 270 313 | −5,7% | 3 247 296 (−0,7%) |
| SQL select po kluczu | 1 182 846 | −3,5% | 1 162 133 (−1,8%) |
| SQL update po kluczu | 1 061 879 | – | 1 054 278 (−0,7%) |
| SQL select przez indeks | 1 053 513 | – | 1 012 938 (−3,9%) |
| SQL pełny skan z filtrem | 10 244 012 | −6,3% | 9 849 641 (−3,8%) |
| SQL `ORDER BY` bez indeksu (wiersze/s) | 8 249 779 | −7,9% | 7 591 934 (−8,0%) |
| SQL `generate_series` (wiersze/s) | 25 962 115 | – | 24 242 542 (−6,6%) |
| dwa rzadkie słowa w GIN | 113 500 | – | 126 289 (+11,3%) |
| zapis / odczyt skompresowanych 2000 B | 427 731 / 581 323 | – | 459 541 / 608 078 (+7,4% / +4,6%) |
| odczyt skompresowanych 64 KiB | 70 046 | – | 78 333 (+11,8%) |

Kompresję przyspieszył `lz4_flex` 1.0. Skan, `ORDER BY` bez indeksu i `generate_series` spowalnia systemowy alokator macOS (`free` częściej czyta zegar), a nie nasz kod: z `mimalloc`, którego na macOS używa biblioteka dla Javy, skan z filtrem jest o 13% szybszy niż w 0.12.0, `ORDER BY` −2%, `generate_series` −4%.

Sterownik JDBC (`jdbc/benchmark`, 1 mln wierszy, JAR 0.12.0 z Maven Central i nowy kod z LTO, na przemian, mediany z 5 przebiegów; `lz4_flex` jeszcze stary):

| Operacja | 0.12.0 | nowa | zmiana |
|---|---|---|---|
| zapis masowy, 2 indeksy | 767 635 | 764 837 | −0,4% |
| select po kluczu | 725 660 | 716 135 | −1,3% |
| select po tekście UNIQUE | 460 865 | 462 372 | +0,3% |
| zakres 20 wierszy z JOIN-em | 80 910 | 80 822 | −0,1% |
| odczyt wszystkich wierszy | 5 127 837 | 5 088 282 | −0,8% |
| GROUP BY, 1000 grup | 8 037 549 | 8 120 252 | +1,0% |
| JOIN + GROUP BY | 6 074 203 | 5 702 772 | −6,1% (szum: przebiegi od 5,6 do 6,1 mln/s) |
| select po kluczu, 8 wątków | 3 189 623 | 3 089 743 | −3,1% |
| update po kluczu | 985 730 | 984 433 | −0,1% |
| delete po kluczu | 265 140 | 265 561 | +0,2% |
| insert, commit co wiersz | 92 191 | 91 743 | −0,5% |
| insert, trwały commit co wiersz | 250 | 250 | 0% |

Porównanie z H2 i SQLite na stronę i do README (`Compare`, 5 rund, już z `lz4_flex` 1.0; tego przebiegu nie porównuj z tabelą 0.12.0, bo wszystkie trzy bazy były w nim wolniejsze):

| operation | JADEITE | H2 | SQLITE |
|---|---|---|---|
| bulk insert, 2 indexes | 764,810/s (2%) | 130,615/s (12%) | 558,723/s (1%) |
| size after load | 151 MiB | 1799 MiB | 136 MiB |
| select by primary key | 695,639/s (2%) | 452,109/s (37%) | 479,506/s (4%) |
| select by unique text index | 439,750/s (4%) | 252,606/s (5%) | 346,373/s (2%) |
| index range, 20 rows + join | 79,264/s (0%) | 1,223/s (14%) | 74,125/s (5%) |
| read all rows | 4,881,193/s (1%) | 2,155,883/s (12%) | 2,377,385/s (5%) |
| group by, 1000 groups | 7,589,907/s (1%) | 4,123,305/s (24%) | 2,389,479/s (2%) |
| join + group by | 5,848,945/s (11%) | 4,458,212/s (4%) | 2,368,986/s (1%) |
| select by primary key, 8 threads | 2,956,061/s (9%) | 1,497,853/s (7%) | 877,596/s (3%) |
| update by primary key, 1 transaction | 968,138/s (4%) | 156,271/s (14%) | 889,778/s (4%) |
| delete by primary key, 1 transaction | 258,127/s (3%) | 53,369/s (12%) | 219,229/s (10%) |
| insert, commit per row | 89,752/s (7%) | 108,562/s (13%) | 22,830/s (2%) |
| insert, durable commit per row | 249/s (1%) | – | 255/s (0%) |

## 0.14.0 wobec 0.13.0 (26h, 27 grudnia 2026)

Obie wersje z LTO, naprzemiennie, mediana z 5 przebiegów, sterownik z JAR-a. Prawie wszystkie wyniki mieszczą się w ±2,5%.

| operacja | 0.13.0 | 0.14.0 | zmiana |
|---|---|---|---|
| zapis masowy, 2 indeksy (JDBC) | 805 300 | 808 500 | +0,4% |
| select po kluczu (JDBC) | 781 700 | 768 400 | −1,7% |
| select po kluczu, 8 wątków (JDBC) | 3 275 000 | 3 169 000 | −3,2% |
| update po kluczu (JDBC) | 1 047 000 | 1 045 000 | −0,2% |
| delete po kluczu (JDBC) | 279 900 | 279 600 | −0,1% |
| insert, commit co wiersz (JDBC) | 95 880 | 95 580 | −0,3% |
| SQL select po kluczu (Rust) | 1 244 000 | 1 266 000 | +1,7% |
| SQL JOIN po kluczu głównym (Rust) | 1 280 000 | 1 290 000 | +0,8% |

„Join + group by” jest w tym benchmarku wolniejsze o 4–9%, ale nie z powodu wolniejszego kodu. Jeden pomiar to trzy wykonania zapytania i w **obu** wersjach ma on kilka stałych „biegów”, zależnie od tego, jak wcześniejsze zapytania ułożyły pamięć procesu: 0.13.0 ok. 0,485 albo 0,52 s, 0.14.0 ok. 0,485, 0,525 albo 0,565 s.
W świeżym procesie, na tym samym pliku, obie wersje dają 162 ms na wykonanie. Po 300 tys. odczytów po kluczu 0.13.0 miało 161, 170 albo 181 ms, a 0.14.0 162–170 ms. Profil w szybkim i wolnym stanie jest prawie taki sam, tylko wszystko trwa trochę dłużej. Wniosek na później: to zapytanie mierz w kilku osobnych procesach, a nie w jednej pętli.
`generate_series` spadło w dużym przebiegu o 9,0%, a przez JDBC w osobnej pętli o ok. 2% (18,2 ms wobec 18,6 ms).
Skoki w drugą stronę (`pełny skan z filtrem` +9,0%, odczyt skompresowanych 64 KiB +7,3%) to ten sam szum. Pełny skan spoza cache wyszedł w dużym przebiegu o 4,4% wolniej (z szyfrowaniem o 3,9%), a w osobnej pętli (5 procesów na zmianę, po 41 skanów) tak samo szybko: 54,3 ms wobec 54,4 ms, z szyfrowaniem 80,9 ms wobec 80,5 ms.

Porównanie z H2 i SQLite na stronę i do README (`Compare`, 5 rund, biblioteka z LTO):

| operation | JADEITE | H2 | SQLITE |
|---|---|---|---|
| bulk insert, 2 indexes | 805,627/s (6%) | 134,191/s (5%) | 596,437/s (1%) |
| size after load | 151 MiB | 1876 MiB | 136 MiB |
| select by primary key | 759,525/s (8%) | 444,399/s (17%) | 508,908/s (2%) |
| select by unique text index | 497,331/s (3%) | 270,644/s (3%) | 370,221/s (2%) |
| index range, 20 rows + join | 83,137/s (4%) | 1,303/s (5%) | 76,302/s (3%) |
| read all rows | 5,110,267/s (6%) | 2,121,676/s (16%) | 2,383,928/s (2%) |
| group by, 1000 groups | 8,376,956/s (1%) | 4,113,239/s (16%) | 2,780,344/s (2%) |
| join + group by | 5,362,817/s (14%) | 4,940,855/s (4%) | 2,734,870/s (1%) |
| select by primary key, 8 threads | 3,174,120/s (2%) | 1,504,901/s (19%) | 890,837/s (1%) |
| update by primary key, 1 transaction | 1,040,081/s (2%) | 160,374/s (14%) | 954,431/s (2%) |
| delete by primary key, 1 transaction | 275,773/s (4%) | 57,640/s (4%) | 230,409/s (1%) |
| insert, commit per row | 94,720/s (2%) | 116,411/s (8%) | 23,802/s (9%) |
| insert, durable commit per row | 249/s (0%) | – | 255/s (1%) |

## 27b: indeks na figurach (27 grudnia 2026, macOS arm64)

Milion punktów i milion małych prostokątów w pamięci, losowe miejsca, punkt podany parametrem, jeden wątek. Bez indeksu każde zapytanie czyta całą tabelę.

| zapytanie | bez indeksu | z indeksem |
|---|---|---|
| najbliższy punkt (`ORDER BY p <-> ... LIMIT 1`) | 279 ms | 0,029 ms |
| 10 najbliższych punktów | 276 ms | 0,047 ms |
| 100 najbliższych punktów | 283 ms | 0,17 ms |
| punkty w kole, ok. 25 wierszy | 331 ms | 0,053 ms |
| punkty w kole, ok. 660 wierszy | 338 ms | 1,5 ms |
| prostokąty zawierające punkt | 255 ms | 0,025 ms |
| prostokąty nachodzące na prostokąt, ok. 23 wiersze | 539 ms | 0,062 ms |
| 10 najbliższych prostokątów | 707 ms | 0,15 ms |

Budowa indeksu na milionie wierszy: 0,39 s (punkty) i 0,52 s (prostokąty). INSERT w jednej transakcji: 3,5 mln/s bez indeksów, 1,4 mln/s z dwoma (drugi z samymi NULL-ami, więc bez wpisów).

## 28b: szybsza budowa indeksów HNSW (29 grudnia 2026, macOS arm64)

Tryb `release`, baza w pamięci, `m = 16`, `ef_construction = 64`, `LIMIT 10`, 100 zapytań; porównanie z wynikiem `20j` oraz ze ścieżką dyskową (`maintenance_work_mem = '1MB'`) w tej samej kompilacji:

| Dane | `maintenance_work_mem` | Czas | Wiersze/s | Względem `20j` | recall@10 | `q/s` |
|---|---|---|---|---|---|---|
| skupiska, 20 tys. × 64 | `64MB` | 0,113 s | **177 181** | **13,8×** (vs 12 826) | 0,995 / 0,995 (`ef` 40/100) | 19 391 / 16 286 |
| losowe, 20 tys. × 64 | `64MB` | 0,328 s | **61 069** | **10,9×** (vs 5 598) | 0,697 / 0,867 (`ef` 40/100) | 9 051 / 5 384 |
| losowe, 100 tys. × 128 | `64MB` | 5,636 s | **17 742** | **8,8×** (vs 2 016) | 0,268 / 0,632 (`ef` 40/200) | 1 103 / 281 |
| losowe, 100 tys. × 128 | `128MB` (`dists0`) | 5,194 s | **19 252** | **9,5×** (vs 2 016) | 0,264 / 0,626 (`ef` 40/200) | 1 063 / 290 |
| losowe, 100 tys. × 128 (dysk) | `1MB` | 98,089 s | 1 019 | — | 0,261 / 0,614 (`ef` 40/200) | 1 141 / 296 |

W porównaniu bezpośrednio na tej samej maszynie i kompilacji równoległa budowa w pamięci (`64MB`) jest **17,4× szybsza** od ścieżki dyskowej (`1MB`), przy niezmienionej wydajności zapytań (`q/s`) i nieznacznie wyższej trafności (recall@10).

## 28c: skompresowane listy kluczy w GIN (29 grudnia 2026, macOS arm64)

Tryb `release`, 100 tys. dokumentów × 10 słów `tsvector`, klucz główny `INT` (format 32, `ix.compact == true`):

| Operacja / miara | Wynik | Uwagi |
|---|---|---|
| Rozmiar indeksu GIN (`pg_relation_size / 4096`) | **489 stron (1,91 MiB)** | ~5 556 stron (21,70 MiB) bez kompresji (**~11,4× mniejszy**) |
| `CREATE INDEX ... USING gin` | 0,431 s (**232 105 dokumentów/s**) | budowa strumieniowa `build_compact` |
| `@@` jedno słowo (~209 trafień/zapytanie, 5000 zapytań) | **5 163 zapytań/s** | ~1,08 mln trafień/s |
| `@@` dwa słowa `AND` (~241 trafień/zapytanie, 2000 zapytań) | **3 126 zapytań/s** | |
| `INSERT` 10 tys. dokumentów z GIN (1 transakcja) | **29 648 dokumentów/s** | 0,337 s |

## 0.16.0: duże dane i szybkość (28f, 29 grudnia 2026, macOS arm64)

Tryb `release`, pojedyncza sesja pomiarowa (`bench_016`):

### 28a: Przelewanie na dysk (`work_mem = '64kB'` vs `'64MB'`)

| Zapytanie | `64MB` (pamięć) | `64kB` (dysk, zwykła) | `64kB` (dysk, szyfrowana) |
|---|---|---|---|
| `ORDER BY` 500 tys. wierszy | 0,327 s (1 529 tys./s) | 0,446 s (1 121 tys./s) | 0,510 s (981 tys./s) |
| `GROUP BY` 500 tys. / 100 tys. grup | 0,084 s (5 946 tys./s) | 0,418 s (1 197 tys./s) | 0,464 s (1 077 tys./s) |
| `JOIN` 200 tys. × 200 tys. (200 tys. trafień) | 0,143 s | 0,291 s | 0,318 s |

### 28d: Strumieniowe BLOB-y (`BlobBuffer`, porcje 256 KiB, próg przelewu 2 MiB)

| Rozmiar / tryb | Zapis | Odczyt |
|---|---|---|
| 10 MiB, zwykła | 0,001 s (~8 356 MiB/s) | 0,001 s (~17 477 MiB/s) |
| 10 MiB, szyfrowana (XAES-256-GCM / blok 64 KiB) | 0,004 s (~2 807 MiB/s) | 0,002 s (~4 114 MiB/s) |
| 50 MiB, zwykła | 0,005 s (~10 036 MiB/s) | 0,002 s (~21 017 MiB/s) |
| 50 MiB, szyfrowana (XAES-256-GCM / blok 64 KiB) | 0,017 s (~2 927 MiB/s) | 0,012 s (~4 022 MiB/s) |

### 28e: `CREATE INDEX CONCURRENTLY` (równoległy pisarz podczas budowy)

| Indeks | Blokujący `CREATE INDEX` | `CONCURRENTLY` | Commity pisarza w trakcie budowy |
|---|---|---|---|
| B-tree, 200 tys. wierszy | 0,048 s | 0,071 s | **20 160** (~284 420 commitów/s) |
| HNSW, 20 tys. × `vector(64)` | 0,093 s | 0,399 s | **4 428** (~11 098 commitów/s) |

### Kontrolny przebieg `examples/bench.rs` (pełne LTO, `codegen-units = 1`, macOS arm64)

Brak regresji względem wcześniejszych pomiarów silnika: `insert sekwencyjny` 4,17 mln op/s, `insert losowy` 1,38 mln op/s, `get losowy` 1,47 mln (1 wątek) / 3,72 mln (4 wątki), `pełny skan` 19,1 mln op/s, `autocommit Normal` 127,6 tys./s, `autocommit Full` 251/s (8 wątków: 1 390/s), SQL `INSERT` 3,57 mln/s, `IDENTITY + UNIQUE` 1,66 mln/s, `SELECT` po kluczu 1,16 mln/s, `UPDATE` po kluczu 1,03 mln/s, `GROUP BY` 9,12 mln/s, `JOIN` (hash) 1,93 mln/s, `UNION` 4,94 mln/s, `CREATE INDEX USING gin` 281,9 tys. dok./s (`@@` ~100 trafień: 13 513 op/s, `AND`: 214 tys. op/s, `INSERT` z GIN: 89,1 tys./s), `CREATE INDEX hnsw` 100 tys. × 128 w 5,94 s (16 824 op/s, `ef_search` 40/200: 3 812 / 1 058 op/s).


## 29b: decyzja o domyślnym `concurrentWrites` (29 grudnia 2026, macOS arm64)

Pomiary porównawcze na `0.17.0` (JDBC, 50 tys. wierszy, macOS arm64 M5, mediana z 3 rund × 700 ms, transakcje/s; dla GIN: 10 tys. dokumentów):

| Scenariusz | Wątki | `normal` (`false`) | `normal` (`true`) | `full` (`false`) | `full` (`true`) |
|---|---:|---:|---:|---:|---:|
| 1× `UPDATE` po PK | 1 | 115 490 | 110 649 (−4,2%) | 251 | 253 (+0,6%) |
| 1× `UPDATE` po PK | 16 | 98 711 | 93 050 (−5,7%) | 2 303 | 2 457 (+6,7%) |
| pisze → czeka 1 ms → pisze | 16 | 760 | **11 759 (+15,5×)** | 739 | **1 999 (+2,7×)** |
| pisze → czeka 10 ms → pisze | 16 | 104 | **1 316 (+12,7×)** | 103 | **889 (+8,6×)** |
| czyta → czeka 1 ms → pisze | 16 | 11 923 | 11 850 (−0,6%) | 1 990 | 1 991 (+0,1%) |
| gorący wiersz (`id=1`, 0 ms) | 16 | 99 993 | 86 467 (−13,5%) | **2 226** | **273 (−87,7%, 8,2× wolniej)** |
| gorący wiersz (`id=1`, 1 ms) | 16 | 764 | 756 (−1,1%) | **741** | **221 (−70,1%, 3,4× wolniej)** |
| `UPDATE` 1 000 wierszy | 1 | 4 229 | 2 674 (−36,8%) | 247 | 224 (−9,2%) |
| `UPDATE` 1 000 wierszy | 8 | 4 044 | 2 879 (−28,8%) | 997 | 977 (−2,0%) |
| skompresowany GIN `UPDATE` (1 wiersz) | 1 | 47 130 | 37 871 (−19,6%) | 260 | 263 (+1,1%) |
| skompresowany GIN `UPDATE` (1 wiersz) | 8 | 36 774 | 36 609 (−0,5%) | 1 199 | 1 144 (−4,5%) |

Uwaga: próba trybu TCP nie uruchomiła się w sandboxie (`SocketException: Operation not permitted`).

**Decyzja właściciela (29 grudnia 2026):** `concurrentWrites` zostaje domyślnie **`false`** w `0.17.0` i `1.0.0`. Zysk (2,7–15,5×) występuje wyłącznie przy transakcjach „pisze → czeka → pisze”, natomiast gorący wiersz w domyślnym `sync=full` zwalnia 3,4–8,2× (blokada wiersza musi trzymać się do `fsync`), duże `UPDATE`-y 29–37%, a jednowątkowy `UPDATE` skompresowanego GIN ok. 20%; typowy schemat „czyta → czeka → pisze” (Hibernate) nie zyskuje nic. Do tego dochodzą zakleszczenia `40P01` i widoczność cudzych commitów po pierwszym zapisie w transakcji.

## 30b: 0.17.1 wobec 0.15.0 i 0.17.0 (30 grudnia 2026, macOS arm64)

`core/examples/bench.rs`, pełne LTO, trzy wersje na zmianę, po 5 przebiegów, mediany. 0.17.1 wobec 0.17.0: wszystko w granicach szumu. Wobec 0.15.0 (przed przelewaniem na dysk) różnią się tylko:

| Operacja | 0.15.0 | 0.17.1 | Zmiana |
|---|---:|---:|---:|
| budowa HNSW, 100 tys. × 128 (wiersze/s) | 2 284 | 17 665 | **+673%** |
| JOIN przez tablicę skrótów (wiersze/s) | 1 164 563 | 1 862 094 | **+60%** |
| `@@` przez GIN, dwa słowa | 127 916 | 169 124 | **+32%** |
| budowa indeksu GIN (dokumenty/s) | 395 253 | 286 383 | −28% (cena za ~11× mniejszy indeks, 28c) |
| `INSERT` z indeksem GIN | 76 619 | 65 377 | −15% (to samo) |
| `WITH RECURSIVE`, 300 tys. kroków, osobna pętla | 66,4 ms | 73,3 ms | −10% (30c: wynik nie mieści się w 4 MB `work_mem` i idzie do pliku tymczasowego; przy 1 GB zostaje ok. 4%) |

Skan z filtrem wyszedł w benchmarku o 15% wolniejszy, ale w osobnej pętli (12 powtórzeń × 5) jest taki sam: 103,7 i 105,6 ms.

**Cena poprawki `ORDER BY` (30a)**, JOIN 200 tys. × 200 tys. wierszy bez indeksu, najlepszy z 15 wyników, ms:

| `work_mem` | Zapytanie | 0.15.0 | 0.17.0 | 0.17.1 |
|---|---|---:|---:|---:|
| 4 MB (przelane) | `ORDER BY a.id` | 166 | 130 (zła kolejność) | 181 |
| 4 MB (przelane) | `ORDER BY a.id LIMIT 200` | 59 | 63 (złe wiersze) | 142 |
| 4 MB (przelane) | bez `ORDER BY` | 166 | 129 | 130 |
| 1 GB (w pamięci) | `ORDER BY a.id LIMIT 200` | 56 | 58 | 58 |

Przy przelaniu `LIMIT` nie przerywa złączenia wcześniej, bo kolejność jest znana dopiero po wszystkich partycjach. Pomaga indeks na kolumnie złączenia albo większe `work_mem`.

**`DISTINCT` (30c)**, 30 tys. różnych wartości w pamięci, mediana z 5 przebiegów: 0.15.0 4,25 ms, przed zmianą 4,45 ms, po zmianie 4,13 ms (jedno szukanie w zbiorze na wiersz zamiast dwóch).
Powyżej `work_mem` (100 tys. wartości) 11,1 ms w 0.15.0 i 16,0 ms teraz: to cena przelania na dysk.

## 30g: porównanie z H2 i SQLite, wolniejsze czytanie przez JDBC od 0.16.0 (30/31 grudnia 2026, macOS arm64)

Program z `jdbc/benchmark` (1 mln wierszy, Java 25.0.5.1), cztery warianty na zmianę, 5 rund, mediany, w nawiasie rozrzut, biblioteka z LTO, sumy kontrolne równe. 0.14.0 to JAR z Maven Central:

| operacja | po poprawce | 0.14.0 | H2 | SQLite |
|---|---:|---:|---:|---:|
| bulk insert, 2 indexes | 805,858/s (4%) | 812,051/s (2%) | 134,903/s (5%) | 595,872/s (2%) |
| size after load | 151 MiB | 151 MiB | 1868 MiB | 136 MiB |
| select by primary key | 757,357/s (8%) | 760,424/s (5%) | 432,040/s (50%) | 508,188/s (3%) |
| select by unique text index | 498,808/s (7%) | 494,049/s (14%) | 267,366/s (31%) | 370,557/s (2%) |
| index range, 20 rows + join | 82,096/s (1%) | 82,930/s (1%) | 1,305/s (9%) | 77,832/s (0%) |
| read all rows | 4,838,319/s (1%) | 5,181,134/s (2%) | 2,321,535/s (31%) | 2,426,005/s (9%) |
| group by, 1000 groups | 8,091,605/s (3%) | 8,296,870/s (1%) | 4,723,246/s (26%) | 2,761,482/s (10%) |
| join + group by | 6,074,818/s (1%) | 6,027,850/s (14%) | 4,853,685/s (4%) | 2,706,756/s (30%) |
| select by primary key, 8 threads | 3,070,523/s (3%) | 3,161,136/s (3%) | 1,549,119/s (6%) | 885,527/s (3%) |
| update by primary key, 1 transaction | 995,396/s (3%) | 1,016,319/s (2%) | 160,588/s (24%) | 937,232/s (3%) |
| delete by primary key, 1 transaction | 273,177/s (1%) | 277,901/s (3%) | 57,016/s (10%) | 227,059/s (3%) |
| insert, commit per row | 93,149/s (4%) | 93,779/s (2%) | 111,473/s (18%) | 22,705/s (3%) |
| insert, durable commit per row | 250/s (1%) | 250/s (1%) | – | 254/s (1%) |

Pierwszy przebieg, jeszcze przed poprawką, dał `read all rows` 4 359 618/s wobec 5 192 869/s w 0.14.0 (−16%), krótki zakres −5% i odczyty z 8 wątków −5%.

Osobna próba (te same dane, 15 powtórzeń w procesie, po 3–5 procesów na wersję, środkowe wyniki):

| Wersja | 1 mln wierszy | 20 wierszy z indeksu + JOIN | po kluczu |
|---|---:|---:|---:|
| 0.14.0 | 183 ms | 12,1 µs | 1,37 µs |
| 0.15.0 | 190 ms | 12,4 µs | 1,38 µs |
| 0.16.0 i 0.17.1 | 214 ms | 12,9 µs | 1,43 µs |
| po poprawce | 195 ms | 12,4 µs | 1,39 µs |

Przyczyna: strumieniowe BLOB-y (28d) sprawdzały i obsługiwały każdą wartość osobno (`docs/history.md`, 30g).

## Zimny i rozgrzany procesor (1 stycznia 2027, macOS arm64, kod 0.17.2 pod numerem 1.0.0)

Ten sam `Workload` co w 30g (1 mln wierszy, Java 25.0.5.1, biblioteka z LTO), krótko po restarcie MacBooka Air (bez wentylatora). „Zimny”: minuta przerwy przed każdym procesem; „rozgrzany”: zaraz potem to samo bez przerw (ok. 8 minut).
Po 5 rund na zmianę, mediany, w nawiasie rozrzut, sumy kontrolne równe:

| operacja | Jadeite zimny | Jadeite rozgrzany | H2 zimny | SQLite zimny |
|---|---:|---:|---:|---:|
| bulk insert, 2 indexes | 817,809/s (5%) | 804,547/s (6%) | 132,564/s (19%) | 608,933/s (1%) |
| size after load | 151 MiB | 151 MiB | 1874 MiB | 136 MiB |
| select by primary key | 763,460/s (2%) | 754,986/s (6%) | 503,946/s (47%) | 517,325/s (3%) |
| select by unique text index | 501,935/s (2%) | 503,339/s (4%) | 294,875/s (40%) | 377,400/s (4%) |
| index range, 20 rows + join | 83,053/s (1%) | 82,619/s (1%) | 1,326/s (8%) | 77,601/s (3%) |
| read all rows | 4,866,264/s (1%) | 4,869,247/s (2%) | 2,287,035/s (11%) | 2,472,945/s (3%) |
| group by, 1000 groups | 8,191,586/s (0%) | 8,158,155/s (2%) | 4,798,100/s (20%) | 2,797,519/s (1%) |
| join + group by | 6,159,086/s (1%) | 6,137,652/s (0%) | 5,006,446/s (4%) | 2,750,767/s (1%) |
| select by primary key, 8 threads | 3,172,218/s (4%) | 3,179,000/s (2%) | 1,561,065/s (6%) | 898,295/s (4%) |
| update by primary key, 1 transaction | 1,036,824/s (5%) | 1,031,857/s (3%) | 162,041/s (19%) | 965,559/s (1%) |
| delete by primary key, 1 transaction | 271,804/s (13%) | 274,551/s (2%) | 56,798/s (14%) | 226,662/s (2%) |
| insert, commit per row | 93,178/s (5%) | 93,260/s (2%) | 113,622/s (9%) | 23,353/s (2%) |
| insert, durable commit per row | 250/s (10%) | 250/s (1%) | – | 254/s (1%) |

Temperatura zmienia wynik Jadeite najwyżej o 2%, czyli mniej niż zwykły rozrzut. Stała pętla obliczeniowa przed każdym procesem: 61,4 ms na zimno, 62,6 ms po rozgrzaniu. Wobec 30g (po wielu godzinach pracy) wyniki na zimno są wyższe o 0–4%, więc liczby na stronie zostają.

## 31a: szybszy odczyt dużych wyników (1 stycznia 2027, macOS arm64)

`jdbc/benchmark` (1 mln wierszy, Java 25.0.5.1, LTO), trzy wersje na zmianę, 5 rund, mediany, w nawiasie rozrzut, sumy kontrolne równe; 0.17.2 i 0.14.0 to JAR-y z Maven Central:

| operacja | po zmianie | 0.17.2 | 0.14.0 |
|---|---:|---:|---:|
| bulk insert, 2 indexes | 811,012/s (2%) | 812,661/s (2%) | 813,681/s (2%) |
| select by primary key | 760,891/s (0%) | 753,032/s (2%) | 761,165/s (1%) |
| select by unique text index | 501,962/s (1%) | 505,705/s (2%) | 500,404/s (2%) |
| index range, 20 rows + join | 84,119/s (1%) | 82,281/s (1%) | 83,523/s (1%) |
| read all rows | 5,274,245/s (2%) | 4,921,499/s (2%) | 5,180,688/s (1%) |
| group by, 1000 groups | 8,511,771/s (3%) | 8,121,721/s (2%) | 8,375,199/s (1%) |
| join + group by | 6,294,692/s (3%) | 6,093,449/s (1%) | 5,390,945/s (13%) |
| select by primary key, 8 threads | 3,195,517/s (2%) | 3,162,594/s (2%) | 3,182,575/s (1%) |
| update by primary key, 1 transaction | 1,024,057/s (3%) | 1,016,960/s (2%) | 1,020,916/s (4%) |
| delete by primary key, 1 transaction | 261,625/s (1%) | 261,619/s (8%) | 263,344/s (9%) |
| insert, commit per row | 87,946/s (3%) | 89,051/s (6%) | 89,247/s (2%) |
| insert, durable commit per row | 249/s (1%) | 249/s (0%) | 249/s (1%) |

`core/examples/bench.rs` wobec 0.17.2 (5 przebiegów na zmianę): pełny skan z filtrem +14,7%, `UNION` +6,4%, `LATERAL` +5,9%, sortowanie bez indeksu +3,2%, `WITH RECURSIVE` +3,1%; na minusie `SELECT` przez indeks −2,6%, INSERT z GIN −2,3% i `EXISTS` −1,9%
(w osobnej próbie odczyt jednego wiersza przez indeks: 1321 ns wobec 1323 ns, bez różnicy); reszta w granicach ±2% albo pomiarów rozproszonych.

## 31d: nowy silnik wyrażeń regularnych (2 stycznia 2027, macOS arm64)

200 tys. wierszy, czas całego zapytania, przed → po:

| Zapytanie | przed | po |
|---|---|---|
| `~ 'mail3'` | 296 ms | 110 ms |
| `~ '^user1'` | 199 ms | 98 ms |
| `~ '(foo\|bar\|number) 3'` | 602 ms | 247 ms |
| `regexp_replace(..., 'g')` | 357 ms | 300 ms |
| `regexp_match` z dwiema grupami | 214 ms | 411 ms |

`SIMILAR TO` bez zmian. Wolniejsze `regexp_match` to cena za podział na grupy jak w PostgreSQL. `(a+)+b` na 30 literach: dawniej 54000, teraz od razu wynik.
