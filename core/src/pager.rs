//! Pager: współbieżny dostęp do stron – snapshoty dla czytelników, transakcja pisarza,
//! WAL, checkpoint i group commit.
//!
//! Strona 0 to nagłówek pliku:
//!
//! ```text
//! offset  rozmiar  pole
//! 0       4        CRC32C
//! 4       1        typ = Header
//! 8       8        magic "JADEITE\0"
//! 16      4        wersja formatu
//! 20      4        rozmiar strony
//! 24      8        liczba stron w pliku
//! 32      8        głowa listy wolnych stron (0 = brak)
//! 40      8        korzeń B+drzewa (0 = puste drzewo)
//! 48      8        licznik zmian (rośnie przy każdym commicie, który zmienia nagłówek)
//! 56      8        korzeń drzewa katalogu SQL (0 = nie ma jeszcze żadnej tabeli)
//! 64      8        wersja schematu (rośnie przy każdym CREATE/DROP TABLE)
//! ```
//!
//! ## Wersje stron i snapshoty (MVCC)
//! Każdy commit dopisuje do WAL nowe wersje stron; ramka ma LSN (rosnący numer). Indeks wersji
//! pamięta dla każdej strony listę (LSN, offset w WAL). **Czytelnik** zapamiętuje przy starcie
//! LSN ostatniego widocznego commitu (snapshot) i dla każdej strony bierze najnowszą wersję
//! o LSN ≤ snapshot, a gdy jej nie ma – stronę z pliku bazy. Późniejsze commity są dla niego
//! niewidoczne, a on sam niczego nie blokuje.
//!
//! **Pisarz** jest jeden naraz (stan [`WriterState`] przechodzi z rąk do rąk, inni czekają do
//! `busy_timeout`). Zmienione strony trzyma prywatnie (`dirty`); przy commicie trafiają do WAL,
//! indeksu wersji i cache. Gdy prywatnych stron jest za dużo, nadmiar idzie do WAL jako ramki
//! bez znacznika commitu (po awarii ignorowane).
//!
//! **Checkpoint** kopiuje do pliku bazy tylko wersje widoczne dla wszystkich aktywnych
//! czytelników (LSN ≤ najstarszy snapshot) – nie zmienia więc niczego, co ktoś aktualnie
//! czyta z pliku bazy. WAL jest czyszczony dopiero, gdy skopiowano wszystko.
//!
//! **Group commit** (tryb `Full`): commit oddaje pisarza zaraz po zapisie do WAL, a dopiero
//! potem czeka na fsync. Kolejny pisarz pracuje w tym czasie, a jeden fsync utrwala commity
//! wielu wątków naraz. Kto robi fsync, czeka przedtem krótko na resztę ([`Pager::gather`]), a WAL
//! ma zapas miejsca, żeby dopisywanie nie czekało na trwający fsync. Commit staje się widoczny dla czytelników dopiero po fsync.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io;
use crate::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use crate::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use crate::btree::Root;
use crate::draft::{Log, Place};
use crate::interrupt;
use crate::{Options, SyncMode};
use crate::cache::{Padded, PageCache, lock};
use crate::crypto::{self, Cipher, KEY_PAGE, Layout, Password};
use crate::error::{Error, Result};
use crate::page::*;
use crate::storage::Storage;
use crate::wal::{Commit, FrameRef, POINT_PAGE, WalWriter, now_micros};

pub const MAGIC: &[u8; 8] = b"JADEITE\0";
/// 23 = reguły sortowania tekstów (`COLLATE`, katalog `[7]`, opcje kolumn i części indeksów).
/// 24 = funkcje użytkownika (katalog `[8]`).
/// 25 = wiele schematów (katalog `[9]`, schematy w odwołaniach między obiektami).
/// 31 = typy geometryczne.
/// 32 = skompresowane listy kluczy wierszy (posting lists) w indeksach GIN.
pub const FORMAT_VERSION: u32 = 32;
/// Najstarsza wersja, którą umiemy otworzyć. Wersja 3 nie miała katalogu SQL, a jego pola
/// w nagłówku były zerami (= „brak tabel”), więc plik nie wymaga przebudowy: pierwszy
/// zapis nagłówka podbija numer wersji. Wersja 4 miała prostsze opisy tabel w katalogu
/// (bez indeksów, CHECK i IDENTITY), a 5 nie miała kluczy obcych – czytamy je dalej.
/// Wersja 7 dodała szyfrowanie; niezaszyfrowane pliki 6 i 7 różnią się tylko numerem.
/// Wersja 8 dodała skompresowane wartości (flaga w komórce liścia).
/// Wersja 9 dodała typy `json` i `jsonb` w katalogu (kolumna takiego typu powstaje zawsze
/// razem ze zmianą nagłówka, więc plik dostaje wtedy numer 9).
/// Wersja 10 dodała indeksy na wyrażeniach i częściowe (opis tabeli w wersji 4); `CREATE INDEX`
/// zmienia nagłówek, więc taki indeks nigdy nie trafi do pliku ze starszym numerem.
/// Wersja 11 dodała typy `real` i `char(n)` w katalogu (jak przy wersji 9: kolumna powstaje
/// razem ze zmianą nagłówka). Wersja 12 – `interval`, 13 – `tsvector` i `tsquery` (tak samo).
/// Wersja 14 dodała indeksy GIN (flaga 8 w opisie indeksu, `sql/catalog.rs`; `CREATE INDEX` zmienia nagłówek).
/// Wersja 15 – typy `vector`, `halfvec`, `sparsevec`, `bit` i `bit varying` w katalogu (jak przy wersji 9).
/// Wersja 16 – indeksy HNSW: strony typów 7 i 8 (`sql/hnsw.rs`), flaga 16 indeksu w katalogu (numer przy CREATE INDEX).
/// Wersja 17 – numer ostatniej transakcji (72) i linia bazy (80) w nagłówku (PITR, 8e). Starsze pliki mają tam zera:
/// numer 0 = „brak numerowanych transakcji”, linia 0 = „jeszcze nie nadana” (nadaje ją pierwszy commit).
/// Wersja 18 – widoki w katalogu; 19 – tablice; 20 – DESC/NULLS FIRST/LAST części klucza indeksu
/// (flaga 32; `CREATE INDEX` zmienia nagłówek, więc taki indeks nie trafi do pliku ze starszym numerem); 21 – typ `jsonpath`
/// w katalogu (kod 28); 22 – krótki zapis kluczy w nowych indeksach (flaga 128 indeksu w katalogu).
const MIN_FORMAT_VERSION: u32 = 3;
/// Checkpoint, gdy od poprzedniego przybyło tyle zatwierdzonych ramek, ile stron ma baza – najmniej ~16 MiB, najwyżej ~128 MiB.
/// Każdy checkpoint czeka kilka razy na dysk i przepisuje zmienione strony do pliku bazy; im rzadszy, tym więcej zmian tej samej
/// strony kończy się jednym zapisem. WAL nie jest więc większy od bazy (poza małymi).
const CHECKPOINT_FRAMES: std::ops::RangeInclusive<u64> = 4096..=32768;
/// Co ile czekający na pisarza sprawdza, czy jego instrukcji nie przerwano.
const INTERRUPT_POLL: Duration = Duration::from_millis(20);
/// Kto czeka na pisarza tak długo, dostaje go do ręki, ale nie częściej niż co [`HANDOVER_GAP`]: każde przekazanie to chwila, w której
/// nikt nie pisze (budzenie wątku), więc przy krótkich transakcjach sprawiedliwość za każdym razem byłaby kilka razy wolniejsza.
const HANDOVER_WAIT: Duration = Duration::from_millis(2);
const HANDOVER_GAP: Duration = Duration::from_millis(1);
/// Najdłuższe czekanie na commity innych wątków przed fsync ([`Pager::gather`]); krótszego niż `GATHER_MIN` nie warto zaczynać.
const GATHER_MAX: Duration = Duration::from_micros(400);
const GATHER_MIN: Duration = Duration::from_micros(50);
/// Maksymalna paczka stron dla grupowanego odczytu z WAL i zapisu do pliku bazy (~1 MiB).
const IO_BATCH: usize = 256;
/// Minimalna liczba nowych stron w transakcji, przy której zapisujemy je raz prosto do pliku bazy
/// zamiast podwójnie przez WAL (gdy archiwum PITR jest wyłączone).
const DIRECT_WRITE_MIN: usize = 256;
/// Maksymalna przerwa między sąsiednimi ramkami w WAL, przy której czytamy je jednym `read_at` (~64 KiB).
const WAL_READ_GAP: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Header {
    /// Wersja formatu zapisana w pliku. Przy zapisie nagłówka zawsze staje się bieżąca.
    pub version: u32,
    pub page_count: u64,
    pub freelist_head: PageId,
    /// Korzeń drzewa klucz–wartość (`db.put`/`db.get`).
    pub root: PageId,
    pub change_counter: u64,
    /// Korzeń drzewa katalogu SQL.
    pub catalog_root: PageId,
    pub schema_version: u64,
    /// Numer ostatniej zatwierdzonej transakcji (8e). W pamięci zawsze aktualny; w pliku – stan z ostatniej
    /// ramki nagłówka (checkpoint dopisuje „odświeżenie”, zanim wyczyści WAL).
    pub commit: u64,
    /// Losowy identyfikator „linii” bazy: ta sama baza i jej kopie `Encryption::Same` mają tę samą, odtworzona
    /// kopia (`restore`) dostaje nową. Segmenty archiwum WAL są oznaczone linią, więc się nie mieszają.
    pub lineage: u64,
}

/// Największa wartość licznika z nagłówka lub z WAL-a, w którą wierzymy.
const MAX_COUNTER: u64 = i64::MAX as u64;

impl Header {
    pub fn new() -> Header {
        Header {
            version: FORMAT_VERSION,
            page_count: 1,
            freelist_head: 0,
            root: 0,
            change_counter: 0,
            catalog_root: 0,
            schema_version: 0,
            commit: 0,
            lineage: 0,
        }
    }

    pub(crate) fn encode(&self, buf: &mut PageBuf) {
        buf.fill(0);
        buf[OFF_TYPE] = PageType::Header as u8;
        buf[8..16].copy_from_slice(MAGIC);
        put_u32(buf, 16, FORMAT_VERSION);
        put_u32(buf, 20, PAGE_SIZE as u32);
        put_u64(buf, 24, self.page_count);
        put_u64(buf, 32, self.freelist_head);
        put_u64(buf, 40, self.root);
        put_u64(buf, 48, self.change_counter);
        put_u64(buf, 56, self.catalog_root);
        put_u64(buf, 64, self.schema_version);
        put_u64(buf, 72, self.commit);
        put_u64(buf, 80, self.lineage);
        seal(buf, 0);
    }

    pub(crate) fn decode(buf: &PageBuf) -> Result<Header> {
        if &buf[8..16] != MAGIC {
            return Err(Error::Corruption("not a Jadeite database file".into()));
        }
        if !verify(buf, 0) {
            return Err(Error::Corruption("header checksum mismatch".into()));
        }
        let version = get_u32(buf, 16);
        if !(MIN_FORMAT_VERSION..=FORMAT_VERSION).contains(&version) {
            return Err(Error::Corruption(format!("unsupported format version {version}")));
        }
        let page_size = get_u32(buf, 20) as usize;
        if page_size != PAGE_SIZE {
            return Err(Error::Corruption(format!("unsupported page size {page_size}")));
        }
        let h = Header {
            version,
            page_count: get_u64(buf, 24),
            freelist_head: get_u64(buf, 32),
            root: get_u64(buf, 40),
            change_counter: get_u64(buf, 48),
            catalog_root: get_u64(buf, 56),
            schema_version: get_u64(buf, 64),
            commit: get_u64(buf, 72),
            lineage: get_u64(buf, 80),
        };
        if h.page_count == 0 {
            return Err(Error::Corruption("header claims zero pages".into()));
        }
        // Liczniki rosną po jednym, więc uczciwie nigdy tam nie dojdą, a dalsze dodawanie mogłoby się przepełnić.
        if [h.change_counter, h.schema_version, h.commit].iter().any(|&n| n > MAX_COUNTER) {
            return Err(Error::Corruption("header counter out of range".into()));
        }
        Ok(h)
    }
}

