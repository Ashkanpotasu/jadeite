# Projekt: kilku piszących naraz

Stan: **A zrobione w 0.11.0** (krok 23i), **B zrobione w 0.13.0** (krok 25d, decyzja właściciela z 25 grudnia 2026) za przełącznikiem `concurrentWrites=true`, domyślnie wyłączonym — **decyzja dla `1.0.0` (krok 29b, 29 grudnia 2026): domyślne zostaje `false`**. C jest poza planem.
Opis poniżej pokazuje stan sprzed zmian i liczby z prób; wykonanie i końcowe wyniki – na końcu.

## Dziś

W bazie pisze jedna transakcja naraz, jakby był jeden długopis. Czytać może dowolnie wielu, bez czekania.

- Transakcja JDBC bierze długopis przy pierwszej zmianie danych i oddaje go przy `commit`. Samo czytanie go nie potrzebuje.
- Czekanie na dysk (fsync, na Macu ok. 4 ms) odbywa się już po oddaniu długopisu, więc kilka commitów może skorzystać z jednego fsync.
- Kto nie doczeka się długopisu przez `busyTimeout` (domyślnie 10 s), dostaje błąd 55P03.

## Kiedy jeden długopis naprawdę ogranicza

Pomiar: JDBC, 100 tys. wierszy, MacBook z M5, mediana z 3 rund (pełne liczby w [`benchmarks.md`](benchmarks.md), sekcja 23i). H2 ma prawdziwych kilku piszących, więc pokazuje,
ile to może dać. H2 nie czeka na dysk, dlatego porównujemy ją z Jadeite bez czekania na dysk (`sync=normal`). Liczby to transakcje na sekundę.

| Co robi transakcja | Wątki | Jadeite | H2 | Wniosek |
|---|---:|---:|---:|---|
| jeden `UPDATE`, od razu commit | 1 → 8 | 128 tys. → 101 tys. | 414 tys. → 487 tys. | H2 z ośmiu wątków zyskuje tylko 18% |
| `UPDATE` 1000 wierszy | 1 → 8 | 3 740 → 3 820 | 1 680 → 1 480 | kilku piszących nic nie daje |
| czyta, **czeka 1 ms**, potem pisze | 16 | 8 800 | 10 500 | prawie bez różnicy |
| pisze, **czeka 1 ms**, pisze jeszcze raz | 1 → 16 | 620 → 620 | 640 → 10 700 | **tu jeden długopis ogranicza: 17×** |
| pisze, **czeka 10 ms**, pisze jeszcze raz | 16 | 73 | 1 180 | jak wyżej: 16× |
| wszyscy zmieniają ten sam wiersz, 1 ms czekania | 1 → 16 | 750 → 750 | 770 → 790 | nic nie pomoże, w żadnej bazie |

Czyli problemem nie jest samo pisanie, bo ono trwa mikrosekundy. Problemem jest **trzymanie długopisu, gdy transakcja robi coś innego**: liczy w Javie, woła inną usługę,
czeka na sieć (tryb serwerowy). Wtedy cała baza robi najwyżej `1 / czas trzymania` transakcji na sekundę.

Jak często tak jest w Springu z Hibernate? Hibernate zwykle wysyła zmiany dopiero przy commicie, więc trzyma długopis krótko (wiersz „czyta, czeka, pisze”).
Wyjątki: `GenerationType.IDENTITY` (`INSERT` idzie od razu przy `persist()`), `flush()` albo zapytanie w środku metody, `JdbcTemplate` i MyBatis (każda zmiana idzie od razu).

## Co wyszło przy okazji: dziś tracimy też w trybie trwałym

To nie wymaga kilku piszących.

1. **Wydłużanie dziennika (WAL) czeka na dysk.** Na Macu dopisanie na końcu pliku stoi, dopóki trwa fsync tego pliku (2,7 ms), a zapis w miejscu już zarezerwowanym trwa 0,02 ms.
   Nasz WAL zawsze rośnie na końcu, więc następny commit czeka z długopisem w ręku.
2. **Autobus odjeżdża w połowie pusty.** Commit, który przyjdzie w trakcie fsync, czeka na następny. Zanim ten ruszy, warto poczekać chwilę (najwyżej 0,4 ms) na resztę pasażerów.
3. **Kolejka nie jest sprawiedliwa.** Wątek, który właśnie oddał długopis, zwykle bierze go znowu. Przy 16 wątkach i trzymaniu przez 1,6 ms co setna transakcja czeka ponad 0,3–0,8 s.

Próba z poprawkami 1 i 2 (tryb trwały, transakcje na sekundę):

