# Jadeite

Wbudowana, plikowa baza danych w Ruście, projektowana jako szybki silnik OLTP
z dostępem z Javy (JDBC). Stan: **faza 4 z 9** – transakcyjny, wielowątkowy magazyn klucz–wartość na B+drzewie z WAL i MVCC.

```bash
cargo test --release                      # 31 testów (w tym ~400 symulowanych awarii)
cargo run --release --example bench       # benchmark na 1 mln kluczy
```

## Przykład

```rust
use std::sync::Arc;
use jadeite::Db;

let db = Arc::new(Db::open("app.jdt")?); // obok powstaje app.jdt-wal (dziennik); Db: Send + Sync
db.put(b"user:1", b"Ala")?;              // autocommit

let mut tx = db.begin()?;                // transakcja pisząca: wszystko albo nic
tx.put(b"konto:1", b"90")?;              // (naraz jedna; inne czekają do busy_timeout → Error::Busy)
tx.put(b"konto:2", b"110")?;
tx.commit()?;                            // bez commit = rollback

let r = db.read();                       // snapshot: dowolnie wiele naraz, nigdy nie czeka
for item in r.prefix(b"user:") {
    let (key, value) = item?;
}
```

## Co już działa

| Obszar | Szczegóły |
|---|---|
| Format pliku | strony 4 KiB, nagłówek z magic/wersją, lista wolnych stron; węzły jako strony slotowe (wyszukiwanie binarne, zmiany w miejscu) |
| Integralność | CRC32C (sprzętowe) na każdej stronie, zasiane numerem strony – wykrywa też zapis pod zły adres |
| Cache | współdzielony, 16 części (blokady odczytu), algorytm CLOCK, rozmiar konfigurowalny |
| B+drzewo | insert/get/delete, zakresy, prefiksy, iterator |
| Duże wartości | do 1 GiB: gdy klucz + wartość > 1000 B, wartość trafia do łańcucha stron przepełnienia, liść trzyma tylko odwołanie |
| Wydajność | zero-copy przy schodzeniu po drzewie, wyszukiwanie binarne, insert/usuwanie w miejscu bez przebudowy strony, suffix truncation separatorów, podział 100/0 dla rosnących kluczy (99% wypełnienia) |
| Miejsce na dysku | puste strony wracają na listę wolnych i są używane ponownie; zwolnione strony są zerowane |
| Transakcje | ACID: `begin()/commit()/rollback()`, autocommit; WAL z odtwarzaniem po awarii; tryby trwałości `Full` (fsync przy commicie) i `Normal` |
| Współbieżność | MVCC: czytelnicy widzą spójny snapshot i nie blokują pisarza (ani on ich); jeden pisarz naraz; group commit (wspólny fsync dla commitów z wielu wątków) |
| Testy awarii | symulowany dysk, awaria przy każdej operacji zapisu (także w trakcie odtwarzania), rozdarte i zgubione zapisy |
| Bezpieczeństwo | blokada pliku na wyłączność, dekodowanie stron odporne na uszkodzenia (błąd, nigdy panika), `check_integrity()` |

## Wyniki (1 mln kluczy 8 B, wartości 100 B, cache 128 MiB, MacBook Air / Apple Silicon)

| Operacja | op/s |
|---|---|
| insert sekwencyjny (1 transakcja) | ~2 300 000 |
| insert losowy (1 transakcja) | ~1 000 000 |
| get losowy, 1 wątek | ~1 350 000 |
| get losowy, 8 wątków | ~2 800 000 |
| pełny skan | ~16 000 000 |
| autocommit, `SyncMode::Full` (fsync przy każdym commicie) | ~250 |
| autocommit, `SyncMode::Full`, 8 wątków (group commit) | ~1 000 |
| autocommit, `SyncMode::Normal` | ~46 000 |

## Ograniczenia tej fazy

- Jedna transakcja pisząca naraz (czytelników dowolnie wielu); współbieżni pisarze – później.
- `SyncMode::Full` na macOS: ~250 commitów/s z jednego wątku (koszt prawdziwego fsync); wiele wątków dzieli fsync.
- Odczyt z jednego wątku ~15% wolniejszy niż w fazie 3 (koszt współdzielonego cache), duże wartości czytane ~4× wolniej.
- Klucz ≤ 512 B, wartość ≤ 1 GiB i w całości w pamięci (brak strumieniowania BLOB-ów).
- Liście nie są scalane po usunięciach (puste są zwalniane, niedopełnione zostają).

## Plan

1. ✅ Pager, strony, sumy kontrolne, buffer pool
2. ✅ B+drzewo
3. ✅ WAL, odtwarzanie po awarii, transakcje ACID
4. ✅ MVCC i współbieżność
5. Parser SQL, katalog, executor
6. Planer kosztowy, indeksy wtórne, JOIN-y
7. Szyfrowanie (AES-256-GCM per strona, Argon2) i kompresja
8. JSON, wyszukiwanie pełnotekstowe i wektorowe, backup online
9. Sterownik JDBC (Java FFM API) + natywne biblioteki w JAR dla Linux/macOS/Windows
