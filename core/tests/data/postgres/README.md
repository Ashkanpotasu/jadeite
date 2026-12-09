# Wyniki z prawdziwego PostgreSQL

Test zgodności (`core/tests/postgres.rs`) wykonuje w Jadeite każde wyrażenie z plików `*.sql` w tym katalogu i porównuje wynik
z tym, co dał PostgreSQL – zapisanym obok w `*.expected`.

- `*.sql` – jedno wyrażenie SQL na linię (bez `SELECT`), puste linie i `--` pomijane. Wyrażenia piszemy my.
- `*.expected` – `wyrażenie<TAB>wynik` (tekst jak w `psql`, `\n` i `\t` jako `\\n`, `\\t`; NULL jako `<NULL>`, błąd jako
  `ERROR <SQLSTATE>`). **Nie edytować ręcznie** – liczy go zadanie CI `postgres` (`scripts/pg-expected.py`) na PostgreSQL
  zainstalowanym na maszynie GitHub Actions (baza UTF-8, `C.UTF-8`).

Po zmianie pliku `.sql`: wypchnąć zmianę, w zadaniu `postgres` pobrać artefakt `postgres-expected` (`gh run download -n
postgres-expected -D core/tests/data/postgres`) i zatwierdzić nowy `.expected`. Zadanie kończy się błędem, gdy zapisany
`.expected` różni się od wyniku PostgreSQL – tak wychodzi też zmiana zachowania w nowej wersji PostgreSQL.