/// Czyta do `buf` blok klucza – pierwszą kopię, a gdy jest uszkodzona, drugą.
pub(crate) fn read_key_block(db: &dyn Storage, buf: &mut PageBuf) -> Result<bool> {
    let copies = (db.size()? / PAGE_SIZE as u64).min(2);
    for i in 0..copies {
        db.read_at(buf, i * PAGE_SIZE as u64)?;
        if crypto::is_key_block(buf) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Rozmiar strony na dysku, jeśli początek pliku bazy pozwala go ustalić.
fn known_page_len(db: &dyn Storage, buf: &mut PageBuf) -> Result<Option<usize>> {
    if read_key_block(db, buf)? {
        return Ok(Some(crypto::SEALED_PAGE));
    }
    if db.size()? < PAGE_SIZE as u64 {
        return Ok(None);
    }
    db.read_at(buf, 0)?;
    Ok((&buf[8..16] == MAGIC && buf[OFF_TYPE] == PageType::Header as u8 && verify(buf, 0)).then_some(PAGE_SIZE))
}

/// Odczyt stron (w Javie: interfejs). Implementują go widok czytelnika i widok pisarza,
/// więc ten sam kod B+drzewa działa na obu.
/// `Send`, bo wynik zapytania (`Rows`) trzyma źródło stron, a sterownik JDBC przekazuje połączenie
/// między wątkami (pula połączeń).
pub(crate) trait PageRead: Send {
    /// Strona do odczytu; referencja ważna do następnego wywołania.
    fn read(&mut self, id: PageId) -> Result<&PageBuf>;
    /// Czyta stronę i przekazuje ją do `f` bez klonowania `Arc` przy trafieniu we współdzielonym cache.
    fn visit_page(&mut self, id: PageId, f: &mut dyn FnMut(&PageBuf)) -> Result<()> {
        f(self.read(id)?);
        Ok(())
    }
    /// Czyta stronę prosto do `dst` z pominięciem współdzielonego cache (łańcuchy przepełnienia, kopia zapasowa).
    fn read_uncached(&mut self, id: PageId, dst: &mut PageBuf) -> Result<()>;
    fn header(&self) -> &Header;
    /// Zapamiętuje liść, w którym właśnie znaleziono klucz drzewa o korzeniu `root` – patrz [`PageWrite::recent_leaf`].
    /// `pos`: indeks komórki z kluczem ([`POS_UNKNOWN`], gdy klucza nie ma albo pozycja nie jest znana);
    /// `rightmost`: czy liść jest skrajnie prawy w drzewie (wolno dopisywać za jego ostatnim kluczem).
    fn note_leaf(&mut self, _root: PageId, _leaf: PageId, _pos: u16, _rightmost: bool) {}
    /// Czy to źródło stron należy do zaszyfrowanej bazy?
    fn is_encrypted(&self) -> bool {
        false
    }
    /// Czy to źródło stron pozwala zapisywać (czyli jest to [`WriteView`])?
    fn is_writable(&self) -> bool {
        false
    }
    /// Wykonuje `f` na [`WriteView`], jeśli to źródło stron jest zapisywalne. Zwraca `Ok(false)`, gdy jest tylko do odczytu.
    fn write_with(&mut self, _f: &mut dyn FnMut(&mut WriteView<'_>) -> Result<()>) -> Result<bool> {
        Ok(false)
    }
    /// Czy widać tu schemat zmieniony przez trwającą transakcję? Jego numeru wersji nie wolno użyć we wspólnej pamięci.
    fn has_private_schema(&self) -> bool {
        false
    }
    /// Numer trwającej transakcji piszącej (`txid_current`). Odczyt go nie ma.
    fn transaction_number(&self) -> Option<u64> {
        None
    }
}

/// Nieznana pozycja komórki w zapamiętanym liściu.
pub(crate) const POS_UNKNOWN: u16 = u16::MAX;

/// Zapamiętany liść drzewa: gdzie ostatnio znaleziono (albo trzymano) klucz.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct LeafMemo {
    pub leaf: PageId,
    /// Pozycja komórki z tym kluczem w liściu (`POS_UNKNOWN` = nieznana; przed użyciem trzeba sprawdzić).
    pub pos: u16,
    /// Czy liść był skrajnie prawy, gdy go zapamiętano (dzieje się tak tylko w transakcji piszącej).
    pub rightmost: bool,
}

const NO_MEMO: LeafMemo = LeafMemo { leaf: 0, pos: POS_UNKNOWN, rightmost: false };
const LEAF_SLOTS: usize = 4;

/// Zapamiętane liście kilku drzew naraz: INSERT z indeksami dotyka drzewa tabeli i każdego indeksu
/// przy każdym wierszu – z jednym miejscem pamięć wyrzucałaby się co operację.
#[derive(Clone, Copy)]
struct LeafMemos {
    /// (korzeń drzewa, liść); korzeń 0 = puste miejsce.
    slots: [(PageId, LeafMemo); LEAF_SLOTS],
    next: usize,
}

impl Default for LeafMemos {
    fn default() -> Self {
        LeafMemos { slots: [(0, NO_MEMO); LEAF_SLOTS], next: 0 }
    }
}

impl LeafMemos {
    /// Unieważnia wszystko (zmienił się układ stron: liście mogły się podzielić albo zniknąć).
    fn clear(&mut self) {
        for s in &mut self.slots {
            s.0 = 0;
        }
    }

    fn note(&mut self, root: PageId, memo: LeafMemo) {
        if let Some(s) = self.slots.iter_mut().find(|s| s.0 == root) {
            *s = (root, memo);
            return;
        }
        self.slots[self.next] = (root, memo);
        self.next = (self.next + 1) % LEAF_SLOTS;
    }

    fn recent(&self, root: PageId) -> Option<LeafMemo> {
        self.slots.iter().find(|s| s.0 == root).map(|s| s.1)
    }
}

/// Zapis stron – tylko w transakcji pisarza.
pub(crate) trait PageWrite: PageRead {
    /// Czy nowe duże wartości mają być kompresowane.
    fn compression(&self) -> bool;
    /// Czy bieżąca transakcja zapisuje logiczny dziennik brudnopisu (`concurrent_writes`).
    #[allow(dead_code)]
    fn is_logging(&self) -> bool {
        false
    }
    /// Strona do zmiany w miejscu (kopia prywatna transakcji).
    fn write(&mut self, id: PageId) -> Result<&mut PageBuf>;
    /// Strona do całkowitego nadpisania (bez czytania starej treści).
    fn overwrite(&mut self, id: PageId) -> Result<&mut PageBuf>;
    fn allocate(&mut self) -> Result<PageId>;
    fn free(&mut self, id: PageId) -> Result<()>;
    /// Nagłówek do zmiany (zostanie zapisany przy commicie).
    fn header_mut(&mut self) -> &mut Header;
    /// Zapamiętuje stan użytej sekwencji, żeby przetrwał powrót do savepointu.
    /// `false` = stanu nie trzeba teraz zapisywać (zrobi to commit brudnopisu).
    fn note_sequence(&mut self, _id: u32, _state: SequenceBytes) -> bool {
        true
    }
    /// Zmiana wpisu drzewa (`None` = usunięcie) – do dziennika brudnopisu ([`crate::draft`]).
    fn note_change(&mut self, _root: Root, _key: &[u8], _val: Option<&[u8]>) {}
    /// Powiadamia obserwatora korzenia (`CREATE INDEX CONCURRENTLY`) bez wpisywania do dziennika brudnopisu.
    fn note_watched(&mut self, _root: Root, _key: &[u8]) {}
    /// Logiczna zmiana wpisu indeksu GIN ze skompresowanymi listami kluczy (`add` = wstawienie/usunięcie).
    fn note_gin(&mut self, _root: PageId, _term: &[u8], _row_key: &[u8], _add: bool) {}
    /// Zmiana, której dziennik nie opisze. `disruptive` = psuje też dzienniki innych transakcji (czyści albo usuwa całe drzewo).
    fn note_unlogged(&mut self, _disruptive: bool) {}
    /// Ostatnio użyty liść drzewa o korzeniu `root`, jeśli od tego czasu układ stron się nie zmienił. Zmiana wiersza
    /// przed chwilą przeczytanego trafia dzięki temu prosto w jego stronę, bez drugiego schodzenia od korzenia.
    fn recent_leaf(&self, _root: PageId) -> Option<LeafMemo> {
        None
    }
}

impl<T: PageRead + ?Sized> PageRead for &mut T {
    fn read(&mut self, id: PageId) -> Result<&PageBuf> {
        (**self).read(id)
    }
    #[inline]
    fn visit_page(&mut self, id: PageId, f: &mut dyn FnMut(&PageBuf)) -> Result<()> {
        (**self).visit_page(id, f)
    }
    fn read_uncached(&mut self, id: PageId, dst: &mut PageBuf) -> Result<()> {
        (**self).read_uncached(id, dst)
    }
    fn header(&self) -> &Header {
        (**self).header()
    }
    fn note_leaf(&mut self, root: PageId, leaf: PageId, pos: u16, rightmost: bool) {
        (**self).note_leaf(root, leaf, pos, rightmost);
    }
    fn is_writable(&self) -> bool {
        (**self).is_writable()
    }
    fn is_encrypted(&self) -> bool {
        (**self).is_encrypted()
    }
    fn write_with(&mut self, f: &mut dyn FnMut(&mut WriteView<'_>) -> Result<()>) -> Result<bool> {
        (**self).write_with(f)
    }
    fn has_private_schema(&self) -> bool {
        (**self).has_private_schema()
    }
    fn transaction_number(&self) -> Option<u64> {
        (**self).transaction_number()
    }
}

/// Przekazuje wszystkie operacje na stronach, ale pomija zapis zmian B+drzewa do dziennika brudnopisu.
/// Używane przy zmianie skompresowanych list GIN, które zapisują do dziennika logiczne zdarzenie przez `note_gin`.
pub(crate) struct NoLog<'a, P: ?Sized>(pub(crate) &'a mut P);

impl<P: PageRead + ?Sized> PageRead for NoLog<'_, P> {
    fn read(&mut self, id: PageId) -> Result<&PageBuf> {
        self.0.read(id)
    }
    #[inline]
    fn visit_page(&mut self, id: PageId, f: &mut dyn FnMut(&PageBuf)) -> Result<()> {
        self.0.visit_page(id, f)
    }
    fn read_uncached(&mut self, id: PageId, dst: &mut PageBuf) -> Result<()> {
        self.0.read_uncached(id, dst)
    }
    fn header(&self) -> &Header {
        self.0.header()
    }
    fn note_leaf(&mut self, root: PageId, leaf: PageId, pos: u16, rightmost: bool) {
        self.0.note_leaf(root, leaf, pos, rightmost);
    }
    fn is_writable(&self) -> bool {
        self.0.is_writable()
    }
    fn is_encrypted(&self) -> bool {
        self.0.is_encrypted()
    }
    fn write_with(&mut self, f: &mut dyn FnMut(&mut WriteView<'_>) -> Result<()>) -> Result<bool> {
        self.0.write_with(f)
    }
    fn has_private_schema(&self) -> bool {
        self.0.has_private_schema()
    }
    fn transaction_number(&self) -> Option<u64> {
        self.0.transaction_number()
    }
}

impl<P: PageWrite + ?Sized> PageWrite for NoLog<'_, P> {
    fn compression(&self) -> bool {
        self.0.compression()
    }
    fn note_sequence(&mut self, id: u32, state: SequenceBytes) -> bool {
        self.0.note_sequence(id, state)
    }
    fn note_change(&mut self, _root: Root, _key: &[u8], _val: Option<&[u8]>) {}
    fn note_watched(&mut self, root: Root, key: &[u8]) {
        self.0.note_watched(root, key);
    }
    fn note_gin(&mut self, root: PageId, term: &[u8], row_key: &[u8], add: bool) {
        self.0.note_gin(root, term, row_key, add);
    }
    fn note_unlogged(&mut self, disruptive: bool) {
        self.0.note_unlogged(disruptive);
    }
    fn write(&mut self, id: PageId) -> Result<&mut PageBuf> {
        self.0.write(id)
    }
    fn overwrite(&mut self, id: PageId) -> Result<&mut PageBuf> {
        self.0.overwrite(id)
    }
    fn allocate(&mut self) -> Result<PageId> {
        self.0.allocate()
    }
    fn free(&mut self, id: PageId) -> Result<()> {
        self.0.free(id)
    }
    fn header_mut(&mut self) -> &mut Header {
        self.0.header_mut()
    }
    fn recent_leaf(&self, root: PageId) -> Option<LeafMemo> {
        self.0.recent_leaf(root)
    }
}

impl<T: PageWrite + ?Sized> PageWrite for &mut T {
    fn compression(&self) -> bool {
        (**self).compression()
    }
    fn is_logging(&self) -> bool {
        (**self).is_logging()
    }
    fn note_sequence(&mut self, id: u32, state: SequenceBytes) -> bool {
        (**self).note_sequence(id, state)
    }
    fn note_change(&mut self, root: Root, key: &[u8], val: Option<&[u8]>) {
        (**self).note_change(root, key, val);
    }
    fn note_watched(&mut self, root: Root, key: &[u8]) {
        (**self).note_watched(root, key);
    }
    fn note_gin(&mut self, root: PageId, term: &[u8], row_key: &[u8], add: bool) {
        (**self).note_gin(root, term, row_key, add);
    }
    fn note_unlogged(&mut self, disruptive: bool) {
        (**self).note_unlogged(disruptive);
    }
    fn write(&mut self, id: PageId) -> Result<&mut PageBuf> {
        (**self).write(id)
    }
    fn overwrite(&mut self, id: PageId) -> Result<&mut PageBuf> {
        (**self).overwrite(id)
    }
    fn allocate(&mut self) -> Result<PageId> {
        (**self).allocate()
    }
    fn free(&mut self, id: PageId) -> Result<()> {
        (**self).free(id)
    }
    fn header_mut(&mut self) -> &mut Header {
        (**self).header_mut()
    }
    fn recent_leaf(&self, root: PageId) -> Option<LeafMemo> {
        (**self).recent_leaf(root)
    }
}

/// Sprawdzenie przed każdym odczytem strony: poprawny numer i czy instrukcji nie przerwano.
fn check_id(id: PageId, header: &Header) -> Result<()> {
    interrupt::check()?;
    if id == 0 || id >= header.page_count {
        return Err(Error::Corruption(format!(
            "page reference {id} out of range (page count {})",
            header.page_count
        )));
    }
    Ok(())
}

/// Wszystkie strony z listy wolnych (do sprawdzania integralności).
pub(crate) fn freelist_pages<P: PageRead + ?Sized>(p: &mut P) -> Result<Vec<PageId>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut id = p.header().freelist_head;
    while id != 0 {
        if !seen.insert(id) {
            return Err(Error::Corruption(format!("cycle in free list at page {id}")));
        }
        let buf = p.read(id)?;
        if buf[OFF_TYPE] != PageType::FreeList as u8 {
            return Err(Error::Corruption(format!("page {id} on free list is not free")));
        }
        out.push(id);
        id = get_u64(buf, 8);
    }
    Ok(out)
}

/// Grupuje zapisy kolejnych stron do pliku bazy w ciągi do ~1 MiB (zamiast jednego `write_at` na stronę).
struct DbWriter<'a> {
    db: &'a dyn Storage,
    page_len: usize,
    buf: Vec<u8>,
    run_start: PageId,
    run_len: usize,
}

impl<'a> DbWriter<'a> {
    fn new(db: &'a dyn Storage, page_len: usize) -> DbWriter<'a> {
        DbWriter { db, page_len, buf: Vec::new(), run_start: 0, run_len: 0 }
    }

    fn flush(&mut self) -> Result<()> {
        if self.run_len > 0 {
            self.db.write_at(&self.buf, crypto::page_offset(self.page_len, self.run_start))?;
            self.buf.clear();
            self.run_len = 0;
        }
        Ok(())
    }

    fn push_raw(&mut self, id: PageId, raw: &[u8]) -> Result<()> {
        debug_assert_eq!(raw.len(), self.page_len);
        if id == KEY_PAGE {
            self.flush()?;
            return crypto::write_raw(self.db, id, raw);
        }
        if self.run_len > 0 && (id != self.run_start + self.run_len as u64 || self.run_len >= IO_BATCH) {
            self.flush()?;
        }
        if self.run_len == 0 {
            self.run_start = id;
        }
        self.buf.extend_from_slice(raw);
        self.run_len += 1;
        Ok(())
    }

    fn push_encoded(&mut self, id: PageId, layout: &Layout, page: &PageBuf) -> Result<()> {
        debug_assert_ne!(id, KEY_PAGE);
        if self.run_len > 0 && (id != self.run_start + self.run_len as u64 || self.run_len >= IO_BATCH) {
            self.flush()?;
        }
        if self.run_len == 0 {
            self.run_start = id;
        }
        let at = self.buf.len();
        self.buf.resize(at + self.page_len, 0);
        layout.encode(id, page, &mut self.buf[at..at + self.page_len])?;
        self.run_len += 1;
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.flush()
    }
}

/// Buforowany czytnik ramek WAL: dla sekwencyjnych offsetów (masowy zapis, spill) czyta do ~1 MiB naraz,
/// a dla rozrzuconych (losowe małe commity) tylko pojedynczą stronę bez amplifikacji odczytu.
struct WalReader<'a> {
    wal: &'a dyn Storage,
    page_len: usize,
    buf: Vec<u8>,
    win_start: u64,
}