| Co robi transakcja | Wątki | dziś | po 1 i 2 |
|---|---:|---:|---:|
| jeden `UPDATE` | 1 | 251 | 250 |
| | 2 | 253 | 494 |
| | 8 | 967 | 1 614 |
| | 32 | 1 060 | 2 784 |
| pisze, czeka 1 ms, pisze | 16 | 250 | 559 |
| czyta, czeka 1 ms, pisze | 16 | 775 | 1 897 |
| `UPDATE` 1000 wierszy | 8 | 282 | 953 |

Sprawiedliwa kolejka (poprawka 3) nie jest jeszcze rozwiązana. W próbie skróciła najgorsze czekanie z 510 do ok. 30 ms, ale przy krótkich zapisach bez czekania na dysk zbiła wynik ze
100 tys. do 44 tys. na sekundę. Wersja z progiem 2 ms działa dobrze przy 8 wątkach, a przy 32 spada do 3 tys. Potrzebne jest przekazanie długopisu do ręki jednemu czekającemu i nowy pomiar.
Jeśli nadal będzie szkodzić, zostawiamy kolejkę, jaka jest.

## Warianty

### A. Jeden długopis, bez strat (wybrane)

Poprawki 1 i 2, a 3 tylko wtedy, gdy pomiar pokaże, że nie szkodzi.

- **Zysk:** 2–3 razy więcej trwałych commitów przy wielu wątkach. Jeden wątek bez zmian.
- **Czego nie da:** transakcja, która pisze i czeka, nadal zatrzymuje innych.
- **Koszt i ryzyko:** małe. Format i API bez zmian. Plik `-wal` będzie na dysku trochę większy (zapas 4–32 MiB, znika po checkpoincie). Odtwarzanie po awarii i tak kończy na pierwszej złej ramce,
  a testy awarii sprawdzą to przy każdym zapisie. Do sprawdzenia: w trybie bez czekania na dysk próba wyszła 3–30% wolniejsza przy bardzo rozrzuconych wynikach; ma nie być wolniejsza.

### B. Prywatny brudnopis (zrobione w 0.13.0, za przełącznikiem)

Działa jak gałąź w Gicie z `git rebase` na końcu.

1. Transakcja pisze we własnym brudnopisie i zapisuje listę swoich zmian wierszy. Długopisu nie bierze.
2. Zmieniane wiersze trafiają na listę zajętych, tę samą, której używa `FOR UPDATE`. Kto chce zmienić ten sam wiersz, czeka na koniec tamtej transakcji, jak w PostgreSQL.
3. Gdy ktoś inny zdążył zatwierdzić zmiany, brudnopis jest przenoszony na najnowszy stan przed następną instrukcją i przed commitem.
4. Długopis jest potrzebny tylko na czas commitu. Gdy nikt inny nic nie zatwierdził, strony z brudnopisu są brane wprost, więc jeden użytkownik nie powinien stracić.

- **Zysk:** do kilkunastu razy więcej transakcji, które piszą i czekają. Górną granicę pokazuje dziś „czyta, czeka, pisze”: 8 800 zamiast 620. Znika też sekunda osłony przy blokadach wierszy
  i fałszywe zakleszczenia z [`row-locks.md`](row-locks.md).
- **Czego nie da:** szybszego zapisu, który nie czeka, ani zmian jednego gorącego wiersza.
- **Koszt i ryzyko:** duże, ale format pliku, WAL i odporność na awarie zostają. Najtrudniejsze miejsca:
  - `UNIQUE`: drugi `INSERT` z tą samą wartością musi poczekać na pierwszy, więc blokowane są też wartości, nie tylko wiersze;
  - klucze obce, odłożone ograniczenia i savepointy muszą przeżyć przeniesienie brudnopisu;
  - tabele bez klucza głównego (ukryte numery wierszy trzeba nadać od nowa) i indeksy wektorowe;
  - duże transakcje, zmiany schematu, `TRUNCATE` i `VACUUM` biorą długopis od razu, jak dziś.
- **Zmieni się zachowanie aplikacji** (na takie jak w PostgreSQL):
  - dwie transakcje zmieniające te same wiersze w odwrotnej kolejności mogą dostać 40P01 (zakleszczenie), czego dziś nie ma;
  - po własnym zapisie transakcja zobaczy w następnej instrukcji zmiany zatwierdzone w tym czasie przez innych. Dziś od pierwszego zapisu do commitu świat dla niej stoi.

  Dlatego warto dać przełącznik, a o domyślnym ustawieniu zdecydować po próbach z prawdziwymi aplikacjami.

### C. Prawdziwi piszący naraz, jak w środku PostgreSQL (niezalecane)

