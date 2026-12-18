# Wydanie do Maven Central

Wydanie robi CI (`.github/workflows/ci.yml`, zadanie `release`) po wypchnięciu tagu `v<wersja>`:
buduje bibliotekę natywną dla 8 platform, testuje sterownik na każdym systemie, składa jeden JAR z kompletem
bibliotek, podpisuje go (GPG) i wysyła do portalu Central. Wysłane wydanie czeka w portalu jako **validated** –
publikuje się je ręcznie, bo z Maven Central niczego nie da się usunąć ani poprawić.

Publikowane są `io.github.ashkanpotasu:jadeite-parent` (pom) i `io.github.ashkanpotasu:jadeite` (sterownik)
(JAR + `-sources` + `-javadoc`); `jadeite-spring-test` nie.

JAR zawiera w `META-INF/` pliki `LICENSE`, `NOTICE` (Snowball – licencja BSD wymaga informacji przy dystrybucji binarnej)
i `THIRD-PARTY-NOTICES` (licencje bibliotek Rusta wkompilowanych w bibliotekę natywną). Ten ostatni generuje
`python3 scripts/third-party.py` – po każdej zmianie zależności Rusta (`cargo update`, `cargo add`) trzeba go uruchomić
i zatwierdzić wynik; CI (`rust`, Linux x64) sprawdza, że plik jest aktualny.

## Przygotowanie (raz)

1. **Konto i przestrzeń nazw.** Zaloguj się na <https://central.sonatype.com> przez GitHub (konto `Ashkanpotasu`).
   Przestrzeń `io.github.ashkanpotasu` jest wtedy zweryfikowana automatycznie (*Namespaces*).
2. **Token.** *Account → Generate User Token*. Do sekretów repozytorium (*Settings → Secrets and variables → Actions*,
   najlepiej w środowisku `maven-central`, patrz punkt 4):
   - `CENTRAL_USERNAME` – nazwa z tokenu,
   - `CENTRAL_TOKEN` – hasło z tokenu.
3. **Klucz GPG** (Central wymaga podpisów):
   ```sh
   gpg --quick-gen-key "Jadeite <adres>" ed25519 sign 3y
   gpg --list-secret-keys --keyid-format long           # identyfikator klucza
   gpg --keyserver keys.openpgp.org --send-keys <ID>    # Central sprawdza podpis kluczem publicznym z serwera
   gpg --armor --export-secret-keys <ID>                # całość (z BEGIN/END) do sekretu GPG_PRIVATE_KEY
   ```
   Sekrety: `GPG_PRIVATE_KEY` i `GPG_PASSPHRASE` (hasło klucza). Na keys.openpgp.org potwierdź adres z maila –
   bez tego serwer nie pokazuje identyfikatora, choć sam klucz do weryfikacji wystarcza.
4. **Środowisko** `maven-central` (*Settings → Environments*): sekrety z punktów 2–3 i najlepiej
   *Required reviewers* – wtedy każde wydanie czeka na kliknięcie.

## Wydanie

0. **Historia zmian i strona.** W `CHANGELOG.md` zmień nagłówek `## [X.Y.Z] – unreleased` na datę wydania i popraw link
   na dole (`compare/vA...vB`, nowa wersja → `releases/tag/vX.Y.Z`); na stronie (`site/docs/index.md`, `getting-started.md`)
   wpisz nową wersję w przykładach zależności. Po pushu na `main` workflow `site` sam publikuje stronę.
1. Wersja w tagu, bez `-SNAPSHOT` (CI ustawia ją w pom-ach na czas budowania; w repozytorium zostaje `-SNAPSHOT`).
   Sterownik czyta wersję z pom-a (`version.properties` filtrowany przez Mavena), więc `DatabaseMetaData` sam pokaże wersję z taga.
   Po wydaniu podbij w repozytorium następną wersję: trzy pom-y (`X.Y.0-SNAPSHOT`) i `core/Cargo.toml`, `ffi/Cargo.toml`. Tag:
   ```sh
   git tag -a v0.1.0 -m "Jadeite 0.1.0"
   git push origin v0.1.0
   ```
2. Poczekaj na zielone CI (zadania `rust`, `java`, `java-alpine`, potem `release`). Zadanie anulowane z braku maszyny
   (macOS arm64, „not acquired by Runner”) albo inny chwilowy błąd GitHuba: **Re-run failed jobs** w tym samym przebiegu –
   bez nowego taga. Zmiana w kodzie lub workflow wymaga przesunięcia taga (przebieg buduje commit, na który tag wskazuje):
   ```sh
   git tag -d v0.1.0 && git push origin :refs/tags/v0.1.0
   git tag -a v0.1.0 -m "Jadeite 0.1.0" && git push origin v0.1.0
   ```
   Wolno to tylko przed kliknięciem **Publish**. Krok „sekrety wydania” zgłasza pusty sekret, a „klucz GPG i hasło” pokazuje
   identyfikator klucza, długość hasła i robi próbny podpis – tam szukaj przyczyny błędów podpisu.