impl<'a> WalReader<'a> {
    fn new(wal: &'a dyn Storage, page_len: usize) -> WalReader<'a> {
        WalReader { wal, page_len, buf: Vec::new(), win_start: 0 }
    }

    fn read_page(&mut self, off: u64, upcoming: impl Iterator<Item = u64>) -> Result<&[u8]> {
        let page_len = self.page_len as u64;
        let win_end = self.win_start + self.buf.len() as u64;
        if off < self.win_start || off + page_len > win_end {
            let max_span = (IO_BATCH * (crate::wal::FRAME_HDR + self.page_len)) as u64;
            let mut end = off + page_len;
            for next in upcoming {
                if next < end || next - end > WAL_READ_GAP || next + page_len - off > max_span {
                    break;
                }
                end = next + page_len;
            }
            let len = (end - off) as usize;
            self.buf.resize(len, 0);
            if let Err(e) = self.wal.read_at(&mut self.buf, off) {
                self.buf.clear();
                self.win_start = 0;
                return Err(e.into());
            }
            self.win_start = off;
        }
        let at = (off - self.win_start) as usize;
        Ok(&self.buf[at..at + self.page_len])
    }
}

/// Wersje stron w WAL: numer strony → [(LSN, offset ramki)], rosnąco po LSN.
#[derive(Default)]
struct Versions {
    pages: PageMap<Vec<(u64, u64)>>,
}

impl Versions {
    /// Najnowsza wersja strony widoczna w snapshocie `lsn`.
    fn lookup(&self, id: PageId, lsn: u64) -> Option<(u64, u64)> {
        let v = self.pages.get(&id)?;
        let i = v.partition_point(|&(l, _)| l <= lsn);
        (i > 0).then(|| v[i - 1])
    }
}

/// Część rejestru czytelników. Rejestr jest podzielony na [`READER_SHARDS`] części, a każdy
/// wątek używa „swojej” – czytelnicy z różnych wątków nie walczą o jedną blokadę.
/// Każda część ma własną kopię stanu widocznego (commit aktualizuje wszystkie – rzadko;
/// czytelnik czyta tylko swoją – często).
struct ReadState {
    /// Ostatni commit widoczny dla nowych czytelników.
    visible_lsn: u64,
    visible_header: Header,
    /// Liczba czytelników na bieżącym `visible_lsn` (bez alokacji `BTreeMap` przy każdym `snapshot()`).
    current_readers: usize,
    /// Starsze aktywne snapshoty (`lsn < visible_lsn`): LSN → liczba czytelników.
    readers: BTreeMap<u64, usize>,
}

pub(crate) const READER_SHARDS: usize = 16;

/// Numer części rejestru dla bieżącego wątku (stały przez cały czas życia wątku).
pub(crate) fn reader_shard() -> usize {
    use crate::sync::atomic::AtomicUsize;
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    thread_local! {
        static SHARD: usize = NEXT.fetch_add(1, Ordering::Relaxed) % READER_SHARDS;
    }
    #[cfg(test)]
    if let Some(i) = crate::sync::sched::index() {
        return i % READER_SHARDS; // pod planistą nie może zależeć od innych testów w tym procesie
    }
    SHARD.with(|s| *s)
}

/// Wszystko, co należy do pisarza. Jest jeden egzemplarz – kto go trzyma, ten pisze.
pub(crate) struct WriterState {
    wal: WalWriter,
    /// Nagłówek po ostatnim zapisanym commicie.
    header: Header,
    /// LSN ostatniego zapisanego commitu (może jeszcze czekać na fsync).
    written_lsn: u64,
    /// Wszystkie wersje o LSN ≤ tej wartości są już w pliku bazy.
    checkpointed_lsn: u64,
    /// Liczba ramek w WAL przy ostatnim checkpoincie (próg następnego).
    frames_at_checkpoint: u64,
    /// Nagłówek z ostatniej ramki nagłówka w WAL (albo z pliku bazy). Gdy różni się od `header`
    /// (numer transakcji rośnie bez zapisu nagłówka), checkpoint najpierw dopisuje „odświeżenie”.
    on_disk: Header,
    /// Czas ostatniego commitu (µs) – czasy commitów nie maleją, nawet gdy zegar się cofnie.
    last_time: i64,
}

struct SyncState {
    durable_lsn: u64,
    /// Commity zapisane, ale czekające na fsync (tryb `Full` albo `synchronous_commit = on`), rosnąco po LSN.
    waiting: VecDeque<(u64, Header)>,
    /// Ile commitów czekało pod koniec ostatniego fsync (objęte nim i te, które przyszły w jego trakcie) – tylu można się znów spodziewać.
    group: usize,
    /// Ile trwał ostatni fsync.
    sync_time: Duration,
    /// Ktoś czeka w [`Pager::gather`], więc nowy commit ma go obudzić.
    gathering: bool,
}

/// Miejsce, w którym leży wolny pisarz, i kolejka czekających na niego.
struct WriterSlot {
    state: Option<WriterState>,
    queue: VecDeque<Arc<Waiter>>,
    /// Leżący tu pisarz jest dla pierwszego z kolejki, nikt inny nie może go wziąć.
    reserved: bool,
    last_handover: Option<Instant>,
}

struct Waiter {
    since: Instant,
    free: Condvar,
}

pub(crate) struct Pager {
    db: Box<dyn Storage>,
    wal: Box<dyn Storage>,
    layout: Layout,
    /// Aktualny blok klucza zaszyfrowanej bazy (do kopii zapasowej z tym samym hasłem).
    key_block: Mutex<Option<Box<PageBuf>>>,
    compression: bool,
    sync: SyncMode,
    busy_timeout: Duration,
    /// Ile prywatnych stron może mieć transakcja, zanim nadmiar trafi do WAL.
    dirty_limit: usize,
    /// Pusta strona, wzór dla nowych stron pisarza: `Arc::new([0; 4096])` buduje ją najpierw na stosie, więc kosztuje dodatkową kopię.
    /// Tylko dla pisarza: czytelnicy z wielu wątków dławiliby się na jej wspólnym liczniku odwołań.
    zero: Arc<PageBuf>,
    cache: PageCache,
    versions: RwLock<Versions>,
    /// Liczba stron w indeksie wersji; 0 = wszystko jest w pliku bazy (szybka ścieżka odczytu).
    versioned: AtomicUsize,
    read_state: Vec<Padded<Mutex<ReadState>>>,
    writer: Mutex<WriterSlot>,
    /// Właściciel blokad wierszy, który trzyma pisarza (0 = nieznany); ustawia `Db`, zeruje oddanie pisarza.
    holder: Arc<AtomicU64>,
    /// Największy numer transakcji wydany brudnopisowi ([`WriteView::number`]).
    given_numbers: AtomicU64,
    sync_lock: Mutex<()>,
    sync_state: Mutex<SyncState>,
    /// Przybył commit, na który czeka [`Pager::gather`].
    commit_arrived: Condvar,
    /// Ustawiane po błędzie fsync lub checkpointu: stan pliku jest niepewny, więc dalsze
    /// zapisy są odrzucane do ponownego otwarcia bazy.
    poisoned: AtomicBool,
    /// Katalog archiwum WAL (8e): przed każdym czyszczeniem WAL-a jego zatwierdzone ramki trafiają tam
    /// jako segment.
    archive: Option<std::path::PathBuf>,
    /// Liczba aktywnych obserwatorów zmian korzeni drzew (`CREATE INDEX CONCURRENTLY`).
    watch_count: AtomicUsize,
    /// Szybka ścieżka dla dokładnie jednego obserwowanego korzenia (0 = brak lub więcej niż jeden).
    watch_single_root: AtomicU64,
    watches: Mutex<Vec<Arc<Mutex<WatchInner>>>>,
}

struct WatchInner {
    root: PageId,
    dirty_keys: HashSet<Vec<u8>>,
    rescan: bool,
}

/// Obserwator zmian wierszy w drzewie `root` na czas budowy indeksu bez blokady pisarza.
pub(crate) struct RootWatch<'a> {
    pager: &'a Pager,
    inner: Arc<Mutex<WatchInner>>,
}

impl RootWatch<'_> {
    pub fn take(&self) -> (HashSet<Vec<u8>>, bool) {
        let mut inner = lock(&self.inner);
        let keys = std::mem::take(&mut inner.dirty_keys);
        let rescan = std::mem::take(&mut inner.rescan);
        (keys, rescan)
    }
}

impl Drop for RootWatch<'_> {
    fn drop(&mut self) {
        let mut list = lock(&self.pager.watches);
        list.retain(|w| !Arc::ptr_eq(w, &self.inner));
        let single = if list.len() == 1 { lock(&list[0]).root } else { 0 };
        self.pager.watch_single_root.store(single, Ordering::Release);
        self.pager.watch_count.store(list.len(), Ordering::Release);
    }
}

impl Pager {
    /// Otwiera bazę: kopiuje zatwierdzone transakcje z WAL do pliku bazy (odtwarzanie po
    /// awarii) i czyści WAL.
    pub fn open(db: Box<dyn Storage>, wal: Box<dyn Storage>, options: &Options) -> Result<Pager> {
        let (mut writer, recovered) = WalWriter::open(&*wal)?;
        let mut buf = Box::new([0u8; PAGE_SIZE]);
        let recovered_any = !recovered.pages.is_empty();
        if recovered_any {
            // Cudzy WAL obok pliku bazy zniszczyłby ją, więc rodzaj stron musi się zgadzać.
            // (Nie da się go ustalić, gdy awaria przerwała zapis pierwszych bajtów pliku.)
            if let Some(len) = known_page_len(&*db, &mut buf)?
                && len != writer.page_len()
            {
                return Err(Error::Corruption("the WAL file belongs to a different database".into()));
            }
            // WAL musi być trwały, zanim zaczniemy zmieniać plik bazy (inaczej po kolejnej
            // awarii plik bazy byłby częściowo nowy, a WAL – źródło reszty zmian – mógłby zniknąć).
            wal.sync()?;
            let mut latest = PageMap::default();
            for (page, off) in recovered.pages {
                latest.insert(page, off);
            }
            let mut pages: Vec<_> = latest.into_iter().collect();
            pages.sort_unstable();
            // Każda strona dopisana za końcem pliku ma ramkę, więc numer ponad tę sumę to albo strona ucięta przez VACUUM (niepotrzebna),
            // albo uszkodzenie: zapisanie jej zrobiłoby z bazy plik wielkości petabajtów. Braki wykryje sprawdzenie długości niżej.
            let end = db.size()? / writer.page_len() as u64 + 1 + pages.len() as u64;
            pages.retain(|&(page, _)| page < end || page == KEY_PAGE);
            let mut wal_in = WalReader::new(&*wal, writer.page_len());
            let mut db_out = DbWriter::new(&*db, writer.page_len());
            for (i, &(page, off)) in pages.iter().enumerate() {
                // postać dyskowa jest w WAL i w pliku bazy ta sama – hasło nie jest tu potrzebne
                let raw = wal_in.read_page(off, pages[i + 1..].iter().map(|&(_, o)| o))?;
                db_out.push_raw(page, raw)?;
            }
            db_out.finish()?;
            db.sync()?;
            // WAL w wersji 2 czyści dopiero checkpoint na końcu otwarcia (po archiwizacji i zapisaniu
            // numeru ostatniej transakcji); do starego WAL-a nie da się dopisać ramek nowej postaci.
            if writer.last_commit().number == 0 {
                writer.reset(&*wal)?;
            }
        }

        let db_len = db.size()?;
        let fresh = db_len == 0; // nowa baza (albo awaria przed pierwszym commitem – też nic w niej nie ma)
        if !fresh && db_len < PAGE_SIZE as u64 {
            return Err(Error::Corruption("file too short to be a database".into()));
        }
        let password = options.password.as_ref();
        let mut key_block = None;
        let mut current_key_block = None;
        let layout = if fresh {
            match password {
                Some(p) => {
                    let cipher = Cipher::generate()?;
                    let block = cipher.key_block(p)?;
                    current_key_block = Some(block.clone());
                    key_block = Some(block);
                    Layout::Encrypted(Box::new(cipher))
                }
                None => Layout::Plain,
            }
        } else if read_key_block(&*db, &mut buf)? {
            let cipher = Cipher::unlock(&buf, password)?;
            crypto::repair_key_blocks(&*db, &buf)?;
            current_key_block = Some(buf.clone());
            Layout::Encrypted(Box::new(cipher))
        } else {
            Layout::Plain
        };
        let mut header = if fresh {
            Header::new()
        } else {
            layout.read(&*db, crypto::page_offset(layout.page_len(), 0), 0, &mut buf)?;
            let header = Header::decode(&buf)?;
            if matches!(layout, Layout::Plain) && password.is_some() {
                return Err(Error::NotEncrypted);
            }
            header
        };
        let expected_len = crypto::page_offset(layout.page_len(), header.page_count);
        if !fresh && expected_len > db_len {
            return Err(Error::Corruption(format!(
                "header claims {} pages but file has {db_len} bytes",
                header.page_count
            )));
        }
        if !fresh && db_len > expected_len {
            db.set_len(expected_len)?;
            db.sync()?;
        }
        writer.set_page_len(&*wal, layout.page_len())?;
        let on_disk = header;
        if let Some(last) = recovered.last {
            if last.number > MAX_COUNTER {
                return Err(Error::Corruption("WAL transaction number out of range".into()));
            }
            header.commit = header.commit.max(last.number);
        }
        let last_time = recovered.last.map_or(0, |c| c.time);

        let cache_pages = options.cache_pages.max(8);
        let pager = Pager {
            db,
            wal,
            layout,
            key_block: Mutex::new(current_key_block),
            compression: options.compression,
            sync: options.sync,
            busy_timeout: options.busy_timeout,
            dirty_limit: cache_pages,
            zero: Arc::new([0u8; PAGE_SIZE]),
            cache: PageCache::new(cache_pages),
            versions: RwLock::new(Versions::default()),
            versioned: AtomicUsize::new(0),
            read_state: (0..READER_SHARDS)
                .map(|_| {
                    Padded(Mutex::new(ReadState {
                        visible_lsn: 0,
                        visible_header: header,
                        current_readers: 0,
                        readers: BTreeMap::new(),
                    }))
                })
                .collect(),
            writer: Mutex::new(WriterSlot {
                state: Some(WriterState {
                    wal: writer,
                    header,
                    written_lsn: 0,
                    checkpointed_lsn: 0,
                    frames_at_checkpoint: 0,
                    on_disk,
                    last_time,
                }),
                queue: VecDeque::new(),
                reserved: false,
                last_handover: None,
            }),
            holder: Arc::default(),
            given_numbers: AtomicU64::new(0),
            sync_lock: Mutex::new(()),
            sync_state: Mutex::new(SyncState { durable_lsn: 0, waiting: VecDeque::new(), group: 0, sync_time: Duration::ZERO, gathering: false }),
            commit_arrived: Condvar::new(),
            poisoned: AtomicBool::new(false),
            archive: options.wal_archive.clone(),
            watch_count: AtomicUsize::new(0),
            watch_single_root: AtomicU64::new(0),
            watches: Mutex::new(Vec::new()),
        };
        if fresh {
            // Nagłówek nowej bazy też idzie przez WAL – utworzenie jest atomowe.
            // Blok klucza jest w tej samej transakcji: albo jest cała zaszyfrowana baza, albo nic.
            let mut w = pager.begin()?;
            if let Some(block) = key_block {
                w.dirty.insert(KEY_PAGE, Arc::from(block));
            }
            w.header_dirty = true;
            w.commit()?;
        }
        if fresh || recovered_any {
            // Archiwum (gdy go nie ma albo jest niedostępne, WAL zostaje do następnego checkpointu).
            pager.checkpoint_quiet()?;
        }
        Ok(pager)
    }

    fn poison(&self) {
        self.poisoned.store(true, Ordering::SeqCst);
    }

    fn check_poisoned(&self) -> Result<()> {
        if self.poisoned.load(Ordering::SeqCst) {
            return Err(Error::Io(io::Error::other(
                "database is unusable after an earlier write failure; reopen it",
            )));
        }
        Ok(())
    }

    // ---------------------------------------------------------------- odczyt

