# Projekt: blokady pojedynczych wierszy (`SELECT ... FOR UPDATE`)

Stan: **zrobione w 0.7.0 (krok 19f)** – właściciel wybrał wariant B (17 grudnia 2026). Kod: `core/src/rowlock.rs`, testy: `core/tests/row_locks.rs`.
Z `concurrentWrites=true` (0.13.0, 25d) działa to szerzej, bez osłony `GRACE`: [`writers.md`](writers.md), „Jak zostało zrobione B”.
Opis działania poniżej jest opisem stanu sprzed zmiany i propozycji; szczegóły wykonania – na końcu.

## Dziś

W bazie pisze jedna transakcja naraz, jakby był jeden długopis. `FOR UPDATE` bierze ten długopis i trzyma do `commit`. Wyniki są poprawne, ale:
- transakcja, która tylko trzyma blokadę (np. migracji), zatrzymuje wszystkie zapisy w bazie;
- gdy ta sama aplikacja trzyma blokadę na jednym połączeniu, a pisze na drugim, czeka sama na siebie aż do `busyTimeout`;
- `SKIP LOCKED` czeka zamiast pomijać, więc kolejkę zadań obsługuje naraz jeden pracownik.

## Propozycja

Długopis zostaje jeden. Dochodzi lista zajętych wierszy w pamięci, jak kartki „zajęte” na pojedynczych teczkach.

1. `FOR UPDATE` bierze długopis tylko na chwilę: czyta najnowszy stan, wpisuje wiersze na listę i oddaje długopis. Blokady znikają przy `commit`, `rollback`
   i powrocie do savepointu sprzed nich. W tej chwili nikt nie pisze, więc nie trzeba drugi raz sprawdzać, czy wiersz się nie zmienił.
2. Wiersz zajęty przez kogoś innego: czekamy na koniec tamtej transakcji, `NOWAIT` daje od razu 55P03, `SKIP LOCKED` pomija wiersz.
3. UPDATE, DELETE, MERGE, `ON CONFLICT`, kaskady i sprawdzanie kluczy obcych pytają listę o każdy wiersz (pusta lista = jedno sprawdzenie licznika). TRUNCATE i zmiany
   schematu czekają na wszystkie blokady tabeli. Cztery siły blokad są zgodne ze sobą tak jak w PostgreSQL.
4. Transakcje czekające na siebie w kółko: jedna dostaje 40P01, jak w PostgreSQL.
5. Ponad 10 000 zablokowanych wierszy w jednej transakcji: zachowanie jak dziś, czyli trzymanie długopisu (ochrona pamięci).

Format pliku i publiczne API bez zmian. Zmiana dotyczy JDBC w READ COMMITTED (domyślne w Springu). SERIALIZABLE i `db.begin()` w Ruście trzymają długopis od początku, jak dziś.

## Główne ryzyko: zakleszczenia, których PostgreSQL nie ma

1. Transakcja A blokuje wiersz 5 przez `FOR UPDATE`.
2. Transakcja B zmienia wiersz 1 (ma długopis), a potem chce zmienić wiersz 5, więc czeka na A.
3. A chce zapisać wiersz 5, więc potrzebuje długopisu, który ma B.

W PostgreSQL A po prostu zapisze, bo pisać może wielu naraz. U nas jedna z nich musiałaby dostać błąd 40P01, choć dziś B spokojnie czeka na początku. To zwykły układ (zablokuj stan
magazynu, zmień go), więc błędy pojawiłyby się w działających aplikacjach.

Osłona: **przez pierwszą sekundę blokada wiersza działa jak dziś**, czyli transakcja bez własnych blokad, która chce zacząć pisać, czeka na koniec tamtej. Dopiero blokada trzymana
dłużej przestaje zatrzymywać resztę bazy. Krótkie transakcje zachowują się więc jak teraz, a fałszywe zakleszczenie jest możliwe przy blokadach dłuższych niż sekunda oraz między transakcjami,
które same trzymają blokady wierszy. Koszt: pierwszy zapis obok długiej blokady czeka do sekundy.

