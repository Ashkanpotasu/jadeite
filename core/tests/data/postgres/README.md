# Wyniki z prawdziwego PostgreSQL

Test zgodności (`core/tests/postgres.rs`) wykonuje w Jadeite każde wyrażenie z plików `*.sql` w tym katalogu i porównuje wynik
z tym, co dał PostgreSQL – zapisanym obok w `*.expected`.

- `*.sql` – jedno wyrażenie SQL na linię (bez `SELECT`), puste linie i `--` pomijane. Wyrażenia piszemy my.
- `*.expected` – `wyrażenie<TAB>wynik` (tekst jak w `psql`, `\n` i `\t` jako `\\n`, `\\t`; NULL jako `<NULL>`, błąd jako
  `ERROR <SQLSTATE>`). **Nie edytować ręcznie** – liczy go zadanie CI `postgres` (`scripts/pg-expected.py`) na PostgreSQL
  zainstalowanym na maszynie GitHub Actions (baza UTF-8, `C.UTF-8`).

Po zmianie pliku `.sql`: wypchnąć zmianę, w zadaniu `postgres` pobrać artefakt `postgres-expected` do pustego katalogu
(`gh run download -n postgres-expected -D /tmp/pg-expected` – `gh` nie nadpisuje istniejących plików), skopiować stamtąd
`*.expected` do tego katalogu i zatwierdzić. Zadanie kończy się błędem, gdy zapisany
`.expected` różni się od wyniku PostgreSQL – tak wychodzi też zmiana zachowania w nowej wersji PostgreSQL.

Linia `-- timezone: Europe/Warsaw` ustawia strefę sesji dla wyrażeń poniżej, aż do następnej takiej linii (bez niej: UTC). Skrypt
przekazuje ją do `psql` przez zmienną `PGTZ`, a test w Jadeite – przez `SET TIME ZONE`. Tak samo działa `-- search_path: a, b` (ścieżka schematów) i `-- role: jd_a` (`SET ROLE`).
Role należą w PostgreSQL do całego serwera, nie do bazy, więc plik, który je tworzy, musi je na końcu usunąć.

Gdy pierwsza niepusta linia pliku to `-- mode: statements`, każda linia jest uruchamiana jako pełna instrukcja SQL
(bez dopisywania `SELECT`), w osobnej, świeżej bazie (`jd_probe` w CI, `Db::memory()` w teście). Służy to do sondowania
funkcji, procedur, bloków `DO` i wyzwalaczy (`routines.sql`, `triggers.sql`, `schemas.sql`, `plpgsql.sql`) oraz zapytań, tabel i zależności (`queries.sql`, `ddl.sql`, `dependencies.sql`).
`;; ` w linii rozdziela kilka instrukcji wykonywanych w jednej transakcji i sesji (`prepared.sql`); wyniki idą jeden pod drugim.

Linia `-- files: tsearch_data` (`ispell.sql`) znaczy, że instrukcje potrzebują plików ze słowami z katalogu `tsearch_data/`. Skrypt kopiuje je (przez `sudo`)
do katalogu PostgreSQL, a test w Jadeite tworzy wtedy bazę na dysku i kładzie je obok niej. Pliki są nasze, wymyślone do testów; nazwy zaczynają się od `jd_`,
żeby nie nadpisać plików PostgreSQL.

Sortowania `jd_ci` (bez wielkości liter), `jd_ai` (także bez akcentów) i `jd_num` (liczby w tekście według wartości) tworzy
przed uruchomieniem zadanie CI, a w Jadeite test.

`*.differences` – świadome różnice: `wyrażenie<TAB>wynik w Jadeite`, linie `#` to komentarze (każda różnica z powodem).
Test sprawdza, że wyrażenie jest w `.sql`, że Jadeite daje zapisany wynik i że ten wynik **różni się** od PostgreSQL
(różnica, która zniknęła, też jest błędem – trzeba ją usunąć z listy).

Wynik musi być za każdym razem taki sam. Nie wstawiaj więc NaN ani nieskończoności do figur w tabeli z indeksem `gist`: PostgreSQL gubi
wtedy wiersze, i to w każdym przebiegu inne.