    /// Rejestruje czytelnika i zwraca jego snapshot (stan ostatniego widocznego commitu).
    pub fn snapshot(&self) -> Snapshot<'_> {
        let shard = reader_shard();
        // Odczyt stanu widocznego i rejestracja pod tą samą blokadą: checkpoint (który blokuje
        // wszystkie części) albo widzi tego czytelnika, albo czytelnik widzi już nowy stan.
        let mut rs = lock(&self.read_state[shard]);
        let (lsn, header) = (rs.visible_lsn, rs.visible_header);
        rs.current_readers += 1;
        Snapshot { pager: self, lsn, header, shard }
    }

    fn unregister(&self, lsn: u64, shard: usize) {
        let mut rs = lock(&self.read_state[shard]);
        if lsn == rs.visible_lsn {
            rs.current_readers -= 1;
            return;
        }
        if let Some(n) = rs.readers.get_mut(&lsn) {
            *n -= 1;
            if *n == 0 {
                rs.readers.remove(&lsn);
            }
        }
    }

    /// Wersja strony widoczna w snapshocie `lsn`.
    fn get_page(&self, id: PageId, lsn: u64) -> Result<Arc<PageBuf>> {
        self.page_version(id, lsn, true)
    }

    /// Próbuje wykonać `f` na stronie wprost ze współdzielonego cache, bez klonowania `Arc`.
    /// `None` = strona nie jest w cache (trzeba wczytać przez `get_page`).
    #[inline]
    fn with_cached<R>(&self, id: PageId, lsn: u64, f: impl FnOnce(&PageBuf) -> R) -> Option<R> {
        if self.versioned.load(Ordering::Acquire) == 0 {
            return self.cache.with_page((id, 0), f);
        }
        let v = self.versions.read().unwrap_or_else(|e| e.into_inner());
        let key = match v.lookup(id, lsn) {
            Some((vlsn, _)) => (id, vlsn),
            None => (id, 0),
        };
        drop(v);
        self.cache.with_page(key, f)
    }

    /// Pisarz ma już własną kopię strony `id`: wersja z jego snapshotu przyda się tylko innym czytelnikom.
    fn demote(&self, id: PageId, lsn: u64) {
        let version = if self.versioned.load(Ordering::Acquire) == 0 {
            0
        } else {
            let v = self.versions.read().unwrap_or_else(|e| e.into_inner());
            v.lookup(id, lsn).map_or(0, |f| f.0)
        };
        self.cache.demote((id, version));
    }

    /// Jak `get_page`; `keep = false` nie wkłada przeczytanej strony do cache
    /// (kopia całej bazy nie wypycha z niego często używanych stron).
    #[inline]
    fn page_version(&self, id: PageId, lsn: u64, keep: bool) -> Result<Arc<PageBuf>> {
        if self.versioned.load(Ordering::Acquire) == 0 {
            return self.load_from_db(id, keep);
        }
        let v = self.versions.read().unwrap_or_else(|e| e.into_inner());
        let Some((vlsn, off)) = v.lookup(id, lsn) else {
            drop(v);
            return self.load_from_db(id, keep);
        };
        if let Some(p) = self.cache.get((id, vlsn)) {
            return Ok(p);
        }
        // Czytamy pod blokadą odczytu indeksu: reset WAL (pod blokadą zapisu) nie może
        // w tym czasie nadpisać ramki.
        let page = self.load(&*self.wal, off, id)?;
        drop(v);
        if keep {
            self.cache.insert((id, vlsn), page.clone());
        }
        Ok(page)
    }

    /// Czyta wersję strony widoczną w snapshocie `lsn` prosto do `dst`, z pominięciem współdzielonego cache
    /// (bez `Arc::new`, blokad cache i wypychania gorących stron drzewa).
    #[inline]
    fn read_uncached(&self, id: PageId, lsn: u64, dst: &mut PageBuf) -> Result<()> {
        if self.versioned.load(Ordering::Acquire) == 0 {
            return self.load_into(&*self.db, crypto::page_offset(self.layout.page_len(), id), id, dst);
        }
        let v = self.versions.read().unwrap_or_else(|e| e.into_inner());
        match v.lookup(id, lsn) {
            Some((_, off)) => self.load_into(&*self.wal, off, id, dst),
            None => {
                drop(v);
                self.load_into(&*self.db, crypto::page_offset(self.layout.page_len(), id), id, dst)
            }
        }
    }

    fn load_from_db(&self, id: PageId, keep: bool) -> Result<Arc<PageBuf>> {
        if let Some(p) = self.cache.get((id, 0)) {
            return Ok(p);
        }
        let page = self.load(&*self.db, crypto::page_offset(self.layout.page_len(), id), id)?;
        if keep {
            self.cache.insert((id, 0), page.clone());
        }
        Ok(page)
    }

    /// Strona wypchnięta do WAL przez trwającą transakcję: z cache albo z ramki.
    fn load_pending(&self, f: &FrameRef) -> Result<Arc<PageBuf>> {
        if let Some(p) = self.cache.get((f.page, f.lsn)) {
            return Ok(p);
        }
        let page = self.load(&*self.wal, f.off, f.page)?;
        self.cache.insert((f.page, f.lsn), page.clone());
        Ok(page)
    }

    /// Czyta i sprawdza stronę – od razu do `Arc`, bez kopiowania gotowej strony.
    fn load(&self, file: &dyn Storage, off: u64, id: PageId) -> Result<Arc<PageBuf>> {
        let mut page = Arc::new([0u8; PAGE_SIZE]);
        let buf = Arc::get_mut(&mut page).expect("not shared yet");
        self.load_into(file, off, id, buf)?;
        Ok(page)
    }

    #[inline]
    fn load_into(&self, file: &dyn Storage, off: u64, id: PageId, buf: &mut PageBuf) -> Result<()> {
        self.layout.read(file, off, id, buf)?;
        if !verify(buf, id) {
            return Err(Error::Corruption(format!("checksum mismatch on page {id}")));
        }
        Ok(())
    }

    // ---------------------------------------------------------------- zapis

    /// Rozpoczyna transakcję pisarza; czeka na poprzedniego do `busy_timeout`.
    pub fn begin(&self) -> Result<WriteView<'_>> {
        self.begin_within(self.busy_timeout)
    }

    /// Wspólny znacznik właściciela pisarza (dla blokad wierszy).
    pub fn holder(&self) -> Arc<AtomicU64> {
        self.holder.clone()
    }

    pub fn busy_timeout(&self) -> Duration {
        self.busy_timeout
    }

    /// Jak [`begin`](Pager::begin), ale czeka najwyżej `timeout` (zero = wcale).
    pub fn begin_within(&self, timeout: Duration) -> Result<WriteView<'_>> {
        let mut slot = lock(&self.writer);
        let st = match if slot.reserved { None } else { slot.state.take() } {
            Some(st) => {
                drop(slot);
                st
            }
            None => self.wait_for_writer(slot, timeout)?,
        };
        let view = WriteView {
            pager: self,
            header: st.header,
            base_lsn: st.written_lsn,
            base: st.header,
            log: None,
            stale: false,
            unlogged: false,
            disruptive: false,
            st: Some(st),
            dirty: PageMap::default(),
            spill_from: 0,
            header_dirty: false,
            last: None,
            reads: 0,
            upper: None,
            leaf: LeafMemos::default(),
            points: Vec::new(),
            sequences: Vec::new(),
            watched: Vec::new(),
            number: AtomicU64::new(0),
        };
        self.check_poisoned()?; // przy błędzie `view` oddaje stan pisarza w Drop
        Ok(view)
    }

    /// Pusty brudnopis bez pisarza: stan bazowy nada mu dopiero [`WriteView::resume`].
    pub fn draft(&self) -> WriteView<'_> {
        WriteView {
            pager: self,
            st: None,
            dirty: PageMap::default(),
            spill_from: 0,
            header: Header::new(),
            header_dirty: false,
            base_lsn: 0,
            base: Header::new(),
            log: Some(Box::default()),
            stale: true,
            unlogged: false,
            disruptive: false,
            last: None,
            reads: 0,
            upper: None,
            leaf: LeafMemos::default(),
            points: Vec::new(),
            sequences: Vec::new(),
            watched: Vec::new(),
            number: AtomicU64::new(0),
        }
    }

    /// Rejestruje obserwatora zmian kluczy w drzewie `root` (wywoływane pod blokadą pisarza).
    pub fn watch_root(&self, root: PageId) -> RootWatch<'_> {
        let inner = Arc::new(Mutex::new(WatchInner { root, dirty_keys: HashSet::new(), rescan: false }));
        let mut list = lock(&self.watches);
        list.push(inner.clone());
        let single = if list.len() == 1 { root } else { 0 };
        self.watch_single_root.store(single, Ordering::Release);
        self.watch_count.store(list.len(), Ordering::Release);
        RootWatch { pager: self, inner }
    }

    fn is_root_watched(&self, root: PageId) -> bool {
        if self.watch_count.load(Ordering::Acquire) == 0 {
            return false;
        }
        let single = self.watch_single_root.load(Ordering::Acquire);
        if single != 0 {
            return single == root;
        }
        let list = lock(&self.watches);
        list.iter().any(|w| lock(w).root == root)
    }

    fn notify_watches(&self, keys: &[(PageId, Vec<u8>)], rescan: bool) {
        let list = lock(&self.watches);
        for w in list.iter() {
            let mut inner = lock(w);
            if rescan {
                inner.rescan = true;
            } else {
                for (r, k) in keys {
                    if *r == inner.root {
                        inner.dirty_keys.insert(k.clone());
                    }
                }
            }
        }
    }

    /// Czeka, aż commit `lsn` będzie widoczny dla nowych snapshotów (bez luki między fazami `CONCURRENTLY`).
    pub fn ensure_visible(&self, lsn: u64) -> Result<()> {
        if lsn == 0 || lock(&self.read_state[0]).visible_lsn >= lsn {
            return Ok(());
        }
        self.sync_to(lsn, false)
    }

    /// Czeka w kolejce na pisarza, najwyżej `timeout`.
    fn wait_for_writer(&self, mut slot: MutexGuard<'_, WriterSlot>, timeout: Duration) -> Result<WriterState> {
        let since = crate::sync::now();
        let deadline = since.checked_add(timeout);
        let me = Arc::new(Waiter { since, free: Condvar::new() });
        slot.queue.push_back(me.clone());
        let result = loop {
            let first = slot.queue.front().is_some_and(|w| Arc::ptr_eq(w, &me));
            // najpierw wolny pisarz, potem przerwanie i termin: obudzony wątek musi go wziąć, bo innego już nikt nie obudzi
            if (first || !slot.reserved)
                && let Some(st) = slot.state.take()
            {
                slot.reserved = false;
                break Ok(st);
            }
            let interruptible = match interrupt::check_interrupt() {
                Ok(i) => i,
                Err(e) => break Err(e),
            };
            let mut wait = Duration::from_secs(3600); // bez terminu: i tak czekamy w pętli
            if let Some(d) = deadline {
                wait = d.saturating_duration_since(crate::sync::now());
                if wait.is_zero() {
                    break Err(Error::Busy);
                }
            }
            if interruptible {
                wait = wait.min(INTERRUPT_POLL);
            }
            slot = me.free.wait_timeout(slot, wait).unwrap_or_else(|e| e.into_inner()).0;
        };
        slot.queue.retain(|w| !Arc::ptr_eq(w, &me));
        result
    }

    /// Oddaje pisarza i budzi pierwszego z kolejki. Zwykle może go ubiec wątek, który właśnie działa (tak jest najszybciej); kto czeka już
    /// długo, dostaje pisarza na wyłączność.
    fn release(&self, st: WriterState) {
        self.holder.store(0, Ordering::Release);
        let mut slot = lock(&self.writer);
        slot.state = Some(st);
        let Some(first) = slot.queue.front().cloned() else { return };
        let now = crate::sync::now();
        if now.saturating_duration_since(first.since) >= HANDOVER_WAIT
            && slot.last_handover.is_none_or(|t| now.saturating_duration_since(t) >= HANDOVER_GAP)
        {
            slot.reserved = true;
            slot.last_handover = Some(now);
        }
        drop(slot);
        first.free.notify_one();
    }

    /// Tryb trwałości, z którym otwarto bazę.
    pub fn sync_mode(&self) -> SyncMode {
        self.sync
    }

    /// Dodaje zatwierdzone ramki do indeksu wersji.
    fn publish(&self, frames: &[FrameRef]) {
        let mut v = self.versions.write().unwrap_or_else(|e| e.into_inner());
        for f in frames {
            v.pages.entry(f.page).or_default().push((f.lsn, f.off));
        }
        self.versioned.store(v.pages.len(), Ordering::Release);
    }

    /// Ogłasza commit nowym czytelnikom. Bierze wszystkie części rejestru naraz (w tej samej kolejności co checkpoint): przy braniu po jednej
    /// jeden wątek widziałby już nowy stan, a drugi, zaczynający po nim, jeszcze stary.
    fn set_visible(&self, lsn: u64, header: Header) {
        let mut parts: [_; READER_SHARDS] = std::array::from_fn(|i| lock(&self.read_state[i]));
        for rs in &mut parts {
            if lsn > rs.visible_lsn {
                if rs.current_readers > 0 {
                    let (old_lsn, old_n) = (rs.visible_lsn, rs.current_readers);
                    *rs.readers.entry(old_lsn).or_insert(0) += old_n;
                    rs.current_readers = 0;
                }
                rs.visible_lsn = lsn;
                rs.visible_header = header;
            }
        }
    }

    /// Group commit: czeka, aż commit `lsn` będzie trwały. Pierwszy czekający robi fsync,
    /// który obejmuje też commity innych wątków zapisane przed nim.
    /// `gather`: wolno chwilę poczekać na commity innych (nie, gdy wołający trzyma pisarza, bo wtedy nikt nie przyjdzie).
    fn sync_to(&self, lsn: u64, gather: bool) -> Result<()> {
        if lock(&self.sync_state).durable_lsn >= lsn {
            return Ok(());
        }
        let _g = lock(&self.sync_lock);
        let target = {
            let mut s = lock(&self.sync_state);
            if s.durable_lsn >= lsn {
                return Ok(()); // ktoś inny zrobił fsync za nas
            }
            if gather {
                s = self.gather(s);
            }
            s.waiting.back().map_or(lsn, |w| w.0)
        };
        let start = crate::sync::now();
        if let Err(e) = self.wal.sync() {
            self.poison();
            return Err(e.into());
        }
        {
            let mut s = lock(&self.sync_state);
            s.group = s.waiting.len();
            s.sync_time = crate::sync::now().saturating_duration_since(start);
        }
        self.mark_durable(target);
        Ok(())
    }

    /// Chwila przed fsync na commity wątków, którym poprzedni fsync właśnie pozwolił działać dalej. Bez niej ten fsync ruszałby prawie pusty,
    /// a one czekałyby na następny. Najwyżej dziesiąta część czasu fsync, więc na szybkim dysku wcale; gdy commituje jeden wątek, nie czeka.
    fn gather<'a>(&self, mut s: MutexGuard<'a, SyncState>) -> MutexGuard<'a, SyncState> {
        // symulowany dysk ma fsync w kilka mikrosekund, a testy mają przechodzić także tędy
        let limit = if cfg!(test) { GATHER_MAX } else { (s.sync_time / 10).min(GATHER_MAX) };
        if s.waiting.len() >= s.group || limit < GATHER_MIN {
            return s;
        }
        let deadline = crate::sync::now() + limit;
        s.gathering = true;
        while s.waiting.len() < s.group {
            let left = deadline.saturating_duration_since(crate::sync::now());
            if left.is_zero() {
                break;
            }
            s = self.commit_arrived.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        s.gathering = false;
        s
    }

    /// Commity do `target` są trwałe: stają się widoczne dla nowych czytelników.
    fn mark_durable(&self, target: u64) {
        // `sync_state` do końca: kto zobaczy w nim, że jego commit jest trwały, kończy commit, więc musi on być już widoczny
        let mut s = lock(&self.sync_state);
        s.durable_lsn = s.durable_lsn.max(target);
        let mut last = None;
        while s.waiting.front().is_some_and(|w| w.0 <= target) {
            last = s.waiting.pop_front();
        }
        if let Some((lsn, header)) = last {
            self.set_visible(lsn, header);
        }
    }

    /// Zapisuje nowy blok klucza zwykłym commitem, a potem przenosi go do pliku bazy.
    pub fn change_password(&self, new: &Password) -> Result<()> {
        let Layout::Encrypted(cipher) = &self.layout else { return Err(Error::NotEncrypted) };
        let block = cipher.key_block(new)?; // wolne, więc przed zajęciem pisarza
        let mut w = self.begin()?;
        w.dirty.insert(KEY_PAGE, Arc::from(block.clone()));
        w.commit()?;
        *lock(&self.key_block) = Some(block);
        self.checkpoint()
    }

    /// Postać stron na dysku (zwykła albo zaszyfrowana).
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Czy baza jest szyfrowana.
    pub fn is_encrypted(&self) -> bool {
        self.layout.is_encrypted()
    }

    /// Kopia aktualnego bloku klucza (`None` = baza niezaszyfrowana).
    pub fn key_block(&self) -> Option<Box<PageBuf>> {
        lock(&self.key_block).clone()
    }

    /// Jawny checkpoint (czeka na pisarza jak `begin`). Błąd archiwizacji WAL-a jest zgłaszany
    /// (WAL zostaje do następnej próby), choć sam checkpoint się udał.
    pub fn checkpoint(&self) -> Result<()> {
        match self.checkpoint_with_archive()? {
            Some(e) => Err(Error::Io(e)),
            None => Ok(()),
        }
    }

    /// Checkpoint, który nie zgłasza błędu archiwizacji (przy otwarciu i po `VACUUM` – archiwum spróbuje następny checkpoint).
    pub(crate) fn checkpoint_quiet(&self) -> Result<()> {
        self.checkpoint_with_archive().map(drop)
    }

    fn checkpoint_with_archive(&self) -> Result<Option<io::Error>> {
        let mut w = self.begin()?;
        let mut st = w.st.take().expect("fresh write view has writer state");
        drop(w);
        let result = self.checkpoint_locked(&mut st);
        self.release(st);
        result
    }

    /// Po ilu ramkach robić checkpoint. W bazie w pamięci dłuższy WAL to tylko więcej zajętej pamięci, a z archiwum PITR – rzadsze
    /// segmenty, czyli więcej transakcji do stracenia; tam zostaje najmniejsza wartość.
    fn checkpoint_frames(&self, pages: u64) -> u64 {
        let (min, max) = CHECKPOINT_FRAMES.into_inner();
        if self.archive.is_some() || self.db.in_memory() { min } else { pages.clamp(min, max) }
    }

    /// Checkpoint; `Ok(Some(e))` = wszystko skopiowane, ale archiwizacja się nie udała, więc WAL nie
    /// został wyczyszczony (to nie psuje bazy, w przeciwieństwie do innych błędów).
    fn checkpoint_locked(&self, st: &mut WriterState) -> Result<Option<io::Error>> {
        self.check_poisoned()?;
        if st.wal.committed_frames() == 0 {
            return Ok(None);
        }
        let result = self.checkpoint_inner(st);
        if result.is_err() {
            self.poison();
        }
        result
    }

    /// Dopisuje do WAL ramkę nagłówka z bieżącym numerem transakcji (commit bez nowego numeru).
    fn refresh_header(&self, st: &mut WriterState) -> Result<()> {
        let mut buf = Box::new([0u8; PAGE_SIZE]);
        st.header.encode(&mut buf);
        let commit = Commit { number: st.header.commit, time: st.last_time };
        let frames = st.wal.append(&*self.wal, &self.layout, &[(0, &buf)], Some(commit))?;
        self.publish(&frames);
        let lsn = frames.last().expect("one frame").lsn;
        self.cache.insert((0, lsn), Arc::from(buf));
        st.written_lsn = lsn;
        st.on_disk = st.header;
        match self.sync {
            SyncMode::Normal => self.set_visible(lsn, st.header),
            SyncMode::Full => lock(&self.sync_state).waiting.push_back((lsn, st.header)),
        }
        Ok(())
    }

    fn checkpoint_inner(&self, st: &mut WriterState) -> Result<Option<io::Error>> {
        // 0. Numer ostatniej transakcji musi przeżyć wyczyszczenie WAL-a: trafia do nagłówka bazy.
        if st.header != st.on_disk {
            self.refresh_header(st)?;
        }
        // 1. Cały WAL trwały (w trybie Normal commit nie robił fsync) i wszystko widoczne.
        {
            let _g = lock(&self.sync_lock);
            self.wal.sync()?;
            self.mark_durable(st.written_lsn);
        }
        // 2. Granica: kopiujemy tylko wersje widoczne dla najstarszego czytelnika.
        let limit = {
            // Wszystkie części naraz (zawsze w tej samej kolejności – bez zakleszczeń).
            let parts: Vec<_> = self.read_state.iter().map(|part| lock(part)).collect();
            let oldest = parts
                .iter()
                .filter_map(|rs| {
                    let old = rs.readers.keys().next().copied();
                    let cur = (rs.current_readers > 0).then_some(rs.visible_lsn);
                    match (old, cur) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    }
                })
                .min();
            oldest.unwrap_or(u64::MAX).min(st.written_lsn)
        };
        let (mut todo, complete) = {
            let v = self.versions.read().unwrap_or_else(|e| e.into_inner());
            let mut todo = Vec::new();
            let mut complete = true;
            for (&id, vers) in &v.pages {
                // bloku klucza nie widzi żaden czytelnik, więc na żadnego nie czeka
                let limit = if id == KEY_PAGE { u64::MAX } else { limit };
                complete &= vers.last().is_some_and(|&(l, _)| l <= limit);
                if let Some((lsn, off)) = v.lookup(id, limit)
                    && lsn > st.checkpointed_lsn
                {
                    todo.push((id, lsn, off));
                }
            }
            (todo, complete)
        };
        if complete {
            todo.retain(|&(id, _, _)| id == KEY_PAGE || id < st.header.page_count);
        }
        // 3. Kopiowanie do pliku bazy (kolejno po numerach stron, w paczkach do ~1 MiB), potem fsync bazy.
        todo.sort_unstable();
        let plain = matches!(self.layout, Layout::Plain);
        let mut wal_in = WalReader::new(&*self.wal, self.layout.page_len());
        let mut db_out = DbWriter::new(&*self.db, self.layout.page_len());
        let mut promoted: Vec<(PageId, u64, Option<Arc<PageBuf>>)> = Vec::with_capacity(todo.len());
        for (i, &(id, lsn, off)) in todo.iter().enumerate() {
            let cached = if id != KEY_PAGE { self.cache.get((id, lsn)) } else { None };
            // zaszyfrowana strona jest przepisywana wprost z WAL, bez ponownego szyfrowania
            if plain && let Some(page) = &cached {
                db_out.push_raw(id, &page[..])?;
            } else {
                let raw = wal_in.read_page(off, todo[i + 1..].iter().map(|&(_, _, o)| o))?;
                db_out.push_raw(id, raw)?;
            }
            if id != KEY_PAGE {
                promoted.push((id, lsn, cached));
            }
        }
        db_out.finish()?;
        self.db.sync()?;
        st.checkpointed_lsn = limit;
        // Aktualizujemy wpisy `(id, 0)` w cache, zanim przytniemy `versions`: zbuforowana strona
        // zostaje ciepła (zamiast wypadać z cache po checkpoincie), a nieobecna unieważnia starą wersję.
        for (id, _, cached) in &promoted {
            match cached {
                Some(page) => self.cache.replace((*id, 0), page.clone()),
                None => self.cache.remove((*id, 0)),
            }
        }
        // 4. Reset WAL – tylko gdy skopiowano wszystko (każdy czytelnik widzi to, co plik bazy),
        //    a przedtem kopia zatwierdzonych ramek do archiwum. Przy częściowym checkpoincie
        //    przyrostowo przycinamy zcheckpointowane wpisy z `versions`.
        let mut archive_error = None;
        if complete
            && let Some(dir) = &self.archive
            && let Err(e) = st.wal.archive(&*self.wal, dir, st.header.lineage)
        {
            archive_error = Some(e);
        }
        if complete && archive_error.is_none() {
            let target_len = crypto::page_offset(self.layout.page_len(), st.header.page_count);
            if self.db.size()? > target_len {
                self.cache.remove_above(st.header.page_count);
                self.db.set_len(target_len)?;
                self.db.sync()?;
            }
            {
                let mut v = self.versions.write().unwrap_or_else(|e| e.into_inner());
                v.pages.clear();
                self.versioned.store(0, Ordering::Release);
            }
            st.wal.reset(&*self.wal)?;
            st.frames_at_checkpoint = 0;
        } else {
            {
                let mut v = self.versions.write().unwrap_or_else(|e| e.into_inner());
                v.pages.retain(|&id, vers| {
                    let cut = if id == KEY_PAGE { u64::MAX } else { limit };
                    vers.retain(|&(l, _)| l > cut);
                    !vers.is_empty()
                });
                self.versioned.store(v.pages.len(), Ordering::Release);
            }
            st.frames_at_checkpoint = st.wal.committed_frames();
        }
        // Po przycięciu `versions` żaden czytelnik nie szuka już `(id, lsn)` – zwalniamy stare sloty cache.
        for (id, lsn, _) in promoted {
            self.cache.remove((id, lsn));
        }
        Ok(archive_error)
    }

    /// Numer ostatniej transakcji widocznej dla nowych czytelników.
    pub fn last_commit(&self) -> u64 {
        lock(&self.read_state[reader_shard()]).visible_header.commit
    }

    /// Nadaje bazie linię (zapisaną w WAL), jeśli jeszcze jej nie ma – przed kopią zapasową, która ją zapamięta.
    pub fn ensure_lineage(&self) -> Result<()> {
        if lock(&self.read_state[reader_shard()]).visible_header.lineage != 0 {
            return Ok(());
        }
        let mut w = self.begin()?;
        if w.header.lineage == 0 {
            let mut st = w.st.take().expect("fresh write view has writer state");
            drop(w);
            st.header.lineage = random_lineage()?;
            let result = self.refresh_header(&mut st);
            let lsn = st.written_lsn;
            self.release(st);
            result?;
            if self.sync == SyncMode::Full {
                self.sync_to(lsn, false)?;
            }
        }
        Ok(())
    }
}