Każdy wiersz ma wersje, a każda strona własną blokadę. To nowy format pliku, nowy WAL, sprzątanie starych wersji w tle i wszystkie testy awarii od początku.
Ponad B daje tylko równoległe użycie procesora przy samym pisaniu, a pomiar H2 pokazuje, że to mało: 18% albo strata. Byłoby to też kopiowanie wnętrza PostgreSQL, czego nie robimy.

### Porównanie

| | Trwałe commity z wielu wątków | Transakcje, które piszą i czekają | Format pliku | Ryzyko |
|---|---|---|---|---|
| Zostawić | jak dziś | jak dziś | bez zmian | żadne |
| **A** | **2–3× więcej** | 2× więcej tylko w trybie trwałym i przy krótkim czekaniu (1 ms; przy 10 ms bez zmian) | bez zmian | małe |
| **A + B** | 2–3× więcej | **do kilkunastu razy więcej** | bez zmian | duże |
| C | jak A | jak B | nowy | bardzo duże |

## Czego nie zmierzono

- **Linux i Windows.** Lokalnie jest tylko Mac. Punkt 1 (wydłużanie pliku) zależy od systemu plików i może tam dać mniej albo nic. Trzeba to zmierzyć w CI przy wariancie A.
- **Sam wariant B.** Jego zysk to szacunek z podobnego obciążenia, a nie pomiar gotowego kodu.
- **Dyski serwerowe**, na których fsync trwa dużo krócej niż 4 ms. Tam zysk z A będzie mniejszy.

## Kolejność prac

**A:** 1. Rezerwowanie miejsca w WAL i testy awarii. 2. Krótkie czekanie na innych przed fsync. 3. Próba sprawiedliwej kolejki. 4. Pomiar na Macu i w CI na Linuksie i Windowsie.

**B:** 1. Lista zmian wierszy i jej przenoszenie na nowy stan, z testem losowym wobec prostego modelu. 2. Blokady wierszy i wartości `UNIQUE`. 3. Klucze obce, odłożone ograniczenia, savepointy.
4. Powrót do długopisu tam, gdzie brudnopis nie działa. 5. Testy deterministyczne z wielu wątków i porównanie zachowania z prawdziwym PostgreSQL. 6. Próby z prawdziwymi aplikacjami i pomiar.

## Jak zostało zrobione A (23i)

- **Zapas w WAL** (`WalWriter::reserve`): 4–32 MiB zer za ostatnią ramką, tylko dla commitów czekających na dysk i tylko w pliku (nie w bazie w pamięci). Znika przy czyszczeniu WAL-a.
  Odtwarzanie kończy na zerach, bo sól ramki nigdy nie jest zerem.
- **Czekanie na innych przed fsync** (`Pager::gather`): tylko gdy przy poprzednim fsync było więcej commitów niż teraz, najwyżej dziesiąta część czasu ostatniego fsync i 0,4 ms. Jeden wątek nigdy nie czeka,
  a na bardzo szybkim dysku (fsync poniżej 0,5 ms) nie czeka nikt.
- **Kolejka** (`WriterSlot`, `Pager::release`): każdy czekający ma własny „dzwonek”. Kto czeka ponad 2 ms, dostaje długopis do ręki, ale takie przekazanie zdarza się najwyżej raz na 1 ms. Próby bez tego drugiego
  ograniczenia dławiły krótkie zapisy, bo przy każdym przekazaniu nikt nie pisał, dopóki wątek się nie obudził.

Wynik (transakcje/s; p99 = na tyle czeka najwolniejszy 1%):

| Transakcja | Wątki | przed | po |
|---|---:|---:|---:|
| `UPDATE`, trwały | 1 | 251 | 250 |
| | 2 | 253 | 499 |
| | 8 | 945 | 1 496 |
| | 32 | 1 031 | 2 699 |
| pisze, czeka 1 ms, pisze; trwały | 16 | 249 | 636 |
| `UPDATE` 1000 wierszy, trwały | 8 | 250 | 956 |
| `UPDATE`, bez czekania na dysk | 8 | 102 343 | 105 003 |
| pisze, czeka 1 ms, pisze; bez czekania na dysk | 16 | 716 (p99 606 ms) | 704 (p99 45 ms) |

Linux i Windows (maszyny GitHuba, workflow `commits`, wobec 0.10.0): liczba trwałych commitów bez zmian w granicach szumu (8 wątków: Linux ok. 12 000 → 12 700/s, Windows ok. 5 600/s), bo ich dyski robią fsync w ułamku milisekundy i nie wstrzymują wydłużania pliku.
Zyskuje za to kolejka: gdy 32 wątki trzymają pisarza po 1 ms, p99 czekania spada z ok. 2 s do 35 ms (Linux) i 57 ms (Windows). Pełne liczby: `benchmarks.md`, sekcja 23j.

## Jak zostało zrobione B (25d)

