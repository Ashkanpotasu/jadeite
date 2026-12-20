# Projekt: funkcje i wyzwalacze (`CREATE FUNCTION`, `CREATE TRIGGER`)

Stan (19 grudnia 2026): **właściciel wybrał wariant D, czyli cały PL/pgSQL**, i zgodził się na format pliku 24. Praca idzie po kolei, kolejność kroków jest niżej; gotowe są kroki 1–4.

## O co chodzi

**Funkcja** to kawałek kodu zapisany w bazie, który wywołuje się z SQL. **Wyzwalacz** to funkcja, którą baza uruchamia sama przy zapisie do tabeli. Odpowiednik z Javy:
`@PreUpdate` z JPA, tylko że działa zawsze, także gdy ktoś zmienia dane z DBeavera.

Najczęstszy przykład:

```sql
CREATE FUNCTION set_updated_at() RETURNS trigger AS $$
BEGIN
    NEW.updated_at := now();
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER orders_updated BEFORE UPDATE ON orders
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

Inne typowe użycia: dziennik zmian (kto i co zmienił), sprawdzanie reguł, których nie wyrazi `CHECK`, oraz liczniki i kolumny liczone z innych tabel.

## Czy ktoś tego potrzebuje

- Migracja z `CREATE TRIGGER` zatrzymuje się dziś na błędzie, a obejścia po stronie bazy nie ma. Strona wymienia ten brak jako powód, by wybrać inną bazę.
- Z drugiej strony PetClinic, RealWorld, JPetStore i KZ-Stargard działają bez funkcji, a Keycloak zatrzymał się na czym innym (`pg_class`). Aplikacje z Hibernate trzymają taką logikę zwykle w Javie.

To brak ważny dla części aplikacji, a nie coś, co blokuje większość. Prawdziwej aplikacji, która na to czeka, jeszcze nie mamy.

## Najważniejszy fakt: wyzwalacz wymaga PL/pgSQL

PostgreSQL ma dwa języki, które nas dotyczą:
- **SQL**: treść funkcji to zwykłe zapytania. To umiemy prawie w całości, ale **w tym języku nie wolno napisać wyzwalacza**.
- **PL/pgSQL**: mały język programowania ze zmiennymi, `IF`, pętlami i wyjątkami. Wyzwalacze pisze się w nim niemal zawsze.

Wyzwalacze oznaczają więc napisanie interpretera języka. Wyrażenia i zapytania w jego środku policzy to, co już mamy; nowe są zmienne i sterowanie.

## Możliwości

| | Co daje | Cena |
|---|---|---|
| A. Zostawić | nic nowego, zero ryzyka | migracje z wyzwalaczami nie działają |
| B. Tylko funkcje w języku SQL | własne funkcje w zapytaniach | najmniej pracy, ale **bez wyzwalaczy**, czyli bez tego, po co się zwykle sięga |
| **C. Wyzwalacze i podstawowy PL/pgSQL** (zalecane, jeśli robimy) | typowe wyzwalacze i funkcje działają jak w PostgreSQL | duży temat na osobną wersję; nowy format pliku; nowe miejsca, w których zapis może się zachować inaczej niż w PostgreSQL |
| D. Cały PL/pgSQL | także procedury z `COMMIT`, kursory, dynamiczny SQL | dużo więcej pracy dla rzadkich użyć; można dojść tu później z C |

Odrzucone: **wyzwalacze jako klasy Javy**, jak w H2. Ta sama migracja nie zadziałałaby na PostgreSQL, a DBeaver i program w Ruście nie mają klas aplikacji.

## Co dokładnie obejmuje C

**Wyzwalacze:** `BEFORE` i `AFTER`, `INSERT`/`UPDATE [OF kolumny]`/`DELETE`, `FOR EACH ROW` i `STATEMENT`, `WHEN (...)`, argumenty, `CREATE OR REPLACE`, `DROP`. Kilka wyzwalaczy działa
w kolejności nazw. Kaskady kluczy obcych też je uruchamiają. Wszystko jak w PostgreSQL.

**PL/pgSQL:** `DECLARE`, przypisania, `IF`, `CASE`, pętle (`LOOP`, `WHILE`, `FOR` po liczbach i po zapytaniu), `RETURN`, `RAISE`, `PERFORM`, `SELECT ... INTO`, `FOUND`, zmiany danych,
`NEW`, `OLD` i zmienne `TG_*`.

**Funkcje:** w obu językach, zwracające jedną wartość, do użycia w zapytaniach.

**Nie na początek** (czytelny błąd `0A000` już przy `CREATE`, więc migracja zatrzyma się od razu, a nie w środku nocy przy pierwszym zapisie):
- bloki `EXCEPTION`: każdy to ukryty savepoint, a u nas savepoint wypycha zmienione strony do WAL, więc w pętli byłyby drogie;
- `EXECUTE` (dynamiczny SQL), kursory, `DO`, procedury i `CALL`;
- funkcje zwracające wiele wierszy;
- `INSTEAD OF`, `CONSTRAINT TRIGGER`, wyzwalacze na `TRUNCATE` i tabele przejściowe (`REFERENCING`).

## Główne trudności

1. **Co widzi wyzwalacz.** W PostgreSQL wyzwalacz `BEFORE ... FOR EACH ROW` widzi wiersze zmienione wcześniej przez tę samą instrukcję. U nas UPDATE i DELETE najpierw zbierają wszystkie wiersze,
   a potem je zapisują. Tabela z takim wyzwalaczem potrzebuje osobnej drogi, wiersz po wierszu. `AFTER` jest łatwiejszy: działa na końcu instrukcji, gdzie mamy już kaskady kluczy obcych.
2. **Szybkie drogi zapisu.** UPDATE w zapisanym wierszu (`patch_rows`), zapamiętane plany zmian, wsad JDBC, `DELETE` bez `WHERE`, `MERGE` i `ON CONFLICT`: każda musi uruchomić wyzwalacze
   albo ustąpić zwykłej. Pominięcie jednej oznacza wyzwalacz, który czasem po cichu nie działa. Pilnować ma tego test losowy: ten sam zapis wszystkimi drogami, ten sam dziennik zmian.
3. **`SELECT`, który pisze.** `SELECT dodaj_zamowienie(...)` zmienia dane, a dziś o tym, czy instrukcja potrzebuje pisarza, decyduje sam jej tekst. Trzeba będzie zajrzeć do opisu funkcji. Bez tego
   funkcja pisząca dostałaby błąd w zwykłym SELECT.
4. **`NEW` i `OLD` jako całe wiersze.** Dziennik zmian często pisze `to_jsonb(NEW)` albo `OLD.*`, a typu „wiersz” nie mamy. W C dostaną go tylko zmienne w PL/pgSQL, nie kolumny i wyniki zapytań.
5. **Wyzwalacz, który uruchamia sam siebie.** Przepełnienie stosu w kodzie natywnym zamyka cały proces Javy. Potrzebny jest limit głębokości (błąd `54001`) i nowy przypadek w teście stosu.
6. **Pętla bez końca** musi dać się przerwać przez `cancel()` i `setQueryTimeout`, jak każde zapytanie.
7. **Narzędzia.** Silnik nie czyta jeszcze napisów `$$ ... $$`, a nasza wtyczka Flyway dzieli skrypt na każdym średniku, także w treści funkcji. Trzeba poprawić oba, a Liquibase i skrypty
   `schema.sql` ze Springa sprawdzić.

**Wydajność:** tabela bez wyzwalaczy płaci jedno sprawdzenie na instrukcję. Trzeba to potwierdzić pomiarem. Zapis do tabeli z wyzwalaczem będzie wolniejszy, bo na każdy wiersz działa interpreter.

**Format pliku:** nowe wpisy w katalogu (funkcje i wyzwalacze), czyli format 24. Starsze pliki otwierają się bez konwersji, ale pliku z formatem 24 nie otworzy 0.8.0 ani wcześniejsza wersja.

**Publiczne API:** bez zmian w Ruście i sterowniku. Dochodzą `information_schema.triggers` i `routines` oraz wyniki w `DatabaseMetaData`.

## Kolejność prac (dla D, obowiązująca)

1. ✅ **21c** Napisy `$$`, funkcje w języku SQL zwracające jedną wartość, zapis w katalogu (format 24), `DROP FUNCTION`, podział skryptów w Flyway.
2. ✅ **21d** Interpreter PL/pgSQL dla funkcji, które tylko liczą i czytają: zmienne, `IF`, `CASE`, pętle, `RETURN`, `RAISE`, `SELECT INTO`. Głębsza rekurencja (dziś 30–40 poziomów)
   jest w kroku 21i.
3. ✅ **21e** Wyzwalacze `BEFORE ... FOR EACH ROW`, w tym przykład z początku.
4. ✅ **21f** Zmiany danych w funkcjach (`SELECT`, który pisze), wyzwalacze `AFTER` i `STATEMENT`, kaskady, limit głębokości.
5. ✅ **21g** Bloki `EXCEPTION`, `EXECUTE`, kursory, `DO`, procedury i `CALL` (także z `COMMIT`).
6. ✅ **21h**, w trzech częściach:
   - ✅ **21h1** funkcje zwracające wiele wierszy (`SETOF`, `TABLE`, wiersz tabeli), `OUT`, `DEFAULT`, `VARIADIC`, argumenty z nazwą;
   - ✅ **21h2** funkcje w `CHECK`, `DEFAULT`, `USING` i indeksach;
   - ✅ **21h3** wyzwalacze `INSTEAD OF`, odkładane (`CONSTRAINT TRIGGER`), `TRUNCATE`, tabele przejściowe (`REFERENCING`).
7. **21i** Test losowy wszystkich dróg zapisu, sonda zgodności z prawdziwym PostgreSQL w CI, metadane JDBC, pomiar wydajności, komunikaty `RAISE NOTICE`/`WARNING` jako `SQLWarning` i miejsce błędu w funkcji.
   Także **głębsza rekurencja**: **mierzenie prawdziwego stosu wątku** (decyzja właściciela, 20 grudnia 2026). Zamiast stałego limitu 256 KiB baza sprawdza, ile stosu naprawdę zostało, i przerywa z `54001`,
   zanim się skończy.
   - Bez nowej zależności, ale osobny kod z `unsafe` dla Linuksa (glibc i musl), macOS i Windowsa. Gdy systemu nie da się zapytać, zostaje dzisiejszy stały limit.
   - Głębokość zależy od `-Xss` (szacunek: 50–60 poziomów przy 1 MiB, ok. 180 przy 2 MiB; dziś ok. 30). Chroni też wątki ze stosem mniejszym niż zakładane dziś 256 KiB.
   - Do zrobienia razem z tym: test na wątkach z małym i dużym stosem (Rust i Java), poprawka `deepest_inputs_fit_on_a_small_stack`, opis limitu i `-Xss` na stronie.
   - Odrzucona na teraz: biblioteka `stacker`, która dokłada stos w trakcie. Daje największą głębokość, ale to nowa zależność z asemblerem na 8 platformach i podmiana stosu w wątku Javy, a limit i tak
     byłby potrzebny. Głęboka rekurencja w funkcjach jest rzadka (drzewa czyta się przez `WITH RECURSIVE`). Można do niej wrócić później, bo żadna z opcji nie zmienia formatu pliku ani API.

   Robimy to na końcu, bo kroki 21e–21h zmieniały zużycie stosu.

Czego jeszcze nie ma, daje `0A000` już przy `CREATE`. Wydajemy dopiero po kroku 7.

## Kolejność prac z propozycji (dla C, nieaktualna)

1. Napisy `$$`, funkcje w języku SQL, zapis w katalogu, `DROP FUNCTION`, podział skryptów w Flyway.
2. Interpreter PL/pgSQL dla funkcji, które tylko liczą i czytają.
3. Wyzwalacze `BEFORE ... FOR EACH ROW`, w tym przykład z początku.
4. Wyzwalacze `AFTER` i `STATEMENT`, zmiany danych w funkcjach, kaskady, limit głębokości.
5. Test losowy wszystkich dróg zapisu, sonda zgodności z prawdziwym PostgreSQL w CI, metadane, pomiar wydajności.

Po każdym kroku baza działa. Kroki 1–3 wystarczą na przykład z początku, ale wydawać lepiej całość: po samym kroku 3 nie ma dziennika zmian, czyli drugiego najczęstszego użycia.

## Zalecenie z propozycji (właściciel wybrał D)

**Wariant C w wersji 0.9.0**, razem z gotowymi już `BACKUP TO` i Spring Bootem bez klasy sterownika. Wydanie 0.9.0 i tak nie wychodzi od razu po 0.8.0 (decyzja właściciela, 19 grudnia 2026;
liczba wydań w miesiącu jest ograniczona), więc jest czas na większy temat. Wydajemy dopiero po kroku 5: format 24 trafia wtedy do użytkowników raz, w postaci sprawdzonej całością.

Gdyby trzeba było wydać wcześniej pilną poprawkę, wyszłaby jako 0.8.1 z osobnego brancha, bez niedokończonych wyzwalaczy.

Decyzja właściciela (19 grudnia 2026): wariant D i zgoda na format 24.