/// Zarejestrowany snapshot czytelnika. Dopóki istnieje, checkpoint nie nadpisze stron,
/// które widzi. Wyrejestrowuje się w `Drop`.
pub(crate) struct Snapshot<'a> {
    pager: &'a Pager,
    lsn: u64,
    header: Header,
    /// Część rejestru, w której jest zapisany.
    shard: usize,
}

impl<'a> Snapshot<'a> {
    /// Lekki widok do czytania stron (bez rejestracji – snapshot musi żyć dłużej niż widok).
    pub fn view(&self) -> View<'a> {
        View { pager: self.pager, lsn: self.lsn, header: self.header, last: None, reads: 0, upper: None }
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    /// Przekazuje po kolei wszystkie strony snapshotu (0 = nagłówek), sprawdzone i odszyfrowane,
    /// z pominięciem cache.
    pub fn each_page(&self, mut f: impl FnMut(PageId, &PageBuf) -> Result<()>) -> Result<()> {
        let mut buf = [0u8; PAGE_SIZE];
        for id in 0..self.header.page_count {
            self.pager.read_uncached(id, self.lsn, &mut buf)?;
            f(id, &buf)?;
        }
        Ok(())
    }
}

impl Clone for Snapshot<'_> {
    fn clone(&self) -> Self {
        let mut rs = lock(&self.pager.read_state[self.shard]);
        if self.lsn == rs.visible_lsn {
            rs.current_readers += 1;
        } else {
            *rs.readers.entry(self.lsn).or_insert(0) += 1;
        }
        Snapshot { pager: self.pager, lsn: self.lsn, header: self.header, shard: self.shard }
    }
}

impl Drop for Snapshot<'_> {
    fn drop(&mut self) {
        self.pager.unregister(self.lsn, self.shard);
    }
}

/// Mały, prywatny dla widoku cache górnych poziomów B+drzewa (`PageType::Internal`), bezpośrednio
/// adresowany: trafienie bez blokady `RwLock`, bez `HashMap` i bez atomowego `Arc::clone/drop`.
/// Włączany dopiero po `UPPER_THRESHOLD` odczytach stron wewnętrznych, żeby krótkie zapytania
/// (`db.get`, `SELECT` po kluczu lub indeksie, `HNSW`) nie płaciły za alokację.
const UPPER_SLOTS: usize = 256;
const UPPER_THRESHOLD: u32 = 64;

struct UpperCache {
    slots: [(PageId, Option<Arc<PageBuf>>); UPPER_SLOTS],
}

impl UpperCache {
    fn new() -> Box<UpperCache> {
        Box::new(UpperCache { slots: std::array::from_fn(|_| (0, None)) })
    }

    #[inline]
    fn slot(id: PageId) -> usize {
        (id.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize
    }

    #[inline]
    fn contains(&self, id: PageId) -> bool {
        let (sid, ref page) = self.slots[Self::slot(id)];
        sid == id && page.is_some()
    }

    #[inline]
    fn get(&self, id: PageId) -> &PageBuf {
        self.slots[Self::slot(id)].1.as_deref().expect("checked by contains")
    }

    #[inline]
    fn insert(&mut self, id: PageId, page: Arc<PageBuf>) -> &PageBuf {
        let entry = &mut self.slots[Self::slot(id)];
        *entry = (id, Some(page));
        entry.1.as_deref().expect("just inserted")
    }

    #[inline]
    fn invalidate(&mut self, id: PageId) {
        let entry = &mut self.slots[Self::slot(id)];
        if entry.0 == id {
            *entry = (0, None);
        }
    }
}

/// Widok stron w snapshocie.
pub(crate) struct View<'a> {
    pager: &'a Pager,
    lsn: u64,
    header: Header,
    /// Ostatnio czytana strona – referencja z `read` wskazuje tutaj.
    last: Option<(PageId, Arc<PageBuf>)>,
    /// Odczyty spoza cache lokalnego – `upper` alokujemy dopiero po kilku odczytach (krótki `db.get` nie płaci za alokację).
    reads: u32,
    upper: Option<Box<UpperCache>>,
}

impl PageRead for View<'_> {
    fn read(&mut self, id: PageId) -> Result<&PageBuf> {
        check_id(id, &self.header)?;
        if self.last.as_ref().is_some_and(|(lid, _)| *lid == id) {
            return Ok(&self.last.as_ref().unwrap().1);
        }
        if self.upper.as_ref().is_some_and(|u| u.contains(id)) {
            return Ok(self.upper.as_ref().unwrap().get(id));
        }
        let page = self.pager.get_page(id, self.lsn)?;
        if page[OFF_TYPE] == PageType::Internal as u8 {
            self.reads = self.reads.saturating_add(1);
            if self.upper.is_some() || self.reads >= UPPER_THRESHOLD {
                let u = self.upper.get_or_insert_with(UpperCache::new);
                return Ok(u.insert(id, page));
            }
        }
        Ok(&self.last.insert((id, page)).1)
    }

    #[inline]
    fn visit_page(&mut self, id: PageId, f: &mut dyn FnMut(&PageBuf)) -> Result<()> {
        check_id(id, &self.header)?;
        if let Some(u) = &self.upper
            && u.contains(id)
        {
            f(u.get(id));
            return Ok(());
        }
        if let Some((lid, ref page)) = self.last
            && lid == id
        {
            f(page);
            return Ok(());
        }
        // Trafienie we współdzielonym cache bez atomowego `Arc::clone/drop`; gorące strony wewnętrzne
        // długiego widoku trafiają do `upper`, żeby kolejne zejścia obyły się nawet bez blokady cache.
        let mut is_internal = false;
        if let Some(done) = self.pager.with_cached(id, self.lsn, |buf| {
            is_internal = buf[OFF_TYPE] == PageType::Internal as u8;
            if is_internal && (self.upper.is_some() || self.reads.saturating_add(1) >= UPPER_THRESHOLD) {
                false
            } else {
                f(buf);
                true
            }
        }) {
            if is_internal {
                self.reads = self.reads.saturating_add(1);
            }
            if done {
                return Ok(());
            }
        }
        f(self.read(id)?);
        Ok(())
    }

    fn read_uncached(&mut self, id: PageId, dst: &mut PageBuf) -> Result<()> {
        check_id(id, &self.header)?;
        self.pager.read_uncached(id, self.lsn, dst)
    }

    fn header(&self) -> &Header {
        &self.header
    }

    fn is_encrypted(&self) -> bool {
        self.pager.layout.is_encrypted()
    }
}

/// Własny, tylko-do-odczytu obraz stanu stron transakcji piszącej z chwili utworzenia.
/// Odczyty widzą strony prywatne (dirty + wypchnięte do WAL) nad bazowym snapshotem, ale nie
/// późniejsze zapisy. Używany do izolacji odczytów CTE modyfikujących od zapisów instrukcji (18c):
/// wszystkie części instrukcji czytają stan sprzed instrukcji, jak w PostgreSQL.
pub(crate) struct ReadSnapshot<'a> {
    pager: &'a Pager,
    lsn: u64,
    header: Header,
    pages: PageMap<Arc<PageBuf>>,
    last: Option<(PageId, Arc<PageBuf>)>,
    private_schema: bool,
    /// Numer transakcji, z której powstał.
    number: u64,
}

impl PageRead for ReadSnapshot<'_> {
    fn has_private_schema(&self) -> bool {
        self.private_schema
    }

    fn transaction_number(&self) -> Option<u64> {
        Some(self.number)
    }

    fn is_encrypted(&self) -> bool {
        self.pager.layout.is_encrypted()
    }

    fn read(&mut self, id: PageId) -> Result<&PageBuf> {
        check_id(id, &self.header)?;
        if let Some(p) = self.pages.get(&id) {
            return Ok(p);
        }
        if self.last.as_ref().is_some_and(|(lid, _)| *lid == id) {
            return Ok(&self.last.as_ref().unwrap().1);
        }
        let page = self.pager.get_page(id, self.lsn)?;
        Ok(&self.last.insert((id, page)).1)
    }

    fn visit_page(&mut self, id: PageId, f: &mut dyn FnMut(&PageBuf)) -> Result<()> {
        check_id(id, &self.header)?;
        if let Some(p) = self.pages.get(&id) {
            f(p);
            return Ok(());
        }
        f(self.read(id)?);
        Ok(())
    }

    fn read_uncached(&mut self, id: PageId, dst: &mut PageBuf) -> Result<()> {
        check_id(id, &self.header)?;
        if let Some(p) = self.pages.get(&id) {
            dst.copy_from_slice(&p[..]);
            return Ok(());
        }
        self.pager.read_uncached(id, self.lsn, dst)
    }

    fn header(&self) -> &Header {
        &self.header
    }
}

impl<'a> WriteView<'a> {
    /// Obraz stanu stron tej transakcji w tej chwili (do izolacji odczytów CTE modyfikujących, 18c).
    /// Dalsze zapisy ich nie zmieniają: `write` kopiuje stronę, którą trzyma jeszcze ktoś inny.
    pub(crate) fn read_snapshot(&self) -> Result<ReadSnapshot<'a>> {
        let mut pages = PageMap::default();
        for (&id, buf) in &self.dirty {
            pages.insert(id, buf.clone());
        }
        if let Some(st) = &self.st {
            for (&id, f) in &st.wal.pending {
                if pages.contains_key(&id) {
                    continue;
                }
                pages.insert(id, self.pager.load_pending(f)?);
            }
        }
        Ok(ReadSnapshot { pager: self.pager, lsn: self.base_lsn, header: self.header, pages, last: None, private_schema: self.schema_changed(), number: self.number() })
    }
}