Włącza je `;concurrentWrites=true` w adresie JDBC albo `Options::concurrent_writes` i `Session::begin_concurrent()` w Ruście. Dotyczy całej bazy i transakcji READ COMMITTED; decyduje pierwsze połączenie.

- **Długopis tylko na czas instrukcji i commitu.** Inaczej niż w propozycji: tam transakcja miała go brać dopiero przy commicie. Instrukcja trwa mikrosekundy, a problemem było trzymanie długopisu **między** instrukcjami. Dzięki temu
  każda instrukcja widzi najnowszy stan i może od razu sprawdzić blokady, powtórzone klucze i klucze obce, a wykonanie SQL nie ma drugiej wersji.
- **Przeniesienie brudnopisu** (`WriteView::resume`). Gdy w przerwie nikt niczego nie zatwierdził, nic nie trzeba robić. Gdy ktoś zatwierdził, ale zmienił inne strony, brudnopis zostaje, jaki jest. Gdy zmienił te same strony, transakcja
  nanosi listę swoich zmian na nowy stan (`draft::Log`: drzewo, klucz, wartość, więc są w niej także indeksy, kaskady i skutki wyzwalaczy).
- **Blokady do końca transakcji**: zmienionych wierszy, wstawionych kluczy i wartości `UNIQUE` oraz `EXCLUDE`. Drugi `INSERT` tej samej wartości czeka na pierwszy. Kto trafi na zajęty wiersz, cofa instrukcję, oddaje długopis, czeka i wykonuje ją od nowa.
  Zakleszczenie daje 40P01.
- **Kto potrzebuje bazy dla siebie**: zmiany schematu, `TRUNCATE`, `VACUUM`, indeksy wektorowe, SERIALIZABLE, skrypty, `db.begin()`, `put`/`delete` i transakcja z ogromną liczbą zmian (16 MiB listy, 10 000 blokad, 100 000 zmian nanoszonych od nowa). Czekają, aż transakcje, które już coś zmieniły,
  się skończą. Samo `FOR UPDATE` nikogo tu nie zatrzymuje.
- **Format pliku i WAL bez zmian**: brudnopis nie zostawia śladu w pliku, dopóki nie ma commitu.

Wynik (JDBC, 100 tys. wierszy, mediana z 3 rund po 0,7 s, transakcje/s):

| Transakcja | Wątki | normal, wyłączone | normal, włączone | trwały, wyłączone | trwały, włączone |
|---|---:|---:|---:|---:|---:|
| pisze, czeka 1 ms, pisze | 1 | 633 | 634 | 184 | 184 |
| | 16 | 628 | **9 279** | 592 | **1 897** |
| pisze, czeka 10 ms, pisze | 16 | 73 | **1 147** | 70 | **810** |
| czyta, czeka 1 ms, pisze | 16 | 9 971 | 9 933 | 1 901 | 1 902 |
| jeden `UPDATE` | 1 | 115 563 | 109 912 | 250 | 250 |
| | 16 | 100 517 | 94 176 | 1 975 | 2 131 |
| wszyscy zmieniają ten sam wiersz, 1 ms | 16 | 632 | 615 | 614 | **190** |
| `UPDATE` 1000 wierszy | 1 | 4 561 | 2 774 | – | – |
| | 16 | 4 422 | 3 094 | – | – |

**Dlaczego domyślnie wyłączone (potwierdzone dla `1.0.0`, krok 29b, 29 grudnia 2026).** Pełne pomiary na `0.17.0`: [`benchmarks.md`](benchmarks.md), sekcja `29b`. Zysk (2,7–15,5×) mają tylko transakcje, które piszą i czekają; typowy przepływ „czyta → czeka → pisze” (Hibernate) nie zyskuje nic. Duże `UPDATE`-y są o 29–37% wolniejsze (blokada i wpis na liście dla każdego wiersza), jednowątkowy `UPDATE` ze skompresowanym indeksem GIN (`0.16.0`) o ok. 20%, a jeden gorący wiersz w trybie trwałym (`sync=full`) jest **3,4–8,2× wolniejszy** (221 vs 741 tx/s przy 1 ms i 273 vs 2 226 tx/s przy 0 ms): następny pisarz może go zmienić dopiero, gdy commit poprzedniego jest na dysku.
Wcześniejsze oddanie blokady gubiło zmiany, co wykrył test. Dochodzą też różnice w zachowaniu opisane w wariancie B (`40P01`, widoczne cudze commity po własnym zapisie) oraz większa złożoność ścieżki brudnopisu. Dlatego `concurrentWrites=true` zostaje jako świadomy wybór (opt-in) dla wielowątkowych aplikacji typu „pisze → czeka → pisze”.
