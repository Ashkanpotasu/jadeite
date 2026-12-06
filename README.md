# Jadeite

Wbudowana, plikowa baza danych w Ruście, projektowana jako szybki silnik OLTP
z dostępem z Javy (JDBC). Stan: **faza 1–2 z 9** – trwały magazyn klucz–wartość na B+drzewie.

```bash
cargo test --release                      # 11 testów
cargo run --release --example bench       # benchmark na 1 mln kluczy
```

## Co już działa

| Obszar | Szczegóły |
|---|---|
| Format pliku | strony 4 KiB, nagłówek z magic/wersją, lista wolnych stron |
| Integralność | CRC32C (sprzętowe) na każdej stronie, zasiane numerem strony – wykrywa też zapis pod zły adres |
| Cache | buffer pool z algorytmem CLOCK, rozmiar konfigurowalny |
| B+drzewo | insert/get/delete, zakresy, prefiksy, iterator |
| Wydajność | zero-copy przy schodzeniu po drzewie, suffix truncation separatorów, podział 100/0 dla rosnących kluczy (99% wypełnienia) |
| Miejsce na dysku | puste strony wracają na listę wolnych i są używane ponownie; zwolnione strony są zerowane |
| Bezpieczeństwo | blokada pliku na wyłączność, dekodowanie stron odporne na uszkodzenia (błąd, nigdy panika), `check_integrity()` |

## Wyniki (1 mln kluczy 8 B, wartości 100 B, cache 128 MiB)

| Operacja | op/s |
|---|---|
| insert sekwencyjny (z flush) | ~410 000 |
| insert losowy (z flush) | ~230 000 |
| get losowy | ~460 000 |
| pełny skan | ~8 800 000 |

## Ograniczenia tej fazy

- Brak WAL: awaria w trakcie `flush()` może uszkodzić plik (zostanie wykryte, nie naprawione) → **faza 3**.
- Jeden wątek, API przez `&mut self` → **faza 4 (MVCC)**.
- Klucz ≤ 512 B, klucz + wartość ≤ 1000 B → strony przepełnienia (overflow) w kolejnym kroku.
- Liście nie są scalane po usunięciach (puste są zwalniane, niedopełnione zostają).
- W węzłach szukanie liniowe; tablica slotów z wyszukiwaniem binarnym przyspieszy `get`.

## Plan

1. ✅ Pager, strony, sumy kontrolne, buffer pool
2. ✅ B+drzewo
3. WAL, odtwarzanie po awarii, transakcje ACID
4. MVCC i współbieżność
5. Parser SQL, katalog, executor
6. Planer kosztowy, indeksy wtórne, JOIN-y
7. Szyfrowanie (AES-256-GCM per strona, Argon2) i kompresja
8. JSON, wyszukiwanie pełnotekstowe i wektorowe, backup online
9. Sterownik JDBC (Java FFM API) + natywne biblioteki w JAR dla Linux/macOS/Windows