/// Transakcja pisarza: prywatne kopie zmienionych stron + własny nagłówek.
/// Porzucona bez `commit` wycofuje się i oddaje stan pisarza.
/// Stan transakcji w chwili savepointu ([`WriteView::savepoint`]).
#[derive(Debug, Clone)]
pub(crate) struct Mark {
    wal: crate::wal::WalMark,
    header: Header,
    header_dirty: bool,
    log: Place,
}

pub(crate) struct WriteView<'a> {
    pager: &'a Pager,
    st: Option<WriterState>,
    /// W `Arc`, choć strona jest prywatna: po zapisie do WAL przechodzi do wspólnego cache bez kopiowania.
    dirty: PageMap<Arc<PageBuf>>,
    /// Od tej strony zacznie się następne wypychanie ([`spill_some`](Self::spill_some)).
    spill_from: PageId,
    header: Header,
    header_dirty: bool,
    /// Snapshot, na którym transakcja pracuje (ostatni zapisany commit).
    base_lsn: u64,
    /// Nagłówek z początku transakcji (strony od jego `page_count` są nowe i niewidoczne dla starszych czytelników).
    base: Header,
    /// Dziennik zmian, gdy transakcja jest brudnopisem ([`crate::draft`]).
    log: Option<Box<Log>>,
    /// Strony brudnopisu nie zgadzają się z dziennikiem (instrukcja wycofana w połowie): trzeba je zbudować od nowa.
    stale: bool,
    /// Zmiany, których dziennik nie opisał ([`PageWrite::note_unlogged`]).
    unlogged: bool,
    disruptive: bool,
    last: Option<(PageId, Arc<PageBuf>)>,
    reads: u32,
    upper: Option<Box<UpperCache>>,
    /// Ostatnio użyte liście kilku drzew. Ważne, dopóki żadna strona nie została przydzielona ani zwolniona –
    /// bez tego liść nie mógł się podzielić, zniknąć ani trafić do innego drzewa.
    leaf: LeafMemos,
    /// Punkty przywracania utworzone w tej transakcji (`pg_create_restore_point`).
    points: Vec<String>,
    /// Sekwencje użyte w tej transakcji: numer i ostatni stan. Powrót do savepointu ich nie cofa.
    sequences: Vec<(u32, SequenceBytes)>,
    /// Klucze zmienione w obserwowanych drzewach (`CREATE INDEX CONCURRENTLY`).
    watched: Vec<(PageId, Vec<u8>)>,
    /// Numer wydany przez [`number`](Self::number), 0 = jeszcze żaden.
    number: AtomicU64,
}

/// Stan sekwencji w postaci z katalogu.
pub(crate) type SequenceBytes = [u8; 9];

impl WriteView<'_> {
    pub fn base_lsn(&self) -> u64 {
        self.base_lsn
    }

    fn st(&mut self) -> &mut WriterState {
        self.st.as_mut().expect("write transaction already finished")
    }

    /// Czy transakcja jeszcze niczego nie zmieniła? Taką można porzucić i zacząć od nowa bez skutków.
    pub fn untouched(&self) -> bool {
        self.dirty.is_empty() && !self.header_dirty && self.points.is_empty() && self.st.as_ref().is_some_and(|st| st.wal.pending.is_empty())
    }

    /// Ustawia właściciela blokad wierszy, który trzyma tego pisarza.
    pub fn set_holder(&self, owner: u64) {
        self.pager.holder.store(owner, Ordering::Release);
    }

    pub fn sync_mode(&self) -> SyncMode {
        self.pager.sync
    }

    /// Sekwencje do zapisania od nowa po [`rollback_to`](Self::rollback_to).
    pub fn used_sequences(&self) -> &[(u32, SequenceBytes)] {
        &self.sequences
    }

    /// Czy ta transakcja zmieniła schemat (CREATE/DROP TABLE)? Jej numer wersji schematu jest
    /// wtedy prywatny – po rollbacku inna transakcja może użyć tego samego numeru.
    pub fn schema_changed(&self) -> bool {
        self.st.as_ref().is_some_and(|st| st.header.schema_version != self.header.schema_version)
    }

    /// Dodaje prywatną stronę; gdy jest ich za dużo, wypycha część do WAL ([`spill_some`](Self::spill_some)).
    fn insert_dirty(&mut self, id: PageId, buf: Arc<PageBuf>) -> Result<()> {
        if self.dirty.len() >= self.pager.dirty_limit {
            self.spill_some()?;
        }
        self.dirty.insert(id, buf);
        Ok(())
    }

    /// Numer tej transakcji (`txid_current`), ten sam aż do jej końca. Jedyny pisarz dostanie przy commicie kolejny numer, więc jest znany z góry.
    /// Brudnopisów bywa kilka naraz i nie wiadomo, który skończy pierwszy, dlatego one biorą numery ze wspólnego licznika.
    pub fn number(&self) -> u64 {
        let own = self.number.load(Ordering::Relaxed);
        if own != 0 {
            return own;
        }
        let next = self.header.commit + 1;
        let given = &self.pager.given_numbers;
        let number = if self.log.is_none() && given.load(Ordering::Relaxed) == 0 {
            next
        } else {
            // liczbę zmienia tylko ten, kto trzyma pisarza
            let n = next.max(given.load(Ordering::Relaxed) + 1);
            given.store(n, Ordering::Relaxed);
            n
        };
        self.number.store(number, Ordering::Relaxed);
        number
    }

    /// Dodaje punkt przywracania; zwraca numer transakcji, która go zapisze. Punkt trafia do WAL przed
    /// stronami tej transakcji, a odtwarzanie do niego kończy się przed nią (jak w PostgreSQL, gdzie punkt
    /// leży w WAL przed commitem bieżącej transakcji). Przy rollbacku punkt i tak jest zapisywany.
    pub fn restore_point(&mut self, name: &str) -> u64 {
        self.points.push(name.to_string());
        self.header.commit + 1
    }

    /// Savepoint: stan transakcji, do którego można wrócić ([`rollback_to`](Self::rollback_to)). Prywatne strony
    /// idą najpierw do WAL (bez znacznika commitu, bez fsync) – ramki w WAL się nie zmieniają, więc znacznik to tylko
    /// miejsce w pliku i mapa stron, bez kopii ich treści w pamięci.
    pub fn savepoint(&mut self) -> Result<Mark> {
        if !self.dirty.is_empty() {
            self.spill_all()?;
        }
        let log = self.place();
        Ok(Mark { wal: self.st().wal.mark(), header: self.header, header_dirty: self.header_dirty, log })
    }

    /// Wraca do stanu z `mark`: zmiany stron i nagłówka po nim znikają. Punkty przywracania zostają
    /// (w PostgreSQL też nie są transakcyjne).
    pub fn rollback_to(&mut self, mark: &Mark) {
        self.dirty.clear();
        self.last = None;
        self.upper = None;
        self.leaf.clear();
        self.st().wal.rewind(&mark.wal);
        self.header = mark.header;
        self.header_dirty = mark.header_dirty;
        if let Some(log) = &mut self.log {
            log.cut(mark.log);
        }
    }

    /// Wszystkie prywatne strony do WAL jako ramki bez znacznika commitu (savepoint).
    fn spill_all(&mut self) -> Result<()> {
        let pages: Vec<(PageId, Arc<PageBuf>)> = self.dirty.drain().collect();
        self.spill_pages(pages)
    }

    /// Wypycha część prywatnych stron do WAL, zostawiając w pamięci gorące węzły wewnętrzne B+drzewa
    /// (a gdy dużą część stanowią strony przepełnienia pisane raz – wypycha tylko je).
    fn spill_some(&mut self) -> Result<()> {
        let limit = self.dirty.len();
        let ids = |keep: fn(u8) -> bool| -> Vec<PageId> { self.dirty.iter().filter(|(_, b)| keep(b[OFF_TYPE])).map(|(&id, _)| id).collect() };
        let mut picked = ids(|t| t == PageType::Overflow as u8);
        if picked.len() * 4 < limit {
            picked = ids(|t| t != PageType::Internal as u8);
            if picked.len() * 2 < limit {
                return self.spill_all();
            }
            // Ćwiartka, kolejno po numerach stron od miejsca, w którym skończyło poprzednie wypychanie. Wypchnięcie wszystkiego
            // naraz zmuszało transakcję zmieniającą losowe strony do czytania większości z nich z powrotem.
            let n = (limit / 4).clamp(1, picked.len());
            let from = self.spill_from;
            picked.select_nth_unstable_by_key(n - 1, |&id| id.wrapping_sub(from));
            picked.truncate(n);
            self.spill_from = picked[n - 1].wrapping_add(1);
        }
        let pages: Vec<_> = picked.into_iter().filter_map(|id| self.dirty.remove(&id).map(|b| (id, b))).collect();
        self.spill_pages(pages)
    }

    /// Wypchnięte strony zostają we wspólnym cache: duża transakcja zmieniająca losowe strony wraca do nich wiele razy.
    /// Nikt inny ich nie zobaczy, bo LSN ramki zna tylko ta transakcja, a po rollbacku żadna ramka go nie dostanie.
    fn spill_pages(&mut self, mut pages: Vec<(PageId, Arc<PageBuf>)>) -> Result<()> {
        pages.sort_unstable_by_key(|p| p.0);
        for (id, buf) in &mut pages {
            seal(Arc::make_mut(buf), *id);
        }
        let refs: Vec<(PageId, &PageBuf)> = pages.iter().map(|(id, b)| (*id, &**b)).collect();
        let pager = self.pager;
        let wal = &mut self.st().wal;
        wal.append(&*pager.wal, &pager.layout, &refs, None)?;
        for (id, buf) in pages {
            if buf[OFF_TYPE] != PageType::Overflow as u8
                && let Some(f) = wal.pending.get(&id)
            {
                pager.cache.insert((id, f.lsn), buf);
            }
        }
        Ok(())
    }

    /// Zatwierdza transakcję w trybie trwałości bazy – patrz [`commit_as`](Self::commit_as).
    pub fn commit(self) -> Result<()> {
        let wait = self.pager.sync == SyncMode::Full;
        self.commit_as(wait)
    }

    /// Zatwierdza transakcję: WAL → indeks wersji → widoczność (od razu bez `wait`, z `wait` po fsync).
    /// Przy błędzie transakcja jest wycofana. Commit bez czekania pokazuje też wcześniejsze commity innych, które jeszcze
    /// czekają na fsync: po awarii WAL i tak urywa się w jednym miejscu, więc nigdy nie zostanie późniejszy bez wcześniejszego.
    pub fn commit_as(mut self, wait: bool) -> Result<()> {
        let _shield = interrupt::shield();
        let mut st = self.st.take().expect("write transaction already finished");
        let pager = self.pager;
        match self.commit_inner(&mut st, wait) {
            Err(e) => {
                st.wal.rollback();
                pager.release(st);
                Err(e)
            }
            Ok(None) => {
                pager.release(st);
                Ok(())
            }
            Ok(Some(lsn)) => {
                let due = st.wal.committed_frames().saturating_sub(st.frames_at_checkpoint) >= pager.checkpoint_frames(st.header.page_count);
                // błąd archiwum nie dotyczy tej transakcji – zgłosi go jawny checkpoint
                let checkpoint = if due { pager.checkpoint_locked(&mut st).map(drop) } else { Ok(()) };
                pager.release(st); // następny pisarz może zaczynać, zanim zrobimy fsync
                checkpoint?;
                if wait {
                    pager.sync_to(lsn, true)?;
                }
                Ok(())
            }
        }
    }

    /// Zapis do WAL i publikacja wersji. `None` = transakcja niczego nie zmieniła.
    fn commit_inner(&mut self, st: &mut WriterState, wait: bool) -> Result<Option<u64>> {
        let pager = self.pager;
        pager.check_poisoned()?;
        if self.dirty.is_empty() && !self.header_dirty && st.wal.pending.is_empty() && self.points.is_empty() {
            return Ok(None);
        }
        let mut pages: Vec<(PageId, Arc<PageBuf>)> = self.dirty.drain().collect();
        pages.sort_unstable_by_key(|p| p.0);
        for (id, buf) in &mut pages {
            seal(Arc::make_mut(buf), *id);
        }
        // Duża transakcja bez archiwum PITR i bez wcześniejszego wypychania (`spill`): nowo przydzielone
        // strony (niewidoczne dla żadnego starego czytelnika) zapisujemy raz prosto do pliku bazy + fsync,
        // zanim zatwierdzimy nagłówek i stare zmienione strony w WAL. Gdy część stron już trafiła do WAL,
        // dzielenie zapisu na dwie osobne synchronizacje z dziurami w pliku byłoby wolniejsze.
        let mut direct = Vec::new();
        if pager.archive.is_none() && st.wal.pending.is_empty() {
            let base = self.base.page_count;
            let end = self.header.page_count;
            let eligible = |id: PageId| id >= base && id < end;
            if pages.iter().filter(|(id, _)| eligible(*id)).count() >= DIRECT_WRITE_MIN {
                let mut wal_pages = Vec::new();
                for p in pages {
                    if eligible(p.0) {
                        direct.push(p);
                    } else {
                        wal_pages.push(p);
                    }
                }
                pages = wal_pages;
                let mut db_out = DbWriter::new(&*pager.db, pager.layout.page_len());
                for (id, buf) in &direct {
                    db_out.push_encoded(*id, &pager.layout, buf)?;
                }
                db_out.finish()?;
                pager.db.sync()?;
            }
        }
        let points = point_pages(&std::mem::take(&mut self.points));
        let mut header = self.header;
        header.commit += 1;
        if header.lineage == 0 {
            header.lineage = random_lineage()?; // pierwszy commit nadaje bazie linię (stary plik albo nowa baza)
        }
        // Znacznik commitu musi być na jakiejś ramce: gdy wszystkie strony zostały wcześniej
        // wypchnięte do WAL albo zapisane wprost do bazy, commit niesie ramka nagłówka.
        // Plik ze starszej wersji dostaje nowy numer już z pierwszą zmianą, bo zwykły wiersz może mieć wartość, której tamta nie zna
        // (`NaN` w `numeric`, format 30).
        let with_header = self.header_dirty
            || st.on_disk.version != FORMAT_VERSION
            || header.lineage != self.header.lineage
            || (pages.is_empty() && points.is_empty())
            || !direct.is_empty();
        let mut header_buf = Box::new([0u8; PAGE_SIZE]);
        if with_header {
            header.change_counter += 1;
            header.version = FORMAT_VERSION;
            header.encode(&mut header_buf);
        }
        // punkty przed stronami: odtwarzanie do punktu kończy się przed tą transakcją
        let mut refs: Vec<(PageId, &PageBuf)> = points.iter().map(|b| (POINT_PAGE, &**b)).collect();
        refs.extend(pages.iter().map(|(id, b)| (*id, &**b)));
        if with_header {
            refs.push((0, &header_buf));
        }
        let time = now_micros().max(st.last_time);
        if wait {
            st.wal.reserve(&*pager.wal, refs.len());
        }
        let frames = st.wal.append(&*pager.wal, &pager.layout, &refs, Some(Commit { number: header.commit, time }))?;
        st.last_time = time;
        if with_header {
            st.on_disk = header;
        }
        let commit_lsn = st.wal.next_lsn() - 1;
        pager.publish(&frames);
        // Zatwierdzone strony od razu do cache (bez ponownego czytania); strony przepełnienia pomijamy,
        // bo ich odczyt i tak omija cache, więc tylko wypychałyby gorące strony B+drzewa.
        for (id, buf) in direct {
            if buf[OFF_TYPE] != PageType::Overflow as u8 {
                pager.cache.replace((id, 0), buf);
            }
        }
        let lsn_of: PageMap<u64> = frames.iter().map(|f| (f.page, f.lsn)).collect();
        for (id, buf) in pages {
            if buf[OFF_TYPE] != PageType::Overflow as u8
                && let Some(&lsn) = lsn_of.get(&id)
            {
                pager.cache.insert((id, lsn), buf);
            }
        }
        st.header = header;
        st.written_lsn = commit_lsn;
        if wait {
            let mut s = lock(&pager.sync_state);
            s.waiting.push_back((commit_lsn, header));
            if s.gathering && s.waiting.len() >= s.group {
                pager.commit_arrived.notify_one();
            }
        } else {
            pager.set_visible(commit_lsn, header);
        }
        if pager.watch_count.load(Ordering::Acquire) > 0 {
            let rescan = self.disruptive || self.schema_changed();
            if !rescan && let Some(log) = &self.log {
                log.visit_keys(|r, k| {
                    if pager.is_root_watched(r) {
                        self.watched.push((r, k.to_vec()));
                    }
                });
            }
            pager.notify_watches(&std::mem::take(&mut self.watched), rescan);
        } else {
            self.watched.clear();
        }
        Ok(Some(commit_lsn))
    }

    /// Zatwierdza bieżące zmiany i od razu zaczyna kolejną transakcję na tym samym pisarzu (`COMMIT` w procedurze / `DO`).
    pub fn commit_and_continue(&mut self, wait: bool) -> Result<()> {
        let _shield = interrupt::shield();
        let mut st = self.st.take().expect("write transaction already finished");
        let pager = self.pager;
        match self.commit_inner(&mut st, wait) {
            Err(e) => {
                st.wal.rollback();
                pager.release(st);
                Err(e)
            }
            Ok(None) => {
                self.restart(st);
                Ok(())
            }
            Ok(Some(lsn)) => {
                let due = st.wal.committed_frames().saturating_sub(st.frames_at_checkpoint) >= pager.checkpoint_frames(st.header.page_count);
                let checkpoint = if due { pager.checkpoint_locked(&mut st).map(drop) } else { Ok(()) };
                if wait
                    && let Err(e) = pager.sync_to(lsn, false)
                {
                    pager.release(st);
                    return Err(e);
                }
                self.restart(st);
                checkpoint
            }
        }
    }

    /// Wycofuje bieżące zmiany i od razu zaczyna kolejną transakcję na tym samym pisarzu (`ROLLBACK` w procedurze / `DO`).
    pub fn rollback_and_continue(&mut self) {
        let _shield = interrupt::shield();
        let mut st = self.st.take().expect("write transaction already finished");
        st.wal.rollback();
        if !self.points.is_empty() {
            flush_points_on_rollback(self.pager, &mut st, std::mem::take(&mut self.points));
        }
        self.restart(st);
    }

    /// Nowa transakcja na ostatnim zatwierdzonym stanie, bez oddawania pisarza.
    fn restart(&mut self, st: WriterState) {
        self.dirty.clear();
        self.spill_from = 0;
        self.header = st.header;
        self.header_dirty = false;
        self.base_lsn = st.written_lsn;
        self.base = st.header;
        (self.unlogged, self.disruptive) = (false, false);
        self.last = None;
        self.reads = 0;
        self.upper = None;
        self.leaf.clear();
        self.points.clear();
        self.sequences.clear();
        self.watched.clear();
        self.number = AtomicU64::new(0);
        self.st = Some(st);
    }
}

