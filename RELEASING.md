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

1. Wersja w tagu, bez `-SNAPSHOT` (CI ustawia ją w pom-ach na czas budowania; w repozytorium zostaje `-SNAPSHOT`):
   ```sh
   git tag -a v0.1.0 -m "Jadeite 0.1.0"
   git push origin v0.1.0
   ```
2. Poczekaj na zielone CI (zadania `rust`, `java`, `java-alpine`, potem `release`).
3. Na <https://central.sonatype.com/publishing/deployments> sprawdź zawartość (JAR ma katalogi
   `io/github/ashkanpotasu/jadeite/native/<platforma>/` dla wszystkich 8 platform) i kliknij **Publish**.
   Po kilkunastu minutach artefakt jest w Maven Central. Coś nie tak – **Drop** i nowy tag.

## Platformy

| Katalog w JAR-ze | System | Uwagi |
|---|---|---|
| `linux-x86_64`, `linux-aarch64` | Linux z glibc ≥ 2.28 | RHEL 8+, Debian 10+, Ubuntu 20.04+ (budowane w `manylinux_2_28`) |
| `linux-musl-x86_64`, `linux-musl-aarch64` | Alpine (musl) | wykrywane przez `/lib/ld-musl-*` |
| `macos-x86_64`, `macos-aarch64` | macOS 11+ | |
| `windows-x86_64`, `windows-aarch64` | Windows 10/11 | |

Inny system: własna kompilacja (`cargo build --release -p jadeite-ffi`) i `-Djadeite.native.path=<plik>`.
