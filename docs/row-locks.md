# Projekt: blokady pojedynczych wierszy (`SELECT ... FOR UPDATE`)

Stan: **propozycja, czeka na decyzję właściciela** (17 grudnia 2026). Nic z tego nie jest w kodzie.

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