/// Jak w PostgreSQL punkt przywracania zostaje mimo rollbacku: osobny commit bez stron.
/// Błąd zapisu jest tu pomijany (rollback i tak się udał); zatruwa bazę jak każdy błąd commitu.
fn flush_points_on_rollback(pager: &Pager, st: &mut WriterState, points: Vec<String>) {
    let mut view = WriteView {
        pager,
        st: None,
        dirty: PageMap::default(),
        spill_from: 0,
        header: st.header,
        header_dirty: false,
        base_lsn: st.written_lsn,
        base: st.header,
        log: None,
        stale: false,
        unlogged: false,
        disruptive: false,
        last: None,
        reads: 0,
        upper: None,
        leaf: LeafMemos::default(),
        points,
        sequences: Vec::new(),
        watched: Vec::new(),
        number: AtomicU64::new(0),
    };
    match view.commit_inner(st, pager.sync == SyncMode::Full) {
        Ok(_) => {}
        Err(_) => {
            st.wal.rollback();
            pager.poison();
        }
    }
}

impl Drop for WriteView<'_> {
    fn drop(&mut self) {
        if let Some(mut st) = self.st.take() {
            let _shield = interrupt::shield();
            st.wal.rollback(); // wypchnięte, niezatwierdzone ramki zostaną nadpisane
            if !self.points.is_empty() {
                flush_points_on_rollback(self.pager, &mut st, std::mem::take(&mut self.points));
            }
            self.pager.release(st);
        }
    }
}

/// Ramki punktów przywracania: `[długość nazwy u16][nazwa UTF-8]`, zapieczętowane jak strona [`POINT_PAGE`].
fn point_pages(names: &[String]) -> Vec<Box<PageBuf>> {
    names
        .iter()
        .map(|name| {
            let mut buf = Box::new([0u8; PAGE_SIZE]);
            let n = name.len().min(PAGE_SIZE - 8);
            put_u16(&mut buf[..], 4, n as u16); // bajt 4 to typ strony w zwykłych stronach – tu bez znaczenia
            buf[8..8 + n].copy_from_slice(&name.as_bytes()[..n]);
            seal(&mut buf, POINT_PAGE);
            buf
        })
        .collect()
}

/// Nazwa punktu przywracania z obrazu jego strony.
pub(crate) fn point_name(buf: &PageBuf) -> Option<String> {
    if !verify(buf, POINT_PAGE) {
        return None;
    }
    let n = usize::from(get_u16(buf, 4));
    String::from_utf8(buf.get(8..8 + n)?.to_vec()).ok()
}

pub(crate) fn random_lineage() -> Result<u64> {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).map_err(|e| Error::Io(io::Error::other(e.to_string())))?;
    Ok(u64::from_le_bytes(b).max(1))
}

/// Brudnopis: transakcja, która oddaje pisarza między instrukcjami ([`crate::draft`]).
impl WriteView<'_> {
    /// Koniec brudnopisu: od teraz pisarz zostaje przy transakcji, więc dziennik nie jest potrzebny.
    pub fn stop_draft(&mut self) {
        self.log = None;
    }

    pub fn is_draft(&self) -> bool {
        self.log.is_some()
    }

    pub fn place(&self) -> Place {
        self.log.as_ref().map(|l| l.place()).unwrap_or_default()
    }

    /// Czy brudnopis coś zmienił (także numer z sekwencji)?
    pub fn has_draft(&self) -> bool {
        self.log.as_ref().is_some_and(|l| !l.is_empty()) || !self.sequences.is_empty()
    }

    /// Czy transakcja zrobiła coś, czego dziennik nie opisze?
    pub fn is_unlogged(&self) -> bool {
        self.unlogged || self.schema_changed()
    }

    /// Czy zrobiła coś, co psuje dzienniki innych transakcji?
    pub fn is_disruptive(&self) -> bool {
        self.disruptive || self.schema_changed()
    }

    /// Wykonuje `op`, którego zmiany nie dotyczą nikogo innego (np. czyszczenie własnych tabel tymczasowych tuż przed commitem).
    pub fn privately<T>(&mut self, op: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let before = (self.unlogged, self.disruptive);
        let result = op(self);
        (self.unlogged, self.disruptive) = before;
        result
    }

    /// Porzuca zmiany brudnopisu po `place`. Strony są od tej chwili nieważne: zbuduje je na nowo [`resume`](Self::resume).
    pub fn undo_to(&mut self, place: Place) {
        if let Some(log) = &mut self.log {
            log.cut(place);
        }
        (self.unlogged, self.disruptive) = (false, false);
        self.points.clear();
        self.drop_pages();
        self.stale = true;
    }

    fn drop_pages(&mut self) {
        self.dirty.clear();
        self.forget();
        if let Some(st) = &mut self.st {
            st.wal.rollback();
        }
    }

    /// Zapomina strony i liście zapamiętane dla poprzedniego stanu bazowego.
    fn forget(&mut self) {
        self.last = None;
        self.upper = None;
        self.reads = 0;
        self.leaf.clear();
    }

    /// Ściąga strony wypchnięte do WAL z powrotem do pamięci: oddany pisarz nie może mieć niezatwierdzonych ramek. `false` = za dużo stron.
    pub fn gather_pages(&mut self) -> Result<bool> {
        let pager = self.pager;
        let Some(st) = &mut self.st else { return Ok(true) };
        if st.wal.pending.is_empty() {
            return Ok(true);
        }
        if st.wal.pending.len() + self.dirty.len() > pager.dirty_limit {
            return Ok(false);
        }
        for (&id, f) in &st.wal.pending {
            if let Entry::Vacant(slot) = self.dirty.entry(id) {
                slot.insert(match pager.cache.take((id, f.lsn)) {
                    Some(page) => page,
                    None => pager.load_pending(f)?,
                });
            }
        }
        st.wal.rollback();
        self.forget();
        Ok(true)
    }

    /// Oddaje pisarza; zmiany zostają w pamięci tej transakcji.
    pub fn park(&mut self) {
        if let Some(mut st) = self.st.take() {
            if !st.wal.pending.is_empty() {
                st.wal.rollback(); // tylko po błędzie: strony i tak zbuduje dziennik
                self.dirty.clear();
                self.stale = true;
            }
            self.pager.release(st);
        }
    }

    pub fn is_parked(&self) -> bool {
        self.st.is_none()
    }

    /// Bierze pisarza z powrotem i przenosi zmiany na najnowszy stan bazy. Zwraca liczbę zmian wykonanych jeszcze raz.
    pub fn resume(&mut self, timeout: Duration) -> Result<usize> {
        if self.st.is_none() {
            let WriteView { st, .. } = &mut self.pager.begin_within(timeout)?;
            self.st = st.take();
        }
        let Some(st) = &self.st else { return Ok(0) };
        if !self.stale && st.written_lsn == self.base_lsn {
            return Ok(0);
        }
        let moved = !self.stale && self.move_pages(st);
        let (header, lsn) = (st.header, st.written_lsn);
        self.forget();
        self.base_lsn = lsn;
        if moved {
            let (own, base) = (self.header, self.base);
            self.header = header;
            if space(&own) != space(&base) {
                (self.header.page_count, self.header.freelist_head) = space(&own);
            }
            self.header.version = own.version.max(header.version);
            self.base = header;
            return Ok(0);
        }
        self.dirty.clear();
        self.header = header;
        self.header_dirty = false;
        self.base = header;
        self.stale = true; // aż do udanego końca
        let Some(log) = self.log.take() else { return Ok(0) };
        let result = log.replay(Place::default(), log.place(), self);
        self.log = Some(log);
        self.stale = result.is_err();
        result
    }

    /// Czy strony brudnopisu można położyć na nowym stanie bez zmian? Tak, gdy nikt inny nie zapisał żadnej z nich, a strony
    /// przydzielała (albo zwalniała) najwyżej jedna strona. Zmiana w miejscu zależy tylko od swojego liścia, a liść, który ktoś
    /// podzielił, opróżnił albo przeniósł, jest wśród stron zapisanych przez niego.
    fn move_pages(&self, st: &WriterState) -> bool {
        // po checkpoincie indeks wersji nie pamięta już, kto co zapisał
        if st.checkpointed_lsn > self.base_lsn || space(&self.header) != space(&self.base) && space(&st.header) != space(&self.base) {
            return false;
        }
        let v = self.pager.versions.read().unwrap_or_else(|e| e.into_inner());
        self.dirty.keys().all(|id| v.pages.get(id).and_then(|l| l.last()).is_none_or(|&(lsn, _)| lsn <= self.base_lsn))
    }

    /// Zamienia brudnopis (z pisarzem w ręku) na zwykłą transakcję, w której do `places` można wrócić: buduje strony od nowa
    /// i po drodze robi zwykłe savepointy.
    pub fn settle_draft(&mut self, places: &[Place]) -> Result<Vec<Mark>> {
        let Some(log) = self.log.take() else { return Ok(Vec::new()) };
        self.drop_pages();
        self.header = self.base;
        self.header_dirty = false;
        let mut marks = Vec::with_capacity(places.len());
        let mut done = Place::default();
        for &p in places {
            log.replay(done, p, self)?;
            done = p;
            marks.push(self.savepoint()?);
        }
        log.replay(done, log.place(), self)?;
        self.stale = false;
        Ok(marks)
    }
}

/// Pola nagłówka, które zmienia przydzielanie i zwalnianie stron.
fn space(h: &Header) -> (u64, PageId) {
    (h.page_count, h.freelist_head)
}

impl WriteView<'_> {
    /// Strona spoza `dirty`: wypchnięta wcześniej przez tę transakcję albo z jej bazowego snapshotu.
    fn committed_or_spilled(&mut self, id: PageId) -> Result<Arc<PageBuf>> {
        if let Some(f) = self.st().wal.pending.get(&id).copied() {
            return self.pager.load_pending(&f);
        }
        self.pager.get_page(id, self.base_lsn)
    }

    /// Prywatna strona z samych zer. Nowej nie trzeba zerować drugi raz.
    fn blank(&mut self, id: PageId) -> Result<&mut PageBuf> {
        let known = self.dirty.contains_key(&id);
        let buf = self.overwrite(id)?;
        if known {
            buf.fill(0);
        }
        Ok(buf)
    }

    #[inline]
    fn invalidate_local(&mut self, id: PageId) {
        if self.last.as_ref().is_some_and(|(lid, _)| *lid == id) {
            self.last = None;
        }
        if let Some(u) = &mut self.upper {
            u.invalidate(id);
        }
    }
}

impl PageRead for WriteView<'_> {
    fn is_encrypted(&self) -> bool {
        self.pager.layout.is_encrypted()
    }
    fn read(&mut self, id: PageId) -> Result<&PageBuf> {
        check_id(id, &self.header)?;
        if self.dirty.contains_key(&id) {
            return Ok(&self.dirty[&id]);
        }
        if self.last.as_ref().is_some_and(|(lid, _)| *lid == id) {
            return Ok(&self.last.as_ref().unwrap().1);
        }
        if self.upper.as_ref().is_some_and(|u| u.contains(id)) {
            return Ok(self.upper.as_ref().unwrap().get(id));
        }
        let page = self.committed_or_spilled(id)?;
        if page[OFF_TYPE] == PageType::Internal as u8 {
            self.reads = self.reads.saturating_add(1);
            if self.upper.is_some() || self.reads >= UPPER_THRESHOLD {
                let u = self.upper.get_or_insert_with(UpperCache::new);
                return Ok(u.insert(id, page));
            }
        }
        Ok(&self.last.insert((id, page)).1)
    }

    fn read_uncached(&mut self, id: PageId, dst: &mut PageBuf) -> Result<()> {
        check_id(id, &self.header)?;
        if let Some(buf) = self.dirty.get(&id) {
            dst.copy_from_slice(&buf[..]);
            return Ok(());
        }
        if let Some(f) = self.st().wal.pending.get(&id).copied() {
            return self.pager.load_into(&*self.pager.wal, f.off, id, dst);
        }
        self.pager.read_uncached(id, self.base_lsn, dst)
    }

    fn header(&self) -> &Header {
        &self.header
    }

    fn note_leaf(&mut self, root: PageId, leaf: PageId, pos: u16, rightmost: bool) {
        self.leaf.note(root, LeafMemo { leaf, pos, rightmost });
    }

    fn is_writable(&self) -> bool {
        true
    }

    fn write_with(&mut self, f: &mut dyn FnMut(&mut WriteView<'_>) -> Result<()>) -> Result<bool> {
        f(self)?;
        Ok(true)
    }

    fn transaction_number(&self) -> Option<u64> {
        Some(self.number())
    }

    fn has_private_schema(&self) -> bool {
        self.schema_changed()
    }
}

