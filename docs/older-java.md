# Projekt: starsze wersje Javy, Hibernate, Spring Boota i Flyway

Stan (18 grudnia 2026): właściciel wybrał B, a potem C. **B i C są zrobione** (kroki 19h i 19i, 0.7.0), D bez decyzji. Niżej opis sprzed prac; wyniki B:

- JNI dokłada około 0,07 µs na wywołanie, więc odczyt po kluczu trwa 1,03 µs zamiast 0,89 µs (+15%). Duże wyniki są tak samo szybkie. FFM bez zmian.
- Błędów składni było 7, ale kompilator pokazuje przy nich tylko pierwszy `switch` w pliku: do przepisania było 38.
- Wyniki C: Flyway 8.5, 9.22 i 10.22, Liquibase 4.9 i Hibernate 5.6 przechodzą te same testy co nowe wersje. Próba znalazła też błąd sterownika, obecny od 0.1.0:
  `java.sql.Timestamp` w kolumnie `timestamptz` był poza UTC przesunięty (szczegóły: [`history.md`](history.md), „19i”).
- Testy na Javie 17 znalazły różnicę, której kompilacja nie pokazuje: `Double.toString` przed Javą 19 dodaje czasem zbędne cyfry (klasa `Floats`).

## Dziś

Sterownik wymaga Javy 22, bo woła silnik przez FFM (wbudowany w Javę sposób wołania bibliotek natywnych), gotowy dopiero od tej wersji. Z bibliotek działają
Spring Boot 3 i 4, Hibernate 6.6 i 7, Flyway 11–13, Liquibase 4 i 5.

Udział wersji Javy w działających usługach (Datadog, *State of Java* 2026; klienci jednej firmy, więc traktuj to jako przybliżenie):

| Java | 8 | 11 | 17 | 21 | 25 |
|---|---|---|---|---|---|
| Usługi | 7% | 9% | 31% | 40% | 9% |

Z wersji długo wspieranych działamy więc tylko na Javie 25, czyli u mniej więcej co dziesiątego. **Javy 17 i 21 to razem 71%.** Javy 8 i 11 to 16%.

## To są dwie osobne sprawy

1. **Wersja Javy** zależy od tego, jak sterownik woła silnik i jakiej składni używa.
2. **Wersja bibliotek** zależy od naszych wtyczek. Spring Boot 2.7 działa też na Javie 17, więc można go wspierać bez Javy 8.

## Wersja Javy

Dla Javy poniżej 22 potrzebne jest JNI, czyli starszy sposób wołania bibliotek natywnych. W jednym JAR-ze mogą być oba (*multi-release JAR*): Java 22+ sama weźmie klasę
z FFM, starsza tę z JNI. Użytkownik niczego nie wybiera, a na nowych Javach nic się nie zmienia. Z silnikiem rozmawia tylko jedna klasa (`Native`, 20 funkcji), reszta sterownika
o FFM nie wie.

Próba kompilacji samego sterownika (bez wtyczek) pod starsze wersje:

| Java | Błędy składni | Co to znaczy |
|---|---|---|
| 21 | 3 | drobiazg |
| 17 | 7 w 4 plikach | kilka dużych `switch` po typie do przepisania |
| 11 | 101 w 14 plikach | brak rekordów, `switch` ze strzałką i `instanceof` ze zmienną; zmiany w całym sterowniku |
| 8 | 99 w 14 plikach | to samo i brak części metod, np. `strip`, `List.of`, `Path.of` |

Liczby są dolną granicą: kompilator przy błędach składni nie sprawdza jeszcze brakujących metod.

**Java 17 jest naturalną granicą.** Wymagają jej Spring Boot 3 i 4, Hibernate 7, Flyway 10–13 i Liquibase 5. Pod taką wersję można więc dalej kompilować wszystkie
nasze wtyczki z najnowszymi bibliotekami.

### A co z Javą 8 i 11?

Da się, ale cena jest inna niż przy 17:
- **Cały sterownik** (około 10 tysięcy linii) trzeba pisać w starej składni, na zawsze: bez rekordów, nowego `switch` i `instanceof` ze zmienną.
- **Wtyczki do nowych bibliotek** nie skompilują się pod Javę 8, bo same biblioteki wymagają 17. Potrzebne byłyby dwa osobne zestawy klas w JAR-ze.
- **Testy** potrzebują osobnego zestawu, bo JUnit 6 i Spring Boot 3 wymagają Javy 17.
- **Kompilator** Javy 25 nadal tworzy kod dla Javy 8, ale ostrzega, że to przestarzałe i kiedyś zniknie.