## Możliwości

| | Co daje | Cena |
|---|---|---|
| A. Zostawić | nic nowego, zero ryzyka | długa blokada nadal zatrzymuje zapisy, kolejka ma jednego pracownika |
| **B. Lista zajętych wierszy z sekundą osłony** (zalecane) | długie blokady nie zatrzymują bazy, prawdziwe `SKIP LOCKED` i `NOWAIT` | rzadkie 40P01, nowa wspólna struktura do utrzymania |
| C. Wielu piszących naraz | pełne zachowanie PostgreSQL | przebudowa zapisu, WAL i drzew; odejście od modelu A z fazy 4 |

Żadna z nich nie uruchomi sama Keycloaka: on na sztywno wybiera klasę Liquibase dla PostgreSQL i pyta `pg_class`.

## Kolejność prac (dla B)

1. Lista blokad z testem losowym wobec prostego modelu. 2. `FOR UPDATE` i sprawdzanie przy zapisach. 3. `SKIP LOCKED`, `NOWAIT`, wykrywanie zakleszczeń, savepointy. 4. Test wielowątkowy
(stan kont i kolejka zadań bez zgubionych i podwójnych zmian) i pomiar wydajności zapisów bez blokad.

## Jak to zostało zrobione (19f)

- `Session::lock_rows` (ukryte, woła je `ffi/src/conn.rs` w READ COMMITTED bez autocommit): bierze pisarza bez osłony, wykonuje SELECT z `rowlock::enter`, blokady trafiają
  do bloku transakcji sesji (`settings::Block`: właściciel = numer bloku), pisarz wraca od razu. Blokady znikają z blokiem (`close_block`, `Drop`) albo przy powrocie do
  savepointu (`SettingsMark` pamięta ich liczbę).
- Blokada zapada w `Query::next` przed OFFSET i LIMIT (jak węzeł `LockRows` w PostgreSQL), z klucza głównego tabeli (`plan::LockPlan`). Czego nie da się nazwać kluczem
  (tabela bez klucza głównego, widok, podzapytanie, widok zmaterializowany) albo ponad `MAX_ROWS` wierszy – „cała baza” jak dawniej (`rowlock::whole`): `lock_rows` zwraca
  `None` i połączenie bierze pisarza do końca transakcji.
- Zapisy: `rowlock::write` w `delete_rows`, `update_rows` (zmiana kolumny klucza głównego albo unikalnego = `Update`, inaczej `NoKeyUpdate`), `update_one_row`;
  klucz obcy (`foreign::settle`) = `KeyShare` na wierszu rodzica; `TRUNCATE`, `DROP`/`ALTER TABLE` i `DELETE` bez `WHERE` = `rowlock::table` (czeka na wszystkie blokady tabeli).
  **Nowa droga zapisu wierszy musi wołać `rowlock::write`.** Gdy nikt nic nie blokuje, to jedno sprawdzenie licznika.
- Instrukcja, której transakcja niczego jeszcze nie zmieniła, nie czeka z pisarzem w ręku: błąd z numerem właściciela (`RETRY`), oddanie pisarza, `wait_owner`, ponowne wykonanie
  (`Db::autocommit`, `Transaction::sql`, `Session::lock_rows`). Inaczej czeka z pisarzem, a graf oczekiwań (właściciel → właściciel, właściciel → posiadacz pisarza) wykrywa 40P01.
- Osłona `GRACE` = 1 s (`Locks::grace` w `Db::writer`): pisarz bez własnych blokad czeka na właścicieli blokad młodszych niż sekunda.
- Autocommit `FOR UPDATE NOWAIT` czeka teraz na pisarza tylko zero sekund i daje 55P03 z dawnym tekstem, gdy ktoś pisze; trafienie na zablokowany wiersz – `could not obtain lock
  on row in relation "t"` jak w PostgreSQL.