impl PageWrite for WriteView<'_> {
    fn compression(&self) -> bool {
        self.pager.compression
    }

    fn is_logging(&self) -> bool {
        self.log.is_some()
    }

    fn note_sequence(&mut self, id: u32, state: SequenceBytes) -> bool {
        match self.sequences.iter_mut().find(|s| s.0 == id) {
            Some(s) => s.1 = state,
            None => self.sequences.push((id, state)),
        }
        self.log.is_none()
    }

    fn note_change(&mut self, root: Root, key: &[u8], val: Option<&[u8]>) {
        if let Some(log) = &mut self.log {
            let fits = matches!(root, Root::Fixed(r) if log.add(r, key, val));
            self.unlogged |= !fits;
        }
        self.note_watched(root, key);
    }

    fn note_watched(&mut self, root: Root, key: &[u8]) {
        if let Root::Fixed(r) = root
            && self.pager.is_root_watched(r)
        {
            self.watched.push((r, key.to_vec()));
        }
    }

    fn note_gin(&mut self, root: PageId, term: &[u8], row_key: &[u8], add: bool) {
        if let Some(log) = &mut self.log {
            let fits = log.add_gin(root, term, row_key, add);
            self.unlogged |= !fits;
        }
    }

    fn note_unlogged(&mut self, disruptive: bool) {
        self.unlogged = true;
        self.disruptive |= disruptive;
    }

    fn write(&mut self, id: PageId) -> Result<&mut PageBuf> {
        if !self.dirty.contains_key(&id) {
            check_id(id, &self.header)?;
            let last = self.last.take_if(|(lid, _)| *lid == id).map(|(_, page)| page);
            self.invalidate_local(id);
            let pager = self.pager;
            let page = if let Some(f) = self.st().wal.pending.get(&id).copied() {
                // Wypchnięta wersja przestaje być potrzebna (chyba że savepointowi, a ten przeczyta ją z WAL).
                match last.or(pager.cache.take((id, f.lsn))) {
                    Some(page) => page,
                    None => pager.load(&*pager.wal, f.off, id)?,
                }
            } else {
                let page = match last {
                    Some(page) => page,
                    None => pager.get_page(id, self.base_lsn)?,
                };
                pager.demote(id, self.base_lsn);
                page
            };
            self.insert_dirty(id, page)?;
        }
        // kopiuje tylko stronę, którą trzyma jeszcze cache albo `ReadSnapshot`
        Ok(Arc::make_mut(self.dirty.get_mut(&id).expect("page was just made private")))
    }

    fn overwrite(&mut self, id: PageId) -> Result<&mut PageBuf> {
        check_id(id, &self.header)?;
        self.invalidate_local(id);
        if !self.dirty.contains_key(&id) {
            self.insert_dirty(id, self.pager.zero.clone())?;
        }
        Ok(Arc::make_mut(self.dirty.get_mut(&id).expect("page was just made private")))
    }

    /// Przydziela stronę: najpierw z listy wolnych, w ostateczności rozszerza plik.
    fn allocate(&mut self) -> Result<PageId> {
        self.leaf.clear();
        let id = if self.header.freelist_head != 0 {
            let id = self.header.freelist_head;
            let buf = self.read(id)?;
            if buf[OFF_TYPE] != PageType::FreeList as u8 {
                return Err(Error::Corruption(format!("page {id} on free list is not free")));
            }
            self.header.freelist_head = get_u64(buf, 8);
            id
        } else {
            let id = self.header.page_count;
            self.header.page_count += 1;
            id
        };
        self.header_dirty = true;
        self.blank(id)?;
        Ok(id)
    }

    /// Oddaje stronę na listę wolnych. Zawartość jest zerowana, żeby usunięte dane
    /// nie zostawały w pliku.
    fn free(&mut self, id: PageId) -> Result<()> {
        self.leaf.clear();
        let head = self.header.freelist_head;
        let buf = self.blank(id)?;
        buf[OFF_TYPE] = PageType::FreeList as u8;
        put_u64(buf, 8, head);
        self.header.freelist_head = id;
        self.header_dirty = true;
        Ok(())
    }

    fn header_mut(&mut self) -> &mut Header {
        self.header_dirty = true;
        &mut self.header
    }

    fn recent_leaf(&self, root: PageId) -> Option<LeafMemo> {
        self.leaf.recent(root)
    }
}

impl WriteView<'_> {
    /// Skraca logiczny rozmiar bazy do `new_page_count` stron (po przeniesieniu wszystkich żywych stron w `VACUUM`).
    pub(crate) fn truncate_pages(&mut self, new_page_count: u64) {
        debug_assert!(new_page_count >= 1 && new_page_count <= self.header.page_count);
        self.header.freelist_head = 0;
        self.header.page_count = new_page_count;
        self.header_dirty = true;
        self.dirty.retain(|&id, _| id < new_page_count);
        self.last = None;
        self.upper = None;
        self.leaf.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sim::SimDisk;
    use crate::{Db, Options};

    /// Zapamiętany liść przestaje obowiązywać, gdy zmienia się układ stron (liść mógł się podzielić albo zniknąć).
    #[test]
    fn recent_leaf_is_forgotten_when_pages_move() {
        let db = Db::memory().unwrap();
        let mut w = db.pager.begin().unwrap();
        let page = w.allocate().unwrap();
        let mark = w.savepoint().unwrap();
        w.note_leaf(7, page, POS_UNKNOWN, false);
        assert_eq!((w.recent_leaf(7).map(|m| m.leaf), w.recent_leaf(8)), (Some(page), None));
        let other = w.allocate().unwrap();
        assert_eq!(w.recent_leaf(7), None);
        w.note_leaf(7, page, POS_UNKNOWN, false);
        w.free(other).unwrap();
        assert_eq!(w.recent_leaf(7), None);
        w.note_leaf(7, page, POS_UNKNOWN, false);
        w.rollback_to(&mark);
        assert_eq!(w.recent_leaf(7), None);
    }

    /// Kto czeka na pisarza dłużej niż `HANDOVER_WAIT`, dostaje go, choć ktoś inny zgłosił się tuż po zwolnieniu.
    #[test]
    fn long_waiter_gets_the_writer_first() {
        let db = Db::memory().unwrap();
        let pager = &db.pager;
        let held = pager.begin().unwrap();
        let (got, wait_got) = std::sync::mpsc::channel();
        let (done, wait_done) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|s| {
            s.spawn(move || {
                let w = pager.begin().unwrap();
                got.send(()).unwrap();
                wait_done.recv().unwrap();
                drop(w);
            });
            while lock(&pager.writer).queue.is_empty() {
                std::thread::yield_now();
            }
            std::thread::sleep(HANDOVER_WAIT * 2);
            drop(held);
            assert!(matches!(pager.begin_within(Duration::ZERO), Err(Error::Busy)), "the writer was not kept for the waiting thread");
            wait_got.recv().unwrap();
            done.send(()).unwrap();
        });
        let slot = lock(&pager.writer);
        assert!(slot.state.is_some() && slot.queue.is_empty() && !slot.reserved);
    }

    /// Kto przestał czekać (termin), znika z kolejki i nie zostawia pisarza zarezerwowanego dla siebie.
    #[test]
    fn writer_queue_forgets_those_who_gave_up() {
        let db = Db::memory().unwrap();
        let pager = &db.pager;
        let held = pager.begin().unwrap();
        std::thread::scope(|s| {
            for ms in [1, 5, 9] {
                s.spawn(move || assert!(matches!(pager.begin_within(Duration::from_millis(ms)), Err(Error::Busy))));
            }
        });
        assert!(lock(&pager.writer).queue.is_empty());
        drop(held);
        pager.begin_within(Duration::ZERO).unwrap();
    }

    /// Plik w formacie 3 (bez katalogu SQL) otwiera się i po zmianie schematu ma bieżącą wersję.
    #[test]
    fn format_3_files_are_upgraded_in_place() {
        let disk = SimDisk::new(2);
        let open = || Db::open_storage(disk.file(0), disk.file(1), Options::default()).unwrap();
        let version = || {
            let mut buf = [0u8; PAGE_SIZE];
            disk.file(0).read_at(&mut buf, 0).unwrap();
            (get_u32(&buf, 16), buf)
        };
        let db = open();
        db.put(b"k", b"v").unwrap();
        db.close().unwrap();
        let (_, mut buf) = version();
        for (v, ok) in [(FORMAT_VERSION + 1, false), (2, false), (3, true)] {
            put_u32(&mut buf, 16, v);
            seal(&mut buf, 0);
            disk.file(0).write_at(&buf, 0).unwrap();
            let r = Db::open_storage(disk.file(0), disk.file(1), Options::default());
            assert_eq!(r.is_ok(), ok, "format {v}");
        }
        let db = open();
        assert_eq!(db.get(b"k").unwrap(), Some(b"v".to_vec()));
        db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[]).unwrap();
        db.close().unwrap();
        assert_eq!(version().0, FORMAT_VERSION);
        let db = open();
        assert_eq!(db.get(b"k").unwrap(), Some(b"v".to_vec()));
        assert_eq!(db.execute("INSERT INTO t VALUES (1)", &[]).unwrap(), 1);
        db.check_integrity().unwrap();
    }

    /// Checkpoint czeka, aż WAL dorośnie do rozmiaru bazy (16–128 MiB); w pamięci i z archiwum PITR zawsze 16 MiB.
    #[test]
    fn checkpoint_waits_for_a_wal_as_large_as_the_database() {
        let open = |opts| Db::open_storage(SimDisk::new(1).file(0), SimDisk::new(1).file(0), opts).unwrap();
        let file = open(Options::default());
        for (pages, frames) in [(1, 4096), (4096, 4096), (10_000, 10_000), (32_768, 32_768), (1_000_000, 32_768)] {
            assert_eq!(file.pager.checkpoint_frames(pages), frames);
        }
        let dir = std::env::temp_dir().join(format!("jadeite-checkpoint-{}", std::process::id()));
        let archived = open(Options { wal_archive: Some(dir.clone()), ..Default::default() });
        assert_eq!(archived.pager.checkpoint_frames(1_000_000), 4096);
        assert_eq!(Db::memory().unwrap().pager.checkpoint_frames(1_000_000), 4096);
        drop(archived);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Sprawdza krawędzie optymalizacji 17a: `current_readers` przy klonowaniu snapshotu po nowszym commicie,
    /// `UpperCache` w długim `View`/`WriteView` z podziałami i savepointem oraz `read_uncached` dla overflow
    /// w `dirty`, po `spill()`, w WAL i po checkpoincie.
    #[test]
    fn read_optimizations_preserve_mvcc_and_savepoints() {
        let disk = SimDisk::new(2);
        // Mały cache (16 stron) wymusza spill() dla dużych wartości i podziały B+drzewa.
        let opts = Options { cache_pages: 16, sync: SyncMode::Normal, ..Default::default() };
        let db = Db::open_storage(disk.file(0), disk.file(1), opts).unwrap();
        let big1 = vec![0xA5u8; 20 * 1024];
        let big2 = vec![0x5Au8; 20 * 1024];

        // 1. Duża wartość: w dirty → po spill() → po commicie (WAL) → po checkpoincie (plik bazy)
        let mut tx = db.begin().unwrap();
        for i in 0..400u32 {
            tx.put(&i.to_be_bytes(), &[i as u8; 80]).unwrap();
        }
        tx.put(b"big", &big1).unwrap();
        assert_eq!(tx.get(b"big").unwrap().as_deref(), Some(&big1[..]));
        // Savepoint + zmiana dużej wartości i wielu małych (unieważnienie UpperCache przy write/rollback_to)
        tx.savepoint("sp").unwrap();
        tx.put(b"big", &big2).unwrap();
        for i in 0..200u32 {
            tx.put(&i.to_be_bytes(), &[0xFF; 80]).unwrap();
        }
        assert_eq!(tx.get(b"big").unwrap().as_deref(), Some(&big2[..]));
        tx.rollback_to("sp").unwrap();
        assert_eq!(tx.get(b"big").unwrap().as_deref(), Some(&big1[..]));
        assert_eq!(tx.get(&0u32.to_be_bytes()).unwrap().as_deref(), Some(&[0u8; 80][..]));
        tx.commit().unwrap();

        // 2. Snapshot stary + nowszy commit + klon starego snapshotu + checkpoint: stary nadal widzi big1
        let snap1 = db.pager.snapshot();
        assert_eq!(crate::btree::BTree::new(snap1.view(), crate::btree::Root::Kv).get(b"big").unwrap().as_deref(), Some(&big1[..]));
        db.put(b"big", &big2).unwrap();
        let snap2 = db.pager.snapshot();
        // Klonowanie starego snapshotu (już w `readers`, nie `current_readers`) i równoległy checkpoint
        let snap1_clone = snap1.clone();
        db.checkpoint().unwrap();
        assert_eq!(crate::btree::BTree::new(snap1.view(), crate::btree::Root::Kv).get(b"big").unwrap().as_deref(), Some(&big1[..]));
        assert_eq!(crate::btree::BTree::new(snap1_clone.view(), crate::btree::Root::Kv).get(b"big").unwrap().as_deref(), Some(&big1[..]));
        assert_eq!(crate::btree::BTree::new(snap2.view(), crate::btree::Root::Kv).get(b"big").unwrap().as_deref(), Some(&big2[..]));
        // Długi odczyt na jednym widoku (przekracza UPPER_THRESHOLD = 64 i używa UpperCache)
        let mut view = snap2.view();
        for i in 0..400u32 {
            assert_eq!(
                crate::btree::BTree::new(&mut view, crate::btree::Root::Kv).get(&i.to_be_bytes()).unwrap().as_deref(),
                Some(&[i as u8; 80][..])
            );
        }
        drop(view);
        drop(snap1);
        drop(snap1_clone);
        drop(snap2);
        db.checkpoint().unwrap();
        assert_eq!(db.get(b"big").unwrap().as_deref(), Some(&big2[..]));
        db.check_integrity().unwrap();
    }

    /// Duże transakcje przy małym cache: strony na zmianę idą do WAL i wspólnego cache i wracają do pisarza. Wynik musi zgadzać się
    /// z modelem po savepointach i rollbackach, a czytelnik nie może zobaczyć żadnej niezatwierdzonej strony.
    #[test]
    fn spilled_pages_stay_private_and_survive_savepoints() {
        use std::collections::BTreeMap;
        type Model = BTreeMap<u32, u64>;
        let all = |it: crate::Iter| -> Model {
            it.map(|r| r.unwrap()).map(|(k, v)| (u32::from_be_bytes(k[..].try_into().unwrap()), u64::from_le_bytes(v[..8].try_into().unwrap()))).collect()
        };
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for cache_pages in [64, 100] {
            let disk = SimDisk::new(7);
            let opts = Options { cache_pages, sync: SyncMode::Normal, ..Default::default() };
            let db = Db::open_storage(disk.file(0), disk.file(1), opts).unwrap();
            let mut committed = Model::new();
            for round in 0..24u64 {
                let reader = db.read();
                let mut tx = db.begin().unwrap();
                let mut model = committed.clone();
                let mut saved: Option<Model> = None;
                for step in 0..1500u64 {
                    let key = rnd(6000) as u32;
                    match rnd(10) {
                        0..=5 => {
                            let v = round << 32 | step;
                            let mut value = [7u8; 90];
                            value[..8].copy_from_slice(&v.to_le_bytes());
                            tx.put(&key.to_be_bytes(), &value).unwrap();
                            model.insert(key, v);
                        }
                        6..=7 => assert_eq!(tx.delete(&key.to_be_bytes()).unwrap(), model.remove(&key).is_some()),
                        _ => {
                            let got = tx.get(&key.to_be_bytes()).unwrap().map(|v| u64::from_le_bytes(v[..8].try_into().unwrap()));
                            assert_eq!(got, model.get(&key).copied());
                        }
                    }
                    match rnd(400) {
                        0 => {
                            tx.savepoint("s").unwrap();
                            saved = Some(model.clone());
                        }
                        1 if saved.is_some() => {
                            tx.rollback_to("s").unwrap();
                            model = saved.clone().unwrap();
                        }
                        _ => {}
                    }
                }
                assert!(!tx.view.as_ref().unwrap().st.as_ref().unwrap().wal.pending.is_empty(), "the transaction must spill");
                assert_eq!(all(tx.iter()), model);
                assert_eq!(all(reader.iter()), committed);
                drop(reader);
                if rnd(3) == 0 {
                    tx.rollback();
                } else {
                    tx.commit().unwrap();
                    committed = model;
                }
                assert_eq!(all(db.iter()), committed);
                db.check_integrity().unwrap();
            }
            drop(db);
            let db = Db::open_storage(disk.file(0), disk.file(1), Options::default()).unwrap();
            assert_eq!(all(db.iter()), committed);
        }
    }
}