Aplikacje na Javie 8 i 11 używają zwykle Spring Boota 2 i Hibernate 5, więc sama Java nic im nie da bez wtyczek z następnej części. Java 11 nie jest przystankiem po drodze:
kosztuje prawie tyle co 8. Jeśli więc kiedyś schodzić niżej, to od razu do 8.

## Wersje bibliotek

Próba kompilacji obecnych wtyczek z wersjami ze Spring Boot 2.7 (Hibernate 5.6, Flyway 8.5, Liquibase 4.9):

| Biblioteka | Wynik | Praca |
|---|---|---|
| Flyway 10 i 11.7 | bez błędów | potwierdzić testem |
| Flyway 8.5 | 3 błędy | mała: metody, które zmieniły się między wersjami |
| Flyway 9.22 | 2 błędy | jak wyżej |
| Liquibase 4.9 | 3 błędy w klasie używanej przez wersję 4 (reszta dotyczy klas tylko dla wersji 5) | mała |
| Hibernate 5.6 | 54 błędy | osobny dialekt, bo typy i pakiety są inne |

Darmowe wsparcie Spring Boota 2.7 skończyło się w czerwcu 2023, ale takich aplikacji jest wciąż sporo. Kompilacja nie dowodzi, że wszystko działa: rozstrzygnie ta sama aplikacja
testowa uruchomiona na Spring Boot 2.7, tak jak dziś na 3 i 4.

## Możliwości

| | Co daje | Cena |
|---|---|---|
| A. Zostawić Javę 22+ | nic nowego | Jadeite wypróbuje mało osób |
| **B. Java 17+ przez JNI** (zalecane) | zasięg z około 10% do 80% usług; wszystkie nowe biblioteki | drugi sposób wołania silnika do utrzymania i testowania |
| **C. B i Spring Boot 2.7 na Javie 17+** (zalecane jako następny krok) | starsze projekty, które zmieniły już Javę | osobny dialekt Hibernate 5.6, poprawki we wtyczkach, trzeci zestaw testów |
| D. C i Java 8+ | pozostałe 16% usług | cały sterownik w starej składni, podwójne wtyczki i testy |

Jest też tańsza droga dla Javy 8: **mały sterownik tylko do trybu serwerowego**. Klient TCP jest napisany w samej Javie, bez biblioteki natywnej. Wymaga jednak osobnego procesu
z serwerem, więc nie zastąpi H2 wbudowanej w aplikację.

## Zalecenie

Najpierw B, potem C. Wersję D odłożyć, aż ktoś o nią poprosi: B i C niczego jej nie zamykają.

Decyzja jest trudna do wycofania, bo gdy ktoś zacznie używać Jadeite na Javie 17, nie można mu jej po prostu zabrać. Format pliku, SQL i publiczne API zostają bez zmian.

## Ryzyka

- **JNI wymaga ręcznego pilnowania pamięci**, a błąd kończy cały proces Javy. Osłona: jedna mała funkcja przyjmująca i oddająca tablice bajtów zamiast dwudziestu osobnych.
- **Szybkość JNI nie jest zmierzona.** Trzeba ją porównać z FFM na początku prac. Java 22+ zostaje przy FFM, więc nic nie straci.
- **Dwie drogi mogą się rozjechać.** Osłona: wszystkie testy sterownika w CI także na Javie 17 i 21.
- **FFM na Javie 21** istnieje tylko jako wersja próbna, za dodatkową flagą, dlatego 21 też dostanie JNI.

## Kolejność prac (dla B, potem C)

1. Funkcja JNI w `ffi/`, klasa JNI w sterowniku i pomiar wobec FFM.
2. Sterownik i wtyczki kompilowane pod Javę 17, klasa FFM w części JAR-a dla Javy 22+.
3. CI na Javie 17 i 21: sterownik, Spring Boot 3 i 4. Dokumentacja i strona.
4. (C) Flyway 8.5 i 9, Liquibase 4.9, dialekt Hibernate 5.6, aplikacja testowa na Spring Boot 2.7.

## Źródła

- Udział wersji Javy: <https://www.datadoghq.com/state-of-java/>, omówienie: <https://infoq.com/news/2026/12/datadog-java-report-2026>
- FFM od Javy 22: <https://openjdk.org/jeps/454>; ostrzeżenia przy JNI i FFM: <https://openjdk.org/jeps/472>
- Spring Boot 3.5 wymaga Javy 17: <https://docs.spring.io/spring-boot/3.5/system-requirements.html>; koniec wsparcia 2.7:
  <https://spring.io/blog/2023/09/11/spring-boot-2-7-commercial-support-extension>
- Wymagania bibliotek odczytane z ich JAR-ów (wersja klas), liczby błędów z `javac --release N` (JDK 25).