3. Na <https://central.sonatype.com/publishing/deployments> sprawdź zawartość (JAR ma katalogi
   `io/github/ashkanpotasu/jadeite/native/<platforma>/` dla wszystkich 8 platform) i kliknij **Publish**.
   Publikacja wymaga akceptacji warunków Sonatype (raz). **Opublikowanej wersji nie da się zmienić ani usunąć** – coś nie tak:
   **Drop** zamiast Publish i nowy tag. Po kilkunastu minutach do godziny artefakt jest w Maven Central
   (<https://repo1.maven.org/maven2/io/github/ashkanpotasu/jadeite/>); wyszukiwarki (mvnrepository.com) pokazują go później.

## Historia wydań

Co zawiera każda wersja: [CHANGELOG.md](CHANGELOG.md) (także na stronie <https://ashkanpotasu.github.io/jadeite/changelog/>).

| Wersja | Data | Uwagi |
|---|---|---|
| 0.6.0 | **czeka na publikację** (limit Maven Central, patrz niżej) | `INSERT ... ON CONFLICT`, `MERGE`, `WITH` ze zmianą danych, `NATURAL JOIN`, ramki `RANGE`/`GROUPS`, strefy czasowe, matematyka `numeric`, daty w `jsonpath`; JDBC: `cancel`, limit czasu, opis parametrów i wyniku, `Blob`/`Clob`; szybsze JOIN-y, UPDATE, DELETE i odczyty z wielu wątków |
| 0.5.0 | 15 grudnia 2026 | utwardzenie serwera, `UPDATE ... FROM` / `DELETE ... USING`, `to_char`/`to_date`/`to_timestamp`/`format`, `LATERAL`, indeksy `DESC`/`NULLS`/`INCLUDE`, własny silnik regex (ARE + `SIMILAR TO`), `jsonpath`, przyspieszenie odczytów/skanów/zapisów |
| 0.4.0 | 13 grudnia 2026 | tryb serwerowy jak w H2: `JadeiteServer` w JAR-ze sterownika, URL `jdbc:jadeite:tcp://...`, własny protokół, hasło + TLS |
| 0.3.0 | 13 grudnia 2026 | tablice jak w PostgreSQL (wielowymiarowe, elementy każdego typu), JDBC `java.sql.Array`, tablice w Hibernate, indeksy GIN `array_ops` |
| 0.2.0 | 11 grudnia 2026 | baza w pamięci, savepointy, `TRUNCATE`, widoki (zapis przez widoki, widoki zmaterializowane), podpowiedzi w błędach |
| 0.1.0 | 11 grudnia 2026 | pierwsze wydanie: fazy 1–8, sterownik JDBC z Hibernate, Flyway i Liquibase |

### Czeka: 0.6.0

Gotowa 17 grudnia 2026 na gałęzi **`release-0.6`**. Czekała na limit Maven Central; 18 grudnia 2026 Sonatype podniósł go dla `io.github.ashkanpotasu` do **11 wydań, 200 MB
i 1000 plików miesięcznie** (jedno wydanie ma ok. 17 MB, limit liczy się od nowa co miesiąc), więc **można wydawać**. Zmiana limitu: `central-support@sonatype.com`. Gałąź to ostatni commit 0.6.0 z `main` (`b7e797a`)
i poprawka podzapytań przeniesiona z 0.7.0; potrzebna, bo `main` ma już nowe funkcje. Wcześniejsze commity (`a497a08`, `b7e797a`) mają znane błędy, **nie** tagować ich.
Kroki:

1. Tag na końcu gałęzi, po zielonym CI (na gałęzi uruchamia się je ręcznie: `gh workflow run ci.yml --ref release-0.6`):
   ```sh
   git tag -a v0.6.0 release-0.6 -m "Jadeite 0.6.0"
   git push origin v0.6.0
   ```
2. Po zielonym `release`: **Publish** w portalu.
3. Na `main`: data i link 0.6.0 w `CHANGELOG.md` (usunąć notkę „Release delayed”), 0.6.0 w `README.md`, `site/docs/index.md` i `getting-started.md`,
   data w tabeli wyżej, usunąć ten punkt.
4. Gałąź nie jest już potrzebna (commit trzyma tag): `git worktree remove ../jadeite-0.6`, `git branch -D release-0.6`, `git push origin --delete release-0.6`.

## Platformy

| Katalog w JAR-ze | System | Uwagi |
|---|---|---|
| `linux-x86_64`, `linux-aarch64` | Linux z glibc ≥ 2.28 | RHEL 8+, Debian 10+, Ubuntu 20.04+ (budowane w `manylinux_2_28`) |
| `linux-musl-x86_64`, `linux-musl-aarch64` | Alpine (musl) | wykrywane przez `/lib/ld-musl-*` |
| `macos-x86_64`, `macos-aarch64` | macOS 11+ | |
| `windows-x86_64`, `windows-aarch64` | Windows 10/11 | |

Inny system: własna kompilacja (`cargo build --release -p jadeite-ffi`) i `-Djadeite.native.path=<plik>`.
