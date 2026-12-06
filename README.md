# Jadeite

Wbudowana, plikowa baza danych w Ruście, projektowana jako szybki silnik OLTP
z dostępem z Javy (JDBC). Stan: **faza 3 z 9** – transakcyjny magazyn klucz–wartość na B+drzewie z WAL.

```bash
cargo test --release                      # 26 testów (w tym ~400 symulowanych awarii)
cargo run --release --example bench       # benchmark na 1 mln kluczy
```

## Przykład

```rust
use jadeite::Db;

let mut db = Db::open("app.jdt")?;      // obok powstaje app.jdt-wal (dziennik)
db.put(b"user:1", b"Ala")?;             // autocommit

let mut tx = db.begin();                // wszystko albo nic
tx.put(b"konto:1", b"90")?;
tx.put(b"konto:2", b"110")?;
tx.commit()?;                           // bez commit = rollback

for item in db.prefix(b"user:") {
    let (key, value) = item?;
}
db.close()?;
```

## Co już działa

| Obszar | Szczegóły |
|---|---|
| Format pliku | strony 4 KiB, nagłówek z magic/wersją, lista wolnych stron; węzły jako strony slotowe (wyszukiwanie binarne, zmiany w miejscu) |
| Integralność | CRC32C (sprzętowe) na każdej stronie, zasiane numerem strony – wykrywa też zapis pod zły adres |
| Cache | buffer pool z algorytmem CLOCK, rozmiar konfigurowalny |
| B+drzewo | insert/get/delete, zakresy, prefiksy, iterator |
| Duże wartości | do 1 GiB: gdy klucz + wartość > 1000 B, wartość trafia do łańcucha stron przepełnienia, liść trzyma tylko odwołanie |
| Wydajność | zero-copy przy schodzeniu po drzewie, wyszukiwanie binarne, insert/usuwanie w miejscu bez przebudowy strony, suffix truncation separatorów, podział 100/0 dla rosnących kluczy (99% wypełnienia) |
| Miejsce na dysku | puste strony wracają na listę wolnych i są używane ponownie; zwolnione strony są zerowane |
| Transakcje | ACID: `begin()/commit()/rollback()`, autocommit; WAL z odtwarzaniem po awarii; tryby trwałości `Full` (fsync przy commicie) i `Normal` |
| Testy awarii | symulowany dysk, awaria przy każdej operacji zapisu (także w trakcie odtwarzania), rozdarte i zgubione zapisy |
| Bezpieczeństwo | blokada pliku na wyłączność, dekodowanie stron odporne na uszkodzenia (błąd, nigdy panika), `check_integrity()` |

## Wyniki (1 mln kluczy 8 B, wartości 100 B, cache 128 MiB, MacBook Air / Apple Silicon)

| Operacja | op/s |
|---|---|
| insert sekwencyjny (1 transakcja) | ~1 900 000 |
| insert losowy (1 transakcja) | ~940 000 |
| get losowy | ~1 590 000 |
| pełny skan | ~18 450 000 |
| autocommit, `SyncMode::Full` (fsync przy każdym commicie) | ~280 |
| autocommit, `SyncMode::Normal` | ~42 000 |

## Ograniczenia tej fazy

- Jeden wątek, jedna transakcja naraz, API przez `&mut self` → **faza 4 (MVCC)**.
- `SyncMode::Full` na macOS: ~250–300 commitów/s (koszt prawdziwego fsync); group commit w fazie 4.
- Klucz ≤ 512 B, wartość ≤ 1 GiB i w całości w pamięci (brak strumieniowania BLOB-ów).
- Liście nie są scalane po usunięciach (puste są zwalniane, niedopełnione zostają).

## Plan

1. ✅ Pager, strony, sumy kontrolne, buffer pool
2. ✅ B+drzewo
3. ✅ WAL, odtwarzanie po awarii, transakcje ACID
4. MVCC i współbieżność
5. Parser SQL, katalog, executor
6. Planer kosztowy, indeksy wtórne, JOIN-y
7. Szyfrowanie (AES-256-GCM per strona, Argon2) i kompresja
8. JSON, wyszukiwanie pełnotekstowe i wektorowe, backup online
9. Sterownik JDBC (Java FFM API) + natywne biblioteki w JAR dla Linux/macOS/Windows
