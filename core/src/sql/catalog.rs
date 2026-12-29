//! Katalog: opis tabel, indeksów i sekwencji w osobnym B+drzewie (korzeń w nagłówku pliku).
//!
//! ```text
//! klucz [1]                        → następny wolny numer obiektu u32 LE
//! klucz [2] "public" 00 nazwa      → opis tabeli:
//!   [wersja opisu u8 = 3][numer u32 LE][strona korzenia u64 LE]
//!   [liczba kolumn varint] i na kolumnę:
//!       [nazwa][typ u8][parametr typu varint]
//!       [flagi u8: 1 NOT NULL, 2 ma DEFAULT, 4 IDENTITY ALWAYS, 8 IDENTITY BY DEFAULT, 16 ma własną sekwencję, 32 ma sortowanie,
//!        64 generowana (razem z 2: tekst DEFAULT jest wyrażeniem kolumny)]
//!       [tekst wyrażenia DEFAULT, jeśli jest][nazwa własnej sekwencji, jeśli jest]
//!   [nazwa klucza głównego][liczba jego kolumn varint][numery kolumn varint...]
//!   (od wersji opisu 2) [liczba indeksów] i na indeks:
//!       [nazwa][strona korzenia u64 LE][flagi u8: 1 unikalny, 2 z ograniczenia UNIQUE][liczba kolumn][numery...]
//!       (od wersji opisu 4) zamiast numerów: [liczba części] i każda [numer kolumny + 1] albo [0][tekst wyrażenia];
//!       flaga 4 = częściowy ([tekst warunku] na końcu), flaga 8 = GIN (format pliku 14): za częściami [klasa operatorów u8:
//!       1 tsvector_ops, 2 jsonb_ops, 3 jsonb_path_ops, 4 array_ops, 5 zwykły typ] na każdą część; GIN nie jest unikalny, a kilka części ma od wersji 28
//!       flaga 16 = HNSW (format pliku 16): za częściami [klasa operatorów u8 (`hnsw::Ops`)][m u8][ef_construction u16 LE];
//!       jedna część, nie unikalny; korzeń = strona główna grafu (`sql/hnsw.rs`)
//!   (od wersji opisu 2) [liczba warunków CHECK] i na warunek: [nazwa][tekst]
//!   (od wersji opisu 3) [liczba kluczy obcych] i na klucz:
//!       [nazwa][liczba kolumn][numery...][tabela docelowa][nazwa kolumny docelowej...]
//!       [ON DELETE u8][ON UPDATE u8] (0 NO ACTION, 1 RESTRICT, 2 CASCADE, 3 SET NULL, 4 SET DEFAULT)
//!   (od wersji opisu 5, format pliku 18) [rodzaj u8: 0 tabela, 1 widok zmaterializowany bez danych, 2 z danymi]
//!   (od wersji opisu 6, format pliku 23) jawne sortowania części indeksów
//!   (od wersji opisu 7, format pliku 23) ograniczenia DEFERRABLE
//!   (od wersji opisu 8, format pliku 24) wyzwalacze BEFORE ... FOR EACH ROW:
//!       [liczba] i na wyzwalacz: [nazwa][timing u8 = 0][level u8 = 0][zdarzenia u8][kolumny UPDATE OF][flagi u8: 1 ma WHEN]
//!       [tekst WHEN, jeśli jest][nazwa funkcji][liczba argumentów][argumenty...]
//! klucz [3] "public" 00 nazwa      → opis sekwencji:
//!   [wersja u8 = 1][numer u32 LE][krok, minimum, maksimum, start: i64 LE][flagi u8: 1 CYCLE, 2 należy do kolumny]
//! klucz [4] "public" 00 nazwa      → nazwa indeksu (także klucza głównego) → nazwa jego tabeli
//! klucz [5] numer u32 BE           → stan sekwencji: [ostatnia wartość i64 LE][1 = już wydana]
//! klucz [6] "public" 00 nazwa      → opis widoku (format pliku 18):
//!   [wersja u8 = 1][flagi u8: 1 = LOCAL CHECK OPTION, 2 = CASCADED, 4 = zmaterializowany (dane w tabeli o tej nazwie)][tekst zapytania][liczba kolumn varint] i na kolumnę [nazwa][typ jak w tabeli]
//!   [liczba zależności varint] i na zależność: [nazwa tabeli albo widoku][liczba kolumn varint][nazwy kolumn...]
//!   Tekst ma rozwinięte `*` i kolumny z nazwą tabeli (`t.a`); kolumny widoku mają nazwy i typy z chwili utworzenia.
//! klucz [7] "public" 00 nazwa      → opis sortowania (format pliku 23):
//!   [wersja u8 = 1][dostawca u8: 1 builtin, 2 icu][flagi u8: 1 deterministyczne][locale][reguły]
//! Komentarze (`COMMENT ON`, format pliku 26) leżą na końcu opisu obiektu, do którego należą, więc zmiana nazwy, przeniesienie i usunięcie
//! nie wymagają osobnej obsługi:
//!   tabela (wersja 10), widok (4), domena (2): [liczba varint] i na komentarz [rodzaj u8 (`ON_*`)][numer varint][tekst];
//!   sekwencja, enum i sortowanie (2), funkcja (3): [tekst, pusty = brak]; schemat: klucz [9] nazwa → [1][tekst, może być pusty]
//! klucze [12] i [13]: role i członkostwa (format pliku 29), opisane w `roles.rs`; [14]: właściciele i uprawnienia (`privileges.rs`)
//! (nazwy i teksty: [długość varint][bajty UTF-8])
//! ```
//! Parametr typu: długość VARCHAR; NUMERIC: precyzja * 65536 + skala (0 = brak); czas: cyfry ułamka sekundy.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Bound;
use super::tsobject::{self, TextObjects};
use crate::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use crate::sync::{Arc, Mutex, RwLock};

use super::aggregate::{Definition, Step};
use super::routine::{self, Function, Header, Param};
use super::ast::{ArgMode, Language, ObjectName, OnCommit, ReturnType, TRIG_DELETE, TRIG_INSERT, TRIG_TRUNCATE, TRIG_UPDATE, TriggerLevel, TriggerTiming, Volatility, Action, Strategy, TableRef, CheckOption, Deferral, Expr, Identity, Name, Select, SequenceOptions, ViewOptions};
use super::privileges::{self, AccessMap, Kind, Object};
use super::collation::{self, Collation, CollationDef, Derivation, NamedCollation};
use super::composite::{self, Attribute, CompositeDef};
use super::base_type::{BaseDef, BaseKind};
use super::range::RangeKind;
use super::range_type::{self, RangeDef};
use super::domain::{self, DomainCheck, DomainDef, DomainMap, MAX_DOMAIN_DEPTH};
use super::enum_type::{EnumDef, EnumLabel, EnumMap};
use super::exec::ColumnInfo;
use super::codec::{Reader, key_is_lossless, put_value, put_varint};
use super::expr::{Binder, Bound as BoundExpr, Lookup, ScopeTable, TableRow, Subqueries, eval_bool};
use super::inherit;
use super::gin::Ops;
use super::gist;
use super::hnsw;
use super::extension::{self, EXTENSION_TAG};
use super::operator::{self, OPERATOR_TAG, Operators};
use super::parser::parse_expr;
use super::partition::{Above, Bounds, Child, Key, Leaves, Level, Limit, MAX_LEVELS, Scheme, Step as Below, matching_index};
use super::record::Shape;
use super::roles::Roles;
use super::interval::IntervalFields;
use super::types::{DataType, Value};
use super::zone::{self, Dependence, Literals};
use crate::btree::{BTree, Iter, Root, Source, prefix_end};
use crate::cache::lock;
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::page::PageId;
use crate::pager::{PageRead, PageWrite};

/// Komentarz z `COMMENT ON`; nigdy nie jest pusty.
pub type Comment = Option<Arc<str>>;

/// Czego dotyczy komentarz w opisie tabeli, widoku albo domeny (za nim numer: kolumny, indeksu...; 0, gdy jest tylko jeden).
const ON_SELF: u8 = 0;
const ON_COLUMN: u8 = 1;
const ON_INDEX: u8 = 2;
/// Ograniczenie UNIQUE; jego indeks ma osobny komentarz, jak w PostgreSQL.
const ON_UNIQUE: u8 = 3;
const ON_CHECK: u8 = 4;
const ON_FOREIGN: u8 = 5;
const ON_TRIGGER: u8 = 6;
const ON_PK_INDEX: u8 = 7;
const ON_PK: u8 = 8;

pub(super) const NEXT_ID: &[u8] = &[1];
/// Następny wolny numer `oid` ([`assign_oids`], format 29).
pub(super) const NEXT_OID: &[u8] = &[17];
/// Pierwszy numer obiektu użytkownika, jak w PostgreSQL.
pub const FIRST_OID: u32 = 16_384;
pub const PUBLIC_OID: u32 = 2200;
/// Od tego numeru zaczynają się numery wyliczone z nazwy ([`oid_of_name`]); licznik nigdy tu nie dochodzi.
const NAMED_OIDS: u32 = 1 << 30;
pub(super) const TABLE_TAG: u8 = 2;
pub(super) const SEQUENCE_TAG: u8 = 3;
pub(super) const INDEX_TAG: u8 = 4;
pub(super) const VIEW_TAG: u8 = 6;
pub(super) const COLLATION_TAG: u8 = 7;
/// Polityki dostępu do wierszy (format 29): `[16]<schemat>\0<tabela>\0<polityka>`.
pub(super) const POLICY_TAG: u8 = 16;
/// Funkcje: za nazwą i zerem stoją jeszcze typy argumentów, bo warianty jednej funkcji różnią się tylko nimi.
pub(super) const FUNCTION_TAG: u8 = 8;
/// Schematy (format 25): pusty klucz `[9]` = jawna lista schematów istnieje; `[9]<schemat>` = schemat istnieje.
pub(super) const SCHEMA_MARKER: &[u8] = &[9];
/// Typy użytkownika (format 26): `[10]<schemat>\0<nazwa>` → definicja; `[11][id u32 BE]` → `<schemat>\0<nazwa>`.
pub(super) const TYPE_TAG: u8 = 10;
pub(super) const TYPE_ID_TAG: u8 = 11;
/// Wersja 2 (22e) ma na końcu komentarz.
const ENUM_VERSION: u8 = 3;
/// Wersja 2 (22e) ma na końcu komentarze domeny i jej warunków.
const DOMAIN_VERSION: u8 = 3;
pub(super) const TYPE_KIND_ENUM: u8 = 1;
pub(super) const TYPE_KIND_DOMAIN: u8 = 2;
/// Typ złożony (0.12.0, 24b, format 28).
pub(super) const TYPE_KIND_COMPOSITE: u8 = 3;
const COMPOSITE_VERSION: u8 = 2;
/// Zakres użytkownika i jego wielozakres (0.14.0, 26f2, format 30).
pub(super) const TYPE_KIND_RANGE: u8 = 4;
pub(super) const TYPE_KIND_MULTIRANGE: u8 = 5;
pub(super) const RANGE_VERSION: u8 = 1;
/// Typ z rozszerzenia (0.15.0, 27e, format 31).
pub(super) const TYPE_KIND_BASE: u8 = 6;
const BASE_VERSION: u8 = 1;
/// Flagi domeny w katalogu (`TYPE_TAG`).
const DOMAIN_NOT_NULL: u8 = 1;
const DOMAIN_DEFAULT: u8 = 2;
const DOMAIN_COLLATION: u8 = 4;
/// Flagi sprawdzenia `CHECK` domeny.
const DOMAIN_CHECK_NOT_VALID: u8 = 1;

/// Dowolny typ użytkownika w katalogu (`TYPE_TAG`).
#[derive(Debug, Clone)]
pub enum UserType {
    Enum(Arc<EnumDef>),
    Domain(Arc<DomainDef>),
    Composite(Arc<CompositeDef>),
    Range(Arc<RangeDef>),
    /// Wielozakres zakresu z tą definicją.
    Multirange(Arc<RangeDef>),
    /// Typ z rozszerzenia.
    Base(Arc<BaseDef>),
}

/// Definicje typów użytkownika wczytane z katalogu.
#[derive(Debug, Clone, Default)]
pub struct Types {
    pub enums: Vec<EnumDef>,
    pub domains: Vec<DomainDef>,
    pub composites: Vec<CompositeDef>,
    /// Zakresy użytkownika, każdy razem ze swoim wielozakresem.
    pub ranges: Vec<RangeDef>,
    /// Typy z rozszerzeń.
    pub bases: Vec<BaseDef>,
    /// Konfiguracje i słowniki pełnego tekstu (tylko z [`load_all_types`]).
    pub texts: TextObjects,
}

impl UserType {
    pub fn id(&self) -> u32 {
        match self {
            UserType::Enum(d) => d.id,
            UserType::Domain(d) => d.id,
            UserType::Composite(d) => d.id,
            UserType::Range(d) | UserType::Multirange(d) => d.id,
            UserType::Base(d) => d.kind.id(),
        }
    }

    pub fn schema(&self) -> &str {
        match self {
            UserType::Enum(d) => &d.schema,
            UserType::Domain(d) => &d.schema,
            UserType::Composite(d) => &d.schema,
            UserType::Range(d) => &d.schema,
            UserType::Multirange(d) => &d.multi_schema,
            UserType::Base(d) => &d.schema,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            UserType::Enum(d) => &d.name,
            UserType::Domain(d) => &d.name,
            UserType::Composite(d) => &d.name,
            UserType::Range(d) => &d.name,
            UserType::Multirange(d) => &d.multi_name,
            UserType::Base(d) => d.kind.name(),
        }
    }

    pub fn data_type(&self) -> DataType {
        match self {
            UserType::Enum(d) => DataType::Enum(d.id),
            UserType::Domain(d) => DataType::Domain(d.id),
            UserType::Composite(d) => DataType::Composite(d.id),
            UserType::Range(d) => d.data_type(false),
            UserType::Multirange(d) => d.data_type(true),
            UserType::Base(d) => DataType::Base(d.kind),
        }
    }

    pub fn display_name(&self) -> String {
        display_object(self.schema(), self.name())
    }
}
pub const DEFAULT_SCHEMA: &str = "public";
/// Wersja 3 (22e) ma na końcu komentarz.
const FUNCTION_VERSION: u8 = 4;
/// Język treści funkcji.
const LANGUAGE_SQL: u8 = 1;
const LANGUAGE_PLPGSQL: u8 = 2;
const LANGUAGE_AGGREGATE: u8 = 3;
/// Funkcja rozszerzenia; treścią jest `rozszerzenie/id` ([`super::extension::Def`]).
const LANGUAGE_NATIVE: u8 = 4;
/// Flaga obok `STRICT` (1): funkcja nic nie zwraca, więc typu wyniku w opisie nie ma.
const RETURNS_VOID: u8 = 2;
/// Flaga obok `STRICT` (1): funkcja wyzwalacza (`RETURNS trigger`).
const RETURNS_TRIGGER: u8 = 4;
const IS_PROCEDURE: u8 = 8;
const RETURNS_RECORD: u8 = 16;
const RETURNS_SET: u8 = 32;
/// Wynikiem jest wiersz tabeli, której nazwa stoi za typem wyniku.
const ROW_OF: u8 = 64;
/// Od formatu 29.
const SECURITY_DEFINER: u8 = 128;
const ARG_MODES: [ArgMode; 5] = [ArgMode::In, ArgMode::Out, ArgMode::InOut, ArgMode::Variadic, ArgMode::Table];
/// Bit przy trybie parametru: za typem stoi tekst wartości domyślnej.
const ARG_DEFAULT: u8 = 0x80;
/// Wersja 2 (format 24) ma na końcu wyzwalacze.
/// Wersja 3 (format 25) ma na końcu schematy zależności i funkcji wyzwalaczy.
/// Wersja 4 (22e) ma na końcu komentarze.
const VIEW_VERSION: u8 = 6;
/// Flagi widoku: `WITH LOCAL CHECK OPTION` albo `WITH CASCADED CHECK OPTION`.
const CHECK_LOCAL: u8 = 1;
const CHECK_CASCADED: u8 = 2;
/// Widok zmaterializowany: dane leżą w tabeli o tej samej nazwie, tu są tekst i zależności.
const MATERIALIZED: u8 = 4;
/// Od formatu 29; nigdy razem z [`MATERIALIZED`].
const SECURITY_INVOKER: u8 = 8;
/// Wersja 6 (format 23): na końcu opcjonalne sortowania części indeksów (`[liczba][ix][część][nazwa]`).
/// Wersja 7 (też format 23): za nimi ograniczenia DEFERRABLE.
/// Wersja 8 (format 24): za nimi wyzwalacze tabeli.
/// Wersja 9 (format 25): za nimi schematy sortowań, kluczy obcych i funkcji wyzwalaczy.
/// Wersja 10 (22e) ma na końcu komentarze.
/// Wersja 11 (format 27) ma za nimi numery indeksów z `NULLS NOT DISTINCT`.
/// Wersja 12 (też format 27) ma za nimi ograniczenia CHECK i klucze obce, których stare wiersze nie są sprawdzone (`NOT VALID`).
/// Wersja 13 (format 28) ma za nimi indeksy zakresów i operatory ograniczeń `EXCLUDE`.
/// Wersja 14 (format 29) ma na końcu bajt flag: [`ROW_SECURITY`], [`FORCE_ROW_SECURITY`].
/// Wersja 15 (też format 29) ma za nim partycje ([`put_partitions`]).
/// Wersja 17 (format 30) ma za nimi numery kluczy obcych z `PERIOD`.
pub(super) const TABLE_VERSION: u8 = 17;
const ROW_SECURITY: u8 = 1;
const FORCE_ROW_SECURITY: u8 = 2;
/// Flaga indeksu (wersja opisu 4): ma warunek WHERE (indeks częściowy).
const PARTIAL: u8 = 4;
/// Indeks GIN (format 14): za częściami bajt klasy operatorów każdej z nich ([`Ops::code`]).
const GIN: u8 = 8;
/// Najwięcej części indeksu GIN (jak każdego indeksu w PostgreSQL); numer części jest bajtem w kluczu wpisu.
pub const MAX_GIN_PARTS: usize = 32;
/// Indeks HNSW (format 16): za częściami [`hnsw::Spec`].
const HNSW: u8 = 16;
/// Format 20: za częściami bajt kierunku/NULL-i każdej części ([`KeyOpt`]).
const OPTS: u8 = 32;
/// Format 20: kolumny INCLUDE (przechowywane we wpisie, nie w kluczu); za opcjami lista kolumn.
const INCLUDE: u8 = 64;
/// Format 22: krótki zapis klucza B+drzewa ([`super::codec`]); bez tej flagi indeks ma zapis sprzed formatu 22.
const COMPACT: u8 = 128;
const ACTIONS: [Action; 5] = [Action::Nothing, Action::Restrict, Action::Cascade, Action::SetNull, Action::SetDefault];
/// Wersja 2 (22e) ma na końcu komentarz.
const SEQUENCE_VERSION: u8 = 3;
const NOT_NULL: u8 = 1;
pub(super) const HAS_DEFAULT: u8 = 2;
const ALWAYS: u8 = 4;
const BY_DEFAULT: u8 = 8;
pub(super) const HAS_SEQUENCE: u8 = 16;
pub(super) const HAS_COLLATION: u8 = 32;
/// Format 26: kolumna generowana; jej wyrażenie leży na miejscu DEFAULT.
const GENERATED: u8 = 64;
/// Format 28: kolumna generowana `VIRTUAL` (zawsze razem z [`GENERATED`]); w wierszu jest NULL.
const VIRTUAL: u8 = 128;

#[derive(Debug, Clone)]
pub struct Column {
    pub name: String,
    pub ty: DataType,
    pub not_null: bool,
    /// Wyrażenie DEFAULT i jego tekst; w kolumnie generowanej jej wyrażenie.
    pub default: Option<(Expr, String)>,
    /// `GENERATED ALWAYS AS (...)`: wartość liczy baza, przy każdym zapisie wiersza (`exec::Generated`) albo, gdy `is_virtual`, przy odczycie.
    pub generated: bool,
    /// Kolumna generowana `VIRTUAL`: w wierszu (także w pamięci) zawsze NULL, a odwołanie do niej wiązanie zamienia na jej
    /// wyrażenie ([`ScopeTable::value`]).
    pub is_virtual: bool,
    pub identity: Option<Identity>,
    /// Sekwencja należąca do kolumny (IDENTITY, SERIAL); znika razem z tabelą (zawsze w schemacie tabeli).
    pub sequence: Option<String>,
    /// Schemat reguły sortowania (gdy `collation_name` jest ustawione).
    pub collation_schema: Option<String>,
    /// Nazwa reguły sortowania (gdy inna niż `"default"`).
    pub collation_name: Option<String>,
    pub collation: Collation,
    /// Definicja typu `ENUM` dla kolumny `enum` albo `enum[]` (wypełniana przy wczytywaniu tabeli).
    pub enum_def: Option<Arc<EnumDef>>,
    /// Pola kolumny typu `record` (tylko w wyniku podzapytania, nigdy w zapisanej tabeli).
    pub shape: Option<Arc<Shape>>,
    pub comment: Comment,
    /// Kolumna tylko odziedziczona (0.15.0, 27c): dziecko samo jej nie wymieniło, więc znika razem z kolumną ostatniego rodzica.
    pub inherited: bool,
    /// To samo o NOT NULL.
    pub null_inherited: bool,
    /// NOT NULL dotyczy tylko tej tabeli (`ALTER TABLE ONLY ... SET NOT NULL`), nie jej dzieci.
    pub null_no_inherit: bool,
}

impl Column {
    /// Reguły sortowania albo pola, z którymi kolumna wchodzi do wyrażeń.
    pub fn derivation(&self) -> Derivation {
        match &self.shape {
            Some(s) => Derivation::Fields(s.clone()),
            None if self.ty.is_collatable() => Derivation::from_column(self.collation_schema.as_deref(), self.collation_name.as_deref(), &self.collation),
            None => Derivation::None.fit(self.ty),
        }
    }

    pub fn plain(name: String, ty: DataType) -> Column {
        Column {
            name,
            ty,
            not_null: false,
            default: None,
            generated: false,
            is_virtual: false,
            identity: None,
            sequence: None,
            collation_schema: None,
            collation_name: None,
            collation: Collation::default(),
            enum_def: None,
            shape: None,
            comment: None,
            inherited: false,
            null_inherited: false,
            null_no_inherit: false,
        }
    }
}

/// Sort direction and NULL ordering for an index key part (PostgreSQL defaults: `ASC` = `NULLS LAST`, `DESC` = `NULLS FIRST`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct KeyOpt {
    pub desc: bool,
    pub nulls_first: bool,
}

impl KeyOpt {
    pub const ASC: KeyOpt = KeyOpt { desc: false, nulls_first: false };

    pub(crate) fn code(self) -> u8 {
        u8::from(self.desc) | u8::from(self.nulls_first) << 1
    }

    pub(crate) fn from_code(b: u8) -> Option<KeyOpt> {
        match b & !3 {
            0 => Some(KeyOpt { desc: b & 1 != 0, nulls_first: b & 2 != 0 }),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Index {
    pub name: String,
    pub root: PageId,
    /// Drzewo pilnuje, żeby klucze się nie powtarzały. Ograniczenie UNIQUE DEFERRABLE ma tu `false`, a swój tryb w `defer`.
    pub unique: bool,
    /// UNIQUE DEFERRABLE: wpisy wyglądają jak w zwykłym indeksie, a powtórzenia sprawdza [`super::foreign`].
    pub defer: Deferral,
    /// `NULLS NOT DISTINCT`: NULL jest równy NULL-owi, więc klucz z NULL-em wygląda we wpisie jak każdy inny. Jak `compact`, opisuje
    /// drzewo, które już jest w pliku.
    pub nulls_equal: bool,
    /// Powstał z ograniczenia UNIQUE (nie da się go usunąć przez DROP INDEX).
    pub constraint: bool,
    /// To PRIMARY KEY DEFERRABLE (0.10.0). Zwykły klucz główny układa wiersze tabeli, więc nie mógłby się powtórzyć nawet przez chwilę;
    /// odkładany jest więc indeksem jak UNIQUE DEFERRABLE, a tabela ma ukryte numery wierszy (`Table::primary_key` jest puste).
    pub primary: bool,
    /// Części klucza: kolumny albo wyrażenia.
    pub parts: Vec<Part>,
    /// Kierunek i NULL-e każdej części (zawsze tyle, co części).
    pub options: Vec<KeyOpt>,
    /// Kolumny INCLUDE: przechowywane we wpisie indeksu, nie w kluczu (unikalność tylko na kluczu).
    pub include: Vec<usize>,
    /// Indeks częściowy: wpis mają tylko wiersze, dla których warunek jest prawdą.
    pub predicate: Option<Box<IndexExpr>>,
    /// Kolumny zwykłego indeksu (same kolumny, bez warunku) – tylko taki może być ograniczeniem
    /// UNIQUE i celem klucza obcego. Puste dla indeksu na wyrażeniach, częściowego i GIN.
    pub columns: Vec<usize>,
    /// Indeks GIN: klasa operatorów każdej części; puste = to nie GIN.
    pub gin: Vec<Ops>,
    /// Indeks HNSW (jedna część): klasa operatorów i parametry.
    pub hnsw: Option<hnsw::Spec>,
    /// Indeks zakresów ([`super::gist`]).
    pub gist: bool,
    /// Ograniczenie `EXCLUDE`: operator każdej części (tylko z `gist`); puste = to nie jest takie ograniczenie.
    pub exclude: Vec<gist::Op>,
    /// Klucz z okresem (`WITHOUT OVERLAPS`, 0.14.0): PRIMARY KEY albo UNIQUE, którego ostatnia kolumna jest zakresem. To indeks zakresów
    /// z `exclude` = same `=` i na końcu `&&`; `columns` jest puste, kolumny daje [`Index::key_columns`].
    pub period: bool,
    /// Krótki zapis klucza (format 22). Opisuje drzewo, które już jest w pliku: zmienić go wolno tylko razem z budową
    /// indeksu od nowa. Nowe indeksy B+drzewa mają go zawsze, GIN i HNSW nigdy.
    pub compact: bool,
    /// Jawne sortowania podane dla części klucza w `CREATE INDEX`: `(schemat, nazwa)`.
    pub collations: Vec<Option<(String, String)>>,
    /// Skompilowane sortowanie każdej części klucza (zawsze tyle, co części).
    pub part_collations: Vec<Collation>,
    /// Wyrażenie albo warunek woła funkcję użytkownika, więc policzenie wpisu wymaga dostępu do bazy.
    pub calls: bool,
    pub comment: Comment,
    /// Komentarz ograniczenia UNIQUE, które ma ten indeks.
    pub constraint_comment: Comment,
    /// Numer indeksu i jego ograniczenia ([`Table::oid`]).
    pub oid: u32,
    pub constraint_oid: u32,
    /// Indeks partycji: nazwa indeksu tabeli nadrzędnej, którego jest częścią (w jej schemacie).
    pub parent: Option<String>,
}

impl Index {
    /// Czy zmiana którejś z kolumn `changed` może zmienić wpis tego indeksu (klucz, INCLUDE albo warunek)?
    pub fn depends_on(&self, changed: &[usize]) -> bool {
        let reads = |e: &IndexExpr| {
            let mut used = Vec::new();
            e.bound.columns(&mut used);
            used.iter().any(|c| changed.contains(c))
        };
        self.include.iter().any(|c| changed.contains(c))
            || self.predicate.as_deref().is_some_and(reads)
            || self.parts.iter().any(|p| match p {
                Part::Column(c) => changed.contains(c),
                Part::Expr(e) => reads(e),
            })
    }
}

#[derive(Debug, Clone)]
pub enum Part {
    Column(usize),
    Expr(Box<IndexExpr>),
}

/// Wyrażenie indeksu (część klucza albo warunek). W pliku jest tylko tekst, jak w CHECK;
/// `bound` i `ty` powstają przy wczytaniu opisu tabeli ([`Table::bind_indexes`]).
#[derive(Debug, Clone)]
pub struct IndexExpr {
    pub text: String,
    pub expr: Expr,
    pub bound: BoundExpr,
    pub ty: DataType,
    pub derivation: Derivation,
    /// Wynik zależy od strefy albo waluty sesji: indeks jest zawsze liczony w UTC i w dolarach, więc inna sesja go nie używa.
    pub zone: Dependence,
}

impl IndexExpr {
    pub fn new(text: String, expr: Expr) -> Box<IndexExpr> {
        Box::new(IndexExpr { text, expr, bound: BoundExpr::Const(super::types::Value::Null), ty: DataType::Boolean, derivation: Derivation::None, zone: Dependence::None })
    }

    /// Czy w strefie tej sesji wyrażenie ma wartość zapisaną w indeksie?
    pub fn valid_here(&self) -> bool {
        self.zone == Dependence::None || zone::is_default()
    }

    /// Czy wiersz spełnia warunek indeksu częściowego (liczony w UTC, jak cały indeks)?
    pub fn holds(&self, row: &[Value], cx: Subqueries) -> Result<bool> {
        let _utc = (!self.valid_here()).then(|| zone::enter(&None));
        Ok(eval_bool(&self.bound, row, cx)? == Some(true))
    }
}

impl Index {
    pub fn new(name: String, unique: bool, constraint: bool, parts: Vec<Part>, predicate: Option<Box<IndexExpr>>) -> Index {
        let n = parts.len();
        let options = vec![KeyOpt::ASC; n];
        let mut ix = Index {
            name,
            root: 0,
            unique,
            defer: Deferral::Never,
            nulls_equal: false,
            primary: false,
            constraint,
            parts,
            options,
            include: Vec::new(),
            predicate,
            columns: Vec::new(),
            gin: Vec::new(),
            hnsw: None,
            gist: false,
            exclude: Vec::new(),
            period: false,
            compact: true,
            collations: vec![None; n],
            part_collations: vec![Collation::default(); n],
            calls: false,
            comment: None,
            constraint_comment: None,
            oid: 0,
            constraint_oid: 0,
            parent: None,
        };
        ix.refresh();
        ix
    }

    /// Ten sam indeks z `NULLS NOT DISTINCT` (poza UNIQUE nic nie znaczy).
    pub fn with_nulls_equal(mut self, on: bool) -> Index {
        self.nulls_equal = on && self.is_unique();
        self
    }

    /// Kierunek i NULL-e części (DESC/NULLS FIRST/LAST).
    pub fn with_options(mut self, options: Vec<KeyOpt>) -> Index {
        self.options = options;
        self
    }

    /// Sortowania części (`None` = z kolumny albo wyrażenia).
    pub fn with_collations(mut self, collations: Vec<Option<(String, String)>>) -> Index {
        self.collations = collations;
        self
    }

    /// Rodzaj ograniczenia, z którego powstał indeks.
    pub fn constraint_kind(&self) -> &'static str {
        if self.primary { "PRIMARY KEY" } else { "UNIQUE" }
    }

    /// Ten sam indeks z ograniczeniem sprawdzanym według `defer`.
    pub fn with_deferral(mut self, defer: Deferral) -> Index {
        self.unique &= defer == Deferral::Never;
        self.defer = defer;
        self
    }

    /// Czy wartości nie mogą się powtarzać, także gdy sprawdzane są z opóźnieniem?
    pub fn is_unique(&self) -> bool {
        self.unique || self.defer != Deferral::Never && self.exclude.is_empty()
    }

    /// Opcje i-tej części klucza.
    pub fn opt(&self, i: usize) -> KeyOpt {
        self.options.get(i).copied().unwrap_or(KeyOpt::ASC)
    }

    /// Sortowanie i-tej części klucza.
    pub fn part_collation(&self, i: usize) -> &Collation {
        self.part_collations.get(i).unwrap_or(Collation::DEFAULT)
    }

    /// Indeks z samych kolumn.
    pub fn plain(name: String, unique: bool, constraint: bool, columns: Vec<usize>) -> Index {
        Index::new(name, unique, constraint, columns.into_iter().map(Part::Column).collect(), None)
    }

    /// Ten sam indeks jako GIN z klasami operatorów części `ops`.
    pub fn with_gin(mut self, ops: Vec<Ops>) -> Index {
        self.gin = ops;
        self.compact = true;
        self.refresh();
        self
    }

    /// Ten sam indeks jako HNSW.
    pub fn with_hnsw(mut self, spec: hnsw::Spec) -> Index {
        self.hnsw = Some(spec);
        self.compact = false;
        self.refresh();
        self
    }

    /// Ten sam indeks jako indeks zakresów; `exclude` = operatory ograniczenia `EXCLUDE`.
    pub fn with_gist(mut self, exclude: Vec<gist::Op>) -> Index {
        self.gist = true;
        self.exclude = exclude;
        self.compact = false;
        self.refresh();
        self
    }

    /// Ten sam indeks jako klucz z okresem w ostatniej kolumnie.
    pub fn with_period(self) -> Index {
        let mut ops = vec![gist::Op::Equal; self.parts.len()];
        ops.last_mut().into_iter().for_each(|o| *o = gist::Op::Overlaps);
        Index { unique: false, period: true, ..self.with_gist(ops) }
    }

    /// Kolumny ograniczenia PRIMARY KEY albo UNIQUE, także z okresem (wtedy jest ostatni); puste dla każdego innego indeksu niż zwykły.
    pub fn key_columns(&self) -> Vec<usize> {
        match self.period {
            true => self.parts.iter().filter_map(|p| if let Part::Column(c) = p { Some(*c) } else { None }).collect(),
            false => self.columns.clone(),
        }
    }

    /// Czy klucz obcy może opierać się na tym indeksie, a więc zmiana kolumny `c` zmienia klucz wiersza?
    pub fn identifies_by(&self, c: usize) -> bool {
        self.unique && self.columns.contains(&c) || self.period && self.parts.iter().any(|p| matches!(p, Part::Column(x) if *x == c))
    }

    /// Zobacz [`Table::period_key`].
    pub fn has_period_key(&self, columns: &[usize]) -> bool {
        let own = self.key_columns();
        self.period && own.len() == columns.len() && own.last() == columns.last() && columns.iter().all(|c| own.contains(c))
    }

    /// Końcówka nazwy wymyślanej dla indeksu.
    pub fn name_label(&self) -> &'static str {
        match () {
            () if self.primary => "pkey",
            () if !self.exclude.is_empty() && !self.period => "excl",
            () if self.constraint => "key",
            () => "idx",
        }
    }

    /// Przełącza na UTC, gdy klucz indeksu zależy od strefy sesji (na czas życia wyniku).
    pub fn in_utc(&self) -> Option<zone::Entered> {
        let zoned = self.parts.iter().any(|p| matches!(p, Part::Expr(e) if !e.valid_here()));
        zoned.then(|| zone::enter(&None))
    }

    /// Zwykły indeks B+drzewa (nie GIN, nie HNSW, nie zakresów).
    pub fn is_btree(&self) -> bool {
        self.gin.is_empty() && self.hnsw.is_none() && !self.gist
    }

    /// Odświeża `columns` po zmianie części.
    fn refresh(&mut self) {
        let plain = self.is_btree() && self.predicate.is_none() && self.parts.iter().all(|p| matches!(p, Part::Column(_)));
        self.columns = match plain {
            true => self.parts.iter().filter_map(|p| if let Part::Column(c) = p { Some(*c) } else { None }).collect(),
            false => Vec::new(),
        };
    }

    /// Typ i-tej części klucza.
    pub fn part_type(&self, t: &Table, i: usize) -> DataType {
        match &self.parts[i] {
            Part::Column(c) => t.columns[*c].ty,
            Part::Expr(e) => e.ty,
        }
    }

    /// Czy indeks zależy od kolumny (część klucza, wyrażenie albo warunek)?
    pub fn uses_column(&self, t: &Table, c: usize) -> bool {
        let name = &t.columns[c].name;
        let in_expr = |e: &IndexExpr| {
            let mut uses = false;
            e.expr.visit_columns(&mut |_, n| uses |= n.text == *name);
            uses
        };
        self.parts.iter().any(|p| match p {
            Part::Column(x) => *x == c,
            Part::Expr(e) => in_expr(e),
        }) || self.include.contains(&c)
            || self.predicate.as_deref().is_some_and(in_expr)
    }

    /// Przenumerowuje kolumny (po usunięciu jednej z tabeli).
    pub fn renumber(&mut self, f: impl Fn(usize) -> usize) {
        for p in &mut self.parts {
            if let Part::Column(c) = p {
                *c = f(*c);
            }
        }
        for c in &mut self.include {
            *c = f(*c);
        }
        self.refresh();
    }

    /// Wyrażenia indeksu (części i warunek).
    pub fn exprs(&self) -> impl Iterator<Item = &IndexExpr> {
        let parts = self.parts.iter().filter_map(|p| if let Part::Expr(e) = p { Some(&**e) } else { None });
        parts.chain(self.predicate.as_deref())
    }

    /// To samo do zmiany.
    pub fn exprs_mut(&mut self) -> impl Iterator<Item = &mut IndexExpr> {
        let parts = self.parts.iter_mut().filter_map(|p| if let Part::Expr(e) = p { Some(&mut **e) } else { None });
        parts.chain(self.predicate.as_deref_mut())
    }
}

/// Dostęp do zdefiniowanych sortowań i funkcji bezpośrednio z drzewa katalogu.
pub struct CatalogCollations<'a> {
    pager: RefCell<&'a mut (dyn PageRead + 'a)>,
    /// Zmienia się na czas wiązania wyrażenia innego obiektu, np. CHECK domeny z innego schematu ([`super::expr::in_schema`]).
    search: RefCell<Vec<String>>,
    operators: std::cell::OnceCell<Option<Arc<Operators>>>,
}

impl<'a> CatalogCollations<'a> {
    pub fn with_schema(pager: &'a mut (dyn PageRead + 'a), schema: &str) -> Self {
        CatalogCollations { pager: RefCell::new(pager), search: RefCell::new(super::expr::stored_path(schema)), operators: std::cell::OnceCell::new() }
    }
}

/// Sekwencja w wyrażeniu, które ma być niezmienne; miejsce wiązania zamienia to na własny komunikat (`impure`).
const NO_SEQUENCES: &str = "sequences are not allowed here";

/// Błąd 42P17 z podanym tekstem zamiast informacji o sekwencji; inne błędy bez zmian.
fn impure(e: Error, message: &str) -> Error {
    match &e {
        Error::Sql(s) if s.message == NO_SEQUENCES => sql_err("42P17", message),
        _ => e,
    }
}

impl Lookup for CatalogCollations<'_> {
    fn swap_path(&self, schema: Option<&str>) -> Option<Vec<String>> {
        let schema = schema.filter(|s| !s.is_empty())?;
        Some(self.search.replace(super::expr::stored_path(schema)))
    }
    fn restore_path(&self, path: Option<Vec<String>>) {
        if let Some(path) = path {
            self.search.replace(path);
        }
    }
    fn sequence(&self, _: Option<&str>, _: &str) -> Result<super::expr::SequenceRef> {
        Err(sql_err("42P17", NO_SEQUENCES))
    }
    fn table(&self, name: &ObjectName) -> Result<Arc<Table>> {
        Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", name.name.text), name.pos()))
    }
    fn system(&self, name: &ObjectName) -> Result<(Table, Vec<Vec<Value>>)> {
        Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", name.name.text), name.pos()))
    }
    fn schemas(&self) -> Vec<String> {
        self.search.borrow().clone()
    }
    fn operators(&self) -> Result<Option<Arc<Operators>>> {
        if let Some(o) = self.operators.get() {
            return Ok(o.clone());
        }
        let all = Operators::new(operator::load(&mut **self.pager.borrow_mut())?);
        Ok(self.operators.get_or_init(|| all).clone())
    }
    /// Stąd wiążemy tylko zapisane wyrażenia.
    fn plain_operators(&self, _: i32) -> bool {
        true
    }
    fn functions(&self, schema: Option<&str>, name: &str) -> Result<Arc<[Arc<Function>]>> {
        let mut p = self.pager.borrow_mut();
        match schema {
            Some(s) => Ok(load_functions(&mut **p, s, name)?.into_iter().map(Arc::new).collect()),
            None => {
                // warianty ze wszystkich schematów, jak w `Objects::resolve_functions`; przy tych samych typach wygrywa wcześniejszy
                let mut out: Vec<Arc<Function>> = Vec::new();
                for s in self.search.borrow().iter() {
                    for f in load_functions(&mut **p, s, name)? {
                        if !out.iter().any(|o| o.types().eq(f.types())) {
                            out.push(Arc::new(f));
                        }
                    }
                }
                Ok(out.into())
            }
        }
    }
    /// Wyrażenie indeksu nie może czytać `now()`, a poznajemy to po ustalonym zegarze ([`bind_index_expr`]).
    fn fixes_clock(&self) -> bool {
        false
    }
    fn collation(&self, name: &ObjectName) -> Result<NamedCollation> {
        let mut p = self.pager.borrow_mut();
        resolve_collation_in(&mut **p, &self.search.borrow(), name.schema_str(), &name.name.text)?
            .ok_or_else(|| super::collation::unknown(&name.name))
    }
    fn resolve_type(&self, name: &ObjectName) -> Result<Option<UserType>> {
        let mut p = self.pager.borrow_mut();
        match name.schema_str() {
            Some("pg_catalog") | Some("information_schema") => Ok(None),
            Some(s) => load_type(&mut **p, s, &name.name.text),
            None => {
                for s in self.search.borrow().iter() {
                    if super::temp::skipped(s) {
                        continue;
                    }
                    if let Some(d) = load_type(&mut **p, s, &name.name.text)? {
                        return Ok(Some(d));
                    }
                }
                Ok(None)
            }
        }
    }
    fn roles(&self) -> Result<Arc<Roles>> {
        super::roles::load(&mut **self.pager.borrow_mut()).map(Arc::new)
    }
    fn enum_by_id(&self, id: u32) -> Result<Option<Arc<EnumDef>>> {
        let mut p = self.pager.borrow_mut();
        load_enum_by_id(&mut **p, id).map(|o| o.map(Arc::new))
    }
    fn domain_map(&self) -> Result<Option<Arc<DomainMap>>> {
        let mut p = self.pager.borrow_mut();
        load_all_types(&mut **p)?.domain_map()
    }
    fn current_schema(&self) -> Result<Option<String>> {
        Ok(self.search.borrow().first().cloned())
    }
}

/// Wiąże wyrażenie indeksu z kolumnami tabeli i sprawdza, czy wolno go użyć (jak w PostgreSQL:
/// tylko funkcje niezmienne, bez podzapytań). `predicate` = warunek WHERE, `stored` = wyrażenie z katalogu: pliki sprzed 0.6.0
/// mogą mieć indeks zależny od strefy sesji (np. `ts::date`), wtedy nie ma błędu, tylko [`Dependence::Session`].
pub fn bind_index_expr(
    t: &Table,
    e: &Expr,
    predicate: bool,
    stored: bool,
    lookup: Option<&dyn Lookup>,
) -> Result<(BoundExpr, DataType, Derivation, Dependence)> {
    let _literals = zone::literals(if stored { Literals::Utc } else { Literals::Stored });
    let scope = [ScopeTable { schema: Some(&t.schema), visible: &t.name, table: t, offset: 0, row: TableRow::Stored }];
    let now = std::cell::OnceCell::new();
    let b = Binder { tables: &scope, ..Binder::plain(&[], &now, lookup) };
    let (bound, zone) = zone::watch(|| match predicate {
        true => Ok((b.boolean(e, "WHERE")?, DataType::Boolean, Derivation::None)),
        false => b.output_with_derivation(e),
    });
    let what = if predicate { "predicate" } else { "expression" };
    let (bound, ty, deriv) = bound.map_err(|e| impure(e, &format!("functions in index {what} must be marked IMMUTABLE")))?;
    if bound.any(&|e| matches!(e, BoundExpr::Subquery(_))) {
        return Err(sql_err("0A000", format!("cannot use subquery in index {what}")));
    }
    let mut calls = Vec::new();
    super::parser::expr_calls(e, &mut calls);
    let schema_stable = calls.iter().any(|c| c == "current_schema" || c == "current_schemas");
    if !bound.is_immutable() || now.get().is_some() || schema_stable || (zone == Dependence::Session && !stored) {
        return Err(sql_err("42P17", format!("functions in index {what} must be marked IMMUTABLE")));
    }
    // typ części (np. `json` bez kolejności) sprawdza `ddl::create_index`, zależnie od rodzaju indeksu
    Ok((bound, ty, deriv, zone))
}

/// Typ użytkownika albo rozszerzenia (`ENUM`, domena, `citext`) albo tablica takich?
pub fn is_user_type(ty: DataType) -> bool {
    let user = |t| matches!(t, DataType::Enum(_) | DataType::Domain(_) | DataType::Composite(_) | DataType::Base(_)) || range_type::is_user(t);
    user(ty) || ty.element().is_some_and(user)
}

/// Ograniczenia kolumn wirtualnych, takie same jak w PostgreSQL. Dzięki nim wyrażenie da się policzyć z samego wiersza, bez dostępu do bazy.
fn check_virtual(t: &Table, col: &Column, bound: &BoundExpr) -> Result<()> {
    let refused = |msg: String, what: &str| {
        Err(sql_err("0A000", msg).with_detail(format!("Virtual generated columns that make use of user-defined {what} are not yet supported.")))
    };
    if is_user_type(col.ty) {
        return refused(format!("virtual generated column \"{}\" cannot have a user-defined type", col.name), "types");
    }
    if routine::is_used(bound) {
        return refused("generation expression uses user-defined function".into(), "functions");
    }
    let user_type = |e: &BoundExpr| match e {
        BoundExpr::Cast { to, .. } => is_user_type(*to),
        BoundExpr::Const(v) => v.data_type().is_some_and(is_user_type),
        BoundExpr::Column(c) => is_user_type(t.columns[*c].ty),
        BoundExpr::DomainCheck(_) => true,
        _ => false,
    };
    if bound.any(&user_type) {
        return refused("generation expression uses user-defined type".into(), "types");
    }
    Ok(())
}

/// Wiąże wyrażenie kolumny generowanej `c` z kolumnami tabeli. `stored` = z katalogu, inaczej z tej instrukcji.
pub fn bind_generated(t: &Table, c: usize, stored: bool, lookup: Option<&dyn Lookup>) -> Result<BoundExpr> {
    let col = &t.columns[c];
    let Some((e, _)) = col.default.as_ref().filter(|_| col.generated) else {
        return Err(Error::Corruption(format!("column \"{}\" of table \"{}\" has no generation expression", col.name, t.name)));
    };
    let mut other = None;
    e.visit_columns(&mut |_, n| {
        if other.is_none() && t.column(&n.text).is_some_and(|x| t.columns[x].generated) {
            other = Some(n.clone());
        }
    });
    if let Some(n) = other {
        return Err(sql_err_at("42P17", format!("cannot use generated column \"{}\" in column generation expression", n.text), n.pos)
            .with_detail("A generated column cannot reference another generated column."));
    }
    let _literals = zone::literals(if stored { Literals::Utc } else { Literals::Stored });
    let scope = [ScopeTable { schema: Some(&t.schema), visible: &t.name, table: t, offset: 0, row: TableRow::Stored }];
    let now = std::cell::OnceCell::new();
    let b = Binder { tables: &scope, only_builtin: col.is_virtual && stored, ..Binder::plain(&[], &now, lookup) };
    let (bound, zone) = zone::watch(|| b.assign(e, &col.name, col.ty));
    let bound = bound.map_err(|e| impure(e, "generation expression is not immutable"))?;
    let mut calls = Vec::new();
    super::parser::expr_calls(e, &mut calls);
    let schema_stable = calls.iter().any(|c| c == "current_schema" || c == "current_schemas");
    // z katalogu bez tego sprawdzenia: funkcję mogło zmienić CREATE OR REPLACE, a zapis ma dalej działać (jak w PostgreSQL)
    if !stored && (!bound.is_immutable() || now.get().is_some() || schema_stable || zone == Dependence::Session) {
        return Err(sql_err("42P17", "generation expression is not immutable"));
    }
    if col.is_virtual && !stored {
        check_virtual(t, col, &bound)?;
    }
    Ok(bound)
}

/// Skąd partycja ma warunek CHECK.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Origin {
    #[default]
    Own,
    /// Z tabeli nadrzędnej.
    Parent,
    /// Miała taki sam własny, zanim została dołączona: zostanie, gdy tabela nadrzędna swój straci.
    Both,
}

#[derive(Debug, Clone)]
pub struct Check {
    pub name: String,
    pub expr: Expr,
    pub text: String,
    /// Dodane z `NOT VALID`: wiersze sprzed ograniczenia mogą go nie spełniać.
    pub not_valid: bool,
    pub comment: Comment,
    pub oid: u32,
    pub origin: Origin,
    /// `NO INHERIT`: warunek dotyczy tylko tej tabeli, nie jej dzieci.
    pub no_inherit: bool,
}

#[derive(Debug, Clone)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<usize>,
    /// Schemat i tabela docelowa (oraz jej kolumny) – po nazwach, więc usunięcie innej kolumny nic tu nie zmienia.
    pub schema: String,
    pub table: String,
    pub target: Vec<String>,
    pub on_delete: Action,
    pub on_update: Action,
    pub defer: Deferral,
    /// `PERIOD`: ostatnia kolumna jest zakresem i musi go w całości pokrywać suma zakresów wierszy docelowych o tych samych pozostałych.
    pub period: bool,
    /// Jak w [`Check`].
    pub not_valid: bool,
    pub comment: Comment,
    pub oid: u32,
    /// Kopia klucza tabeli nadrzędnej (w partycji).
    pub inherited: bool,
}

#[derive(Debug, Clone)]
pub struct Trigger {
    pub name: String,
    pub timing: TriggerTiming,
    pub level: TriggerLevel,
    pub events: u8,
    /// Kolumny z `UPDATE OF`; puste = dowolna kolumna.
    pub columns: Vec<usize>,
    /// `CONSTRAINT TRIGGER`; tylko on może mieć `defer`.
    pub constraint: bool,
    pub defer: Deferral,
    /// Nazwy tabel przejściowych (`REFERENCING`).
    pub old_table: Option<String>,
    pub new_table: Option<String>,
    pub when: Option<(Expr, String)>,
    /// Schemat i nazwa funkcji wyzwalacza.
    pub function_schema: String,
    pub function: String,
    pub args: Vec<String>,
    /// Wyłączony przez `ALTER TABLE ... DISABLE TRIGGER`.
    pub disabled: bool,
    pub comment: Comment,
    /// Numer wyzwalacza i ograniczenia (tylko `CONSTRAINT TRIGGER`).
    pub oid: u32,
    pub constraint_oid: u32,
    /// Kopia wyzwalacza tabeli nadrzędnej (w partycji).
    pub inherited: bool,
}

#[derive(Debug, Clone)]
pub struct Table {
    pub id: u32,
    /// Stała strona korzenia drzewa z wierszami.
    pub root: PageId,
    pub schema: String,
    pub name: String,
    pub columns: Vec<Column>,
    /// Kolumny klucza głównego; puste = ukryty numer wiersza.
    pub primary_key: Vec<usize>,
    pub pk_name: String,
    /// Kolumny trzymane w wartości wpisu (reszta jest w kluczu).
    pub stored: Vec<usize>,
    pub indexes: Vec<Index>,
    /// W kolejności nazw (tak sprawdza je PostgreSQL).
    pub checks: Vec<Check>,
    pub foreign: Vec<ForeignKey>,
    /// Wyzwalacze w kolejności nazw.
    pub triggers: Vec<Trigger>,
    /// Widok zmaterializowany: `Some(wypełniony)` (dane z ostatniego `REFRESH`); `None` = zwykła tabela.
    pub materialized: Option<bool>,
    /// Tabela tymczasowa: co z nią zrobić przy zatwierdzeniu transakcji (zwykła ma zawsze `PreserveRows`).
    pub on_commit: OnCommit,
    /// Komentarz tabeli albo widoku zmaterializowanego (jego wpis widoku komentarzy nie ma).
    pub comment: Comment,
    /// Komentarze klucza głównego: jego indeksu i samego ograniczenia.
    pub pk_comments: [Comment; 2],
    /// Numer z `pg_catalog`, nadawany przy pierwszym zapisie opisu ([`assign_oids`]); zostaje przy zmianie nazwy. `0` = jeszcze nienadany.
    pub oid: u32,
    /// Numery klucza głównego: jego indeksu i samego ograniczenia.
    pub pk_oids: [u32; 2],
    /// Związane wyrażenia kolumn wirtualnych ([`Table::bind_virtuals`]).
    pub virtuals: Arc<[(usize, BoundExpr)]>,
    /// Kopia opisu, przy której kolumny wirtualne liczy już odczyt wiersza ([`Table::computing`]).
    pub computes: bool,
    /// Kolumny, których nie może czytać rola wiążąca instrukcję (0.13.0, 25a2). Tylko w opisie zrobionym na czas wiązania, nigdy w pamięci.
    pub denied: Option<Arc<privileges::Denied>>,
    /// `TABLESAMPLE`: które wiersze czytać. Tylko w opisie zrobionym na czas zapytania.
    pub sample: Option<super::sample::Sample>,
    /// `ENABLE ROW LEVEL SECURITY` (0.13.0, 25a4): o widocznych wierszach decydują polityki.
    pub row_security: bool,
    /// `FORCE ROW LEVEL SECURITY`: polityki dotyczą też właściciela.
    pub force_security: bool,
    /// Tabela partycjonowana ([`super::partition`]): podział. Nie ma wtedy własnych stron (`root` = 0, także w indeksach).
    pub scheme: Option<Arc<Scheme>>,
    /// Jej partycje z danymi. Są tylko w opisie z [`load`], nie z [`load_all`]: bez nich odczyt i zapis kończą się błędem.
    pub leaves: Option<Arc<Leaves>>,
    /// Partycja: schemat i nazwa tabeli nadrzędnej.
    pub parent: Option<Box<(String, String)>>,
    /// Partycja: tabele nad nią, od najbliższej (też tylko z [`load`]).
    pub above: Arc<[Above]>,
    /// Partycja: nazwa klucza głównego tabeli nadrzędnej, którego częścią jest jej klucz.
    pub pk_parent: Option<String>,
    /// Dziedziczenie ([`super::inherit`]): `(schemat, nazwa)` rodziców i dzieci, w kolejności dołączania.
    pub parents: Vec<(String, String)>,
    pub children: Vec<(String, String)>,
    /// Ta tabela razem z potomkami, dla instrukcji bez `ONLY`; jest, gdy tabela ma dzieci (tylko z [`load`]).
    pub family: Option<Arc<Table>>,
    /// Ostatnia kolumna tabeli rodzinnej to `tableoid` (numer tabeli, z której jest wiersz); nie widać jej w `*`.
    pub oid_column: bool,
    /// [`Table::stored`] nie rośnie: opis potomka z kolumnami w kolejności rodzica.
    pub shuffled: bool,
    /// `FROM t AS x(a, b)`: tabela pod własnymi nazwami kolumn i liczba nazw za aliasem. Tylko w opisie zrobionym na czas wiązania.
    pub renamed: Option<(Arc<Table>, usize)>,
}

impl Table {
    /// Ta sama tabela z nazwami kolumn podanymi za aliasem (`FROM t AS x(a, b)`).
    pub fn with_names(table: Arc<Table>, visible: &str, names: &[Name], pos: usize) -> Result<Arc<Table>> {
        if names.is_empty() {
            return Ok(table);
        }
        let columns = table.width();
        if names.len() > columns {
            let msg = format!("table \"{visible}\" has {columns} columns available but {} columns specified", names.len());
            return Err(sql_err_at("42P10", msg, pos));
        }
        let mut t = Table::clone(&table);
        t.columns.iter_mut().zip(names).for_each(|(c, n)| c.name = n.text.clone());
        t.renamed = Some((table, names.len()));
        Ok(Arc::new(t))
    }

    /// Opis z prawdziwymi nazwami kolumn (patrz [`Table::with_names`]).
    pub fn real(&self) -> &Table {
        self.renamed.as_ref().map_or(self, |(t, _)| t)
    }

    /// Wiąże wyrażenia indeksów z (być może zmienionymi) kolumnami tabeli.
    pub fn bind_indexes(&mut self, lookup: Option<&dyn Lookup>) -> Result<()> {
        self.bind_virtuals(lookup)?;
        self.bind_scheme(lookup)?;
        let mut bound = Vec::new();
        for ix in &self.indexes {
            for p in &ix.parts {
                if let Part::Expr(e) = p {
                    bound.push(bind_index_expr(self, &e.expr, false, true, lookup)?);
                }
            }
            if let Some(p) = &ix.predicate {
                bound.push(bind_index_expr(self, &p.expr, true, true, lookup)?);
            }
        }
        let mut bound = bound.into_iter();
        for e in self.indexes.iter_mut().flat_map(Index::exprs_mut) {
            (e.bound, e.ty, e.derivation, e.zone) = bound.next().expect("one per expression");
        }
        for ix in &mut self.indexes {
            let calls = ix.exprs().any(|e| routine::is_used(&e.bound));
            ix.calls = calls;
        }
        let resolve_name = |schema: &str, name: &str| -> Result<Collation> {
            match lookup {
                Some(l) => {
                    let obj = ObjectName::qualified(Name { text: schema.to_string(), pos: 0 }, Name { text: name.to_string(), pos: 0 });
                    Ok(l.collation(&obj)?.collation)
                }
                None => collation::builtin(name)?
                    .map(|c| c.collation)
                    .ok_or_else(|| Error::Corruption(format!("unknown collation \"{schema}.{name}\" in catalog"))),
            }
        };
        for i in 0..self.indexes.len() {
            let mut colls = Vec::with_capacity(self.indexes[i].parts.len());
            for j in 0..self.indexes[i].parts.len() {
                let explicit = self.indexes[i].collations.get(j).and_then(Option::as_ref);
                let ty = self.indexes[i].part_type(self, j);
                let coll = if let Some((schema, name)) = explicit {
                    if !ty.is_collatable() {
                        return Err(sql_err("42804", format!("collations are not supported by type {}", ty.shown())));
                    }
                    resolve_name(schema, name)?
                } else {
                    match &self.indexes[i].parts[j] {
                        Part::Column(c) => self.columns[*c].collation.clone(),
                        Part::Expr(e) => e.derivation.resolve("index expression")?,
                    }
                };
                colls.push(coll);
            }
            self.indexes[i].part_collations = colls;
        }
        // klasa operatorów GIN musi pasować do typu części (po ALTER ... TYPE już nie musi – jak w PostgreSQL błąd 42804;
        // przy wczytaniu z pliku nie powinno się zdarzyć)
        for ix in &self.indexes {
            if ix.is_btree()
                && let Some(bad) = (0..ix.parts.len()).map(|i| ix.part_type(self, i)).find(|t| t.require(true).is_err())
            {
                return Err(sql_err(
                    "42704",
                    format!("data type {} has no default operator class for access method \"btree\"", bad.shown()),
                ));
            }
            if ix.gist {
                gist::check_types(self, ix)?;
            }
            for (i, ops) in ix.gin.iter().enumerate() {
                let ty = ix.part_type(self, i);
                if !ops.accepts(ty) {
                    return Err(match ops {
                        Ops::Scalar => sql_err("42704", format!("data type {} has no default operator class for access method \"gin\"", ty.shown())),
                        _ => sql_err("42804", format!("operator class \"{}\" does not accept data type {}", ops.name(ty), ty.shown())),
                    });
                }
            }
            let ty = ix.part_type(self, 0);
            if let Some(spec) = ix.hnsw {
                if !spec.ops.accepts(ty) {
                    return Err(sql_err("42804", format!("operator class \"{}\" does not accept data type {}", spec.ops.name(), ty.shown())));
                }
                hnsw::check_type(spec.ops, ty)?;
            }
        }
        Ok(())
    }

    /// Wiąże klucz podziału na partycje i układa je według granic.
    fn bind_scheme(&mut self, lookup: Option<&dyn Lookup>) -> Result<()> {
        let Some(scheme) = &self.scheme else { return Ok(()) };
        let mut s = Scheme::clone(scheme);
        for k in &mut s.keys {
            let derivation = match &mut k.part {
                Part::Column(c) => self.columns[*c].derivation(),
                Part::Expr(e) => {
                    (e.bound, e.ty, e.derivation, e.zone) = bind_index_expr(self, &e.expr, false, true, lookup)?;
                    e.derivation.clone()
                }
            };
            k.coll = match (&k.collation, lookup) {
                (None, _) => derivation.resolve("partition expression")?,
                (Some((schema, name)), Some(l)) => {
                    let part = |text: &String| Name { text: text.clone(), pos: 0 };
                    l.collation(&ObjectName::qualified(part(schema), part(name)))?.collation
                }
                (Some((_, name)), None) => {
                    collation::builtin(name)?.ok_or_else(|| Error::Corruption(format!("unknown collation \"{name}\" in catalog")))?.collation
                }
            };
        }
        s.calls = s.keys.iter().any(|k| matches!(&k.part, Part::Expr(e) if routine::is_used(&e.bound)));
        s.arrange();
        if !s.is_sound() {
            return Err(Error::Corruption(format!("malformed partitions of table \"{}\"", self.name)));
        }
        self.scheme = Some(Arc::new(s));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: u32,
        root: PageId,
        name: String,
        columns: Vec<Column>,
        primary_key: Vec<usize>,
        pk_name: String,
        indexes: Vec<Index>,
        checks: Vec<Check>,
    ) -> Table {
        Table::in_schema(id, root, DEFAULT_SCHEMA.to_string(), name, columns, primary_key, pk_name, indexes, checks)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn in_schema(
        id: u32,
        root: PageId,
        schema: String,
        name: String,
        columns: Vec<Column>,
        primary_key: Vec<usize>,
        pk_name: String,
        indexes: Vec<Index>,
        mut checks: Vec<Check>,
    ) -> Table {
        checks.sort_by(|a, b| a.name.cmp(&b.name));
        let (stored, foreign, triggers) = (vec![], vec![], vec![]);
        let mut t = Table { id, root, schema, name, columns, primary_key, pk_name, stored, indexes, checks, foreign, triggers, materialized: None, on_commit: OnCommit::PreserveRows, comment: None, pk_comments: [None, None], oid: 0, pk_oids: [0, 0], virtuals: Arc::default(), computes: false, denied: None, sample: None, row_security: false, force_security: false, scheme: None, leaves: None, parent: None, above: Arc::default(), pk_parent: None, parents: vec![], children: vec![], family: None, oid_column: false, shuffled: false, renamed: None };
        t.layout();
        t
    }

    /// Usuwa klucz główny z opisu (razem z jego komentarzami).
    pub fn clear_primary_key(&mut self) {
        self.pk_parent = None;
        self.primary_key.clear();
        self.pk_name.clear();
        self.pk_comments = [None, None];
        self.pk_oids = [0, 0];
    }

    /// Miejsca na numery, zawsze w tej samej kolejności: tak leżą w pliku.
    pub(super) fn oids(&mut self) -> Vec<&mut u32> {
        let mut out = vec![&mut self.oid];
        if !self.primary_key.is_empty() {
            out.extend(&mut self.pk_oids);
        }
        for ix in &mut self.indexes {
            out.push(&mut ix.oid);
            if ix.constraint {
                out.push(&mut ix.constraint_oid);
            }
        }
        out.extend(self.checks.iter_mut().map(|c| &mut c.oid));
        out.extend(self.foreign.iter_mut().map(|f| &mut f.oid));
        out.extend(trigger_oids(&mut self.triggers));
        out
    }

    /// Plik sprzed numerów: każdy obiekt dostaje numer z nazwy i zatrzymuje go od pierwszego zapisu opisu.
    fn name_oids(&mut self) {
        let (schema, name) = (self.schema.as_str(), self.name.as_str());
        self.oid = oid_of_name(&[schema, name]);
        if !self.primary_key.is_empty() {
            self.pk_oids = [oid_of_name(&[schema, &self.pk_name]), oid_of_name(&[schema, name, &self.pk_name])];
        }
        for ix in &mut self.indexes {
            (ix.oid, ix.constraint_oid) = (oid_of_name(&[schema, &ix.name]), if ix.constraint { oid_of_name(&[schema, name, &ix.name]) } else { 0 });
        }
        self.checks.iter_mut().for_each(|c| c.oid = oid_of_name(&[schema, name, &c.name]));
        self.foreign.iter_mut().for_each(|f| f.oid = oid_of_name(&[schema, name, &f.name]));
        name_trigger_oids(schema, name, &mut self.triggers);
    }

    pub fn is_partitioned(&self) -> bool {
        self.scheme.is_some()
    }

    /// Czy tabela ma rodziców albo dzieci (dziedziczenie, nie partycje)?
    pub fn inherits(&self) -> bool {
        !self.parents.is_empty() || !self.children.is_empty()
    }

    /// Czy zmiana kolumn tej tabeli dotyczy też innych tabel?
    pub fn has_family(&self) -> bool {
        self.is_partitioned() || self.parent.is_some() || self.inherits()
    }

    /// Czy wiersze leżą w liściach (partycjach albo tabelach rodziny), a nie w drzewie tej tabeli?
    #[inline]
    pub fn has_leaves(&self) -> bool {
        self.scheme.is_some() || self.leaves.is_some()
    }

    /// Opis dla instrukcji SQL: z potomkami, a po `ONLY` – bez nich.
    pub fn named(t: Arc<Table>, r: &TableRef) -> Arc<Table> {
        match &t.family {
            Some(f) if !r.only && !r.oid => f.clone(),
            Some(f) if !r.only => {
                let mut f = Table::clone(f);
                f.columns.push(Column::plain("tableoid".into(), DataType::Oid));
                f.oid_column = true;
                Arc::new(f)
            }
            None if r.only && t.is_partitioned() => Arc::new(t.alone()),
            _ => t,
        }
    }

    /// Tabela z katalogu, której opisem rodzinnym jest ten opis (albo on sam).
    pub fn base(self: &Arc<Table>) -> &Arc<Table> {
        self.leaves.as_ref().and_then(|l| l.family()).map_or(self, |kin| &kin.own[0])
    }

    /// Liczba kolumn bez ukrytej `tableoid`.
    pub fn width(&self) -> usize {
        self.columns.len() - usize::from(self.oid_column)
    }

    /// Partycje z danymi; opis bez nich ([`load_all`]) nie nadaje się do odczytu ani zapisu wierszy.
    pub fn loaded_leaves(&self) -> Result<&Leaves> {
        let leaves = self.leaves.as_deref().ok_or_else(|| Error::Corruption(format!("partitions of table \"{}\" are not loaded", self.name)))?;
        if leaves.family().is_some_and(|k| k.torn) {
            return Err(sql_err("55006", format!("cannot read table \"{}\" while the columns of its child tables are being changed", self.name)));
        }
        Ok(leaves)
    }

    /// Opis dla `ONLY`: tabela partycjonowana bez partycji nie ma żadnego wiersza.
    pub fn alone(&self) -> Table {
        let empty = |s: &Arc<Scheme>| Arc::new(Leaves::none(&self.name, s));
        Table { leaves: self.scheme.as_ref().map(empty), ..self.clone() }
    }

    /// Czy indeks (albo klucz główny) obejmuje wszystkie wiersze? Po `ALTER TABLE ONLY ... ADD CONSTRAINT` i `CREATE INDEX ... ON ONLY`
    /// tabela partycjonowana ma sam opis, dopóki każda partycja nie dostanie swojego odpowiednika.
    pub fn is_complete(&self, index: &str) -> bool {
        match &self.leaves {
            Some(l) => l.list.iter().all(|leaf| matching_index(self, leaf, index).is_some()),
            None => !self.is_partitioned(),
        }
    }

    /// Czy to ta sama tabela (`(schemat, nazwa)`).
    pub fn same_as(&self, schema: &str, name: &str) -> bool {
        self.schema == schema && self.name == name
    }

    /// Ustala układ wiersza na nowo – po każdej zmianie kolumn lub klucza głównego.
    /// Kolumny klucza głównego z sortowaniem ICU nie są bezstratne (np. 'A' = 'a'), więc pełny tekst trzymamy w wierszu.
    pub fn layout(&mut self) {
        let in_key = |c: &usize| {
            self.primary_key.contains(c) && key_is_lossless(self.columns[*c].ty) && self.columns[*c].collation.is_default()
        };
        self.stored = (0..self.columns.len()).filter(|c| !in_key(c)).collect();
    }

    /// Klucz główny albo indeks UNIQUE złożony dokładnie z tych kolumn (w dowolnej kolejności).
    /// Wynik: drzewo, indeks (`None` = klucz główny) i kolumny w kolejności klucza.
    pub fn unique_key(&self, columns: &[usize]) -> Option<(Root, Option<&Index>, &[usize])> {
        let same = |key: &[usize]| key.len() == columns.len() && columns.iter().all(|c| key.contains(c));
        if !columns.is_empty() && same(&self.primary_key) {
            return Some((self.tree(), None, &self.primary_key));
        }
        let ix = self.indexes.iter().find(|ix| {
            ix.unique
                && !ix.columns.is_empty()
                && same(&ix.columns)
                && ix.columns.iter().enumerate().all(|(i, &c)| ix.part_collation(i) == &self.columns[c].collation)
        })?;
        Some((Root::Fixed(ix.root), Some(ix), &ix.columns))
    }

    /// Klucz z okresem (`WITHOUT OVERLAPS`) złożony dokładnie z tych kolumn: okres musi być ostatni, reszta w dowolnej kolejności.
    pub fn period_key(&self, columns: &[usize]) -> Option<&Index> {
        self.indexes.iter().find(|ix| ix.defer == Deferral::Never && ix.has_period_key(columns))
    }

    /// Kolumny klucza głównego, które wyznaczają resztę wiersza (`GROUP BY` po nich pozwala czytać pozostałe); puste przy kluczu odkładanym.
    pub fn determining_key(&self) -> Vec<usize> {
        if let Some(kin) = self.leaves.as_ref().and_then(|l| l.family()) {
            return kin.own[0].determining_key(); // jak w PostgreSQL klucz rodzica, choć nie pilnuje wierszy dzieci
        }
        let period = || self.indexes.iter().find(|ix| ix.primary && ix.period && ix.defer == Deferral::Never);
        if self.primary_key.is_empty() { period().map(Index::key_columns).unwrap_or_default() } else { self.primary_key.clone() }
    }

    /// Czy ograniczenie o tej nazwie to klucz z [`Self::determining_key`]?
    pub fn has_determining_key(&self, name: &str) -> bool {
        (!self.primary_key.is_empty() && self.pk_name == name) || self.indexes.iter().any(|ix| ix.primary && ix.period && ix.name == name)
    }

    /// Ograniczenie, na którym może się oprzeć klucz obcy do tych kolumn; `period` = z okresem w ostatniej.
    pub fn referenced_key(&self, columns: &[usize], period: bool) -> Option<&str> {
        match period {
            true => self.period_key(columns).map(|ix| ix.name.as_str()),
            false => self.unique_key(columns).map(|(_, ix, _)| ix.map_or(self.pk_name.as_str(), |ix| &ix.name)),
        }
    }

    /// Czy po zapisie wierszy trzeba sprawdzać klucze ([`super::foreign::Effects::written`])?
    pub fn checks_writes(&self) -> bool {
        !self.foreign.is_empty() || self.indexes.iter().any(|ix| ix.defer != Deferral::Never)
    }

    pub fn has_generated(&self) -> bool {
        self.columns.iter().any(|c| c.generated)
    }

    pub fn has_virtual(&self) -> bool {
        self.columns.iter().any(|c| c.is_virtual)
    }

    /// Wiąże wyrażenia kolumn wirtualnych; potrzebne po każdej zmianie kolumn, zanim ktoś zwiąże z tabelą inne wyrażenie.
    pub fn bind_virtuals(&mut self, lookup: Option<&dyn Lookup>) -> Result<()> {
        if !self.virtuals.is_empty() || self.has_virtual() {
            let columns = (0..self.columns.len()).filter(|&c| self.columns[c].is_virtual);
            self.virtuals = columns.map(|c| Ok((c, bind_generated(self, c, true, lookup)?))).collect::<Result<_>>()?;
        }
        Ok(())
    }

    /// Wyrażenie kolumny wirtualnej `c`.
    pub fn virtual_expr(&self, c: usize) -> Result<&BoundExpr> {
        let missing = || sql_err("XX000", format!("virtual column \"{}\" of table \"{}\" is not bound", self.columns[c].name, self.name));
        self.virtuals.iter().find(|v| v.0 == c).map(|v| &v.1).ok_or_else(missing)
    }

    /// Opis dla tabeli, której wiersza może nie być (strona uzupełniana NULL-ami w złączeniu, `old` w RETURNING). Kolumny wirtualne liczy
    /// wtedy odczyt wiersza, a nie wyrażenie nad złączeniem: inaczej `coalesce(a, 0)` dałoby 0 zamiast NULL dla wiersza, którego nie ma.
    pub fn computing(&self) -> Table {
        let leaves = match &self.leaves {
            Some(l) if self.has_virtual() => Some(Arc::new(l.computing())),
            l => l.clone(),
        };
        Table { computes: true, leaves, ..self.clone() }
    }

    /// Czy rola, która wiąże instrukcję, może czytać kolumnę `i`?
    #[inline]
    pub fn may_read(&self, i: usize) -> Result<()> {
        match &self.denied {
            Some(d) if d.columns[i] => Err(privileges::denied(&d.object)),
            Some(d) => {
                d.read.mark();
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Pierwsza kolumna NOT NULL, która w tym wierszu ma NULL (wirtualne są tu liczone).
    pub fn null_violation(&self, row: &[Value]) -> Result<Option<usize>> {
        for (i, (c, v)) in self.columns.iter().zip(row).enumerate() {
            if c.not_null && v.is_null() && (!c.is_virtual || super::expr::eval(self.virtual_expr(i)?, row, None)?.is_null()) {
                return Ok(Some(i));
            }
        }
        Ok(None)
    }

    /// Kolumny generowane, których wyrażenie czyta kolumnę `c`.
    pub fn generated_from(&self, c: usize) -> Vec<usize> {
        let reads = |g: &Column| {
            let mut uses = false;
            if let Some((e, _)) = g.default.as_ref().filter(|_| g.generated) {
                e.visit_columns(&mut |_, n| uses |= n.text == self.columns[c].name);
            }
            uses
        };
        (0..self.columns.len()).filter(|&i| reads(&self.columns[i])).collect()
    }

    /// Dopisuje do zmienianych kolumn te generowane, które od nich zależą.
    pub fn add_generated(&self, changed: &mut Vec<usize>) {
        if !self.has_generated() {
            return;
        }
        for i in 0..changed.len() {
            for g in self.generated_from(changed[i]) {
                if !changed.contains(&g) {
                    changed.push(g);
                }
            }
        }
    }

    /// Numery kolumn o tych nazwach.
    pub fn positions(&self, names: &[String]) -> Result<Vec<usize>> {
        let missing = |n: &String| Error::Corruption(format!("foreign key points to a missing column \"{n}\""));
        names.iter().map(|n| self.column(n).ok_or_else(|| missing(n))).collect()
    }

    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns[..self.width()].iter().position(|c| c.name == name)
    }

    pub fn tree(&self) -> Root {
        Root::Fixed(self.root)
    }
}

/// Klucz `[tag] <schemat> \0 <nazwa>` w drzewie katalogu.
pub(super) fn obj_key(tag: u8, schema: &str, name: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(2 + schema.len() + name.len());
    k.push(tag);
    k.extend_from_slice(schema.as_bytes());
    k.push(0);
    k.extend_from_slice(name.as_bytes());
    k
}

pub(super) fn table_key(schema: &str, name: &str) -> Vec<u8> {
    obj_key(TABLE_TAG, schema, name)
}

pub(super) fn view_key(schema: &str, name: &str) -> Vec<u8> {
    obj_key(VIEW_TAG, schema, name)
}

pub(super) fn sequence_key(schema: &str, name: &str) -> Vec<u8> {
    obj_key(SEQUENCE_TAG, schema, name)
}

pub(super) fn type_key(schema: &str, name: &str) -> Vec<u8> {
    obj_key(TYPE_TAG, schema, name)
}

pub(super) fn collation_key(schema: &str, name: &str) -> Vec<u8> {
    obj_key(COLLATION_TAG, schema, name)
}

pub(super) fn schema_key(name: &str) -> Vec<u8> {
    [SCHEMA_MARKER, name.as_bytes()].concat()
}

/// Rodzaj obiektu, który ma właściciela i leży pod tym kluczem (odmian typu, funkcji i tabeli sam klucz nie rozróżnia).
pub(super) fn kind_of_key(key: &[u8]) -> Option<Kind> {
    if key.len() < 2 {
        return None;
    }
    Some(match key[0] {
        TABLE_TAG => Kind::Table,
        VIEW_TAG => Kind::View,
        SEQUENCE_TAG => Kind::Sequence,
        FUNCTION_TAG => Kind::Function,
        TYPE_TAG => Kind::Type,
        COLLATION_TAG => Kind::Collation,
        OPERATOR_TAG => Kind::Operator,
        tsobject::CONFIG_TAG => Kind::TextConfig,
        tsobject::DICTIONARY_TAG => Kind::TextDictionary,
        EXTENSION_TAG => Kind::Extension,
        9 => Kind::Schema,
        _ => return None,
    })
}

/// Klucz tego samego obiektu po zmianie nazwy jego schematu; `None` = obiekt jest gdzie indziej.
pub(super) fn key_in_schema(key: &[u8], old: &str, new: &str) -> Option<Vec<u8>> {
    let tag = *key.first().filter(|t| **t != SCHEMA_MARKER[0])?;
    let rest = key.strip_prefix(schema_prefix(tag, old).as_slice())?;
    Some([&schema_prefix(tag, new), rest].concat())
}

/// Schemat i nazwa (dla funkcji razem z typami argumentów w postaci zapisu) spod klucza obiektu, który leży w schemacie.
pub(super) fn parts_of_key(key: &[u8]) -> Result<(&str, &[u8])> {
    split_key(key, key[0])
}

/// Schemat obiektu spod tego klucza; `None` = to sam schemat albo baza.
pub(super) fn schema_of_key(key: &[u8]) -> Option<&str> {
    kind_of_key(key).filter(|k| !matches!(k, Kind::Schema | Kind::Extension))?;
    split_key(key, key[0]).ok().map(|(schema, _)| schema)
}

/// Czy pod tym kluczem katalogu coś jest?
pub(super) fn has_key<P: PageRead>(p: P, key: &[u8]) -> Result<bool> {
    Ok(BTree::new(p, Root::Catalog).get(key)?.is_some())
}

/// Obiekt spod klucza opisany jak w PostgreSQL (`table t`, `function f(integer)`).
pub(super) fn describe_key(p: &mut dyn PageRead, key: &[u8]) -> Result<String> {
    let kind = kind_of_key(key);
    Ok(match kind {
        None if let Some(n) = key.strip_prefix(&[POLICY_TAG]).and_then(|n| std::str::from_utf8(n).ok()).and_then(|n| PolicyName::of("", n)) => {
            format!("policy {} on table {}", n.policy, display_object(n.schema, n.table))
        }
        None => format!("database {}", super::system::CATALOG),
        Some(kind @ (Kind::Schema | Kind::Extension)) => format!("{} {}", kind.shown(), String::from_utf8_lossy(&key[1..])),
        Some(Kind::Operator) => {
            let found = operator::load(p)?.into_iter().find(|o| o.key() == key);
            found.map_or_else(|| "operator".into(), |o| format!("operator {}", o.signature()))
        }
        Some(Kind::Function) => {
            let (schema, rest) = split_key(key, FUNCTION_TAG)?;
            let name = rest.split(|b| *b == 0).next().unwrap_or_default();
            let name = std::str::from_utf8(name).map_err(|_| Error::Corruption("invalid name in the catalog".into()))?;
            let list = load_functions(&mut *p, schema, name)?;
            let found = list.iter().find(|f| function_key(f) == key);
            found.map_or_else(|| format!("function {name}"), |f| format!("{} {}", Object::function(f).kind.shown(), f.display_signature()))
        }
        Some(kind) => {
            let (schema, name) = entry_pair(key, key[0])?;
            let matview = kind == Kind::Table && has_key(&mut *p, &view_key(schema, name))?;
            format!("{} {}", if matview { Kind::MatView.shown() } else { kind.shown() }, display_object(schema, name))
        }
    })
}

/// Nazwy kolumn relacji spod tego klucza (dla innych obiektów puste); `None` = nic tam nie ma.
pub(super) fn columns_at(p: &mut dyn PageRead, key: &[u8]) -> Result<Option<Vec<String>>> {
    if key[0] == SCHEMA_MARKER[0] {
        let name = std::str::from_utf8(&key[1..]).map_err(|_| Error::Corruption("invalid schema name in the catalog".into()))?;
        return Ok(schema_exists(p, name)?.then(Vec::new));
    }
    let Some(data) = BTree::new(&mut *p, Root::Catalog).get(key)? else { return Ok(None) };
    Ok(match key[0] {
        TABLE_TAG => {
            let (schema, name) = entry_pair(key, TABLE_TAG)?;
            // typy użytkownika z katalogu, bo mapy wątku mogą być teraz puste
            let lookup = CatalogCollations::with_schema(&mut *p, schema);
            Some(decode_table_in(schema, name, &data, Some(&lookup))?.columns.into_iter().map(|c| c.name).collect())
        }
        VIEW_TAG => {
            let (schema, name) = entry_pair(key, VIEW_TAG)?;
            load_view(p, schema, name)?.map(|v| v.columns.into_iter().map(|c| c.name).collect())
        }
        _ => Some(Vec::new()),
    })
}

/// Prefiks `[tag] <schemat> \0` do skanowania obiektów jednego schematu.
fn schema_prefix(tag: u8, schema: &str) -> Vec<u8> {
    obj_key(tag, schema, "")
}

/// Rozdziela klucz `[tag] <schemat> \0 <reszta>` na `(schemat, reszta)`.
fn split_key(key: &[u8], tag: u8) -> Result<(&str, &[u8])> {
    let rest = key.strip_prefix(&[tag]).ok_or_else(|| Error::Corruption("invalid prefix in the catalog".into()))?;
    let sep = rest.iter().position(|&b| b == 0).ok_or_else(|| Error::Corruption("invalid name in the catalog".into()))?;
    let schema = std::str::from_utf8(&rest[..sep]).map_err(|_| Error::Corruption("invalid schema name in the catalog".into()))?;
    Ok((schema, &rest[sep + 1..]))
}

/// Rozdziela klucz `[tag] <schemat> \0 <nazwa>` na `(schemat, nazwa)`.
pub(super) fn entry_pair(key: &[u8], tag: u8) -> Result<(&str, &str)> {
    let (schema, rest) = split_key(key, tag)?;
    let name = std::str::from_utf8(rest).map_err(|_| Error::Corruption("invalid name in the catalog".into()))?;
    Ok((schema, name))
}

/// Czy nazwa schematu jest zastrzeżona dla systemu (`pg_*` lub `information_schema`).
pub fn is_reserved_schema(name: &str) -> bool {
    name == "information_schema" || name.starts_with("pg_")
}

/// Czy schemat istnieje (w tym domyślny `public` w plikach sprzed formatu 25).
pub fn schema_exists<P: PageRead>(mut pager: P, name: &str) -> Result<bool> {
    let mut cat = BTree::new(&mut pager, Root::Catalog);
    if cat.get(SCHEMA_MARKER)?.is_none() {
        return Ok(name == DEFAULT_SCHEMA);
    }
    let mut k = Vec::with_capacity(1 + name.len());
    k.push(SCHEMA_MARKER[0]);
    k.extend_from_slice(name.as_bytes());
    Ok(cat.get(&k)?.is_some())
}

/// Wszystkie schematy użytkownika, w kolejności nazw.
pub fn load_schemas(pager: &mut dyn PageRead) -> Result<Vec<String>> {
    if BTree::new(&mut *pager, Root::Catalog).get(SCHEMA_MARKER)?.is_none() {
        return Ok(vec![DEFAULT_SCHEMA.to_string()]);
    }
    let mut it = Iter::new(Source::Borrowed(&mut *pager), Root::Catalog, Bound::Excluded(SCHEMA_MARKER), Bound::Unbounded);
    it.set_end(prefix_end(SCHEMA_MARKER));
    let mut out = Vec::new();
    for entry in it {
        let (k, _) = entry?;
        let name = k.strip_prefix(SCHEMA_MARKER).and_then(|b| std::str::from_utf8(b).ok())
            .ok_or_else(|| Error::Corruption("invalid schema name in the catalog".into()))?;
        out.push(name.to_string());
    }
    Ok(out)
}

/// Upewnia się, że jawna lista schematów (`[9]`) istnieje w katalogu; dla plików sprzed formatu 25 dopisuje `public`.
pub(super) fn ensure_schema_list<P: PageWrite>(pager: &mut P) -> Result<()> {
    let mut cat = BTree::new(&mut *pager, Root::Catalog);
    if cat.get(SCHEMA_MARKER)?.is_none() {
        cat.insert(SCHEMA_MARKER, &[1])?;
        let mut pub_key = vec![SCHEMA_MARKER[0]];
        pub_key.extend_from_slice(DEFAULT_SCHEMA.as_bytes());
        cat.insert(&pub_key, &[1])?;
    }
    Ok(())
}

/// `[1][komentarz]` w starszych plikach i przy pierwszym `public` (ma stały numer), `[2][numer u32][komentarz]` przy pozostałych.
pub(super) fn schema_entry(name: &str, data: &[u8]) -> Result<(u32, Comment)> {
    let corrupt = || Error::Corruption(format!("malformed catalog entry of schema \"{name}\""));
    let mut r = Reader(data);
    let oid = match r.u8()? {
        1 if name == DEFAULT_SCHEMA => PUBLIC_OID,
        1 => oid_of_name(&[name]),
        2 if r.0.starts_with(&PUBLIC_OID.to_le_bytes()) => u32::from_le_bytes(r.array()?),
        2 => read_oid(&mut r, &corrupt)?,
        _ => return Err(corrupt()),
    };
    let text = std::str::from_utf8(r.0).map_err(|_| corrupt())?;
    Ok((oid, (!text.is_empty()).then(|| text.into())))
}

/// Numer i komentarz schematu.
pub fn schema_info<P: PageRead>(pager: P, name: &str) -> Result<(u32, Comment)> {
    let data = BTree::new(pager, Root::Catalog).get(&[SCHEMA_MARKER, name.as_bytes()].concat())?;
    schema_entry(name, data.as_deref().unwrap_or(&[1]))
}

pub(super) fn save_schema<P: PageWrite>(pager: &mut P, name: &str, oid: u32, comment: &Comment) -> Result<()> {
    let text = comment.as_deref().unwrap_or_default().as_bytes();
    let value = if oid == PUBLIC_OID && name == DEFAULT_SCHEMA { [&[1], text].concat() } else { [&[2], &oid.to_le_bytes()[..], text].concat() };
    BTree::new(&mut *pager, Root::Catalog).insert(&[SCHEMA_MARKER, name.as_bytes()].concat(), &value)?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

/// Nowa nazwa schematu: wpis z tym samym numerem i komentarzem; stary usuwa wołający, gdy przeniesie obiekty.
pub fn copy_schema<P: PageWrite>(pager: &mut P, old: &str, new: &str) -> Result<()> {
    ensure_schema_list(pager)?;
    let (oid, comment) = schema_info(&mut *pager, old)?;
    save_schema(pager, new, oid, &comment)
}

pub fn create_schema<P: PageWrite>(pager: &mut P, name: &str) -> Result<()> {
    ensure_schema_list(pager)?;
    let oid = assigned(pager, 0)?;
    save_schema(pager, name, oid, &None)
}

pub fn schema_comment<P: PageRead>(pager: P, name: &str) -> Result<Comment> {
    Ok(schema_info(pager, name)?.1)
}

/// Ustawia komentarz istniejącego schematu.
pub fn comment_schema<P: PageWrite>(pager: &mut P, name: &str, comment: &Comment) -> Result<()> {
    ensure_schema_list(pager)?;
    let (oid, _) = schema_info(&mut *pager, name)?;
    save_schema(pager, name, oid, comment)
}

pub fn drop_schema_entry<P: PageWrite>(pager: &mut P, name: &str) -> Result<()> {
    ensure_schema_list(pager)?;
    let mut k = Vec::with_capacity(1 + name.len());
    k.push(SCHEMA_MARKER[0]);
    k.extend_from_slice(name.as_bytes());
    BTree::new(&mut *pager, Root::Catalog).delete(&k)?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

/// Wersja `format_ident` / `quote_ident` dla zapisu w katalogu i komunikatów.
pub(crate) fn quote_ident(s: &str) -> String {
    if !s.is_empty()
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('"', "\"\""))
    }
}

pub(crate) fn display_object(schema: &str, name: &str) -> String {
    if let Some(p) = PolicyName::of(schema, name) {
        return format!("{} on table {}", quote_ident(p.policy), display_object(p.schema, p.table));
    }
    if schema == DEFAULT_SCHEMA || super::temp::is_temp_schema(schema) {
        quote_ident(name)
    } else {
        format!("{}.{}", quote_ident(schema), quote_ident(name))
    }
}

fn put_list(out: &mut Vec<u8>, list: &[usize]) {
    put_varint(out, list.len() as u64);
    list.iter().for_each(|&c| put_varint(out, c as u64));
}

pub(super) fn put_str(out: &mut Vec<u8>, s: &str) {
    put_varint(out, s.len() as u64);
    out.extend(s.as_bytes());
}

/// Typ kolumny: kod i parametr (długość, precyzja...).
pub(super) fn put_type(out: &mut Vec<u8>, ty: DataType) {
    let (tag, len) = match ty {
        DataType::Boolean => (1, 0),
        DataType::SmallInt => (2, 0),
        DataType::Integer => (3, 0),
        DataType::BigInt => (4, 0),
        DataType::Double => (5, 0),
        DataType::Text => (6, 0),
        DataType::Varchar(n) => (7, n.unwrap_or(0)),
        DataType::Bytea => (8, 0),
        DataType::Numeric(n) => (9, n.map_or(0, |(p, s)| u32::from(p) << 16 | u32::from(s))),
        DataType::Date => (10, 0),
        DataType::Time(p) => (11, p.into()),
        DataType::Timestamp(p) => (12, p.into()),
        DataType::Timestamptz(p) => (13, p.into()),
        DataType::Uuid => (14, 0),
        // format 28
        DataType::TimeTz(p) => (34, p.into()),
        DataType::Inet => (35, 0),
        DataType::Cidr => (36, 0),
        // format 29
        DataType::Oid => (37, 0),
        DataType::Reg(k) => (38, k.code()),
        DataType::Money => (39, 0),
        DataType::Xml => (40, 0),
        // format 30
        DataType::MacAddr => (42, 0),
        DataType::MacAddr8 => (43, 0),
        // format 31
        DataType::Geo(k) => (46, k.code()),
        DataType::Json => (15, 0),
        DataType::Jsonb => (16, 0),
        DataType::Jsonpath => (28, 0),
        DataType::TsVector => (20, 0),
        DataType::TsQuery => (21, 0),
        // format 30; `ddl::storable` nie wpuszcza go do tabeli, ale może być parametrem i wynikiem funkcji
        DataType::RefCursor => (41, 0),
        // format 31: `ddl::storable` nie wpuszcza go do tabeli, ale mogą go używać funkcje rozszerzeń (`hstore(record)`)
        DataType::Record => (48, 0),
        DataType::Real => (17, 0),
        DataType::Char(n) => (18, n.unwrap_or(0)),
        // pola << 8 | dokładność + 1 (0 = bez dokładności)
        DataType::Interval(fields, p) => (19, fields.code() << 8 | p.map_or(0, |p| u32::from(p) + 1)),
        // wymiar albo długość; 0 = bez ograniczenia (format 15)
        DataType::Vector(n) => (22, n.unwrap_or(0)),
        DataType::HalfVec(n) => (23, n.unwrap_or(0)),
        DataType::SparseVec(n) => (24, n.unwrap_or(0)),
        DataType::Bit(n) => (25, n.unwrap_or(0)),
        DataType::VarBit(n) => (26, n.unwrap_or(0)),
        DataType::Enum(id) => (29, id),
        DataType::Domain(id) => (30, id),
        DataType::Composite(id) => (31, id),
        // zakresy (format 28): parametr = rodzaj
        // zakresy użytkownika (format 30): parametr = numer typu
        DataType::Base(k) => (47, k.code().into()),
        DataType::Range(RangeKind::User(id)) => (44, id),
        DataType::Multirange(RangeKind::User(id)) => (45, id),
        DataType::Range(k) => (32, k.code()),
        DataType::Multirange(k) => (33, k.code()),
        // tablica (format 19): kod 27, długość 0, potem typ elementów (nigdy tablica)
        DataType::Array(a) => {
            out.extend([27, 0]);
            return put_type(out, a.element());
        }
    };
    out.push(tag);
    put_varint(out, len.into());
}

fn encode_table(t: &mut Table) -> Vec<u8> {
    let mut out = vec![TABLE_VERSION];
    out.extend(t.id.to_le_bytes());
    out.extend(t.root.to_le_bytes());
    put_varint(&mut out, t.columns.len() as u64);
    for c in &t.columns {
        put_str(&mut out, &c.name);
        put_type(&mut out, c.ty);
        let mut flags = 0;
        for (set, bit) in [
            (c.not_null, NOT_NULL),
            (c.default.is_some(), HAS_DEFAULT),
            (c.identity == Some(Identity::Always), ALWAYS),
            (c.identity == Some(Identity::ByDefault), BY_DEFAULT),
            (c.sequence.is_some(), HAS_SEQUENCE),
            (c.collation_name.is_some(), HAS_COLLATION),
            (c.generated, GENERATED),
            (c.is_virtual, VIRTUAL),
        ] {
            flags |= if set { bit } else { 0 };
        }
        out.push(flags);
        if let Some((_, text)) = &c.default {
            put_str(&mut out, text);
        }
        if let Some(s) = &c.sequence {
            put_str(&mut out, s);
        }
        if let Some(col) = &c.collation_name {
            put_str(&mut out, col);
        }
    }
    put_str(&mut out, &t.pk_name);
    put_list(&mut out, &t.primary_key);
    put_varint(&mut out, t.indexes.len() as u64);
    for ix in &t.indexes {
        put_str(&mut out, &ix.name);
        out.extend(ix.root.to_le_bytes());
        let method = if !ix.gin.is_empty() { GIN } else if ix.hnsw.is_some() { HNSW } else { 0 };
        let opts = ix.options.iter().any(|o| *o != KeyOpt::ASC);
        out.push(u8::from(ix.unique) | u8::from(ix.constraint) << 1 | if ix.predicate.is_some() { PARTIAL } else { 0 } | method
            | if opts { OPTS } else { 0 } | if ix.include.is_empty() { 0 } else { INCLUDE }
            | if ix.compact { COMPACT } else { 0 });
        // część: numer kolumny + 1 albo 0 i tekst wyrażenia
        put_varint(&mut out, ix.parts.len() as u64);
        for p in &ix.parts {
            match p {
                Part::Column(c) => put_varint(&mut out, *c as u64 + 1),
                Part::Expr(e) => {
                    out.push(0);
                    put_str(&mut out, &e.text);
                }
            }
        }
        if opts {
            for o in &ix.options {
                out.push(o.code());
            }
        }
        if !ix.include.is_empty() {
            put_list(&mut out, &ix.include);
        }
        out.extend(ix.gin.iter().map(|ops| ops.code()));
        if let Some(spec) = ix.hnsw {
            spec.encode(&mut out);
        }
        if let Some(p) = &ix.predicate {
            put_str(&mut out, &p.text);
        }
    }
    put_varint(&mut out, t.checks.len() as u64);
    for c in &t.checks {
        put_str(&mut out, &c.name);
        put_str(&mut out, &c.text);
    }
    put_varint(&mut out, t.foreign.len() as u64);
    for f in &t.foreign {
        put_str(&mut out, &f.name);
        put_list(&mut out, &f.columns);
        put_str(&mut out, &f.table);
        f.target.iter().for_each(|c| put_str(&mut out, c));
        out.extend([f.on_delete, f.on_update].map(|a| ACTIONS.iter().position(|x| *x == a).unwrap_or(0) as u8));
    }
    out.push(match (t.materialized, t.on_commit) {
        (Some(false), _) => 1,
        (Some(true), _) => 2,
        (None, OnCommit::PreserveRows) => 0,
        (None, OnCommit::DeleteRows) => 3,
        (None, OnCommit::Drop) => 4,
    });
    let explicit_colls: Vec<(usize, usize, &str)> = t
        .indexes
        .iter()
        .enumerate()
        .flat_map(|(i, ix)| {
            ix.collations
                .iter()
                .enumerate()
                .filter_map(move |(j, c)| c.as_ref().map(|(_, n)| (i, j, n.as_str())))
        })
        .collect();
    put_varint(&mut out, explicit_colls.len() as u64);
    for (i, j, n) in explicit_colls {
        put_varint(&mut out, i as u64);
        put_varint(&mut out, j as u64);
        put_str(&mut out, n);
    }
    // ograniczenia DEFERRABLE: [0 = indeks UNIQUE, 1 = klucz obcy, 2 = indeks PRIMARY KEY (format 26)][numer][1 = INITIALLY DEFERRED]
    let late = t.indexes.iter().enumerate().map(|(i, ix)| (if ix.primary { 2 } else { 0 }, i, ix.defer)).chain(t.foreign.iter().enumerate().map(|(i, f)| (1, i, f.defer)));
    let late: Vec<_> = late.filter(|l| l.2 != Deferral::Never).collect();
    put_varint(&mut out, late.len() as u64);
    for (kind, i, defer) in late {
        out.push(kind);
        put_varint(&mut out, i as u64);
        out.push(u8::from(defer == Deferral::Deferred));
    }
    put_triggers(&mut out, &t.triggers);
    // wersja 9 (format 25): rzadkie listy schematów dla sortowań, kluczy obcych i funkcji wyzwalaczy
    let default_coll_schema = |name: &str| if collation::is_builtin(name) { "pg_catalog" } else { DEFAULT_SCHEMA };
    let col_schemas: Vec<_> = t.columns.iter().enumerate().filter_map(|(i, c)| {
        let s = c.collation_schema.as_deref()?;
        let n = c.collation_name.as_deref()?;
        (s != default_coll_schema(n)).then_some((i, s))
    }).collect();
    put_varint(&mut out, col_schemas.len() as u64);
    for (i, s) in col_schemas {
        put_varint(&mut out, i as u64);
        put_str(&mut out, s);
    }
    let ix_schemas: Vec<_> = t.indexes.iter().enumerate().flat_map(|(i, ix)| {
        ix.collations.iter().enumerate().filter_map(move |(j, c)| {
            let (s, n) = c.as_ref()?;
            (s != default_coll_schema(n)).then_some((i, j, s.as_str()))
        })
    }).collect();
    put_varint(&mut out, ix_schemas.len() as u64);
    for (i, j, s) in ix_schemas {
        put_varint(&mut out, i as u64);
        put_varint(&mut out, j as u64);
        put_str(&mut out, s);
    }
    let fk_schemas: Vec<_> = t.foreign.iter().enumerate().filter(|(_, f)| f.schema != DEFAULT_SCHEMA).collect();
    put_varint(&mut out, fk_schemas.len() as u64);
    for (i, f) in fk_schemas {
        put_varint(&mut out, i as u64);
        put_str(&mut out, &f.schema);
    }
    put_trigger_schemas(&mut out, &t.triggers);
    let own = [(ON_SELF, 0, &t.comment), (ON_PK_INDEX, 0, &t.pk_comments[0]), (ON_PK, 0, &t.pk_comments[1])];
    let columns = t.columns.iter().enumerate().map(|(i, c)| (ON_COLUMN, i, &c.comment));
    let indexes = t.indexes.iter().enumerate().flat_map(|(i, ix)| [(ON_INDEX, i, &ix.comment), (ON_UNIQUE, i, &ix.constraint_comment)]);
    let checks = t.checks.iter().enumerate().map(|(i, c)| (ON_CHECK, i, &c.comment));
    let foreign = t.foreign.iter().enumerate().map(|(i, f)| (ON_FOREIGN, i, &f.comment));
    let triggers = t.triggers.iter().enumerate().map(|(i, tr)| (ON_TRIGGER, i, &tr.comment));
    put_comments(&mut out, own.into_iter().chain(columns).chain(indexes).chain(checks).chain(foreign).chain(triggers));
    let equal: Vec<_> = t.indexes.iter().enumerate().filter(|(_, ix)| ix.nulls_equal).map(|(i, _)| i as u64).collect();
    put_varint(&mut out, equal.len() as u64);
    equal.into_iter().for_each(|i| put_varint(&mut out, i));
    let checks = t.checks.iter().enumerate().filter(|(_, c)| c.not_valid).map(|(i, _)| (ON_CHECK, i));
    let foreign = t.foreign.iter().enumerate().filter(|(_, f)| f.not_valid).map(|(i, _)| (ON_FOREIGN, i));
    let not_valid: Vec<_> = checks.chain(foreign).collect();
    put_varint(&mut out, not_valid.len() as u64);
    for (kind, i) in not_valid {
        out.push(kind);
        put_varint(&mut out, i as u64);
    }
    let spans: Vec<_> = t.indexes.iter().enumerate().filter(|(_, ix)| ix.gist).collect();
    put_varint(&mut out, spans.len() as u64);
    for (i, ix) in spans {
        put_varint(&mut out, i as u64);
        // 0 = zwykły, 1 = EXCLUDE i operatory, 2 i 3 (wersja 17) = UNIQUE i PRIMARY KEY z WITHOUT OVERLAPS
        match ix.period {
            true => out.push(2 + u8::from(ix.primary)),
            false => {
                out.push(u8::from(!ix.exclude.is_empty()));
                out.extend(ix.exclude.iter().map(|o| o.code()));
            }
        }
    }
    out.push(if t.row_security { ROW_SECURITY } else { 0 } | if t.force_security { FORCE_ROW_SECURITY } else { 0 });
    put_partitions(&mut out, t);
    put_inheritance(&mut out, t);
    let periods: Vec<_> = t.foreign.iter().enumerate().filter(|(_, f)| f.period).map(|(i, _)| i as u64).collect();
    put_varint(&mut out, periods.len() as u64);
    periods.into_iter().for_each(|i| put_varint(&mut out, i));
    put_oids(&mut out, t.oids());
    out
}

const PARTITIONED: u8 = 1;
const PARTITION: u8 = 2;
/// Format 31: za partycjami leży dziedziczenie ([`put_inheritance`]).
const INHERITANCE: u8 = 4;
const STRATEGIES: [Strategy; 3] = [Strategy::Range, Strategy::List, Strategy::Hash];

/// `[flagi u8: 1 = partycjonowana, 2 = partycja]`, a za nimi:
/// - partycjonowana: `[rodzaj u8: 1 RANGE, 2 LIST, 3 HASH][liczba części]`, na część `[numer kolumny + 1] | [0][tekst]`, `[typ]`,
///   `[0] | [1][schemat][nazwa]` sortowania; `[liczba partycji]`, na każdą `[schemat][nazwa][granice]`: `0` DEFAULT, `1` LIST `[liczba]` × (`0` NULL |
///   `1` + wartość jak w kolumnie), `2` RANGE: dolna i górna, każda część `0` MINVALUE | `1` + wartość | `2` MAXVALUE, `3` HASH `[moduł u32][reszta u32]`;
/// - partycja: `[schemat][nazwa]` tabeli nadrzędnej, `[nazwa jej klucza głównego albo pusty tekst]`, `[liczba]` × `[rodzaj u8 jak w komentarzach][numer]`
///   tego, co pochodzi z niej; przy indeksie jeszcze `[nazwa jej indeksu]`, a przy CHECK `[1 = warunek jest też własny]`.
fn put_partitions(out: &mut Vec<u8>, t: &Table) {
    let kin = if has_inheritance(t) { INHERITANCE } else { 0 };
    out.push(if t.scheme.is_some() { PARTITIONED } else { 0 } | if t.parent.is_some() { PARTITION } else { 0 } | kin);
    if let Some(s) = &t.scheme {
        out.push(STRATEGIES.iter().position(|x| *x == s.strategy).unwrap_or(0) as u8 + 1);
        put_varint(out, s.keys.len() as u64);
        for k in &s.keys {
            match &k.part {
                Part::Column(c) => put_varint(out, *c as u64 + 1),
                Part::Expr(e) => {
                    out.push(0);
                    put_str(out, &e.text);
                }
            }
            put_type(out, k.ty);
            out.push(u8::from(k.collation.is_some()));
            if let Some((schema, name)) = &k.collation {
                put_str(out, schema);
                put_str(out, name);
            }
        }
        put_varint(out, s.children.len() as u64);
        for c in &s.children {
            put_str(out, &c.schema);
            put_str(out, &c.name);
            put_bounds(out, &c.bounds);
        }
    }
    let Some(parent) = &t.parent else { return };
    put_str(out, &parent.0);
    put_str(out, &parent.1);
    put_str(out, t.pk_parent.as_deref().unwrap_or_default());
    let indexes = t.indexes.iter().enumerate().filter(|(_, ix)| ix.parent.is_some()).map(|(i, _)| (ON_INDEX, i));
    let checks = t.checks.iter().enumerate().filter(|(_, c)| c.origin != Origin::Own).map(|(i, _)| (ON_CHECK, i));
    let foreign = t.foreign.iter().enumerate().filter(|(_, f)| f.inherited).map(|(i, _)| (ON_FOREIGN, i));
    let triggers = t.triggers.iter().enumerate().filter(|(_, tr)| tr.inherited).map(|(i, _)| (ON_TRIGGER, i));
    let marks: Vec<_> = indexes.chain(checks).chain(foreign).chain(triggers).collect();
    put_varint(out, marks.len() as u64);
    for (kind, i) in marks {
        out.push(kind);
        put_varint(out, i as u64);
        match kind {
            ON_INDEX => put_str(out, t.indexes[i].parent.as_deref().unwrap_or_default()),
            ON_CHECK => out.push(u8::from(t.checks[i].origin == Origin::Both)),
            _ => {}
        }
    }
}

fn has_inheritance(t: &Table) -> bool {
    !t.parents.is_empty() || !t.children.is_empty() || t.checks.iter().any(|c| c.no_inherit) || t.columns.iter().any(|c| c.null_no_inherit)
}

/// `[liczba varint]` × `[schemat][nazwa]` rodziców, tak samo dzieci, na każdą kolumnę bajt (`1` = tylko odziedziczona, `2` = jej NOT NULL
/// też, `4` = NOT NULL nie przechodzi na dzieci), na każdy CHECK bajt (`1` = odziedziczony, `2` = odziedziczony i własny, `4` = `NO INHERIT`). Nie ma tego, gdy w fladze brak bitu `4`.
fn put_inheritance(out: &mut Vec<u8>, t: &Table) {
    if !has_inheritance(t) {
        return;
    }
    for list in [&t.parents, &t.children] {
        put_varint(out, list.len() as u64);
        for (schema, name) in list {
            put_str(out, schema);
            put_str(out, name);
        }
    }
    out.extend(t.columns.iter().map(|c| u8::from(c.inherited) | u8::from(c.null_inherited) << 1 | u8::from(c.null_no_inherit) << 2));
    // przy partycji pochodzenie warunków zapisuje [`put_partitions`]
    let origin = |c: &Check| match c.origin {
        _ if t.parent.is_some() => 0,
        Origin::Own => 0,
        Origin::Parent => 1,
        Origin::Both => 2,
    };
    out.extend(t.checks.iter().map(|c| origin(c) | u8::from(c.no_inherit) << 2));
}

fn read_inheritance(r: &mut Reader, t: (&mut [Column], &mut [Check]), alone: bool, corrupt: &dyn Fn() -> Error) -> Result<[Vec<(String, String)>; 2]> {
    let mut links = [Vec::new(), Vec::new()];
    for list in &mut links {
        for _ in 0..r.len()? {
            let link = (r.string()?, r.string()?);
            if link.1.is_empty() || list.contains(&link) || !alone {
                return Err(corrupt());
            }
            list.push(link);
        }
    }
    let inherits = !links[0].is_empty();
    for c in t.0 {
        let flags = r.u8()?;
        if flags > 7 || flags & 3 != 0 && !inherits || flags & 6 != 0 && !c.not_null || flags & 6 == 6 {
            return Err(corrupt());
        }
        (c.inherited, c.null_inherited, c.null_no_inherit) = (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0);
    }
    for c in t.1 {
        let flags = r.u8()?;
        c.no_inherit = flags & 4 != 0;
        match flags & 3 {
            0 => {}
            origin @ (1 | 2) if inherits && !c.no_inherit => c.origin = if origin == 1 { Origin::Parent } else { Origin::Both },
            _ => return Err(corrupt()),
        }
        if flags > 7 {
            return Err(corrupt());
        }
    }
    Ok(links)
}

fn put_bounds(out: &mut Vec<u8>, b: &Bounds) {
    match b {
        Bounds::Default => out.push(0),
        Bounds::List(values) => {
            out.push(1);
            put_varint(out, values.len() as u64);
            for v in values {
                out.push(u8::from(!v.is_null()));
                put_value(out, v);
            }
        }
        Bounds::Range(from, to) => {
            out.push(2);
            for l in from.iter().chain(to) {
                match l {
                    Limit::Min => out.push(0),
                    Limit::Value(v) => {
                        out.push(1);
                        put_value(out, v);
                    }
                    Limit::Max => out.push(2),
                }
            }
        }
        Bounds::Hash { modulus, remainder } => {
            out.push(3);
            out.extend(modulus.to_le_bytes());
            out.extend(remainder.to_le_bytes());
        }
    }
}

/// Podział zapisany przez [`put_partitions`]; części klucza wiąże dopiero [`Table::bind_indexes`].
fn read_scheme(r: &mut Reader, columns: &[Column], lookup: Option<&dyn Lookup>, corrupt: &dyn Fn() -> Error) -> Result<Scheme> {
    let strategy = *usize::from(r.u8()?).checked_sub(1).and_then(|i| STRATEGIES.get(i)).ok_or_else(corrupt)?;
    let mut keys = Vec::new();
    let mut enums = Vec::new();
    for _ in 0..r.len()? {
        let part = match r.len()? {
            0 => {
                let text = r.string()?;
                Part::Expr(IndexExpr::new(text.clone(), parse_expr(&text).map_err(|_| corrupt())?))
            }
            n if n <= columns.len() => Part::Column(n - 1),
            _ => return Err(corrupt()),
        };
        let ty = read_type(r).ok_or_else(corrupt)?;
        enums.push(match (ty, lookup) {
            (DataType::Enum(id), Some(l)) => Some(l.enum_by_id(id)?.ok_or_else(corrupt)?),
            (DataType::Domain(_), _) => return Err(corrupt()),
            _ => None,
        });
        let collation = match r.u8()? {
            0 => None,
            1 => Some((r.string()?, r.string()?)),
            _ => return Err(corrupt()),
        };
        keys.push(Key { part, ty, collation, coll: Collation::default() });
    }
    if keys.is_empty() || keys.len() > super::partition::MAX_KEYS {
        return Err(corrupt());
    }
    let limits = |r: &mut Reader| -> Result<Vec<Limit>> {
        let limit = |(k, def): (&Key, &Option<Arc<EnumDef>>)| match r.u8()? {
            0 => Ok(Limit::Min),
            1 => Ok(Limit::Value(r.value_with(k.ty, def.as_ref())?)),
            2 => Ok(Limit::Max),
            _ => Err(corrupt()),
        };
        keys.iter().zip(&enums).map(limit).collect()
    };
    let mut children = Vec::new();
    for _ in 0..r.len()? {
        let (schema, name) = (r.string()?, r.string()?);
        let bounds = match r.u8()? {
            0 => Bounds::Default,
            1 => {
                let mut values = Vec::new();
                for _ in 0..r.len()? {
                    values.push(match r.u8()? {
                        0 => Value::Null,
                        1 => r.value_with(keys[0].ty, enums[0].as_ref())?,
                        _ => return Err(corrupt()),
                    });
                }
                Bounds::List(values)
            }
            2 => {
                let from = limits(r)?;
                Bounds::Range(from, limits(r)?)
            }
            3 => Bounds::Hash { modulus: u32::from_le_bytes(r.array()?), remainder: u32::from_le_bytes(r.array()?) },
            _ => return Err(corrupt()),
        };
        if name.is_empty() || children.iter().any(|c: &Child| c.schema == schema && c.name == name) {
            return Err(corrupt());
        }
        children.push(Child { schema, name, bounds });
    }
    Ok(Scheme::new(strategy, keys, children))
}

/// Numer wyliczony z nazwy: dla obiektów ze starszych plików. Zawsze parzysty, bo następny należy do typu tablicy.
pub fn oid_of_name(parts: &[&str]) -> u32 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for b in parts.join("\0").bytes() {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    NAMED_OIDS | ((hash ^ hash >> 32) as u32 & (NAMED_OIDS - 1) & !1)
}

/// Nadaje numery obiektom, które go jeszcze nie mają. Każdy dostaje parę: przy typach i tabelach drugi numer to typ tablicy.
/// Numery nie wracają po usunięciu obiektu.
fn assign_oids<P: PageWrite>(pager: &mut P, slots: Vec<&mut u32>) -> Result<()> {
    let empty: Vec<_> = slots.into_iter().filter(|o| **o == 0).collect();
    if empty.is_empty() {
        return Ok(());
    }
    let mut cat = BTree::new(pager, Root::Catalog);
    let mut next = match cat.get(NEXT_OID)? {
        None => FIRST_OID,
        Some(b) => u32::from_le_bytes(Reader(&b).array()?),
    };
    for slot in empty {
        if !(FIRST_OID..NAMED_OIDS).contains(&next) {
            return Err(Error::Corruption("object numbers exhausted".into()));
        }
        *slot = next;
        next += 2;
    }
    cat.insert(NEXT_OID, &next.to_le_bytes())
}

/// Numery z licznika nie powtarzają się i są od niego mniejsze. Te wyliczone z nazwy (starsze pliki) mogą się powtórzyć.
pub fn check_oids(pager: &mut dyn PageRead, tables: &mut [Table], types: Types) -> Result<()> {
    let mut all: Vec<u32> = tables.iter_mut().flat_map(Table::oids).map(|o| *o).collect();
    for v in &mut load_queries(&mut *pager)? {
        all.extend(v.oids().into_iter().map(|o| *o));
    }
    all.extend(load_sequences(&mut *pager)?.iter().map(|s| s.oid));
    all.extend(load_all_functions(&mut *pager)?.iter().map(|f| f.oid));
    all.extend(load_all_collations(&mut *pager)?.iter().map(|c| c.oid));
    all.extend(operator::load(&mut *pager)?.iter().map(|o| o.oid));
    all.extend(extension::load(&mut *pager)?.iter().map(|e| e.oid));
    all.extend(types.enums.iter().map(|e| e.oid));
    all.extend(types.composites.iter().map(|c| c.oid));
    all.extend(types.bases.iter().map(|b| b.oid));
    all.extend(types.texts.oids());
    for mut r in types.ranges {
        all.extend(r.oids().into_iter().map(|o| *o));
    }
    for mut d in types.domains {
        all.extend(d.oids().into_iter().map(|o| *o));
    }
    for s in load_schemas(&mut *pager)? {
        all.push(schema_info(&mut *pager, &s)?.0);
    }
    let next = match BTree::new(&mut *pager, Root::Catalog).get(NEXT_OID)? {
        None => FIRST_OID,
        Some(b) => u32::from_le_bytes(Reader(&b).array()?),
    };
    all.retain(|o| *o < NAMED_OIDS);
    all.sort_unstable();
    if let Some(o) = all.windows(2).find(|w| w[0] == w[1]).map(|w| w[0]).or(all.last().copied().filter(|o| *o >= next && *o != PUBLIC_OID)) {
        return Err(Error::Corruption(format!("object number {o} is used twice or was never given")));
    }
    Ok(())
}

/// `oid` albo, gdy obiekt go jeszcze nie ma, nowy numer.
pub(super) fn assigned<P: PageWrite>(pager: &mut P, mut oid: u32) -> Result<u32> {
    assign_oids(pager, vec![&mut oid])?;
    Ok(oid)
}

pub(super) fn read_oid(r: &mut Reader, corrupt: &dyn Fn() -> Error) -> Result<u32> {
    let oid = u32::from_le_bytes(r.array()?);
    if oid < FIRST_OID || oid % 2 != 0 || oid >= 1 << 31 { Err(corrupt()) } else { Ok(oid) }
}

fn trigger_oids(list: &mut [Trigger]) -> impl Iterator<Item = &mut u32> {
    list.iter_mut().flat_map(|tr| [Some(&mut tr.oid), tr.constraint.then_some(&mut tr.constraint_oid)]).flatten()
}

fn name_trigger_oids(schema: &str, owner: &str, list: &mut [Trigger]) {
    for tr in list {
        tr.oid = oid_of_name(&[schema, owner, &tr.name]);
        tr.constraint_oid = if tr.constraint { oid_of_name(&[schema, owner, &tr.name, "trigger"]) } else { 0 };
    }
}

fn put_oids(out: &mut Vec<u8>, list: Vec<&mut u32>) {
    list.into_iter().for_each(|o| out.extend_from_slice(&o.to_le_bytes()));
}

/// Lista komentarzy na końcu opisu: `(rodzaj, numer, komentarz)`, bez pustych.
fn put_comments<'a>(out: &mut Vec<u8>, list: impl Iterator<Item = (u8, usize, &'a Comment)>) {
    let list: Vec<_> = list.filter_map(|(kind, i, c)| Some((kind, i, c.as_deref()?))).collect();
    put_varint(out, list.len() as u64);
    for (kind, i, text) in list {
        out.push(kind);
        put_varint(out, i as u64);
        put_str(out, text);
    }
}

/// Odwrotność [`put_comments`]. `put` wstawia komentarz na miejsce i zwraca poprzedni; `None` = nie ma takiego miejsca.
fn read_comments(r: &mut Reader, corrupt: &dyn Fn() -> Error, mut put: impl FnMut(u8, usize, Comment) -> Option<Comment>) -> Result<()> {
    for _ in 0..r.len()? {
        let (kind, i, text) = (r.u8()?, r.len()?, r.string()?);
        if text.is_empty() || put(kind, i, Some(text.into())) != Some(None) {
            return Err(corrupt());
        }
    }
    Ok(())
}

/// Komentarz obiektu, który ma tylko jeden; pusty tekst = brak.
pub(super) fn put_comment(out: &mut Vec<u8>, c: &Comment) {
    put_str(out, c.as_deref().unwrap_or_default());
}

pub(super) fn read_comment(r: &mut Reader) -> Result<Comment> {
    let text = r.string()?;
    Ok((!text.is_empty()).then(|| text.into()))
}

fn put_trigger_schemas(out: &mut Vec<u8>, triggers: &[Trigger]) {
    let list: Vec<_> = triggers.iter().enumerate().filter(|(_, tr)| tr.function_schema != DEFAULT_SCHEMA).collect();
    put_varint(out, list.len() as u64);
    for (i, tr) in list {
        put_varint(out, i as u64);
        put_str(out, &tr.function_schema);
    }
}

fn read_trigger_schemas(r: &mut Reader, triggers: &mut [Trigger], corrupt: &dyn Fn() -> Error) -> Result<()> {
    for _ in 0..r.len()? {
        let i = r.len()?;
        let s = r.string()?;
        if s.is_empty() {
            return Err(corrupt());
        }
        triggers.get_mut(i).ok_or_else(corrupt)?.function_schema = s;
    }
    Ok(())
}

/// Wyzwalacze tabeli albo widoku: `[liczba]` i na każdy `[nazwa][0 BEFORE, 1 AFTER, 2 INSTEAD OF][0 ROW, 1 STATEMENT][zdarzenia][kolumny UPDATE OF]
/// [flagi: 1 = WHEN, 2 = CONSTRAINT, 4 = DEFERRABLE, 8 = INITIALLY DEFERRED, 16 = OLD TABLE, 32 = NEW TABLE]`, potem tekst WHEN i nazwy tabel
/// przejściowych (gdy są), funkcja i argumenty.
fn put_triggers(out: &mut Vec<u8>, triggers: &[Trigger]) {
    put_varint(out, triggers.len() as u64);
    for tr in triggers {
        put_str(out, &tr.name);
        out.push(match tr.timing {
            TriggerTiming::Before => 0,
            TriggerTiming::After => 1,
            TriggerTiming::InsteadOf => 2,
        });
        out.push(match tr.level {
            TriggerLevel::Row => 0,
            TriggerLevel::Statement => 1,
        });
        out.push(tr.events);
        put_list(out, &tr.columns);
        out.push(
            u8::from(tr.when.is_some())
                | u8::from(tr.constraint) << 1
                | u8::from(tr.defer != Deferral::Never) << 2
                | u8::from(tr.defer == Deferral::Deferred) << 3
                | u8::from(tr.old_table.is_some()) << 4
                | u8::from(tr.new_table.is_some()) << 5
                | u8::from(tr.disabled) << 6,
        );
        let texts = tr.when.as_ref().map(|w| &w.1).into_iter().chain(&tr.old_table).chain(&tr.new_table).chain([&tr.function]);
        texts.for_each(|s| put_str(out, s));
        put_varint(out, tr.args.len() as u64);
        tr.args.iter().for_each(|a| put_str(out, a));
    }
}

/// Odwrotność [`put_triggers`]; `width` = liczba kolumn tabeli albo widoku.
fn read_triggers(r: &mut Reader, width: usize, view: bool, corrupt: &dyn Fn() -> Error) -> Result<Vec<Trigger>> {
    let mut triggers: Vec<Trigger> = Vec::new();
    for _ in 0..r.len()? {
        let name = r.string()?;
        let timing = match r.u8()? {
            0 => TriggerTiming::Before,
            1 => TriggerTiming::After,
            2 => TriggerTiming::InsteadOf,
            _ => return Err(corrupt()),
        };
        let level = match r.u8()? {
            0 => TriggerLevel::Row,
            1 => TriggerLevel::Statement,
            _ => return Err(corrupt()),
        };
        let events = r.u8()?;
        if events == 0 || events & !(TRIG_INSERT | TRIG_UPDATE | TRIG_DELETE | TRIG_TRUNCATE) != 0 {
            return Err(corrupt());
        }
        let columns = (0..r.len()?).map(|_| r.len()).collect::<Result<Vec<usize>>>()?;
        let repeated = |(i, c): (usize, &usize)| columns[..i].contains(c);
        if columns.iter().any(|&c| c >= width) || columns.iter().enumerate().any(repeated) || !columns.is_empty() && events & TRIG_UPDATE == 0 {
            return Err(corrupt());
        }
        let flags = r.u8()?;
        let has = |bit: u8| flags & bit != 0;
        if flags & !127 != 0 || has(4) && !has(2) || has(8) && !has(4) {
            return Err(corrupt());
        }
        let when = match has(1) {
            true => {
                let text = r.string()?;
                Some((parse_expr(&text).map_err(|_| corrupt())?, text))
            }
            false => None,
        };
        let old_table = has(16).then(|| r.string()).transpose()?;
        let new_table = has(32).then(|| r.string()).transpose()?;
        let constraint = has(2);
        let valid = if view {
            (if timing == TriggerTiming::InsteadOf {
                level == TriggerLevel::Row && when.is_none() && columns.is_empty()
            } else {
                level == TriggerLevel::Statement
            }) && events & TRIG_TRUNCATE == 0
                && !constraint
                && old_table.is_none()
                && new_table.is_none()
        } else {
            let trans_ok = if old_table.is_some() || new_table.is_some() {
                timing == TriggerTiming::After
                    && events.count_ones() == 1
                    && events & TRIG_TRUNCATE == 0
                    && columns.is_empty()
                    && (old_table.is_none() || events & TRIG_INSERT == 0)
                    && (new_table.is_none() || events & TRIG_DELETE == 0)
                    && (old_table.is_none() || old_table != new_table)
            } else {
                true
            };
            timing != TriggerTiming::InsteadOf
                && (events & TRIG_TRUNCATE == 0 || level == TriggerLevel::Statement)
                && (!constraint || timing == TriggerTiming::After && level == TriggerLevel::Row)
                && trans_ok
        };
        if !valid {
            return Err(corrupt());
        }
        let defer = match (has(4), has(8)) {
            (false, _) => Deferral::Never,
            (_, false) => Deferral::Immediate,
            _ => Deferral::Deferred,
        };
        let function = r.string()?;
        let args = (0..r.len()?).map(|_| r.string()).collect::<Result<_>>()?;
        if function.is_empty() || triggers.iter().any(|tr| tr.name == name) {
            return Err(corrupt());
        }
        triggers.push(Trigger {
            name,
            timing,
            level,
            events,
            columns,
            constraint,
            defer,
            old_table,
            new_table,
            when,
            function_schema: DEFAULT_SCHEMA.to_string(),
            function,
            args,
            disabled: has(64),
            comment: None,
            oid: 0,
            constraint_oid: 0,
            inherited: false,
        });
    }
    triggers.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(triggers)
}

/// Typ zapisany przez [`put_type`]; `None` = uszkodzony.
pub(super) fn read_type(r: &mut Reader) -> Option<DataType> {
    let tag = r.u8().ok()?;
    let len = u32::try_from(r.varint().ok()?).ok()?;
    Some(match tag {
        1 => DataType::Boolean,
        2 => DataType::SmallInt,
        3 => DataType::Integer,
        4 => DataType::BigInt,
        5 => DataType::Double,
        6 => DataType::Text,
        7 if len > 10_485_760 => return None,
        7 => DataType::Varchar((len > 0).then_some(len)),
        8 => DataType::Bytea,
        9 if len > 0 => {
            let (p, s) = ((len >> 16) as u16, len as u16);
            if !(1..=1000).contains(&p) || s > p {
                return None;
            }
            DataType::Numeric(Some((p, s)))
        }
        9 => DataType::Numeric(None),
        10 => DataType::Date,
        11..=13 if len > 6 => return None,
        11 => DataType::Time(len as u8),
        12 => DataType::Timestamp(len as u8),
        13 => DataType::Timestamptz(len as u8),
        14 => DataType::Uuid,
        34 if len > 6 => return None,
        34 => DataType::TimeTz(len as u8),
        35 => DataType::Inet,
        36 => DataType::Cidr,
        37 => DataType::Oid,
        38 => DataType::Reg(super::oid::RegKind::from_code(len)?),
        39 => DataType::Money,
        40 => DataType::Xml,
        41 => DataType::RefCursor,
        42 => DataType::MacAddr,
        43 => DataType::MacAddr8,
        46 => DataType::Geo(super::geo::GeoKind::from_code(len)?),
        15 => DataType::Json,
        16 => DataType::Jsonb,
        20 => DataType::TsVector,
        21 => DataType::TsQuery,
        28 => DataType::Jsonpath,
        22 | 23 if len as usize > super::vector::MAX_DIM => return None,
        24 if len as usize > super::vector::SPARSE_MAX_DIM => return None,
        25 | 26 if len as usize > super::bits::MAX_BITS => return None,
        22 => DataType::Vector((len > 0).then_some(len)),
        23 => DataType::HalfVec((len > 0).then_some(len)),
        24 => DataType::SparseVec((len > 0).then_some(len)),
        25 => DataType::Bit((len > 0).then_some(len)),
        26 => DataType::VarBit((len > 0).then_some(len)),
        29 if len == 0 => return None,
        29 => DataType::Enum(len),
        30 if len == 0 => return None,
        30 => DataType::Domain(len),
        31 if len == 0 => return None,
        31 => DataType::Composite(len),
        32 => DataType::Range(RangeKind::from_code(len)?),
        33 => DataType::Multirange(RangeKind::from_code(len)?),
        44 | 45 if len == 0 => return None,
        44 => DataType::Range(RangeKind::User(len)),
        45 => DataType::Multirange(RangeKind::User(len)),
        47 => DataType::Base(BaseKind::from_code(len)?),
        48 if len == 0 => DataType::Record,
        // uszkodzony łańcuch `27 0 27 0 ...` nie może zejść w głęboką rekurencję
        27 if len == 0 && r.0.first() != Some(&27) => match read_type(r)? {
            DataType::Array(_) => return None,
            elem => elem.array_of(),
        },
        17 => DataType::Real,
        18 if len > 10_485_760 => return None,
        18 => DataType::Char((len > 0).then_some(len)),
        19 => {
            let fields = IntervalFields::from_code(len >> 8)?;
            let p = match len & 0xFF {
                0 => None,
                p @ 1..=7 => Some(p as u8 - 1),
                _ => return None,
            };
            DataType::Interval(fields, p)
        }
        _ => return None,
    })
}

#[cfg(test)]
pub fn decode_table(name: &str, data: &[u8]) -> Result<Table> {
    let mut t = decode_table_in(DEFAULT_SCHEMA, name, data, None)?;
    t.bind_indexes(None)?;
    Ok(t)
}

pub(super) fn decode_table_with_collations(schema: &str, name: &str, data: &[u8], pager: &mut dyn PageRead) -> Result<Table> {
    let lookup = CatalogCollations::with_schema(pager, schema);
    decode_table_in(schema, name, data, Some(&lookup))
}

pub(super) fn save_table_raw<P: PageWrite>(pager: &mut P, t: &mut Table) -> Result<()> {
    BTree::new(&mut *pager, Root::Catalog).insert(&obj_key(TABLE_TAG, &t.schema, &t.name), &encode_table(t))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

pub(super) fn decode_table_in(schema: &str, name: &str, data: &[u8], lookup: Option<&dyn Lookup>) -> Result<Table> {
    let corrupt = || Error::Corruption(format!("malformed catalog entry of table \"{name}\""));
    let mut r = Reader(data);
    let version = r.u8()?;
    if !(1..=TABLE_VERSION).contains(&version) {
        return Err(corrupt());
    }
    let id = u32::from_le_bytes(r.array()?);
    let root = u64::from_le_bytes(r.array()?);
    let mut columns = Vec::new();
    for _ in 0..r.len()? {
        let name = r.string()?;
        let ty = read_type(&mut r).ok_or_else(corrupt)?;
        let flags = r.u8()?;
        let default = if flags & HAS_DEFAULT != 0 {
            let text = r.string()?;
            Some((parse_expr(&text).map_err(|_| corrupt())?, text))
        } else {
            None
        };
        let identity = match flags & (ALWAYS | BY_DEFAULT) {
            0 => None,
            ALWAYS => Some(Identity::Always),
            _ => Some(Identity::ByDefault),
        };
        let generated = flags & GENERATED != 0;
        if generated && flags & (HAS_DEFAULT | ALWAYS | BY_DEFAULT | HAS_SEQUENCE) != HAS_DEFAULT {
            return Err(corrupt());
        }
        let is_virtual = flags & VIRTUAL != 0;
        if is_virtual && (!generated || is_user_type(ty)) {
            return Err(corrupt());
        }
        let sequence = if flags & HAS_SEQUENCE != 0 { Some(r.string()?) } else { None };
        let (collation_schema, collation_name) = if flags & HAS_COLLATION != 0 {
            let cname = r.string()?;
            let cschema = if collation::is_builtin(&cname) { "pg_catalog" } else { DEFAULT_SCHEMA };
            (Some(cschema.to_string()), Some(cname))
        } else {
            (None, None)
        };
        columns.push(Column {
            name,
            ty,
            not_null: flags & NOT_NULL != 0,
            default,
            generated,
            is_virtual,
            identity,
            sequence,
            collation_schema,
            collation_name,
            collation: Collation::default(),
            enum_def: None,
            shape: None,
            comment: None,
            inherited: false,
            null_inherited: false,
            null_no_inherit: false,
        });
    }
    let pk_name = r.string()?;
    let column_list = |r: &mut Reader| {
        let mut list = Vec::new();
        for _ in 0..r.len()? {
            let c = r.len()?;
            if c >= columns.len() || list.contains(&c) {
                return Err(corrupt());
            }
            list.push(c);
        }
        Ok(list)
    };
    let primary_key = column_list(&mut r)?;
    if primary_key.iter().any(|&c| columns[c].is_virtual || !columns[c].not_null || columns[c].ty.require(true).is_err()) {
        return Err(corrupt());
    }
    let (mut indexes, mut checks, mut foreign) = (Vec::new(), Vec::new(), Vec::new());
    if version >= 2 {
        for _ in 0..r.len()? {
            let name = r.string()?;
            let root = u64::from_le_bytes(r.array()?);
            let flags = r.u8()?;
            let (unique, constraint) = (flags & 1 != 0, flags & 2 != 0);
            let mut ix = if version < 4 {
                let cols = column_list(&mut r)?;
                if cols.is_empty() {
                    return Err(corrupt());
                }
                Index::plain(name, unique, constraint, cols)
            } else {
                let read_expr = |r: &mut Reader| -> Result<Box<IndexExpr>> {
                    let text = r.string()?;
                    let e = parse_expr(&text).map_err(|_| corrupt())?;
                    Ok(IndexExpr::new(text, e))
                };
                let mut parts = Vec::new();
                for _ in 0..r.len()? {
                    parts.push(match r.len()? {
                        0 => Part::Expr(read_expr(&mut r)?),
                        c if c <= columns.len() => Part::Column(c - 1),
                        _ => return Err(corrupt()),
                    });
                }
                let options = match flags & OPTS {
                    0 => vec![KeyOpt::ASC; parts.len()],
                    _ => {
                        let mut opts = Vec::with_capacity(parts.len());
                        for _ in 0..parts.len() {
                            opts.push(KeyOpt::from_code(r.u8()?).ok_or_else(corrupt)?);
                        }
                        opts
                    }
                };
                let include = match flags & INCLUDE {
                    0 => Vec::new(),
                    _ => column_list(&mut r)?,
                };
                let gin = match flags & GIN {
                    0 => Vec::new(),
                    _ => (0..parts.len()).map(|_| Ops::from_code(r.u8()?).ok_or_else(corrupt)).collect::<Result<Vec<_>>>()?,
                };
                let hnsw = match flags & HNSW {
                    0 => None,
                    _ => Some(hnsw::Spec::decode(r.array()?).ok_or_else(corrupt)?),
                };
                let predicate = if flags & PARTIAL != 0 { Some(read_expr(&mut r)?) } else { None };
                let special = !gin.is_empty() || hnsw.is_some();
                if parts.is_empty()
                    || (!gin.is_empty() && hnsw.is_some())
                    || gin.len() > MAX_GIN_PARTS
                    || (hnsw.is_some() && parts.len() != 1)
                    || (special && (unique || flags & (OPTS | INCLUDE) != 0))
                    || (hnsw.is_some() && flags & COMPACT != 0)
                {
                    return Err(corrupt());
                }
                let mut ix = Index::new(name, unique, constraint, parts, predicate).with_options(options);
                ix.include = include;
                match hnsw {
                    Some(spec) => ix.with_hnsw(spec),
                    None if !gin.is_empty() => ix.with_gin(gin),
                    None => ix,
                }
            };
            ix.root = root;
            ix.compact = version >= 4 && flags & COMPACT != 0;
            indexes.push(ix);
        }
        for _ in 0..r.len()? {
            let (name, text) = (r.string()?, r.string()?);
            checks.push(Check { name, expr: parse_expr(&text).map_err(|_| corrupt())?, text, not_valid: false, comment: None, oid: 0, origin: Origin::Own, no_inherit: false });
        }
    }
    if version >= 3 {
        for _ in 0..r.len()? {
            let (name, columns, table) = (r.string()?, column_list(&mut r)?, r.string()?);
            let target = columns.iter().map(|_| r.string()).collect::<Result<_>>()?;
            let mut action = || ACTIONS.get(usize::from(r.u8()?)).copied().ok_or_else(corrupt);
            let (on_delete, on_update) = (action()?, action()?);
            foreign.push(ForeignKey { name, columns, schema: DEFAULT_SCHEMA.to_string(), table, target, on_delete, on_update, defer: Deferral::Never, period: false, not_valid: false, comment: None, oid: 0, inherited: false });
        }
    }
    let kind = if version < 5 { 0 } else { r.u8()? };
    let (materialized, on_commit) = match kind {
        0 => (None, OnCommit::PreserveRows),
        1 => (Some(false), OnCommit::PreserveRows),
        2 => (Some(true), OnCommit::PreserveRows),
        3 if super::temp::is_temp_schema(schema) => (None, OnCommit::DeleteRows),
        4 if super::temp::is_temp_schema(schema) => (None, OnCommit::Drop),
        _ => return Err(corrupt()),
    };
    if version >= 6 {
        for _ in 0..r.len()? {
            let i = r.len()?;
            let j = r.len()?;
            let cname = r.string()?;
            let cschema = if collation::is_builtin(&cname) { "pg_catalog" } else { DEFAULT_SCHEMA };
            let Some(ix) = indexes.get_mut(i) else { return Err(corrupt()) };
            let Some(slot) = ix.collations.get_mut(j) else { return Err(corrupt()) };
            *slot = Some((cschema.to_string(), cname));
        }
    }
    if version >= 7 {
        for _ in 0..r.len()? {
            let (kind, i) = (r.u8()?, r.len()?);
            let defer = match r.u8()? {
                0 => Deferral::Immediate,
                1 => Deferral::Deferred,
                _ => return Err(corrupt()),
            };
            if kind == 2 {
                let nullable = |ix: &Index| ix.columns.iter().any(|&c| columns.get(c).is_none_or(|c| !c.not_null));
                if version < 10 || !primary_key.is_empty() || indexes.iter().any(|ix| ix.primary) || indexes.get(i).is_none_or(nullable) {
                    return Err(corrupt());
                }
                indexes[i].primary = true;
            }
            let slot = match kind {
                0 | 2 => indexes.get_mut(i).filter(|ix| ix.constraint && !ix.unique && (kind == 0 || !ix.columns.is_empty())).map(|ix| &mut ix.defer),
                1 => foreign.get_mut(i).map(|f| &mut f.defer),
                _ => None,
            };
            *slot.ok_or_else(corrupt)? = defer;
        }
    }
    let mut triggers = if version >= 8 { read_triggers(&mut r, columns.len(), false, &corrupt)? } else { Vec::new() };
    if version >= 9 {
        for _ in 0..r.len()? {
            let i = r.len()?;
            let s = r.string()?;
            let col = columns.get_mut(i).ok_or_else(corrupt)?;
            if col.collation_name.is_none() || s.is_empty() {
                return Err(corrupt());
            }
            col.collation_schema = Some(s);
        }
        for _ in 0..r.len()? {
            let i = r.len()?;
            let j = r.len()?;
            let s = r.string()?;
            let slot = indexes.get_mut(i).and_then(|ix| ix.collations.get_mut(j)).and_then(Option::as_mut).ok_or_else(corrupt)?;
            if s.is_empty() {
                return Err(corrupt());
            }
            slot.0 = s;
        }
        for _ in 0..r.len()? {
            let i = r.len()?;
            let s = r.string()?;
            if s.is_empty() {
                return Err(corrupt());
            }
            foreign.get_mut(i).ok_or_else(corrupt)?.schema = s;
        }
        read_trigger_schemas(&mut r, &mut triggers, &corrupt)?;
    }
    let (mut comment, mut pk_comments) = (None, [None, None]);
    if version >= 10 {
        read_comments(&mut r, &corrupt, |kind, i, text| {
            let slot = match kind {
                ON_SELF if i == 0 => &mut comment,
                ON_PK_INDEX if i == 0 && !primary_key.is_empty() => &mut pk_comments[0],
                ON_PK if i == 0 && !primary_key.is_empty() => &mut pk_comments[1],
                ON_COLUMN => &mut columns.get_mut(i)?.comment,
                ON_INDEX => &mut indexes.get_mut(i)?.comment,
                ON_UNIQUE => &mut indexes.get_mut(i).filter(|ix| ix.constraint)?.constraint_comment,
                ON_CHECK => &mut checks.get_mut(i)?.comment,
                ON_FOREIGN => &mut foreign.get_mut(i)?.comment,
                ON_TRIGGER => &mut triggers.get_mut(i)?.comment,
                _ => return None,
            };
            Some(std::mem::replace(slot, text))
        })?;
    }
    if version >= 11 {
        for _ in 0..r.len()? {
            let i = r.len()?;
            let ix = indexes.get_mut(i).filter(|ix| ix.is_unique() && ix.is_btree() && !ix.primary && !ix.nulls_equal).ok_or_else(corrupt)?;
            ix.nulls_equal = true;
        }
    }
    if version >= 12 {
        for _ in 0..r.len()? {
            let (kind, i) = (r.u8()?, r.len()?);
            let flag = match kind {
                ON_CHECK => checks.get_mut(i).map(|c| &mut c.not_valid),
                ON_FOREIGN => foreign.get_mut(i).map(|f| &mut f.not_valid),
                _ => None,
            };
            if std::mem::replace(flag.ok_or_else(corrupt)?, true) {
                return Err(corrupt());
            }
        }
    }
    if version >= 13 {
        for _ in 0..r.len()? {
            let i = r.len()?;
            let kind = r.u8()?;
            let other_key = !primary_key.is_empty() || indexes.iter().enumerate().any(|(j, ix)| j != i && ix.primary);
            let ix = indexes.get_mut(i).ok_or_else(corrupt)?;
            if let (2 | 3, 17..) = (kind, version) {
                let nullable = ix.columns.iter().any(|&c| columns.get(c).is_none_or(|c| !c.not_null));
                let misplaced = if kind == 3 { other_key || nullable } else { ix.primary };
                let plain = ix.is_btree() && ix.include.is_empty() && ix.options.iter().all(|o| *o == KeyOpt::ASC);
                if !plain || misplaced || ix.columns.len() < 2 || ix.unique || ix.compact || ix.nulls_equal || !ix.constraint {
                    return Err(corrupt());
                }
                *ix = Index { primary: kind == 3, ..ix.clone().with_period() };
                continue;
            }
            let exclude = match kind {
                0 => Vec::new(),
                1 => (0..ix.parts.len()).map(|_| gist::Op::from_code(r.u8()?).ok_or_else(corrupt)).collect::<Result<Vec<_>>>()?,
                _ => return Err(corrupt()),
            };
            let plain = ix.is_btree() && ix.include.is_empty() && ix.options.iter().all(|o| *o == KeyOpt::ASC);
            if !plain || ix.unique || ix.primary || ix.compact || ix.nulls_equal || ix.constraint == exclude.is_empty() {
                return Err(corrupt());
            }
            *ix = ix.clone().with_gist(exclude);
        }
    }
    // odkładane może być tylko ograniczenie: UNIQUE na samych kolumnach albo EXCLUDE
    if indexes.iter().any(|ix| ix.defer != Deferral::Never && ix.columns.is_empty() && ix.exclude.is_empty()) {
        return Err(corrupt());
    }
    if materialized.is_some() && !triggers.is_empty() {
        return Err(corrupt());
    }
    let security = if version >= 14 { r.u8()? } else { 0 };
    if security & !(ROW_SECURITY | FORCE_ROW_SECURITY) != 0 || materialized.is_some() && security != 0 {
        return Err(corrupt());
    }
    let family = if version >= 15 { r.u8()? } else { 0 };
    if family & !(PARTITIONED | PARTITION | INHERITANCE) != 0 || materialized.is_some() && family != 0 {
        return Err(corrupt());
    }
    let scheme = if family & PARTITIONED != 0 { Some(Arc::new(read_scheme(&mut r, &columns, lookup, &corrupt)?)) } else { None };
    if (root == 0) != scheme.is_some() || indexes.iter().any(|ix| (ix.root == 0) != scheme.is_some()) {
        return Err(corrupt());
    }
    let (mut parent, mut pk_parent) = (None, None);
    if family & PARTITION != 0 {
        let above = (r.string()?, r.string()?);
        let pk = r.string()?;
        if above.1.is_empty() || !pk.is_empty() && primary_key.is_empty() {
            return Err(corrupt());
        }
        (parent, pk_parent) = (Some(Box::new(above)), Some(pk).filter(|p| !p.is_empty()));
        for _ in 0..r.len()? {
            let (kind, i) = (r.u8()?, r.len()?);
            let again = match kind {
                ON_INDEX => {
                    let name = r.string()?;
                    indexes.get_mut(i).filter(|_| !name.is_empty()).ok_or_else(corrupt)?.parent.replace(name).is_some()
                }
                ON_CHECK => {
                    let origin = if r.u8()? == 0 { Origin::Parent } else { Origin::Both };
                    std::mem::replace(&mut checks.get_mut(i).ok_or_else(corrupt)?.origin, origin) != Origin::Own
                }
                ON_FOREIGN => std::mem::replace(&mut foreign.get_mut(i).ok_or_else(corrupt)?.inherited, true),
                ON_TRIGGER => std::mem::replace(&mut triggers.get_mut(i).ok_or_else(corrupt)?.inherited, true),
                _ => true,
            };
            if again {
                return Err(corrupt());
            }
        }
    }
    let [parents, children] = match family & INHERITANCE {
        0 => Default::default(),
        _ => read_inheritance(&mut r, (&mut columns, &mut checks), scheme.is_none() && parent.is_none(), &corrupt)?,
    };
    if version >= 17 {
        for _ in 0..r.len()? {
            let i = r.len()?;
            let f = foreign.get_mut(i).filter(|f| !f.period && f.columns.len() > 1).ok_or_else(corrupt)?;
            if (f.on_delete, f.on_update) != (Action::Nothing, Action::Nothing) {
                return Err(corrupt());
            }
            f.period = true;
        }
    }
    let mut numbers = Reader(r.0);
    // sortowania kolumn rozwiązujemy po wczytaniu wersji 9 (z pełnym schematem)
    for c in &mut columns {
        if let (Some(cschema), Some(cname)) = (&c.collation_schema, &c.collation_name) {
            let obj = ObjectName::qualified(Name { text: cschema.clone(), pos: 0 }, Name { text: cname.clone(), pos: 0 });
            c.collation = match lookup {
                Some(l) => l.collation(&obj).map_err(|_| corrupt())?.collation,
                None => collation::builtin(cname).map_err(|_| corrupt())?.ok_or_else(corrupt)?.collation,
            };
        }
        let storage_ty = match lookup {
            Some(l) if c.ty.has_domain() => domain::storage_type_in(l.domain_map()?.as_deref(), c.ty),
            None => c.ty.storage_type(),
            _ => c.ty,
        };
        if storage_ty.folds_case() {
            c.collation = Collation::fold();
        }
        let enum_id = match storage_ty {
            DataType::Enum(id) => Some(id),
            _ => match storage_ty.element() {
                Some(DataType::Enum(id)) => Some(id),
                _ => None,
            },
        };
        if let Some(id) = enum_id {
            c.enum_def = match lookup {
                Some(l) => Some(l.enum_by_id(id)?.ok_or_else(corrupt)?),
                None => Some(super::enum_type::get(id).ok_or_else(corrupt)?),
            };
        }
    }
    let mut t = Table::in_schema(id, root, schema.to_string(), name.to_string(), columns, primary_key, pk_name, indexes, checks);
    t.foreign = foreign;
    t.triggers = triggers;
    t.materialized = materialized;
    t.on_commit = on_commit;
    t.comment = comment;
    t.pk_comments = pk_comments;
    t.row_security = security & ROW_SECURITY != 0;
    t.force_security = security & FORCE_ROW_SECURITY != 0;
    (t.scheme, t.parent, t.pk_parent) = (scheme, parent, pk_parent);
    (t.parents, t.children) = (parents, children);
    if version >= 16 {
        for slot in t.oids() {
            *slot = read_oid(&mut numbers, &corrupt)?;
        }
    } else {
        t.name_oids();
    }
    numbers.finish()?;
    Ok(t)
}

/// Opis tabeli razem ze związanymi wyrażeniami indeksów.
fn decode_bound(schema: &str, name: &str, data: &[u8], lookup: &dyn Lookup) -> Result<Table> {
    let mut t = decode_table_in(schema, name, data, Some(lookup))?;
    t.bind_indexes(Some(lookup)).map_err(|e| match &e {
        // brak miejsca na stosie i przerwanie to nie uszkodzenie: tabelę może wczytywać głęboko zagnieżdżona funkcja
        Error::Sql(s) if !matches!(s.code, "54001" | "57014") => Error::Corruption(format!("malformed catalog entry of table \"{name}\"")),
        _ => e,
    })?;
    Ok(t)
}

/// Tabela razem z partycjami, a dla partycji – z podziałem tabel nad nią.
pub fn load<P: PageRead>(mut pager: P, schema: &str, name: &str) -> Result<Option<Table>> {
    let Some(mut t) = load_one(&mut pager, schema, name)? else { return Ok(None) };
    if t.parent.is_some() || t.scheme.is_some() {
        join_family(&mut pager, &mut t)?;
    }
    if !t.children.is_empty() {
        t.family = Some(Arc::new(inherit::family(&mut pager, &t)?));
    }
    Ok(Some(t))
}

/// Jak [`load`], ale sam opis tej tabeli.
pub fn load_one<P: PageRead>(mut pager: P, schema: &str, name: &str) -> Result<Option<Table>> {
    let data = BTree::new(&mut pager, Root::Catalog).get(&obj_key(TABLE_TAG, schema, name))?;
    let lookup = CatalogCollations::with_schema(&mut pager, schema);
    data.map(|d| decode_bound(schema, name, &d, &lookup)).transpose()
}

/// Uzupełnia [`Table::above`] i [`Table::leaves`].
pub fn join_family(pager: &mut dyn PageRead, t: &mut Table) -> Result<()> {
    let mut above = Vec::new();
    let mut next = t.parent.clone().map(|p| (p, t.schema.clone(), t.name.clone()));
    while let Some((p, schema, name)) = next {
        let broken = || Error::Corruption(format!("table \"{name}\" is not a partition of \"{}\"", p.1));
        let up = load_one(&mut *pager, &p.0, &p.1)?.ok_or_else(broken)?;
        above.push(step_above(&up, &schema, &name).filter(|_| above.len() < MAX_LEVELS).ok_or_else(broken)?);
        next = up.parent.clone().map(|p| (p, up.schema, up.name));
    }
    t.above = above.into();
    if t.scheme.is_some() {
        let mut list = Vec::new();
        let top = level(pager, t, &mut list)?;
        t.leaves = Some(Arc::new(Leaves::new(list, top)));
    }
    Ok(())
}

fn step_above(t: &Table, schema: &str, name: &str) -> Option<Above> {
    let scheme = t.scheme.clone()?;
    let at = scheme.child(schema, name)?;
    let own = t.indexes.iter().map(|ix| (ix.name.clone(), ix.parent.clone()));
    let indexes = own.chain((!t.primary_key.is_empty()).then(|| (t.pk_name.clone(), t.pk_parent.clone()))).collect();
    Some(Above { id: t.id, schema: t.schema.clone(), name: t.name.clone(), scheme, at, indexes })
}

/// Partycje tabeli `t`; te z danymi trafiają do `list`.
fn level(pager: &mut dyn PageRead, t: &Table, list: &mut Vec<Arc<Table>>) -> Result<Level> {
    let scheme = t.scheme.clone().ok_or_else(|| Error::Corruption(format!("table \"{}\" has no partitions", t.name)))?;
    let mut steps = Vec::with_capacity(scheme.children.len());
    for c in &scheme.children {
        let broken = || Error::Corruption(format!("table \"{}\" is not a partition of \"{}\"", c.name, t.name));
        let mut child = load_one(&mut *pager, &c.schema, &c.name)?.ok_or_else(broken)?;
        let linked = child.parent.as_ref().is_some_and(|p| t.same_as(&p.0, &p.1));
        let same = child.columns.len() == t.columns.len() && child.columns.iter().zip(&t.columns).all(|(a, b)| a.ty == b.ty);
        if !linked || !same || t.above.len() >= MAX_LEVELS {
            return Err(broken());
        }
        child.above = step_above(t, &c.schema, &c.name).into_iter().chain(t.above.iter().cloned()).collect();
        steps.push(if child.scheme.is_some() {
            Below::Down(Box::new(level(&mut *pager, &child, list)?))
        } else {
            list.push(Arc::new(child));
            Below::Leaf(list.len() - 1)
        });
    }
    Ok(Level { name: t.name.clone(), scheme, steps })
}

/// Wszystkie tabele ze wszystkich schematów, w kolejności `(schemat, nazwa)`.
pub fn load_all(pager: &mut dyn PageRead) -> Result<Vec<Table>> {
    load_each(pager, &|schema, name, data, lookup| decode_bound(schema, name, data, lookup))
}

/// Jak [`load_all`], ale bez wiązania wyrażeń indeksów: zmiana funkcji sprawdza je sama, żeby zgłosić prawdziwy błąd. Kolumny wirtualne
/// są związane (potrzebują ich CHECK i WHEN), a funkcji użytkownika wołać nie mogą.
pub fn load_all_unbound(pager: &mut dyn PageRead) -> Result<Vec<Table>> {
    load_each(pager, &|schema, name, data, lookup| {
        let mut t = decode_table_in(schema, name, data, Some(lookup))?;
        t.bind_virtuals(Some(lookup))?;
        Ok(t)
    })
}

type Decode<'a> = &'a dyn Fn(&str, &str, &[u8], &dyn Lookup) -> Result<Table>;

fn load_each(pager: &mut dyn PageRead, decode: Decode) -> Result<Vec<Table>> {
    let prefix = &[TABLE_TAG];
    let mut it = Iter::new(Source::Borrowed(&mut *pager), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(prefix_end(prefix));
    let raw: Vec<(String, String, Vec<u8>)> = it
        .map(|entry| {
            let (k, v) = entry?;
            let (schema, name) = entry_pair(&k, TABLE_TAG)?;
            Ok((schema.to_string(), name.to_string(), v))
        })
        .collect::<Result<_>>()?;
    raw.into_iter()
        .map(|(schema, name, v)| {
            let lookup = CatalogCollations::with_schema(&mut *pager, &schema);
            decode(&schema, &name, &v, &lookup)
        })
        .collect()
}

/// Wszystkie tabele z podanego schematu.
pub fn load_tables_in(pager: &mut dyn PageRead, schema: &str) -> Result<Vec<Table>> {
    let prefix = schema_prefix(TABLE_TAG, schema);
    let mut it = Iter::new(Source::Borrowed(&mut *pager), Root::Catalog, Bound::Included(&prefix), Bound::Unbounded);
    it.set_end(prefix_end(&prefix));
    let raw: Vec<(String, Vec<u8>)> = it
        .map(|entry| {
            let (k, v) = entry?;
            let (_, name) = entry_pair(&k, TABLE_TAG)?;
            Ok((name.to_string(), v))
        })
        .collect::<Result<_>>()?;
    let lookup = CatalogCollations::with_schema(pager, schema);
    raw.into_iter().map(|(name, v)| decode_bound(schema, &name, &v, &lookup)).collect()
}

/// Czy nazwa jest zajęta w schemacie? Tabele, widoki, sekwencje i indeksy dzielą jedną przestrzeń nazw.
pub fn name_taken<P: PageRead>(pager: P, schema: &str, name: &str) -> Result<bool> {
    let mut cat = BTree::new(pager, Root::Catalog);
    for tag in [TABLE_TAG, SEQUENCE_TAG, INDEX_TAG, VIEW_TAG] {
        if cat.get(&obj_key(tag, schema, name))?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Czy w schemacie istnieje typ użytkownika o tej nazwie (`TYPE_TAG`).
pub fn type_exists<P: PageRead>(pager: P, schema: &str, name: &str) -> Result<bool> {
    Ok(BTree::new(pager, Root::Catalog).get(&obj_key(TYPE_TAG, schema, name))?.is_some())
}

/// Czy nazwa koliduje w przestrzeni nazw typów PostgreSQL (`pg_type`: typy, tabele, widoki, sekwencje; bez indeksów).
pub fn type_name_taken<P: PageRead>(pager: P, schema: &str, name: &str) -> Result<bool> {
    let mut cat = BTree::new(pager, Root::Catalog);
    for tag in [TYPE_TAG, TABLE_TAG, SEQUENCE_TAG, VIEW_TAG] {
        if cat.get(&obj_key(tag, schema, name))?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Wolny numer obiektu. Numer nie wraca do obiegu w działającym procesie nawet po rollbacku –
/// po nim rozpoznajemy stan sekwencji trzymany w pamięci.
pub(super) fn new_id<P: PageWrite>(pager: &mut P, objects: &Objects) -> Result<u32> {
    let mut cat = BTree::new(pager, Root::Catalog);
    let saved = match cat.get(NEXT_ID)? {
        None => 1,
        Some(b) => u32::from_le_bytes(Reader(&b).array()?),
    };
    let id = saved.max(objects.next_id.load(Ordering::SeqCst));
    let next = id.checked_add(1).ok_or_else(|| Error::Corruption("object numbers exhausted".into()))?;
    objects.next_id.store(next, Ordering::SeqCst);
    cat.insert(NEXT_ID, &next.to_le_bytes())?;
    Ok(id)
}

/// Zapisuje (nowy lub zmieniony) opis tabeli.
pub fn save_table<P: PageWrite>(pager: &mut P, t: &Table) -> Result<()> {
    let mut t = t.clone();
    assign_oids(pager, t.oids())?;
    BTree::new(&mut *pager, Root::Catalog).insert(&obj_key(TABLE_TAG, &t.schema, &t.name), &encode_table(&mut t))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

/// Usuwa stary wpis tabeli bez niszczenia jej stron (do `ALTER TABLE ... SET SCHEMA`).
pub fn delete_table_entry<P: PageWrite>(pager: &mut P, schema: &str, name: &str) -> Result<()> {
    BTree::new(&mut *pager, Root::Catalog).delete(&obj_key(TABLE_TAG, schema, name))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

/// Zapisuje tabelę pod nową nazwą w tym samym schemacie (musi być wolna). Klucze obce innych tabel zmienia wołający.
pub fn rename_table<P: PageWrite>(pager: &mut P, t: &mut Table, name: &str) -> Result<()> {
    BTree::new(&mut *pager, Root::Catalog).delete(&obj_key(TABLE_TAG, &t.schema, &t.name))?;
    privileges::moved(pager, &table_key(&t.schema, &t.name), &table_key(&t.schema, name))?;
    move_policies(pager, [&t.schema, &t.name], [&t.schema, name])?;
    t.name = name.to_string();
    for ix in t.indexes.iter().map(|ix| &ix.name).chain(Some(&t.pk_name).filter(|n| !n.is_empty())) {
        register_index(pager, &t.schema, ix, name)?;
    }
    save_table(pager, t)
}

/// Tworzy pustą tabelę (nazwy muszą być wolne). Pozostałe ograniczenia dodaje `ddl`.
pub fn create<P: PageWrite>(
    pager: &mut P,
    objects: &Objects,
    schema: &str,
    name: &str,
    columns: Vec<Column>,
    (primary_key, pk_name): (Vec<usize>, String),
) -> Result<Table> {
    for c in &columns {
        super::ddl::check_column_name(&c.name, 0)?;
    }
    let id = new_id(pager, objects)?;
    let root = BTree::create(pager)?;
    if !primary_key.is_empty() {
        register_index(pager, schema, &pk_name, name)?;
    }
    let mut t = Table::in_schema(id, root, schema.to_string(), name.to_string(), columns, primary_key, pk_name, vec![], vec![]);
    assign_oids(pager, t.oids())?;
    save_table(pager, &t)?;
    privileges::created(pager, &table_key(schema, name))?;
    Ok(t)
}

/// Nowe, puste drzewo (albo graf HNSW) indeksu; zwraca numer korzenia.
pub fn create_index_storage<P: PageWrite>(pager: &mut P, ix: &Index) -> Result<PageId> {
    match ix.hnsw {
        Some(_) => hnsw::create(pager),
        None => BTree::create(pager),
    }
}

/// Zwalnia wszystkie strony indeksu.
pub fn destroy_index_storage<P: PageWrite>(pager: P, ix: &Index) -> Result<()> {
    match ix.hnsw {
        Some(_) => hnsw::destroy(pager, ix),
        None => BTree::new(pager, Root::Fixed(ix.root)).destroy(),
    }
}

/// Usuwa wszystkie wpisy indeksu, zostawiając go na tym samym miejscu.
pub fn clear_index_storage<P: PageWrite>(pager: P, ix: &Index) -> Result<()> {
    match ix.hnsw {
        Some(_) => hnsw::clear(pager, ix),
        None => BTree::new(pager, Root::Fixed(ix.root)).clear().map(drop),
    }
}

pub fn drop_table<P: PageWrite>(pager: &mut P, t: &Table) -> Result<()> {
    if !t.is_partitioned() {
        BTree::new(&mut *pager, t.tree()).destroy()?;
    }
    for ix in &t.indexes {
        if !t.is_partitioned() {
            destroy_index_storage(&mut *pager, ix)?;
        }
        unregister_index(pager, &t.schema, &ix.name)?;
    }
    unregister_index(pager, &t.schema, &t.pk_name)?;
    for name in t.columns.iter().filter_map(|c| c.sequence.as_ref()) {
        if let Some(seq) = load_sequence(&mut *pager, &t.schema, name)? {
            drop_sequence(pager, &seq)?;
        }
    }
    for v in load_policies(&mut *pager, &t.schema, &t.name)? {
        drop_view(pager, &v.schema, &v.name)?;
    }
    BTree::new(&mut *pager, Root::Catalog).delete(&obj_key(TABLE_TAG, &t.schema, &t.name))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

pub fn register_index<P: PageWrite>(pager: &mut P, schema: &str, name: &str, table: &str) -> Result<()> {
    BTree::new(pager, Root::Catalog).insert(&obj_key(INDEX_TAG, schema, name), table.as_bytes())
}

pub fn unregister_index<P: PageWrite>(pager: &mut P, schema: &str, name: &str) -> Result<()> {
    BTree::new(pager, Root::Catalog).delete(&obj_key(INDEX_TAG, schema, name)).map(drop)
}

/// Tabela w podanym schemacie, do której należy indeks.
pub fn index_owner<P: PageRead>(pager: P, schema: &str, name: &str) -> Result<Option<String>> {
    let table = BTree::new(pager, Root::Catalog).get(&obj_key(INDEX_TAG, schema, name))?;
    table.map(|t| String::from_utf8(t).map_err(|_| Error::Corruption("table name is not valid UTF-8".into()))).transpose()
}

/// Wszystkie wpisy indeksów `[4]`: `(schemat, nazwa_indeksu, nazwa_tabeli)`.
pub fn load_all_index_owners(pager: &mut dyn PageRead) -> Result<Vec<(String, String, String)>> {
    let prefix = &[INDEX_TAG];
    let mut it = Iter::new(Source::Borrowed(pager), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(prefix_end(prefix));
    it.map(|entry| {
        let (k, v) = entry?;
        let (schema, name) = entry_pair(&k, INDEX_TAG)?;
        let table = String::from_utf8(v).map_err(|_| Error::Corruption("table name is not valid UTF-8".into()))?;
        Ok((schema.to_string(), name.to_string(), table))
    })
    .collect()
}

/// Sprawdza, że indeksy zawierają dokładnie `entries`: wpisy wynikające z wierszy, osobno
/// dla każdego indeksu.
pub fn check_indexes(pager: &mut dyn PageRead, t: &Table, entries: Vec<Vec<(Vec<u8>, Vec<u8>)>>) -> Result<()> {
    for (ix, mut expected) in t.indexes.iter().zip(entries) {
        if ix.hnsw.is_some() {
            continue; // sprawdza `hnsw::check`
        }
        if !ix.gin.is_empty() && ix.compact {
            super::gin::check(&mut *pager, t, ix, expected)?;
            continue;
        }
        expected.sort_unstable();
        let expected: Vec<_> = expected.iter().collect();
        let mut found = 0;
        for e in Iter::new(Source::Borrowed(&mut *pager), Root::Fixed(ix.root), Bound::Unbounded, Bound::Unbounded) {
            if expected.get(found) != Some(&&e?) {
                break;
            }
            found += 1;
        }
        let total = BTree::new(&mut *pager, Root::Fixed(ix.root)).last_key()?;
        if found != expected.len() || total.as_ref() != expected.last().map(|e| &e.0) {
            return Err(Error::Corruption(format!("index \"{}\" does not match table \"{}\"", ix.name, t.name)));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- sekwencje

/// Sekwencja. Jej stan żyje w pamięci i **nie cofa się przy rollbacku** (jak w PostgreSQL):
/// Hibernate pobiera numery paczkami i używa ich dalej także po wycofanej transakcji, więc
/// ponowne wydanie tej samej paczki dałoby duplikaty. Na dysk stan trafia razem z transakcją.
#[derive(Debug, Clone)]
pub struct Sequence {
    pub id: u32,
    pub schema: String,
    pub name: String,
    pub options: SequenceOptions,
    /// Należy do kolumny (IDENTITY, SERIAL).
    pub owned: bool,
    pub comment: Comment,
    pub oid: u32,
    /// Wspólny dla wszystkich, którzy używają sekwencji o tym numerze.
    pub(super) state: Arc<Mutex<SequenceState>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SequenceState {
    last: i64,
    /// `false` = `last` jeszcze nie wydano.
    called: bool,
}

impl SequenceState {
    /// Postać zapisana w katalogu.
    fn bytes(self) -> crate::pager::SequenceBytes {
        let mut out = [0; 9];
        out[..8].copy_from_slice(&self.last.to_le_bytes());
        out[8] = self.called.into();
        out
    }
}

impl Sequence {
    pub fn next(&self) -> Result<i64> {
        let o = &self.options;
        let mut s = lock(&self.state);
        let next = if !s.called {
            s.last
        } else {
            match s.last.checked_add(o.increment).filter(|n| (o.min..=o.max).contains(n)) {
                Some(n) => n,
                None if o.cycle => if o.increment > 0 { o.min } else { o.max },
                None => {
                    let (what, limit) = if o.increment > 0 { ("maximum", o.max) } else { ("minimum", o.min) };
                    let msg = format!("nextval: reached {what} value of sequence \"{}\" ({limit})", self.name);
                    return Err(sql_err("2200H", msg));
                }
            }
        };
        *s = SequenceState { last: next, called: true };
        Ok(next)
    }

    pub fn set(&self, last: i64, called: bool) -> Result<i64> {
        let o = &self.options;
        if !(o.min..=o.max).contains(&last) {
            let msg = format!("setval: value {last} is out of bounds for sequence \"{}\" ({}..{})", self.name, o.min, o.max);
            return Err(sql_err("22003", msg));
        }
        *lock(&self.state) = SequenceState { last, called };
        Ok(last)
    }

    /// Ostatni wydany numer; `None` = jeszcze żadnego.
    pub fn last_value(&self) -> Option<i64> {
        let s = lock(&self.state);
        s.called.then_some(s.last)
    }
}

pub(super) fn state_key(id: u32) -> Vec<u8> {
    [&[5], &id.to_be_bytes()[..]].concat()
}

pub fn create_sequence<P: PageWrite>(
    pager: &mut P,
    objects: &Objects,
    schema: &str,
    name: &str,
    options: SequenceOptions,
    owned: bool,
) -> Result<()> {
    let id = new_id(pager, objects)?;
    let state = Arc::new(Mutex::new(SequenceState { last: options.start, called: false }));
    save_sequence_entry(pager, &Sequence { id, schema: schema.into(), name: name.into(), options, owned, comment: None, oid: 0, state })?;
    privileges::created(pager, &sequence_key(schema, name))
}

/// Zapisuje opis sekwencji (bez jej stanu).
pub fn save_sequence_entry<P: PageWrite>(pager: &mut P, s: &Sequence) -> Result<()> {
    let mut out = vec![SEQUENCE_VERSION];
    out.extend(s.id.to_le_bytes());
    for n in [s.options.increment, s.options.min, s.options.max, s.options.start] {
        out.extend(n.to_le_bytes());
    }
    out.push(u8::from(s.options.cycle) | u8::from(s.owned) << 1);
    put_comment(&mut out, &s.comment);
    out.extend_from_slice(&assigned(pager, s.oid)?.to_le_bytes());
    BTree::new(&mut *pager, Root::Catalog).insert(&obj_key(SEQUENCE_TAG, &s.schema, &s.name), &out)?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

/// Zmienia parametry sekwencji. Dostaje ona nowy numer: rollback wraca do starego numeru,
/// a więc i do starego stanu w pamięci. `restart` = następna wydana wartość.
pub fn alter_sequence<P: PageWrite>(
    pager: &mut P,
    objects: &Objects,
    s: &Sequence,
    options: SequenceOptions,
    restart: Option<i64>,
) -> Result<()> {
    let old = *lock(&s.state);
    let state = restart.map_or(old, |last| SequenceState { last, called: false });
    if !(options.min..=options.max).contains(&state.last) {
        let msg = format!("RESTART value ({}) must be between {} and {}", state.last, options.min, options.max);
        return Err(sql_err("22023", msg));
    }
    drop_sequence(pager, s)?;
    create_sequence(pager, objects, &s.schema, &s.name, options, s.owned)?;
    if let Some(mut new) = load_sequence(&mut *pager, &s.schema, &s.name)? {
        (new.oid, new.comment) = (s.oid, s.comment.clone());
        save_sequence_entry(pager, &new)?;
        *lock(&new.state) = state;
        save_sequence(pager, &new)?;
    }
    Ok(())
}

/// Przenosi sekwencję do innego schematu, zachowując jej `id` i stan.
pub fn move_sequence<P: PageWrite>(pager: &mut P, s: &Sequence, new_schema: &str, new_name: &str) -> Result<()> {
    let old_key = obj_key(SEQUENCE_TAG, &s.schema, &s.name);
    BTree::new(&mut *pager, Root::Catalog).delete(&old_key)?;
    save_sequence_entry(pager, &Sequence { schema: new_schema.into(), name: new_name.into(), ..s.clone() })?;
    privileges::moved(pager, &old_key, &sequence_key(new_schema, new_name))
}

/// Wszystkie sekwencje ze wszystkich schematów, w kolejności `(schemat, nazwa)`.
pub fn load_sequences(pager: &mut dyn PageRead) -> Result<Vec<Sequence>> {
    let prefix = &[SEQUENCE_TAG];
    let mut it = Iter::new(Source::Borrowed(&mut *pager), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(prefix_end(prefix));
    let mut pairs = Vec::new();
    for e in it {
        let (k, _) = e?;
        let (schema, name) = entry_pair(&k, SEQUENCE_TAG)?;
        pairs.push((schema.to_string(), name.to_string()));
    }
    Ok(pairs.iter().map(|(s, n)| load_sequence(&mut *pager, s, n)).collect::<Result<Vec<_>>>()?.into_iter().flatten().collect())
}

pub fn load_sequences_in(pager: &mut dyn PageRead, schema: &str) -> Result<Vec<Sequence>> {
    let prefix = schema_prefix(SEQUENCE_TAG, schema);
    let mut it = Iter::new(Source::Borrowed(&mut *pager), Root::Catalog, Bound::Included(&prefix), Bound::Unbounded);
    it.set_end(prefix_end(&prefix));
    let mut names = Vec::new();
    for e in it {
        let (k, _) = e?;
        let (_, name) = entry_pair(&k, SEQUENCE_TAG)?;
        names.push(name.to_string());
    }
    Ok(names.iter().map(|n| load_sequence(&mut *pager, schema, n)).collect::<Result<Vec<_>>>()?.into_iter().flatten().collect())
}

pub fn load_sequence<P: PageRead>(pager: P, schema: &str, name: &str) -> Result<Option<Sequence>> {
    let mut cat = BTree::new(pager, Root::Catalog);
    let Some(data) = cat.get(&obj_key(SEQUENCE_TAG, schema, name))? else { return Ok(None) };
    let corrupt = || Error::Corruption(format!("malformed catalog entry of sequence \"{name}\""));
    let mut r = Reader(&data);
    let version = r.u8()?;
    if !(1..=SEQUENCE_VERSION).contains(&version) {
        return Err(corrupt());
    }
    let id = u32::from_le_bytes(r.array()?);
    let mut n = || Ok::<_, Error>(i64::from_le_bytes(r.array()?));
    let (increment, min, max, start) = (n()?, n()?, n()?, n()?);
    let flags = r.u8()?;
    let comment = if version >= 2 { read_comment(&mut r)? } else { None };
    let oid = if version >= 3 { read_oid(&mut r, &corrupt)? } else { oid_of_name(&[schema, name]) };
    r.finish()?;
    let mut state = SequenceState { last: start, called: false };
    if let Some(saved) = cat.get(&state_key(id))? {
        let mut r = Reader(&saved);
        state = SequenceState { last: i64::from_le_bytes(r.array()?), called: r.bool()? };
        r.finish()?;
    }
    let options = SequenceOptions { increment, min, max, start, cycle: flags & 1 != 0 };
    if increment == 0 || !(min..=max).contains(&state.last) {
        return Err(corrupt());
    }
    Ok(Some(Sequence { id, schema: schema.into(), name: name.into(), options, owned: flags & 2 != 0, comment, oid, state: Arc::new(Mutex::new(state)) }))
}

pub fn drop_sequence<P: PageWrite>(pager: &mut P, s: &Sequence) -> Result<()> {
    let mut cat = BTree::new(&mut *pager, Root::Catalog);
    cat.delete(&obj_key(SEQUENCE_TAG, &s.schema, &s.name))?;
    cat.delete(&state_key(s.id))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

/// Zapisuje bieżący stan sekwencji w transakcji.
pub fn save_sequence<P: PageWrite>(pager: &mut P, s: &Sequence) -> Result<()> {
    let state = *lock(&s.state);
    let out = state.bytes();
    if !pager.note_sequence(s.id, out) {
        return Ok(()); // brudnopis zapisze stan przy commicie ([`flush_sequences`])
    }
    BTree::new(pager, Root::Catalog).insert(&state_key(s.id), &out)
}

/// Commit transakcji, która była brudnopisem: zapisuje stan jej sekwencji. Bierze go z pamięci, bo inni mogli w międzyczasie zatwierdzić
/// dalsze numery, a starszy stan wydałby je po ponownym otwarciu bazy drugi raz.
pub fn flush_sequences(w: &mut crate::pager::WriteView, objects: &Objects) -> Result<()> {
    for (id, _) in w.used_sequences().to_vec() {
        let state = lock(&objects.sequences).get(&id).map(|s| *lock(s));
        if let Some(state) = state {
            w.note_sequence(id, state.bytes());
        }
    }
    keep_sequences(w)
}

/// Po powrocie do savepointu zapisuje od nowa stan użytych sekwencji: wydane numery są już zużyte (mogły zostać np. w zmiennej
/// PL/pgSQL), więc po ponownym otwarciu bazy nie mogą wyjść drugi raz.
pub fn keep_sequences(w: &mut crate::pager::WriteView) -> Result<()> {
    if w.is_draft() {
        return Ok(()); // zrobi to commit
    }
    for (id, state) in w.used_sequences().to_vec() {
        let key = state_key(id);
        // sekwencja utworzona po savepoincie zniknęła razem z nim; nieużywana wcześniej nie ma jeszcze zapisanego stanu
        if BTree::new(&mut *w, Root::Catalog).get(&key)?.is_some() || load_sequences(w)?.iter().any(|s| s.id == id) {
            BTree::new(&mut *w, Root::Catalog).insert(&key, &state)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- pamięć

// ---------------------------------------------------------------- widoki

/// Tabela lub widok, którego kolumn używa widok.
#[derive(Debug, Clone, PartialEq)]
pub struct Dependency {
    pub schema: String,
    pub relation: String,
    /// Użyte kolumny (bez powtórzeń, w kolejności pierwszego użycia).
    pub columns: Vec<String>,
}

/// Widok: zapytanie zapisane jako tekst, wiązane przy każdym użyciu, ale z kolumnami i zależnościami
/// ustalonymi przy `CREATE VIEW` – jak w PostgreSQL zmiana tabel nie zmienia po cichu widoku.
#[derive(Debug, Clone)]
pub struct View {
    pub schema: String,
    pub name: String,
    pub text: String,
    pub query: Select,
    pub columns: Vec<ColumnInfo>,
    pub deps: Vec<Dependency>,
    /// Plan zapytania z tym widokiem może trafić do pamięci planów (jak [`Parsed`](super::parser::Parsed)).
    pub reusable: bool,
    pub options: ViewOptions,
    /// Widok zmaterializowany (dane w tabeli o tej samej nazwie).
    pub materialized: bool,
    /// `INSTEAD OF` oraz `BEFORE`/`AFTER ... FOR EACH STATEMENT`, w kolejności nazw.
    pub triggers: Vec<Trigger>,
    /// Komentarz widoku (zmaterializowany trzyma swój i swoich kolumn w opisie tabeli).
    pub comment: Comment,
    /// Tyle, co kolumn.
    pub column_comments: Vec<Comment>,
    /// Wartości domyślne kolumn dla `INSERT` przez widok (`ALTER VIEW ... SET DEFAULT`), tyle co kolumn; tekst jak w tabeli.
    pub defaults: Vec<Option<(Expr, String)>>,
    /// Zmaterializowany pokazuje numer swojej tabeli.
    pub oid: u32,
    /// To nie widok, tylko polityka dostępu do wierszy ([`Policy`]).
    pub policy: Option<Policy>,
}

/// Polityka dostępu do wierszy (0.13.0, 25a4). Jej wyrażenia leżą w katalogu jak zapytanie widoku nad jej tabelą:
/// `SELECT (USING) AS "using", (WITH CHECK) AS "check" FROM schemat.tabela` (brak części = `true` i flaga). Dzięki temu zależności
/// i zmiany nazw działają tak samo jak w widokach. W pamięci to [`View`] z pustym schematem i nazwą [`PolicyName::join`].
#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    pub command: PolicyCommand,
    pub permissive: bool,
    /// Numery ról; puste = `PUBLIC`.
    pub roles: Vec<u32>,
    pub using: bool,
    pub check: bool,
}

/// Czego dotyczy polityka (`FOR ...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyCommand {
    All,
    Select,
    Insert,
    Update,
    Delete,
}

impl PolicyCommand {
    const LIST: [PolicyCommand; 5] = [PolicyCommand::All, PolicyCommand::Select, PolicyCommand::Insert, PolicyCommand::Update, PolicyCommand::Delete];
}

const POLICY_VERSION: u8 = 2;
const PERMISSIVE: u8 = 1;
const HAS_USING: u8 = 2;
const HAS_CHECK: u8 = 4;

/// Nazwa polityki rozłożona na części.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolicyName<'a> {
    pub schema: &'a str,
    pub table: &'a str,
    pub policy: &'a str,
}

impl<'a> PolicyName<'a> {
    /// Nazwa [`View`]-a, który jest polityką; `None` = zwykły widok (ma schemat).
    pub fn of(schema: &str, name: &'a str) -> Option<PolicyName<'a>> {
        if !schema.is_empty() {
            return None;
        }
        let mut parts = name.splitn(3, '\0');
        Some(PolicyName { schema: parts.next()?, table: parts.next()?, policy: parts.next()? })
    }

    pub fn join(&self) -> String {
        [self.schema, self.table, self.policy].join("\0")
    }
}

impl View {
    /// Parsuje tekst zapytania; błąd = `None`.
    pub fn new(
        schema: String,
        name: String,
        text: String,
        columns: Vec<ColumnInfo>,
        deps: Vec<Dependency>,
        options: ViewOptions,
        materialized: bool,
    ) -> Option<View> {
        let parsed = super::parser::parse(&text).ok()?;
        let reusable = parsed.reusable;
        let super::ast::Statement::Select(query) = parsed.stmt else { return None };
        let (column_comments, defaults) = (vec![None; columns.len()], vec![None; columns.len()]);
        Some(View { schema, name, text, query: *query, columns, deps, reusable, options, materialized, triggers: Vec::new(), comment: None, column_comments, defaults, oid: 0, policy: None })
    }

    /// Przejmuje z poprzedniej postaci tego widoku to, czego nie ma w jego zapytaniu: numer, wyzwalacze, komentarze i wartości domyślne.
    pub fn replacing(mut self, old: &View) -> View {
        self.triggers = old.triggers.clone();
        self.oid = old.oid;
        self.comment = old.comment.clone();
        self.policy = old.policy.clone();
        self.defaults = old.defaults.clone();
        self.defaults.resize(self.columns.len(), None);
        // `CREATE OR REPLACE VIEW` może tylko dopisać kolumny na końcu, a zmiana nazwy zostawia ich kolejność
        self.column_comments.iter_mut().zip(&old.column_comments).for_each(|(new, old)| new.clone_from(old));
        self
    }

    /// Jak [`Table::oids`].
    pub(super) fn oids(&mut self) -> Vec<&mut u32> {
        std::iter::once(&mut self.oid).chain(trigger_oids(&mut self.triggers)).collect()
    }

    /// Nazwa polityki; `None` = to widok.
    pub fn policy_name(&self) -> Option<PolicyName<'_>> {
        PolicyName::of(&self.schema, &self.name)
    }

    /// Czy widok używa kolumny `column` (`None` = czegokolwiek) z relacji `(schema, relation)`?
    pub fn uses(&self, schema: &str, relation: &str, column: Option<&str>) -> bool {
        self.deps
            .iter()
            .any(|d| d.schema == schema && d.relation == relation && column.is_none_or(|c| d.columns.iter().any(|x| x == c)))
    }
}

fn encode_view(v: &mut View) -> Vec<u8> {
    let flags = match v.options.check {
        None => 0,
        Some(CheckOption::Local) => CHECK_LOCAL,
        Some(CheckOption::Cascaded) => CHECK_CASCADED,
    } | if v.materialized { MATERIALIZED } else { 0 }
        | if v.options.invoker { SECURITY_INVOKER } else { 0 };
    let mut out = vec![VIEW_VERSION, flags];
    put_str(&mut out, &v.text);
    put_varint(&mut out, v.columns.len() as u64);
    for c in &v.columns {
        put_str(&mut out, &c.name);
        put_type(&mut out, c.data_type);
    }
    put_varint(&mut out, v.deps.len() as u64);
    for d in &v.deps {
        put_str(&mut out, &d.relation);
        put_varint(&mut out, d.columns.len() as u64);
        d.columns.iter().for_each(|c| put_str(&mut out, c));
    }
    put_triggers(&mut out, &v.triggers);
    // wersja 3 (format 25): schematy zależności i funkcji wyzwalaczy
    let dep_schemas: Vec<_> = v.deps.iter().enumerate().filter(|(_, d)| d.schema != DEFAULT_SCHEMA).collect();
    put_varint(&mut out, dep_schemas.len() as u64);
    for (i, d) in dep_schemas {
        put_varint(&mut out, i as u64);
        put_str(&mut out, &d.schema);
    }
    put_trigger_schemas(&mut out, &v.triggers);
    let columns = v.column_comments.iter().enumerate().map(|(i, c)| (ON_COLUMN, i, c));
    let triggers = v.triggers.iter().enumerate().map(|(i, tr)| (ON_TRIGGER, i, &tr.comment));
    put_comments(&mut out, std::iter::once((ON_SELF, 0, &v.comment)).chain(columns).chain(triggers));
    put_oids(&mut out, v.oids());
    // wersja 6 (format 30): wartości domyślne kolumn
    let defaults: Vec<_> = v.defaults.iter().enumerate().filter_map(|(i, d)| Some((i, d.as_ref()?))).collect();
    put_varint(&mut out, defaults.len() as u64);
    for (i, (_, text)) in defaults {
        put_varint(&mut out, i as u64);
        put_str(&mut out, text);
    }
    out
}

pub fn decode_view(schema: &str, name: &str, data: &[u8]) -> Result<View> {
    let corrupt = || Error::Corruption(format!("malformed catalog entry of view \"{name}\""));
    let mut r = Reader(data);
    let version = r.u8()?;
    if !(1..=VIEW_VERSION).contains(&version) {
        return Err(corrupt());
    }
    let flags = r.u8()?;
    let check = match flags & !(MATERIALIZED | SECURITY_INVOKER) {
        0 => None,
        CHECK_LOCAL => Some(CheckOption::Local),
        CHECK_CASCADED => Some(CheckOption::Cascaded),
        _ => return Err(corrupt()),
    };
    let materialized = flags & MATERIALIZED != 0;
    let options = ViewOptions { check, invoker: flags & SECURITY_INVOKER != 0 };
    if materialized && options != ViewOptions::default() {
        return Err(corrupt());
    }
    let text = r.string()?;
    let mut columns = Vec::new();
    for _ in 0..r.len()? {
        let name = r.string()?;
        let data_type = read_type(&mut r).ok_or_else(corrupt)?;
        columns.push(ColumnInfo { name, data_type });
    }
    let mut deps = Vec::new();
    for _ in 0..r.len()? {
        let relation = r.string()?;
        let columns = (0..r.len()?).map(|_| r.string()).collect::<Result<_>>()?;
        deps.push(Dependency { schema: DEFAULT_SCHEMA.to_string(), relation, columns });
    }
    let mut triggers = if version >= 2 { read_triggers(&mut r, columns.len(), true, &corrupt)? } else { Vec::new() };
    if version >= 3 {
        for _ in 0..r.len()? {
            let i = r.len()?;
            let s = r.string()?;
            if s.is_empty() {
                return Err(corrupt());
            }
            deps.get_mut(i).ok_or_else(corrupt)?.schema = s;
        }
        read_trigger_schemas(&mut r, &mut triggers, &corrupt)?;
    }
    let (mut comment, mut column_comments) = (None, vec![None; columns.len()]);
    if version >= 4 {
        read_comments(&mut r, &corrupt, |kind, i, text| {
            let slot = match kind {
                ON_SELF if i == 0 && !materialized => &mut comment,
                ON_COLUMN if !materialized => column_comments.get_mut(i)?,
                ON_TRIGGER => &mut triggers.get_mut(i)?.comment,
                _ => return None,
            };
            Some(std::mem::replace(slot, text))
        })?;
    }
    if columns.is_empty() || materialized && !triggers.is_empty() {
        return Err(corrupt());
    }
    let v = View::new(schema.to_string(), name.to_string(), text, columns, deps, options, materialized).ok_or_else(corrupt)?;
    let mut v = View { triggers, comment, column_comments, ..v };
    if version >= 5 {
        for slot in v.oids() {
            *slot = read_oid(&mut r, &corrupt)?;
        }
    } else {
        v.oid = oid_of_name(&[schema, name]);
        name_trigger_oids(schema, name, &mut v.triggers);
    }
    if version >= 6 {
        for _ in 0..r.len()? {
            let (i, text) = (r.len()?, r.string()?);
            let e = super::parser::parse_expr(&text).map_err(|_| corrupt())?;
            let slot = v.defaults.get_mut(i).filter(|d| d.is_none() && !materialized).ok_or_else(corrupt)?;
            *slot = Some((e, text));
        }
    }
    r.finish()?;
    Ok(v)
}

/// Klucz tabeli, której dotyczy polityka spod klucza `key`; `None` = to nie polityka.
pub(super) fn table_of_policy(key: &[u8]) -> Option<Vec<u8>> {
    let name = std::str::from_utf8(key.strip_prefix(&[POLICY_TAG])?).ok()?;
    PolicyName::of("", name).map(|n| table_key(n.schema, n.table))
}

fn policy_key(name: &str) -> Vec<u8> {
    [&[POLICY_TAG], name.as_bytes()].concat()
}

/// Kolumny zapytania polityki: zawsze te same, więc w pliku ich nie ma.
pub(super) fn policy_columns() -> Vec<ColumnInfo> {
    ["using", "check"].map(|name| ColumnInfo { name: name.into(), data_type: DataType::Boolean }).to_vec()
}

fn encode_policy(v: &View, p: &Policy) -> Vec<u8> {
    let command = PolicyCommand::LIST.iter().position(|c| *c == p.command).unwrap_or_default();
    let flags = [(p.permissive, PERMISSIVE), (p.using, HAS_USING), (p.check, HAS_CHECK)];
    let mut out = vec![POLICY_VERSION, command as u8, flags.iter().filter(|f| f.0).map(|f| f.1).sum()];
    put_varint(&mut out, p.roles.len() as u64);
    p.roles.iter().for_each(|r| out.extend_from_slice(&r.to_le_bytes()));
    put_str(&mut out, &v.text);
    put_varint(&mut out, v.deps.len() as u64);
    for d in &v.deps {
        put_str(&mut out, &d.schema);
        put_str(&mut out, &d.relation);
        put_varint(&mut out, d.columns.len() as u64);
        d.columns.iter().for_each(|c| put_str(&mut out, c));
    }
    put_comment(&mut out, &v.comment);
    out.extend_from_slice(&v.oid.to_le_bytes());
    out
}

pub(super) fn decode_policy(name: &str, data: &[u8]) -> Result<View> {
    let corrupt = || Error::Corruption("malformed catalog entry of a row security policy".into());
    if PolicyName::of("", name).is_none_or(|p| p.schema.is_empty() || p.table.is_empty() || p.policy.is_empty() || p.policy.contains('\0')) {
        return Err(corrupt());
    }
    let mut r = Reader(data);
    let version = r.u8()?;
    if !(1..=POLICY_VERSION).contains(&version) {
        return Err(corrupt());
    }
    let command = *PolicyCommand::LIST.get(usize::from(r.u8()?)).ok_or_else(corrupt)?;
    let flags = r.u8()?;
    let (using, check) = (flags & HAS_USING != 0, flags & HAS_CHECK != 0);
    let bad = match command {
        PolicyCommand::Select | PolicyCommand::Delete => check,
        PolicyCommand::Insert => using,
        PolicyCommand::All | PolicyCommand::Update => false,
    };
    if bad || flags & !(PERMISSIVE | HAS_USING | HAS_CHECK) != 0 {
        return Err(corrupt());
    }
    let mut roles = Vec::new();
    for _ in 0..r.len()? {
        let role = u32::from_le_bytes(r.array()?);
        if roles.contains(&role) {
            return Err(corrupt());
        }
        roles.push(role);
    }
    let text = r.string()?;
    let mut deps = Vec::new();
    for _ in 0..r.len()? {
        let (schema, relation) = (r.string()?, r.string()?);
        let columns = (0..r.len()?).map(|_| r.string()).collect::<Result<_>>()?;
        deps.push(Dependency { schema, relation, columns });
    }
    let comment = read_comment(&mut r)?;
    let oid = if version >= 2 { read_oid(&mut r, &corrupt)? } else { oid_of_name(&[name]) };
    r.finish()?;
    let policy = Policy { command, permissive: flags & PERMISSIVE != 0, roles, using, check };
    let v = View::new(String::new(), name.to_string(), text, policy_columns(), deps, ViewOptions::default(), false).ok_or_else(corrupt)?;
    Ok(View { comment, oid, policy: Some(policy), ..v })
}

fn read_policies(pager: &mut dyn PageRead, prefix: &[u8]) -> Result<Vec<View>> {
    let mut it = Iter::new(Source::Borrowed(pager), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(prefix_end(prefix));
    it.map(|entry| {
        let (k, v) = entry?;
        let bad = || Error::Corruption("invalid row security policy name in the catalog".into());
        let name = std::str::from_utf8(k.strip_prefix(&[POLICY_TAG]).ok_or_else(bad)?).map_err(|_| bad())?;
        decode_policy(name, &v)
    })
    .collect()
}

/// Polityki tabeli, w kolejności nazw.
pub fn load_policies(pager: &mut dyn PageRead, schema: &str, table: &str) -> Result<Vec<View>> {
    read_policies(pager, &policy_key(&PolicyName { schema, table, policy: "" }.join()))
}

pub fn load_all_policies(pager: &mut dyn PageRead) -> Result<Vec<View>> {
    read_policies(pager, &[POLICY_TAG])
}

/// Widoki i polityki: wszystko, co ma zapisane zapytanie. **Kto poprawia zapisane teksty albo szuka zależności, bierze je stąd.**
pub fn load_queries(pager: &mut dyn PageRead) -> Result<Vec<View>> {
    let mut all = load_all_views(&mut *pager)?;
    all.extend(load_all_policies(pager)?);
    Ok(all)
}

/// Przenosi polityki razem z tabelą `[schemat, nazwa]`; ich teksty poprawiono wcześniej jak teksty widoków.
pub fn move_policies<P: PageWrite>(pager: &mut P, from: [&str; 2], to: [&str; 2]) -> Result<()> {
    for mut v in load_policies(&mut *pager, from[0], from[1])? {
        drop_view(pager, &v.schema, &v.name)?;
        let moved = v.policy_name().map(|p| PolicyName { schema: to[0], table: to[1], ..p }.join());
        v.name = moved.unwrap_or_default();
        save_view(pager, &v)?;
    }
    Ok(())
}

/// Klucz widoku albo polityki.
fn query_key(schema: &str, name: &str) -> Vec<u8> {
    if schema.is_empty() { policy_key(name) } else { obj_key(VIEW_TAG, schema, name) }
}

/// Widok albo (przy pustym schemacie) polityka.
pub fn load_view<P: PageRead>(pager: P, schema: &str, name: &str) -> Result<Option<View>> {
    if schema.is_empty() {
        let data = BTree::new(pager, Root::Catalog).get(&policy_key(name))?;
        return data.map(|d| decode_policy(name, &d)).transpose();
    }
    let data = BTree::new(pager, Root::Catalog).get(&obj_key(VIEW_TAG, schema, name))?;
    data.map(|d| decode_view(schema, name, &d)).transpose()
}

/// Wszystkie widoki ze wszystkich schematów.
pub fn load_all_views(pager: &mut dyn PageRead) -> Result<Vec<View>> {
    let prefix = &[VIEW_TAG];
    let mut it = Iter::new(Source::Borrowed(pager), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(prefix_end(prefix));
    it.map(|entry| {
        let (k, v) = entry?;
        let (schema, name) = entry_pair(&k, VIEW_TAG)?;
        decode_view(schema, name, &v)
    })
    .collect()
}

pub fn load_views_in(pager: &mut dyn PageRead, schema: &str) -> Result<Vec<View>> {
    let prefix = schema_prefix(VIEW_TAG, schema);
    let mut it = Iter::new(Source::Borrowed(pager), Root::Catalog, Bound::Included(&prefix), Bound::Unbounded);
    it.set_end(prefix_end(&prefix));
    it.map(|entry| {
        let (k, v) = entry?;
        let (_, name) = entry_pair(&k, VIEW_TAG)?;
        decode_view(schema, name, &v)
    })
    .collect()
}

/// Zapisuje (nowy lub zmieniony) widok albo politykę.
pub fn save_view<P: PageWrite>(pager: &mut P, v: &View) -> Result<()> {
    let mut v = v.clone();
    assign_oids(pager, v.oids())?;
    let data = match &v.policy {
        Some(p) => encode_policy(&v, p),
        None => encode_view(&mut v),
    };
    BTree::new(&mut *pager, Root::Catalog).insert(&query_key(&v.schema, &v.name), &data)?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

pub fn drop_view<P: PageWrite>(pager: &mut P, schema: &str, name: &str) -> Result<()> {
    BTree::new(&mut *pager, Root::Catalog).delete(&query_key(schema, name))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

// ---------------------------------------------------------------- sortowania (COLLATE)

pub fn load_collation<P: PageRead>(pager: P, schema: &str, name: &str) -> Result<Option<CollationDef>> {
    let data = BTree::new(pager, Root::Catalog).get(&obj_key(COLLATION_TAG, schema, name))?;
    data.map(|d| CollationDef::decode(schema, name, &d)).transpose()
}

pub fn load_all_collations(pager: &mut dyn PageRead) -> Result<Vec<CollationDef>> {
    let prefix = &[COLLATION_TAG];
    let mut it = Iter::new(Source::Borrowed(pager), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(prefix_end(prefix));
    it.map(|entry| {
        let (k, v) = entry?;
        let (schema, name) = entry_pair(&k, COLLATION_TAG)?;
        CollationDef::decode(schema, name, &v)
    })
    .collect()
}

pub fn load_collations_in(pager: &mut dyn PageRead, schema: &str) -> Result<Vec<CollationDef>> {
    let prefix = schema_prefix(COLLATION_TAG, schema);
    let mut it = Iter::new(Source::Borrowed(pager), Root::Catalog, Bound::Included(&prefix), Bound::Unbounded);
    it.set_end(prefix_end(&prefix));
    it.map(|entry| {
        let (k, v) = entry?;
        let (_, name) = entry_pair(&k, COLLATION_TAG)?;
        CollationDef::decode(schema, name, &v)
    })
    .collect()
}

pub fn save_collation<P: PageWrite>(pager: &mut P, c: &CollationDef) -> Result<()> {
    let oid = assigned(pager, c.oid)?;
    BTree::new(&mut *pager, Root::Catalog).insert(&obj_key(COLLATION_TAG, &c.schema, &c.name), &c.encode(oid))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

pub fn drop_collation<P: PageWrite>(pager: &mut P, schema: &str, name: &str) -> Result<()> {
    BTree::new(&mut *pager, Root::Catalog).delete(&obj_key(COLLATION_TAG, schema, name))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

/// Rozwiązuje sortowanie w podanym schemacie albo według `search_path` (z niejawnym `pg_catalog`).
pub fn resolve_collation_in<P: PageRead>(mut pager: P, search: &[String], schema: Option<&str>, name: &str) -> Result<Option<NamedCollation>> {
    match schema {
        Some("pg_catalog") => collation::builtin(name),
        Some(s) => {
            if !schema_exists(&mut pager, s)? {
                return Err(sql_err("3F000", format!("schema \"{s}\" does not exist")));
            }
            load_collation(pager, s, name)?.map(|d| d.compile()).transpose()
        }
        None => {
            if let Some(b) = collation::builtin(name)? {
                return Ok(Some(b));
            }
            for s in search {
                if super::temp::skipped(s) {
                    continue;
                }
                if let Some(d) = load_collation(&mut pager, s, name)? {
                    return Ok(Some(d.compile()?));
                }
            }
            Ok(None)
        }
    }
}

// ---------------------------------------------------------------- funkcje

pub(super) fn function_key(f: &Function) -> Vec<u8> {
    let mut key = obj_key(FUNCTION_TAG, &f.schema, f.name());
    key.push(0);
    f.vars.list.iter().for_each(|(_, ty)| put_type(&mut key, *ty));
    key
}

fn encode_function(f: &Function, oid: u32) -> Vec<u8> {
    let volatility = match f.volatility {
        Volatility::Immutable => 0,
        Volatility::Stable => 1,
        Volatility::Volatile => 2,
    };
    let language = match f.language {
        Language::Sql => LANGUAGE_SQL,
        Language::PlPgSql => LANGUAGE_PLPGSQL,
        Language::Internal => LANGUAGE_AGGREGATE,
        Language::Native => LANGUAGE_NATIVE,
    };
    let mut flags = match f.return_type {
        ReturnType::Value(_) => 0,
        ReturnType::Void => RETURNS_VOID,
        ReturnType::Trigger => RETURNS_TRIGGER,
        ReturnType::Procedure => IS_PROCEDURE,
        ReturnType::Record => RETURNS_RECORD,
    };
    flags |= u8::from(f.strict) | if f.set { RETURNS_SET } else { 0 } | if f.row_of.is_some() { ROW_OF } else { 0 } | if f.definer { SECURITY_DEFINER } else { 0 };
    let mut out = vec![FUNCTION_VERSION, language, volatility, flags];
    if let ReturnType::Value(ty) = f.return_type {
        put_type(&mut out, ty);
    }
    if let Some((rschema, relation)) = &f.row_of {
        put_str(&mut out, relation);
        put_str(&mut out, rschema);
    }
    put_varint(&mut out, f.params.len() as u64);
    for p in &f.params {
        let mode = ARG_MODES.iter().position(|m| *m == p.mode).unwrap_or(0) as u8;
        out.push(mode | if p.default.is_some() { ARG_DEFAULT } else { 0 });
        put_str(&mut out, &p.name);
        put_type(&mut out, p.ty);
        if let Some((_, text)) = &p.default {
            put_str(&mut out, text);
        }
    }
    match f.aggregate() {
        Some(d) => put_aggregate(&mut out, d),
        None => put_str(&mut out, &f.body),
    }
    put_comment(&mut out, &f.comment);
    out.extend_from_slice(&oid.to_le_bytes());
    out
}

/// Agregat zamiast treści: typ stanu, flagi (1 = pomija NULL-e, 2 = jest wynik ze stanu, 4 = jest stan początkowy) i teksty.
fn put_aggregate(out: &mut Vec<u8>, d: &Definition) {
    put_type(out, d.state);
    out.push(u8::from(d.strict) | u8::from(d.finish.is_some()) << 1 | u8::from(d.init.is_some()) << 2);
    d.steps().map(|s| &s.text).chain(&d.init).for_each(|t| put_str(out, t));
}

fn read_aggregate(r: &mut Reader) -> Result<Definition> {
    let corrupt = || Error::Corruption("malformed catalog entry of an aggregate".into());
    let state = read_type(r).ok_or_else(corrupt)?;
    let flags = r.u8()?;
    if flags > 7 {
        return Err(corrupt());
    }
    let step = |r: &mut Reader| Step::new(r.string()?).map_err(|e| if e.sqlstate() == "54001" { e } else { corrupt() });
    let transition = step(r)?;
    let finish = if flags & 2 != 0 { Some(step(r)?) } else { None };
    let init = if flags & 4 != 0 { Some(r.string()?) } else { None };
    Ok(Definition { state, transition, strict: flags & 1 != 0, finish, init })
}

pub(super) fn decode_function(key: &[u8], data: &[u8]) -> Result<Function> {
    let corrupt = || Error::Corruption("malformed catalog entry of a function".into());
    let (schema, rest) = split_key(key, FUNCTION_TAG).map_err(|_| corrupt())?;
    let end = rest.iter().position(|b| *b == 0).ok_or_else(corrupt)?;
    let owner = std::str::from_utf8(&rest[..end]).map_err(|_| corrupt())?.to_string();
    let mut r = Reader(data);
    let version = r.u8()?;
    let language = match (version, r.u8()?) {
        (1..=FUNCTION_VERSION, LANGUAGE_SQL) => Language::Sql,
        (1..=FUNCTION_VERSION, LANGUAGE_PLPGSQL) => Language::PlPgSql,
        (3..=FUNCTION_VERSION, LANGUAGE_AGGREGATE) => Language::Internal,
        (4..=FUNCTION_VERSION, LANGUAGE_NATIVE) => Language::Native,
        _ => return Err(corrupt()),
    };
    let volatility = match r.u8()? {
        0 => Volatility::Immutable,
        1 => Volatility::Stable,
        2 => Volatility::Volatile,
        _ => return Err(corrupt()),
    };
    let flags = r.u8()?;
    let kind = flags & (RETURNS_VOID | RETURNS_TRIGGER | IS_PROCEDURE | RETURNS_RECORD);
    if flags & ROW_OF != 0 && kind != RETURNS_RECORD || flags & RETURNS_SET != 0 && !matches!(kind, 0 | RETURNS_RECORD) {
        return Err(corrupt());
    }
    let returns = match kind {
        0 => ReturnType::Value(read_type(&mut r).ok_or_else(corrupt)?),
        RETURNS_VOID => ReturnType::Void,
        RETURNS_TRIGGER => ReturnType::Trigger,
        IS_PROCEDURE => ReturnType::Procedure,
        RETURNS_RECORD => ReturnType::Record,
        _ => return Err(corrupt()),
    };
    let row_of = if flags & ROW_OF != 0 {
        let relation = r.string()?;
        let rschema = if version >= 2 { r.string()? } else { DEFAULT_SCHEMA.to_string() };
        if rschema.is_empty() {
            return Err(corrupt());
        }
        Some((rschema, relation))
    } else {
        None
    };
    let malformed = |e: Error| if e.sqlstate() == "54001" { e } else { corrupt() };
    let mut params = Vec::new();
    for _ in 0..r.len()? {
        let bits = r.u8()?;
        let mode = *ARG_MODES.get(usize::from(bits & !ARG_DEFAULT)).ok_or_else(corrupt)?;
        let (name, ty) = (r.string()?, read_type(&mut r).ok_or_else(corrupt)?);
        let default = if bits & ARG_DEFAULT != 0 { Some(r.string()?) } else { None };
        if (default.is_some() || mode == ArgMode::Variadic) && !mode.is_input() || mode == ArgMode::Variadic && !ty.is_array() {
            return Err(corrupt());
        }
        params.push(Param::new(name, ty, mode, default).map_err(malformed)?);
    }
    if language == Language::Internal {
        let ReturnType::Value(returns) = returns else { return Err(corrupt()) };
        let plain = params.iter().all(|p| matches!(p.mode, ArgMode::In | ArgMode::Variadic) && p.default.is_none());
        let def = read_aggregate(&mut r)?;
        let comment = read_comment(&mut r)?;
        let oid = if version >= 4 { Some(read_oid(&mut r, &corrupt)?) } else { None };
        if flags != 0 || volatility != Volatility::Volatile || !plain || schema.is_empty() || owner.is_empty() || !r.0.is_empty() {
            return Err(corrupt());
        }
        let mut f = Function::new_aggregate(schema.to_string(), owner, params, returns, def);
        f.comment = comment;
        f.oid = oid.unwrap_or_else(|| oid_of_name(&[schema, &f.signature()]));
        return if function_key(&f) == key { Ok(f) } else { Err(corrupt()) };
    }
    let body = r.string()?;
    let comment = if version >= 3 { read_comment(&mut r)? } else { None };
    let oid = if version >= 4 { Some(read_oid(&mut r, &corrupt)?) } else { None };
    let outputs: Vec<&Param> = params.iter().filter(|p| p.mode.is_output()).collect();
    let fits = match returns {
        // resztę sprawdza `Def::fits`; kolumny funkcji rozszerzenia bez parametrów `OUT` podaje dopiero zapytanie
        ReturnType::Record if language == Language::Native => true,
        ReturnType::Record => (outputs.len() > 1) != row_of.is_some(),
        ReturnType::Value(ty) => outputs.is_empty() || (outputs.len() == 1 && outputs[0].ty == ty),
        ReturnType::Procedure => true,
        _ => outputs.is_empty(),
    };
    if schema.is_empty() || owner.is_empty() || !r.0.is_empty() || !fits {
        return Err(corrupt());
    }
    let head = Header { schema: schema.to_string(), name: owner, params, returns, set: flags & RETURNS_SET != 0, row_of };
    let mut f = Function::new(head, volatility, flags & 1 != 0, language, body).map_err(malformed)?;
    f.comment = comment;
    f.oid = oid.unwrap_or_else(|| oid_of_name(&[schema, &f.signature()]));
    f.definer = flags & SECURITY_DEFINER != 0;
    if function_key(&f) != key || f.native().is_some_and(|d| !d.fits(&f)) {
        return Err(corrupt());
    }
    Ok(f)
}

/// Pola wiersza (nazwa, typ) i numer typu złożonego, jeśli to on.
pub type RowShape = (Vec<(String, DataType)>, Option<u32>);

/// Kolumny tabeli albo widoku (nazwa i typ); `None`, gdy nie ma takiej relacji.
pub fn row_shape(pager: &mut dyn PageRead, schema: &str, name: &str) -> Result<Option<RowShape>> {
    // bez wyrażeń indeksów: mogą wołać funkcję, dla której właśnie czytamy kolumny
    if let Some(data) = BTree::new(&mut *pager, Root::Catalog).get(&obj_key(TABLE_TAG, schema, name))? {
        let t = decode_table_in(schema, name, &data, Some(&CatalogCollations::with_schema(pager, schema)))?;
        return Ok(Some((t.columns.into_iter().map(|c| (c.name, c.ty)).collect(), None)));
    }
    if let Some(UserType::Composite(def)) = load_type(&mut *pager, schema, name)? {
        return Ok(Some((def.columns(), Some(def.id))));
    }
    Ok(load_view(pager, schema, name)?.map(|v| (v.columns.into_iter().map(|c| (c.name, c.data_type)).collect(), None)))
}

fn read_functions(pager: &mut dyn PageRead, prefix: &[u8]) -> Result<Vec<Function>> {
    let mut it = Iter::new(Source::Borrowed(&mut *pager), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(prefix_end(prefix));
    let mut list = it
        .map(|entry| {
            let (k, v) = entry?;
            decode_function(&k, &v)
        })
        .collect::<Result<Vec<_>>>()?;
    for f in &mut list {
        if let Some((rschema, relation)) = &f.row_of {
            let missing = || Error::Corruption(format!("function \"{}\" returns rows of a missing table \"{rschema}.{relation}\"", f.name()));
            let (columns, id) = row_shape(pager, rschema, relation)?.ok_or_else(missing)?;
            f.set_row(columns, id);
        }
    }
    Ok(list)
}

/// Wszystkie warianty funkcji o tej nazwie w podanym schemacie.
pub fn load_functions(pager: &mut dyn PageRead, schema: &str, name: &str) -> Result<Vec<Function>> {
    let mut prefix = obj_key(FUNCTION_TAG, schema, name);
    prefix.push(0);
    read_functions(pager, &prefix)
}

pub fn load_functions_in(pager: &mut dyn PageRead, schema: &str) -> Result<Vec<Function>> {
    read_functions(pager, &schema_prefix(FUNCTION_TAG, schema))
}

pub fn load_all_functions(pager: &mut dyn PageRead) -> Result<Vec<Function>> {
    read_functions(pager, &[FUNCTION_TAG])
}

pub fn save_function<P: PageWrite>(pager: &mut P, f: &Function) -> Result<()> {
    let oid = assigned(pager, f.oid)?;
    BTree::new(&mut *pager, Root::Catalog).insert(&function_key(f), &encode_function(f, oid))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

pub fn drop_function<P: PageWrite>(pager: &mut P, f: &Function) -> Result<()> {
    BTree::new(&mut *pager, Root::Catalog).delete(&function_key(f))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

// ---------------------------------------------------------------- typy użytkownika (ENUM)

pub(super) fn type_id_key(id: u32) -> [u8; 5] {
    let mut k = [0u8; 5];
    k[0] = TYPE_ID_TAG;
    k[1..].copy_from_slice(&id.to_be_bytes());
    k
}

fn encode_enum(def: &EnumDef, oid: u32) -> Vec<u8> {
    let mut out = vec![ENUM_VERSION, TYPE_KIND_ENUM];
    out.extend_from_slice(&def.id.to_le_bytes());
    out.extend_from_slice(&def.next_label_id.to_le_bytes());
    put_varint(&mut out, def.labels.len() as u64);
    for l in &def.labels {
        out.extend_from_slice(&l.label_id.to_le_bytes());
        out.extend_from_slice(&l.sort_order.to_le_bytes());
        put_str(&mut out, &l.label);
    }
    put_comment(&mut out, &def.comment);
    out.extend_from_slice(&oid.to_le_bytes());
    out
}

pub(super) fn decode_enum(schema: &str, name: &str, data: &[u8]) -> Result<EnumDef> {
    let corrupt = || Error::Corruption(format!("malformed catalog entry of type \"{name}\""));
    let mut r = Reader(data);
    let version = r.u8()?;
    let kind = r.u8()?;
    if !(1..=ENUM_VERSION).contains(&version) || kind != TYPE_KIND_ENUM {
        return Err(corrupt());
    }
    let id = u32::from_le_bytes(r.array()?);
    if id == 0 {
        return Err(corrupt());
    }
    let next_label_id = u32::from_le_bytes(r.array()?);
    let count = r.len()?;
    let mut labels = Vec::with_capacity(count.min(r.0.len()));
    for _ in 0..count {
        let label_id = u32::from_le_bytes(r.array()?);
        let sort_order = f32::from_le_bytes(r.array()?);
        if !sort_order.is_finite() {
            return Err(corrupt());
        }
        let label = r.string()?;
        labels.push(Arc::new(EnumLabel { type_id: id, label_id, sort_order, label }));
    }
    let comment = if version >= 2 { read_comment(&mut r)? } else { None };
    let oid = if version >= 3 { read_oid(&mut r, &corrupt)? } else { oid_of_name(&[schema, name]) };
    r.finish()?;
    labels.sort_by(|a, b| a.sort_order.total_cmp(&b.sort_order));
    Ok(EnumDef { id, schema: schema.to_string(), name: name.to_string(), next_label_id, labels, comment, oid })
}

pub fn alloc_type_id<P: PageWrite>(pager: &mut P, objects: &Objects) -> Result<u32> {
    new_id(pager, objects)
}

pub fn save_enum<P: PageWrite>(pager: &mut P, def: &EnumDef) -> Result<()> {
    let oid = assigned(pager, def.oid)?;
    save_type(pager, &def.schema, &def.name, def.id, &encode_enum(def, oid))
}

pub fn drop_enum<P: PageWrite>(pager: &mut P, def: &EnumDef) -> Result<()> {
    let mut cat = BTree::new(&mut *pager, Root::Catalog);
    cat.delete(&obj_key(TYPE_TAG, &def.schema, &def.name))?;
    cat.delete(&type_id_key(def.id))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

pub fn move_enum<P: PageWrite>(pager: &mut P, old: &EnumDef, new_schema: &str, new_name: &str) -> Result<EnumDef> {
    let moved = EnumDef { schema: new_schema.to_string(), name: new_name.to_string(), ..old.clone() };
    BTree::new(&mut *pager, Root::Catalog).delete(&obj_key(TYPE_TAG, &old.schema, &old.name))?;
    save_enum(pager, &moved)?;
    privileges::moved(pager, &type_key(&old.schema, &old.name), &type_key(new_schema, new_name))?;
    Ok(moved)
}

fn encode_domain(def: &mut DomainDef) -> Vec<u8> {
    let mut out = vec![DOMAIN_VERSION, TYPE_KIND_DOMAIN];
    out.extend_from_slice(&def.id.to_le_bytes());
    put_type(&mut out, def.base_type);
    let mut flags = 0u8;
    if def.not_null {
        flags |= DOMAIN_NOT_NULL;
    }
    if def.default.is_some() {
        flags |= DOMAIN_DEFAULT;
    }
    if def.collation_name.is_some() {
        flags |= DOMAIN_COLLATION;
    }
    out.push(flags);
    if let Some(d) = &def.default {
        put_str(&mut out, d);
    }
    if let (Some(cs), Some(cn)) = (&def.collation_schema, &def.collation_name) {
        put_str(&mut out, cs);
        put_str(&mut out, cn);
    }
    put_varint(&mut out, def.checks.len() as u64);
    for chk in &def.checks {
        out.push(if chk.validated { 0 } else { DOMAIN_CHECK_NOT_VALID });
        put_str(&mut out, &chk.name);
        put_str(&mut out, &chk.expr);
    }
    let checks = def.checks.iter().enumerate().map(|(i, c)| (ON_CHECK, i, &c.comment));
    put_comments(&mut out, std::iter::once((ON_SELF, 0, &def.comment)).chain(checks));
    put_oids(&mut out, def.oids());
    out
}

pub(super) fn decode_domain_raw(schema: &str, name: &str, data: &[u8]) -> Result<DomainDef> {
    let corrupt = || Error::Corruption(format!("malformed catalog entry of domain \"{name}\""));
    let mut r = Reader(data);
    let version = r.u8()?;
    let kind = r.u8()?;
    if !(1..=DOMAIN_VERSION).contains(&version) || kind != TYPE_KIND_DOMAIN {
        return Err(corrupt());
    }
    let id = u32::from_le_bytes(r.array()?);
    if id == 0 {
        return Err(corrupt());
    }
    let base_type = read_type(&mut r).ok_or_else(corrupt)?;
    let flags = r.u8()?;
    if flags & !(DOMAIN_NOT_NULL | DOMAIN_DEFAULT | DOMAIN_COLLATION) != 0 {
        return Err(corrupt());
    }
    let not_null = flags & DOMAIN_NOT_NULL != 0;
    let default = (flags & DOMAIN_DEFAULT != 0).then(|| r.string()).transpose()?;
    let (collation_schema, collation_name) = if flags & DOMAIN_COLLATION != 0 {
        (Some(r.string()?), Some(r.string()?))
    } else {
        (None, None)
    };
    let count = r.len()?;
    let mut checks = Vec::with_capacity(count.min(r.0.len()));
    for _ in 0..count {
        let cf = r.u8()?;
        if cf & !DOMAIN_CHECK_NOT_VALID != 0 {
            return Err(corrupt());
        }
        let cname = r.string()?;
        let expr = r.string()?;
        checks.push(DomainCheck { name: cname, expr, validated: cf & DOMAIN_CHECK_NOT_VALID == 0, comment: None, oid: 0 });
    }
    let mut comment = None;
    if version >= 2 {
        read_comments(&mut r, &corrupt, |kind, i, text| {
            let slot = match kind {
                ON_SELF if i == 0 => &mut comment,
                ON_CHECK => &mut checks.get_mut(i)?.comment,
                _ => return None,
            };
            Some(std::mem::replace(slot, text))
        })?;
    }
    let mut def = DomainDef {
        id,
        schema: schema.to_string(),
        name: name.to_string(),
        base_type,
        root_type: base_type,
        collation_schema,
        collation_name,
        collation: Collation::default(),
        not_null,
        default,
        checks,
        comment,
        oid: 0,
    };
    if version >= 3 {
        for slot in def.oids() {
            *slot = read_oid(&mut r, &corrupt)?;
        }
    } else {
        def.oid = oid_of_name(&[schema, name]);
        def.checks.iter_mut().for_each(|c| c.oid = oid_of_name(&[schema, name, &c.name]));
    }
    r.finish()?;
    Ok(def)
}

fn load_collation_for_domain<P: PageRead + ?Sized>(pager: &mut P, def: &mut DomainDef) -> Result<()> {
    let (Some(cs), Some(cn)) = (&def.collation_schema, &def.collation_name) else {
        def.collation = Collation::default();
        return Ok(());
    };
    let c = if cs == "pg_catalog" {
        collation::builtin(cn)?
    } else {
        load_collation(&mut *pager, cs, cn)?.map(|d| d.compile()).transpose()?
    };
    def.collation = c
        .ok_or_else(|| Error::Corruption(format!("domain \"{}\" references missing collation \"{cs}.{cn}\"", def.name)))?
        .collation;
    Ok(())
}

fn resolve_domains_in_list<P: PageRead + ?Sized>(pager: &mut P, domains: &mut [DomainDef]) -> Result<()> {
    let base_map: HashMap<u32, DataType> = domains.iter().map(|d| (d.id, d.base_type)).collect();
    for d in domains.iter_mut() {
        let mut cur = d.base_type;
        let mut depth = 0;
        while let DataType::Domain(pid) = cur {
            depth += 1;
            if depth > MAX_DOMAIN_DEPTH {
                return Err(Error::Corruption(format!("domain \"{}\" exceeds maximum nesting depth", d.name)));
            }
            cur = *base_map
                .get(&pid)
                .ok_or_else(|| Error::Corruption(format!("domain \"{}\" references missing domain id {pid}", d.name)))?;
        }
        d.root_type = cur;
        load_collation_for_domain(pager, d)?;
    }
    Ok(())
}

fn load_raw_domain_by_id<P: PageRead>(mut pager: P, id: u32) -> Result<Option<DomainDef>> {
    let Some(target) = BTree::new(&mut pager, Root::Catalog).get(&type_id_key(id))? else {
        return Ok(None);
    };
    let sep = target.iter().position(|&b| b == 0).ok_or_else(|| Error::Corruption("invalid type index entry".into()))?;
    let schema = std::str::from_utf8(&target[..sep]).map_err(|_| Error::Corruption("invalid type schema name".into()))?;
    let name = std::str::from_utf8(&target[sep + 1..]).map_err(|_| Error::Corruption("invalid type name".into()))?;
    let Some(data) = BTree::new(pager, Root::Catalog).get(&obj_key(TYPE_TAG, schema, name))? else {
        return Ok(None);
    };
    if data.get(1) != Some(&TYPE_KIND_DOMAIN) {
        return Ok(None);
    }
    decode_domain_raw(schema, name, &data).map(Some)
}

fn resolve_single_domain<P: PageRead + ?Sized>(pager: &mut P, mut def: DomainDef) -> Result<DomainDef> {
    let mut cur = def.base_type;
    let mut depth = 0;
    while let DataType::Domain(pid) = cur {
        depth += 1;
        if depth > MAX_DOMAIN_DEPTH {
            return Err(Error::Corruption(format!("domain \"{}\" exceeds maximum nesting depth", def.name)));
        }
        let parent = load_raw_domain_by_id(&mut *pager, pid)?
            .ok_or_else(|| Error::Corruption(format!("domain \"{}\" references missing domain id {pid}", def.name)))?;
        cur = parent.base_type;
    }
    def.root_type = cur;
    load_collation_for_domain(pager, &mut def)?;
    Ok(def)
}

pub fn save_domain<P: PageWrite>(pager: &mut P, def: &DomainDef) -> Result<()> {
    let mut def = def.clone();
    assign_oids(pager, def.oids())?;
    let data = encode_domain(&mut def);
    save_type(pager, &def.schema, &def.name, def.id, &data)
}

pub fn drop_domain<P: PageWrite>(pager: &mut P, def: &DomainDef) -> Result<()> {
    let mut cat = BTree::new(&mut *pager, Root::Catalog);
    cat.delete(&obj_key(TYPE_TAG, &def.schema, &def.name))?;
    cat.delete(&type_id_key(def.id))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

pub fn move_domain<P: PageWrite>(pager: &mut P, old: &DomainDef, new_schema: &str, new_name: &str) -> Result<DomainDef> {
    let moved = DomainDef { schema: new_schema.to_string(), name: new_name.to_string(), ..old.clone() };
    BTree::new(&mut *pager, Root::Catalog).delete(&obj_key(TYPE_TAG, &old.schema, &old.name))?;
    save_domain(pager, &moved)?;
    privileges::moved(pager, &type_key(&old.schema, &old.name), &type_key(new_schema, new_name))?;
    Ok(moved)
}

/// Wspólny zapis definicji typu: wpis pod nazwą i odwrotny indeks po numerze.
fn save_type<P: PageWrite>(pager: &mut P, schema: &str, name: &str, id: u32, data: &[u8]) -> Result<()> {
    let mut cat = BTree::new(&mut *pager, Root::Catalog);
    cat.insert(&obj_key(TYPE_TAG, schema, name), data)?;
    cat.insert(&type_id_key(id), &[schema.as_bytes(), &[0], name.as_bytes()].concat())?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

/// `[wersja][rodzaj 3][id u32][następny numer varint][liczba atrybutów varint]`, na atrybut `[numer varint][nazwa][typ]
/// [0 albo 1 + schemat i nazwa sortowania]`, na końcu komentarze.
fn encode_composite(def: &CompositeDef, oid: u32) -> Vec<u8> {
    let mut out = vec![COMPOSITE_VERSION, TYPE_KIND_COMPOSITE];
    out.extend_from_slice(&def.id.to_le_bytes());
    put_varint(&mut out, def.next_number.into());
    put_varint(&mut out, def.attributes.len() as u64);
    for a in &def.attributes {
        put_varint(&mut out, a.number.into());
        put_str(&mut out, &a.name);
        put_type(&mut out, a.ty);
        match (&a.collation_schema, &a.collation_name) {
            (Some(s), Some(n)) => {
                out.push(1);
                put_str(&mut out, s);
                put_str(&mut out, n);
            }
            _ => out.push(0),
        }
    }
    let attributes = def.attributes.iter().enumerate().map(|(i, a)| (ON_COLUMN, i, &a.comment));
    put_comments(&mut out, std::iter::once((ON_SELF, 0, &def.comment)).chain(attributes));
    out.extend_from_slice(&oid.to_le_bytes());
    out
}

pub(super) fn decode_composite(schema: &str, name: &str, data: &[u8]) -> Result<CompositeDef> {
    let corrupt = || Error::Corruption(format!("malformed catalog entry of type \"{name}\""));
    let mut r = Reader(data);
    let version = r.u8()?;
    if !(1..=COMPOSITE_VERSION).contains(&version) || r.u8()? != TYPE_KIND_COMPOSITE {
        return Err(corrupt());
    }
    let id = u32::from_le_bytes(r.array()?);
    let next_number = u32::try_from(r.varint()?).map_err(|_| corrupt())?;
    let count = r.len()?;
    if id == 0 || count > composite::MAX_ATTRIBUTES {
        return Err(corrupt());
    }
    let mut attributes: Vec<Attribute> = Vec::with_capacity(count.min(r.0.len()));
    for _ in 0..count {
        let number = u32::try_from(r.varint()?).map_err(|_| corrupt())?;
        let name = r.string()?;
        let ty = read_type(&mut r).ok_or_else(corrupt)?;
        let (collation_schema, collation_name) = if r.bool()? { (Some(r.string()?), Some(r.string()?)) } else { (None, None) };
        if number == 0 || number >= next_number || attributes.iter().any(|a| a.number == number || a.name == name) {
            return Err(corrupt());
        }
        attributes.push(Attribute { number, name, ty, collation_schema, collation_name, collation: Collation::default(), comment: None });
    }
    let mut comment = None;
    read_comments(&mut r, &corrupt, |kind, i, text| {
        let slot = match kind {
            ON_SELF if i == 0 => &mut comment,
            ON_COLUMN => &mut attributes.get_mut(i)?.comment,
            _ => return None,
        };
        Some(std::mem::replace(slot, text))
    })?;
    let oid = if version >= 2 { read_oid(&mut r, &corrupt)? } else { oid_of_name(&[schema, name]) };
    r.finish()?;
    Ok(CompositeDef { id, schema: schema.to_string(), name: name.to_string(), attributes, next_number, comment, oid })
}

fn load_attribute_collations<P: PageRead + ?Sized>(pager: &mut P, def: &mut CompositeDef) -> Result<()> {
    for a in &mut def.attributes {
        let (Some(cs), Some(cn)) = (&a.collation_schema, &a.collation_name) else { continue };
        let found = match cs.as_str() {
            "pg_catalog" => collation::builtin(cn)?,
            _ => load_collation(&mut *pager, cs, cn)?.map(|d| d.compile()).transpose()?,
        };
        let missing = || Error::Corruption(format!("type \"{}\" references missing collation \"{cs}.{cn}\"", def.name));
        a.collation = found.ok_or_else(missing)?.collation;
    }
    Ok(())
}

pub fn save_composite<P: PageWrite>(pager: &mut P, def: &CompositeDef) -> Result<()> {
    let oid = assigned(pager, def.oid)?;
    save_type(pager, &def.schema, &def.name, def.id, &encode_composite(def, oid))
}

pub fn drop_composite<P: PageWrite>(pager: &mut P, def: &CompositeDef) -> Result<()> {
    let mut cat = BTree::new(&mut *pager, Root::Catalog);
    cat.delete(&obj_key(TYPE_TAG, &def.schema, &def.name))?;
    cat.delete(&type_id_key(def.id))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

pub fn move_composite<P: PageWrite>(pager: &mut P, old: &CompositeDef, schema: &str, name: &str) -> Result<()> {
    drop_composite(pager, old)?;
    save_composite(pager, &CompositeDef { schema: schema.to_string(), name: name.to_string(), ..old.clone() })?;
    privileges::moved(pager, &type_key(&old.schema, &old.name), &type_key(schema, name))
}

/// `[wersja][rodzaj 4][id u32][typ końców][0 albo 1 + schemat i nazwa sortowania][schemat i nazwa wielozakresu][komentarze: zakresu, wielozakresu]
/// [numery: zakresu, wielozakresu]`. Wpis wielozakresu: `[wersja][rodzaj 5][id u32]`.
fn encode_range(def: &mut RangeDef) -> Vec<u8> {
    let mut out = vec![RANGE_VERSION, TYPE_KIND_RANGE];
    out.extend_from_slice(&def.id.to_le_bytes());
    put_type(&mut out, def.subtype);
    match (&def.collation_schema, &def.collation_name) {
        (Some(s), Some(n)) => {
            out.push(1);
            put_str(&mut out, s);
            put_str(&mut out, n);
        }
        _ => out.push(0),
    }
    put_str(&mut out, &def.multi_schema);
    put_str(&mut out, &def.multi_name);
    put_comment(&mut out, &def.comment);
    put_comment(&mut out, &def.multi_comment);
    put_oids(&mut out, def.oids());
    out
}

pub(super) fn decode_range<P: PageRead + ?Sized>(pager: &mut P, schema: &str, name: &str, data: &[u8]) -> Result<RangeDef> {
    let corrupt = || Error::Corruption(format!("malformed catalog entry of type \"{name}\""));
    let mut r = Reader(data);
    if r.u8()? != RANGE_VERSION || r.u8()? != TYPE_KIND_RANGE {
        return Err(corrupt());
    }
    let id = u32::from_le_bytes(r.array()?);
    let subtype = read_type(&mut r).filter(|t| id != 0 && *t == t.general()).ok_or_else(corrupt)?;
    let (collation_schema, collation_name) = if r.bool()? { (Some(r.string()?), Some(r.string()?)) } else { (None, None) };
    let collation = match (&collation_schema, &collation_name) {
        (Some(s), Some(n)) => {
            let found = if s == "pg_catalog" { collation::builtin(n)? } else { load_collation(&mut *pager, s, n)?.map(|d| d.compile()).transpose()? };
            found.ok_or_else(|| Error::Corruption(format!("type \"{name}\" references missing collation \"{s}.{n}\"")))?.collation
        }
        _ => Collation::default(),
    };
    let (multi_schema, multi_name) = (r.string()?, r.string()?);
    let (comment, multi_comment) = (read_comment(&mut r)?, read_comment(&mut r)?);
    let (oid, multi_oid) = (read_oid(&mut r, &corrupt)?, read_oid(&mut r, &corrupt)?);
    r.finish()?;
    Ok(RangeDef {
        id, schema: schema.into(), name: name.into(), subtype, collation_schema, collation_name, collation, multi_schema, multi_name, comment, multi_comment, oid, multi_oid,
    })
}

/// Zakres, do którego należy wpis wielozakresu.
fn range_of_multi<P: PageRead>(mut pager: P, schema: &str, name: &str, data: &[u8]) -> Result<RangeDef> {
    let corrupt = || Error::Corruption(format!("malformed catalog entry of type \"{name}\""));
    let mut r = Reader(data);
    if r.u8()? != RANGE_VERSION || r.u8()? != TYPE_KIND_MULTIRANGE {
        return Err(corrupt());
    }
    let id = u32::from_le_bytes(r.array()?);
    r.finish()?;
    let target = BTree::new(&mut pager, Root::Catalog).get(&type_id_key(id))?.ok_or_else(corrupt)?;
    let target = std::str::from_utf8(&target).map_err(|_| corrupt())?;
    let (range_schema, range_name) = target.split_once('\0').ok_or_else(corrupt)?;
    let data = BTree::new(&mut pager, Root::Catalog).get(&obj_key(TYPE_TAG, range_schema, range_name))?.ok_or_else(corrupt)?;
    let def = decode_range(&mut pager, range_schema, range_name, &data)?;
    if def.id != id || def.multi_schema != schema || def.multi_name != name {
        return Err(corrupt());
    }
    Ok(def)
}

/// Zapisuje zakres razem z wpisem jego wielozakresu.
pub fn save_range<P: PageWrite>(pager: &mut P, def: &RangeDef) -> Result<()> {
    let mut def = def.clone();
    assign_oids(pager, def.oids())?;
    let data = encode_range(&mut def);
    save_type(pager, &def.schema, &def.name, def.id, &data)?;
    let multi = [&[RANGE_VERSION, TYPE_KIND_MULTIRANGE][..], &def.id.to_le_bytes()].concat();
    BTree::new(&mut *pager, Root::Catalog).insert(&obj_key(TYPE_TAG, &def.multi_schema, &def.multi_name), &multi)
}

/// Klucz zakresu, gdy wpis należy do wielozakresu (ma właściciela i los swojego zakresu).
pub(super) fn range_of_entry(p: &mut dyn PageRead, key: &[u8], value: &[u8]) -> Result<Option<Vec<u8>>> {
    if key.first() != Some(&TYPE_TAG) || value.get(1) != Some(&TYPE_KIND_MULTIRANGE) {
        return Ok(None);
    }
    let id = value.get(2..6).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    let id = id.ok_or_else(|| Error::Corruption("malformed catalog entry of a multirange type".into()))?;
    let target = BTree::new(p, Root::Catalog).get(&type_id_key(id))?;
    Ok(target.map(|t| [&[TYPE_TAG][..], &t].concat()))
}

pub fn drop_range<P: PageWrite>(pager: &mut P, def: &RangeDef) -> Result<()> {
    let mut cat = BTree::new(&mut *pager, Root::Catalog);
    cat.delete(&obj_key(TYPE_TAG, &def.schema, &def.name))?;
    cat.delete(&obj_key(TYPE_TAG, &def.multi_schema, &def.multi_name))?;
    cat.delete(&type_id_key(def.id))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

/// Zmienia nazwę albo schemat zakresu (`multi` = jego wielozakresu).
pub fn move_range<P: PageWrite>(pager: &mut P, old: &RangeDef, multi: bool, schema: &str, name: &str) -> Result<()> {
    drop_range(pager, old)?;
    if multi {
        return save_range(pager, &RangeDef { multi_schema: schema.into(), multi_name: name.into(), ..old.clone() });
    }
    save_range(pager, &RangeDef { schema: schema.into(), name: name.into(), ..old.clone() })?;
    privileges::moved(pager, &type_key(&old.schema, &old.name), &type_key(schema, name))
}

/// `[wersja][rodzaj 6][który typ u8][komentarz][oid u32]`.
pub(super) fn decode_base(schema: &str, name: &str, data: &[u8]) -> Result<BaseDef> {
    let corrupt = || Error::Corruption(format!("malformed catalog entry of type \"{name}\""));
    let mut r = Reader(data);
    if r.u8()? != BASE_VERSION || r.u8()? != TYPE_KIND_BASE {
        return Err(corrupt());
    }
    let kind = BaseKind::from_code(r.u8()?.into()).filter(|k| k.name() == name).ok_or_else(corrupt)?;
    let comment = read_comment(&mut r)?;
    let oid = read_oid(&mut r, &corrupt)?;
    r.finish()?;
    Ok(BaseDef { kind, schema: schema.into(), comment, oid })
}

pub fn save_base<P: PageWrite>(pager: &mut P, def: &BaseDef) -> Result<()> {
    let mut out = vec![BASE_VERSION, TYPE_KIND_BASE, def.kind.code()];
    put_comment(&mut out, &def.comment);
    out.extend_from_slice(&assigned(pager, def.oid)?.to_le_bytes());
    BTree::new(&mut *pager, Root::Catalog).insert(&obj_key(TYPE_TAG, &def.schema, def.kind.name()), &out)?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

pub fn drop_base<P: PageWrite>(pager: &mut P, def: &BaseDef) -> Result<()> {
    BTree::new(&mut *pager, Root::Catalog).delete(&obj_key(TYPE_TAG, &def.schema, def.kind.name()))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

/// Przenosi typ do innego schematu.
pub fn move_base<P: PageWrite>(pager: &mut P, old: &BaseDef, schema: &str) -> Result<()> {
    drop_base(pager, old)?;
    save_base(pager, &BaseDef { schema: schema.into(), ..old.clone() })?;
    privileges::moved(pager, &type_key(&old.schema, old.kind.name()), &type_key(schema, old.kind.name()))
}

pub fn load_type<P: PageRead>(mut pager: P, schema: &str, name: &str) -> Result<Option<UserType>> {
    let Some(data) = BTree::new(&mut pager, Root::Catalog).get(&obj_key(TYPE_TAG, schema, name))? else {
        return Ok(None);
    };
    match data.get(1) {
        Some(&TYPE_KIND_ENUM) => Ok(Some(UserType::Enum(Arc::new(decode_enum(schema, name, &data)?)))),
        Some(&TYPE_KIND_DOMAIN) => {
            let raw = decode_domain_raw(schema, name, &data)?;
            Ok(Some(UserType::Domain(Arc::new(resolve_single_domain(&mut pager, raw)?))))
        }
        Some(&TYPE_KIND_COMPOSITE) => {
            let mut def = decode_composite(schema, name, &data)?;
            load_attribute_collations(&mut pager, &mut def)?;
            Ok(Some(UserType::Composite(Arc::new(def))))
        }
        Some(&TYPE_KIND_RANGE) => Ok(Some(UserType::Range(Arc::new(decode_range(&mut pager, schema, name, &data)?)))),
        Some(&TYPE_KIND_BASE) => Ok(Some(UserType::Base(Arc::new(decode_base(schema, name, &data)?)))),
        Some(&TYPE_KIND_MULTIRANGE) => Ok(Some(UserType::Multirange(Arc::new(range_of_multi(&mut pager, schema, name, &data)?)))),
        _ => Err(Error::Corruption(format!("malformed catalog entry of type \"{name}\""))),
    }
}

pub fn load_enum<P: PageRead>(pager: P, schema: &str, name: &str) -> Result<Option<EnumDef>> {
    let data = BTree::new(pager, Root::Catalog).get(&obj_key(TYPE_TAG, schema, name))?;
    match data {
        Some(d) if d.get(1) == Some(&TYPE_KIND_ENUM) => decode_enum(schema, name, &d).map(Some),
        Some(d) if matches!(d.get(1), Some(&TYPE_KIND_DOMAIN | &TYPE_KIND_COMPOSITE | &TYPE_KIND_RANGE | &TYPE_KIND_MULTIRANGE | &TYPE_KIND_BASE)) => Ok(None),
        Some(_) => Err(Error::Corruption(format!("malformed catalog entry of type \"{name}\""))),
        None => Ok(None),
    }
}

pub fn load_enum_by_id<P: PageRead>(mut pager: P, id: u32) -> Result<Option<EnumDef>> {
    let Some(target) = BTree::new(&mut pager, Root::Catalog).get(&type_id_key(id))? else {
        return Ok(None);
    };
    let sep = target.iter().position(|&b| b == 0).ok_or_else(|| Error::Corruption("invalid type index entry".into()))?;
    let schema = std::str::from_utf8(&target[..sep]).map_err(|_| Error::Corruption("invalid type schema name".into()))?;
    let name = std::str::from_utf8(&target[sep + 1..]).map_err(|_| Error::Corruption("invalid type name".into()))?;
    load_enum(pager, schema, name)
}

/// Wszystkie wpisy odwrotnego indeksu typów `[11]`: `(id, schemat, nazwa)`.
pub fn load_all_type_ids(pager: &mut dyn PageRead) -> Result<Vec<(u32, String, String)>> {
    let prefix = &[TYPE_ID_TAG];
    let mut it = Iter::new(Source::Borrowed(pager), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(prefix_end(prefix));
    it.map(|entry| {
        let (k, v) = entry?;
        if k.len() != 5 || k[0] != TYPE_ID_TAG {
            return Err(Error::Corruption("invalid type id key in the catalog".into()));
        }
        let id = u32::from_be_bytes([k[1], k[2], k[3], k[4]]);
        let sep = v.iter().position(|&b| b == 0).ok_or_else(|| Error::Corruption("invalid type index entry".into()))?;
        let schema = std::str::from_utf8(&v[..sep]).map_err(|_| Error::Corruption("invalid type schema name".into()))?;
        let name = std::str::from_utf8(&v[sep + 1..]).map_err(|_| Error::Corruption("invalid type name".into()))?;
        Ok((id, schema.to_string(), name.to_string()))
    })
    .collect()
}

pub fn load_types_in(pager: &mut dyn PageRead, schema: &str) -> Result<Types> {
    let prefix = schema_prefix(TYPE_TAG, schema);
    let entries: Vec<(Vec<u8>, Vec<u8>)> = {
        let mut it = Iter::new(Source::Borrowed(&mut *pager), Root::Catalog, Bound::Included(&prefix), Bound::Unbounded);
        it.set_end(prefix_end(&prefix));
        it.collect::<Result<Vec<_>>>()?
    };
    let mut enums = Vec::new();
    let mut domains = Vec::new();
    let mut composites = Vec::new();
    let (mut ranges, mut bases) = (Vec::new(), Vec::new());
    for (k, v) in entries {
        let (_, name) = entry_pair(&k, TYPE_TAG)?;
        match v.get(1) {
            Some(&TYPE_KIND_ENUM) => enums.push(decode_enum(schema, name, &v)?),
            Some(&TYPE_KIND_DOMAIN) => domains.push(decode_domain_raw(schema, name, &v)?),
            Some(&TYPE_KIND_COMPOSITE) => composites.push(decode_composite(schema, name, &v)?),
            Some(&TYPE_KIND_RANGE) => ranges.push(decode_range(&mut *pager, schema, name, &v)?),
            // opis jest przy zakresie; zgodność obu wpisów sprawdza `check_ranges`
            Some(&TYPE_KIND_MULTIRANGE) => {}
            Some(&TYPE_KIND_BASE) => bases.push(decode_base(schema, name, &v)?),
            _ => return Err(Error::Corruption(format!("malformed catalog entry of type \"{name}\""))),
        }
    }
    let mut resolved = Vec::with_capacity(domains.len());
    for d in domains {
        resolved.push(resolve_single_domain(&mut *pager, d)?);
    }
    composites.iter_mut().try_for_each(|c| load_attribute_collations(&mut *pager, c))?;
    Ok(Types { enums, domains: resolved, composites, ranges, bases, texts: TextObjects::default() })
}

pub fn load_all_types(pager: &mut dyn PageRead) -> Result<Types> {
    let prefix = &[TYPE_TAG];
    let entries: Vec<(Vec<u8>, Vec<u8>)> = {
        let mut it = Iter::new(Source::Borrowed(&mut *pager), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
        it.set_end(prefix_end(prefix));
        it.collect::<Result<Vec<_>>>()?
    };
    let mut enums = Vec::new();
    let mut domains = Vec::new();
    let mut composites = Vec::new();
    let (mut ranges, mut bases) = (Vec::new(), Vec::new());
    for (k, v) in entries {
        let (schema, name) = entry_pair(&k, TYPE_TAG)?;
        match v.get(1) {
            Some(&TYPE_KIND_ENUM) => enums.push(decode_enum(schema, name, &v)?),
            Some(&TYPE_KIND_DOMAIN) => domains.push(decode_domain_raw(schema, name, &v)?),
            Some(&TYPE_KIND_COMPOSITE) => composites.push(decode_composite(schema, name, &v)?),
            Some(&TYPE_KIND_RANGE) => ranges.push(decode_range(&mut *pager, schema, name, &v)?),
            // opis jest przy zakresie; zgodność obu wpisów sprawdza `check_ranges`
            Some(&TYPE_KIND_MULTIRANGE) => {}
            Some(&TYPE_KIND_BASE) => bases.push(decode_base(schema, name, &v)?),
            _ => return Err(Error::Corruption(format!("malformed catalog entry of type \"{name}\""))),
        }
    }
    resolve_domains_in_list(&mut *pager, &mut domains)?;
    composites.iter_mut().try_for_each(|c| load_attribute_collations(&mut *pager, c))?;
    let texts = tsobject::load(pager)?;
    Ok(Types { enums, domains, composites, ranges, bases, texts })
}

/// Każdy zakres ma wpis swojego wielozakresu, a każdy wielozakres swój zakres.
pub fn check_ranges(pager: &mut dyn PageRead, ranges: &[RangeDef]) -> Result<()> {
    let prefix = &[TYPE_TAG];
    let mut it = Iter::new(Source::Borrowed(&mut *pager), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(prefix_end(prefix));
    let mut found = 0;
    for entry in it {
        let (k, v) = entry?;
        if v.get(1) != Some(&TYPE_KIND_MULTIRANGE) {
            continue;
        }
        let (schema, name) = entry_pair(&k, TYPE_TAG)?;
        if v[0] != RANGE_VERSION || !ranges.iter().any(|r| r.multi_schema == schema && r.multi_name == name && v[2..] == r.id.to_le_bytes()) {
            return Err(Error::Corruption(format!("multirange type \"{name}\" has no range type")));
        }
        found += 1;
    }
    if found != ranges.len() {
        return Err(Error::Corruption("a range type has no multirange type".into()));
    }
    Ok(())
}

/// Opisy obiektów w pamięci, ważne dla jednej wersji schematu (numer w nagłówku pliku).
/// Dzięki temu zapytanie nie czyta katalogu z drzewa za każdym razem.
pub struct Objects {
    known: RwLock<Known>,
    /// Stan sekwencji wg numeru – niezależny od wersji schematu i rollbacków.
    sequences: Mutex<HashMap<u32, Arc<Mutex<SequenceState>>>>,
    /// Blokady doradcze tej bazy.
    pub(crate) advisory: Arc<crate::advisory::Advisory>,
    next_id: AtomicU32,
    /// Wersja schematu, dla której na pewno nie ma funkcji ani widoków zapisujących (`u64::MAX` = nieznane albo są).
    no_writing_version: AtomicU64,
    /// To samo dla typów użytkownika: pyta o nie każda instrukcja, a wspólna blokada `known` dławiłaby odczyty z wielu wątków.
    no_types_version: AtomicU64,
    /// To samo dla operatorów użytkownika: pyta o nie prawie każde wyrażenie.
    no_operators_version: AtomicU64,
    /// To samo dla wpisów o właścicielach i uprawnieniach.
    no_access_version: AtomicU64,
    /// Ostatnie spisy dla `pg_catalog` ([`Objects::dump`]).
    dumps: Mutex<Vec<KeptDump>>,
}

/// Wersja schematu, `search_path` i policzona z niego ścieżka, dla których spis jest ważny.
type KeptDump = (u64, Vec<String>, Vec<String>, Arc<super::pg::Dump>);
/// Ile spisów trzymamy naraz (sesje z różnymi ścieżkami).
const KEPT_DUMPS: usize = 3;

impl Default for Objects {
    fn default() -> Self {
        Self {
            known: RwLock::default(),
            sequences: Mutex::default(),
            advisory: Arc::default(),
            next_id: AtomicU32::default(),
            no_writing_version: AtomicU64::new(u64::MAX),
            no_types_version: AtomicU64::new(u64::MAX),
            no_operators_version: AtomicU64::new(u64::MAX),
            no_access_version: AtomicU64::new(u64::MAX),
            dumps: Mutex::default(),
        }
    }
}

type ObjectKey = (String, String);
type ReferrerMap = HashMap<ObjectKey, Arc<[Arc<Table>]>>;

/// Mapa według (schemat, nazwa). Domyślny skrót Rusta chroni przed złośliwie dobranymi kluczami, ale na krótkich nazwach jest kilka razy
/// wolniejszy od FNV-1a, a szuka tu każda instrukcja.
type Names<V> = HashMap<ObjectKey, V, std::hash::BuildHasherDefault<NameHasher>>;

struct NameHasher(u64);

impl Default for NameHasher {
    fn default() -> NameHasher {
        NameHasher(0xcbf2_9ce4_8422_2325)
    }
}

impl std::hash::Hasher for NameHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// Para (schemat, nazwa) do szukania w mapach z kluczem `(String, String)` bez budowania takiego klucza: każda instrukcja szuka
/// swojej tabeli, a dwa napisy na próbę kosztowały do 13% czasu prostego INSERT-u (0.10.0, 22j).
trait NamePair {
    fn parts(&self) -> (&str, &str);
}

impl NamePair for ObjectKey {
    fn parts(&self) -> (&str, &str) {
        (&self.0, &self.1)
    }
}

impl NamePair for (&str, &str) {
    fn parts(&self) -> (&str, &str) {
        *self
    }
}

impl<'a> std::borrow::Borrow<dyn NamePair + 'a> for ObjectKey {
    fn borrow(&self) -> &(dyn NamePair + 'a) {
        self
    }
}

/// Musi dawać ten sam skrót co `(String, String)`.
impl std::hash::Hash for dyn NamePair + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl PartialEq for dyn NamePair + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn NamePair + '_ {}

#[derive(Default)]
struct Known {
    version: u64,
    schemas: Option<Arc<HashSet<String>>>,
    tables: Names<Arc<Table>>,
    sequences: Names<Arc<Sequence>>,
    /// Widoki; `None` = nie ma takiego (żeby nie szukać go w katalogu przy każdym zapytaniu o tabelę).
    views: Names<Option<Arc<View>>>,
    collations: Names<Option<NamedCollation>>,
    /// Warianty funkcji wg `(schemat, nazwa)`; pusta lista = nie ma takiej.
    functions: Names<Arc<[Arc<Function>]>>,
    /// `(schemat, tabela)` → tabele, które mają do niej klucz obcy. `None` = jeszcze nie policzone.
    referrers: Option<ReferrerMap>,
    /// Polityki dostępu do wierszy według `(schemat, tabela)`.
    policies: Names<Arc<[View]>>,
    /// Nazwy funkcji i widoków, których wywołanie/czytanie może zapisać do bazy (punkt stały na wersję schematu).
    writing: Option<Arc<(HashSet<String>, HashSet<String>)>>,
    /// Typy użytkownika (`ENUM` i `DOMAIN`) wg `(schemat, nazwa)`.
    types: Names<Option<UserType>>,
    /// Wszystkie typy `ENUM` wg `type_id` (`Some(None)` = baza nie ma żadnych typów `ENUM`).
    enum_map: Option<Option<Arc<EnumMap>>>,
    /// Wszystkie domeny wg `type_id` (`Some(None)` = baza nie ma żadnych domen).
    domain_map: Option<Option<Arc<DomainMap>>>,
    roles: Option<Arc<Roles>>,
    access: Option<Arc<AccessMap>>,
    operators: Option<Arc<Operators>>,
}

impl Objects {
    fn known<T>(&self, version: u64, get: impl Fn(&Known) -> Option<T>) -> Option<T> {
        let k = self.known.read().unwrap_or_else(|e| e.into_inner());
        if k.version == version { get(&k) } else { None }
    }

    fn remember(&self, version: u64, put: impl FnOnce(&mut Known)) {
        let mut k = self.known.write().unwrap_or_else(|e| e.into_inner());
        if version < k.version {
            return; // czytelnik ze starym snapshotem nie psuje pamięci nowszym
        }
        if version > k.version {
            *k = Known { version, ..Known::default() };
        }
        put(&mut k);
    }

    /// Operatory użytkownika; `None` = nie ma żadnego (zwykły przypadek, bez blokady `known`).
    pub fn operators(&self, p: &mut dyn PageRead, private: bool) -> Result<Option<Arc<Operators>>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private {
            if self.no_operators_version.load(Ordering::Relaxed) == version {
                return Ok(None);
            }
            if let Some(o) = self.known(version, |k| k.operators.clone()) {
                return Ok(Some(o));
            }
        }
        let all = Operators::new(operator::load(p)?);
        if !private {
            self.remember(version, |k| {
                self.no_operators_version.store(if all.is_none() { version } else { u64::MAX }, Ordering::Relaxed);
                k.operators = all.clone();
            });
        }
        Ok(all)
    }

    /// Prawdziwa nazwa schematu podanego wprost; brak schematu albo prawa `USAGE` to błąd.
    pub fn enter(&self, p: &mut dyn PageRead, private: bool, search_path: &[String], schema: &Name) -> Result<String> {
        let real = super::temp::real(Some(&schema.text), search_path).unwrap_or(&schema.text);
        if !self.schema_exists(p, private, real)? {
            return Err(sql_err_at("3F000", format!("schema \"{}\" does not exist", schema.text), schema.pos));
        }
        self.entered(p, private, real)?;
        Ok(real.to_string())
    }

    /// Role i członkostwa.
    pub fn roles(&self, p: &mut dyn PageRead, private: bool) -> Result<Arc<Roles>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && let Some(r) = self.known(version, |k| k.roles.clone()) {
            return Ok(r);
        }
        let all = Arc::new(super::roles::load(p)?);
        if !private {
            self.remember(version, |k| k.roles = Some(all.clone()));
        }
        Ok(all)
    }

    /// Właściciele i uprawnienia, które ktoś zmienił.
    pub fn access(&self, p: &mut dyn PageRead, private: bool) -> Result<Arc<AccessMap>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && let Some(a) = self.known(version, |k| k.access.clone()) {
            return Ok(a);
        }
        let all = Arc::new(privileges::load(p)?);
        if !private {
            self.remember(version, |k| {
                self.no_access_version.store(if all.0.is_empty() { version } else { u64::MAX }, Ordering::Relaxed);
                k.access = Some(all.clone());
            });
        }
        Ok(all)
    }

    /// Właściciel obiektu. Zwykła baza nie ma żadnych wpisów i wtedy nie bierzemy nawet blokady `known`.
    pub fn owner(&self, p: &mut dyn PageRead, private: bool, o: impl FnOnce() -> Object) -> Result<u32> {
        if !private && !p.has_private_schema() && self.no_access_version.load(Ordering::Relaxed) == p.header().schema_version {
            return Ok(super::roles::ADMIN);
        }
        Ok(self.access(p, private)?.owner(&o()))
    }

    /// Czy bieżąca rola ma wszystkie te prawa do całego obiektu?
    pub fn allows(&self, p: &mut dyn PageRead, private: bool, o: impl FnOnce() -> Object, rights: u16) -> Result<bool> {
        let Some(who) = privileges::reader() else { return Ok(true) };
        let (roles, access) = (self.roles(p, private)?, self.access(p, private)?);
        Ok(access.rights(&roles, who, &o()) & rights == rights)
    }

    /// Czy bieżąca rola może używać nazw z tego schematu (`USAGE`)? Nieistniejący przechodzi: o nim mówi osobny błąd.
    pub fn usable(&self, p: &mut dyn PageRead, private: bool, schema: &str) -> Result<bool> {
        let Some(who) = privileges::namer() else { return Ok(true) };
        self.has_on_schema(p, private, who, schema, privileges::USAGE)
    }

    pub fn has_on_schema(&self, p: &mut dyn PageRead, private: bool, who: u32, schema: &str, right: u16) -> Result<bool> {
        if super::temp::is_temp_schema(schema) || !self.schema_exists(p, private, schema)? {
            return Ok(true);
        }
        let (roles, access) = (self.roles(p, private)?, self.access(p, private)?);
        Ok(access.rights(&roles, who, &Object::schema(schema)) & right != 0)
    }

    /// Bieżąca rola musi móc tworzyć w tym schemacie (`CREATE`).
    pub fn may_create(&self, p: &mut dyn PageRead, private: bool, schema: &str) -> Result<()> {
        match privileges::namer() {
            Some(who) if !self.has_on_schema(p, private, who, schema, privileges::CREATE)? => Err(privileges::denied(&Object::schema(schema))),
            _ => Ok(()),
        }
    }

    /// Schemat podany w nazwie wprost: bez `USAGE` to błąd, a nie pominięcie jak na `search_path`.
    fn entered(&self, p: &mut dyn PageRead, private: bool, schema: &str) -> Result<()> {
        if self.usable(p, private, schema)? { Ok(()) } else { Err(privileges::denied(&Object::schema(schema))) }
    }

    pub fn schemas(&self, p: &mut dyn PageRead, private: bool) -> Result<Arc<HashSet<String>>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && let Some(s) = self.known(version, |k| k.schemas.clone()) {
            return Ok(s);
        }
        let set: Arc<HashSet<String>> = Arc::new(load_schemas(p)?.into_iter().collect());
        if !private {
            self.remember(version, |k| k.schemas = Some(set.clone()));
        }
        Ok(set)
    }

    pub fn schema_exists(&self, p: &mut dyn PageRead, private: bool, name: &str) -> Result<bool> {
        Ok(self.schemas(p, private)?.contains(name))
    }

    pub fn current_schema(&self, p: &mut dyn PageRead, private: bool, search_path: &[String]) -> Result<Option<String>> {
        let schemas = self.schemas(p, private)?;
        for (i, s) in search_path.iter().enumerate() {
            if s != "$user" && schemas.contains(s.as_str()) && !super::temp::is_implicit(search_path, i) && self.usable(p, private, s)? {
                return Ok(Some(s.clone()));
            }
        }
        Ok(None)
    }

    pub fn current_schemas(&self, p: &mut dyn PageRead, private: bool, search_path: &[String], include_implicit: bool) -> Result<Vec<String>> {
        let schemas = self.schemas(p, private)?;
        let mut out = Vec::new();
        let mut has_pg_catalog = false;
        let mut temporary = None;
        for (i, s) in search_path.iter().enumerate() {
            if s == "$user" {
                continue;
            }
            if super::temp::is_implicit(search_path, i) {
                temporary = Some(s.clone()).filter(|s| schemas.contains(s.as_str()));
                continue;
            }
            if s == "pg_catalog" {
                has_pg_catalog = true;
                if !out.iter().any(|x| x == "pg_catalog") {
                    out.push("pg_catalog".to_string());
                }
            } else if schemas.contains(s.as_str()) && !out.iter().any(|x| x == s) && self.usable(p, private, s)? {
                out.push(s.clone());
            }
        }
        if include_implicit && !has_pg_catalog {
            out.insert(0, "pg_catalog".to_string());
        }
        if include_implicit && let Some(s) = temporary {
            out.insert(0, s);
        }
        Ok(out)
    }

    /// Pierwszy istniejący schemat ze ścieżki `search_path`, w którym można tworzyć obiekty (lub błąd `3F000`). Samo `pg_temp` =
    /// schemat tymczasowy sesji, być może jeszcze nieutworzony.
    pub fn creation_schema(&self, p: &mut dyn PageRead, private: bool, search_path: &[String]) -> Result<String> {
        let schemas = self.schemas(p, private)?;
        for (i, s) in search_path.iter().enumerate() {
            if s == "$user" || super::temp::is_implicit(search_path, i) {
                continue;
            }
            if s == super::temp::ALIAS {
                return Ok(s.clone());
            }
            if s == "pg_catalog" || s == "information_schema" {
                return Err(sql_err("42501", format!("permission denied for schema {s}")));
            }
            if schemas.contains(s.as_str()) && self.usable(p, private, s)? {
                self.may_create(p, private, s)?;
                return Ok(s.clone());
            }
        }
        Err(sql_err("3F000", "no schema has been selected to create in"))
    }

    /// `private`: transakcja zmieniła schemat, więc nie może używać wspólnej pamięci. Zmiana mogła przyjść już w trakcie instrukcji
    /// (`EXECUTE` w wywołanej funkcji), dlatego pytamy też samo źródło stron.
    pub fn table_in(&self, p: &mut dyn PageRead, private: bool, schema: &str, name: &str) -> Result<Option<Arc<Table>>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && let Some(t) = self.known(version, |k| k.tables.get(&(schema, name) as &dyn NamePair).cloned()) {
            return Ok(Some(t));
        }
        let table = load(p, schema, name)?.map(Arc::new);
        if let (Some(t), false) = (&table, private) {
            self.remember(version, |k| drop(k.tables.insert((schema.to_string(), name.to_string()), t.clone())));
        }
        Ok(table)
    }

    /// Szuka tabeli według `ObjectName` i `search_path`.
    pub fn resolve_table(&self, p: &mut dyn PageRead, private: bool, search_path: &[String], name: &ObjectName) -> Result<Option<Arc<Table>>> {
        match super::temp::real(name.schema_str(), search_path) {
            Some("information_schema") => Ok(None),
            Some("pg_catalog") => Ok(None),
            Some(s) => {
                self.entered(p, private, s)?;
                self.table_in(p, private, s, &name.name.text)
            }
            None => {
                for s in search_path {
                    if super::temp::skipped(s) || !self.usable(p, private, s)? {
                        continue;
                    }
                    if let Some(t) = self.table_in(p, private, s, &name.name.text)? {
                        return Ok(Some(t));
                    }
                    if self.view_in(p, private, s, &name.name.text)?.is_some() {
                        return Ok(None);
                    }
                }
                Ok(None)
            }
        }
    }

    /// Widok o tej nazwie w podanym schemacie.
    pub fn view_in(&self, p: &mut dyn PageRead, private: bool, schema: &str, name: &str) -> Result<Option<Arc<View>>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && let Some(v) = self.known(version, |k| k.views.get(&(schema, name) as &dyn NamePair).cloned()) {
            return Ok(v);
        }
        let view = load_view(p, schema, name)?.map(Arc::new);
        if !private {
            self.remember(version, |k| drop(k.views.insert((schema.to_string(), name.to_string()), view.clone())));
        }
        Ok(view)
    }

    /// Szuka widoku według `ObjectName` i `search_path`.
    pub fn resolve_view(&self, p: &mut dyn PageRead, private: bool, search_path: &[String], name: &ObjectName) -> Result<Option<Arc<View>>> {
        match super::temp::real(name.schema_str(), search_path) {
            Some("information_schema") | Some("pg_catalog") => Ok(None),
            Some(s) => {
                self.entered(p, private, s)?;
                self.view_in(p, private, s, &name.name.text)
            }
            None => {
                for s in search_path {
                    if super::temp::skipped(s) || !self.usable(p, private, s)? {
                        continue;
                    }
                    if let Some(v) = self.view_in(p, private, s, &name.name.text)? {
                        return Ok(Some(v));
                    }
                    if self.table_in(p, private, s, &name.name.text)?.is_some() {
                        return Ok(None);
                    }
                }
                Ok(None)
            }
        }
    }

    /// Tabele z kluczem obcym do tabeli `(schema, name)` (także ona sama).
    pub fn referrers<P: PageRead>(&self, p: &mut P, private: bool, schema: &str, name: &str) -> Result<Arc<[Arc<Table>]>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        let find = |m: &HashMap<(String, String), Arc<[Arc<Table>]>>| m.get(&(schema, name) as &dyn NamePair).cloned().unwrap_or_default();
        if !private && let Some(r) = self.known(version, |k| k.referrers.as_ref().map(find)) {
            return Ok(r);
        }
        let mut lists: HashMap<(String, String), Vec<Arc<Table>>> = HashMap::new();
        for mut t in load_all(p)? {
            if !t.foreign.is_empty() && (t.scheme.is_some() || t.parent.is_some()) {
                join_family(p, &mut t)?;
            }
            let t = Arc::new(t);
            // klucz odziedziczony przez partycję sprawdza tabela, od której pochodzi
            for f in t.foreign.iter().filter(|f| !f.inherited) {
                let list = lists.entry((f.schema.clone(), f.table.clone())).or_default();
                if !list.iter().any(|x| Arc::ptr_eq(x, &t)) {
                    list.push(t.clone());
                }
            }
        }
        let map = lists.into_iter().map(|(k, v)| (k, v.into())).collect();
        let found = find(&map);
        if !private {
            self.remember(version, |k| k.referrers = Some(map));
        }
        Ok(found)
    }

    /// Polityki dostępu do wierszy tabeli `(schema, table)`, w kolejności nazw.
    pub fn policies(&self, p: &mut dyn PageRead, private: bool, schema: &str, table: &str) -> Result<Arc<[View]>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && let Some(v) = self.known(version, |k| k.policies.get(&(schema, table) as &dyn NamePair).cloned()) {
            return Ok(v);
        }
        let list: Arc<[View]> = load_policies(p, schema, table)?.into();
        if !private {
            self.remember(version, |k| drop(k.policies.insert((schema.to_string(), table.to_string()), list.clone())));
        }
        Ok(list)
    }

    /// Szybkie sprawdzenie bez blokady `RwLock`, czy w bieżącej wersji schematu istnieją jakiekolwiek obiekty zapisujące.
    pub fn has_writing_objects(&self, p: &mut dyn PageRead, private: bool) -> Result<bool> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && self.no_writing_version.load(Ordering::Relaxed) == version {
            return Ok(false);
        }
        Ok(!self.writing_objects(p, private)?.0.is_empty())
    }

    /// Zbiory nazw (funkcje, widoki), które mogą zmieniać dane (także pośrednio przez inne funkcje lub widoki).
    pub fn writing_objects(&self, p: &mut dyn PageRead, private: bool) -> Result<Arc<(HashSet<String>, HashSet<String>)>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && let Some(w) = self.known(version, |k| k.writing.clone()) {
            return Ok(w);
        }
        let funcs = load_all_functions(p)?;
        let mut writing_fns: HashSet<String> = funcs
            .iter()
            .filter(|f| f.volatility == Volatility::Volatile && f.direct_writes)
            .map(|f| f.name().to_string())
            .collect();
        let mut writing_views: HashSet<String> = HashSet::new();
        let view_refs: Vec<(String, Vec<String>, Vec<String>)> = if writing_fns.is_empty() {
            Vec::new()
        } else {
            load_queries(p)?
                .into_iter()
                .map(|v| {
                    // tabela, której polityka woła piszącą funkcję, pisze przy odczycie tak samo jak widok
                    let shown = v.policy_name().map(|p| p.table.to_string());
                    let (mut calls, mut tables) = (Vec::new(), Vec::new());
                    super::parser::collect_calls(&super::ast::Statement::Select(Box::new(v.query)), &mut calls, &mut tables);
                    (shown.unwrap_or(v.name), calls, tables)
                })
                .collect()
        };
        if !writing_fns.is_empty() {
            let operators = operator::load(p)?;
            loop {
                let mut changed = false;
                // znak operatora stoi na liście wywołań tak jak nazwa funkcji
                for o in &operators {
                    if writing_fns.contains(&o.function.1) && !writing_fns.contains(&o.name) {
                        writing_fns.insert(o.name.clone());
                        changed = true;
                    }
                }
                for f in &funcs {
                    if f.volatility == Volatility::Volatile
                        && !writing_fns.contains(f.name())
                        && (f.calls.iter().any(|c| writing_fns.contains(c)) || f.tables.iter().any(|t| writing_views.contains(t)))
                    {
                        writing_fns.insert(f.name().to_string());
                        changed = true;
                    }
                }
                for (name, calls, tables) in &view_refs {
                    if !writing_views.contains(name)
                        && (calls.iter().any(|c| writing_fns.contains(c)) || tables.iter().any(|t| writing_views.contains(t)))
                    {
                        writing_views.insert(name.clone());
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        let result = Arc::new((writing_fns, writing_views));
        if !private {
            let empty = result.0.is_empty() && result.1.is_empty();
            self.remember(version, |k| {
                k.writing = Some(result.clone());
                self.no_writing_version.store(if empty { version } else { u64::MAX }, Ordering::Relaxed);
            });
        }
        Ok(result)
    }

    /// Warianty funkcji użytkownika o tej nazwie w podanym schemacie.
    pub fn functions_in(&self, p: &mut dyn PageRead, private: bool, schema: &str, name: &str) -> Result<Arc<[Arc<Function>]>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && let Some(f) = self.known(version, |k| k.functions.get(&(schema, name) as &dyn NamePair).cloned()) {
            return Ok(f);
        }
        let list: Arc<[Arc<Function>]> = load_functions(p, schema, name)?.into_iter().map(Arc::new).collect();
        if !private {
            self.remember(version, |k| drop(k.functions.insert((schema.to_string(), name.to_string()), list.clone())));
        }
        Ok(list)
    }

    /// Szuka kandydatów funkcji według `schema` i `search_path`:
    /// jawny schemat sprawdza istnienie (`3F000`) i szuka tylko tam; brak schematu zbiera warianty
    /// w kolejności `search_path`, zachowując pierwszą definicję dla każdej sygnatury typów argumentów.
    pub fn resolve_functions(&self, p: &mut dyn PageRead, private: bool, search_path: &[String], schema: Option<&str>, name: &str) -> Result<Arc<[Arc<Function>]>> {
        match super::temp::real(schema, search_path) {
            Some("pg_catalog") | Some("information_schema") => Ok(Arc::from([])),
            Some(s) => {
                if !self.schema_exists(p, private, s)? {
                    return Err(sql_err("3F000", format!("schema \"{s}\" does not exist")));
                }
                self.entered(p, private, s)?;
                self.functions_in(p, private, s, name)
            }
            None => {
                let mut seen: Vec<Vec<DataType>> = Vec::new();
                let mut out: Vec<Arc<Function>> = Vec::new();
                for s in search_path {
                    if super::temp::skipped(s) || !self.usable(p, private, s)? {
                        continue;
                    }
                    let list = self.functions_in(p, private, s, name)?;
                    for f in list.iter() {
                        let sig: Vec<DataType> = f.vars.list.iter().map(|(_, ty)| *ty).collect();
                        if !seen.iter().any(|x| x == &sig) {
                            seen.push(sig);
                            out.push(f.clone());
                        }
                    }
                }
                Ok(out.into())
            }
        }
    }

    /// Sortowanie o tej nazwie w podanym schemacie (wbudowane z `pg_catalog` albo z katalogu `[7]`).
    pub fn collation_in<P: PageRead>(&self, p: &mut P, private: bool, schema: &str, name: &str) -> Result<Option<NamedCollation>> {
        if schema == "pg_catalog" {
            return collation::builtin(name);
        }
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && let Some(c) = self.known(version, |k| k.collations.get(&(schema, name) as &dyn NamePair).cloned()) {
            return Ok(c);
        }
        let coll = load_collation(p, schema, name)?.map(|d| d.compile()).transpose()?;
        if !private {
            self.remember(version, |k| drop(k.collations.insert((schema.to_string(), name.to_string()), coll.clone())));
        }
        Ok(coll)
    }

    /// Rozwiązuje sortowanie według `ObjectName` i `search_path` (z niejawnym `pg_catalog`).
    pub fn resolve_collation<P: PageRead>(&self, p: &mut P, private: bool, search_path: &[String], name: &ObjectName) -> Result<Option<NamedCollation>> {
        match super::temp::real(name.schema_str(), search_path) {
            Some("pg_catalog") => collation::builtin(&name.name.text),
            Some("information_schema") => Ok(None),
            Some(s) => {
                if !self.schema_exists(p, private, s)? {
                    return Err(sql_err_at("3F000", format!("schema \"{s}\" does not exist"), name.pos()));
                }
                self.entered(p, private, s)?;
                self.collation_in(p, private, s, &name.name.text)
            }
            None => {
                if let Some(b) = collation::builtin(&name.name.text)? {
                    return Ok(Some(b));
                }
                for s in search_path {
                    if super::temp::skipped(s) || !self.usable(p, private, s)? {
                        continue;
                    }
                    if let Some(c) = self.collation_in(p, private, s, &name.name.text)? {
                        return Ok(Some(c));
                    }
                }
                Ok(None)
            }
        }
    }

    /// Sekwencja ze wspólnym stanem w podanym schemacie. Wołać tylko w transakcji pisarza.
    pub fn sequence_in(&self, p: &mut dyn PageRead, private: bool, schema: &str, name: &str) -> Result<Option<Arc<Sequence>>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && let Some(s) = self.known(version, |k| k.sequences.get(&(schema, name) as &dyn NamePair).cloned()) {
            return Ok(Some(s));
        }
        let Some(mut s) = load_sequence(p, schema, name)? else { return Ok(None) };
        // wspólny jest tylko stan: schemat i komentarz mogły się zmienić, a numer został
        s.state = lock(&self.sequences).entry(s.id).or_insert(s.state).clone();
        let s = Arc::new(s);
        if !private {
            self.remember(version, |k| drop(k.sequences.insert((schema.to_string(), name.to_string()), s.clone())));
        }
        Ok(Some(s))
    }

    /// Spis wszystkich obiektów dla `pg_catalog`; budowa czyta cały katalog, więc wynik czeka na następne pytanie.
    pub fn dump(&self, p: &mut dyn PageRead, private: bool, search_path: &[String]) -> Result<Arc<super::pg::Dump>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        let path = self.current_schemas(&mut *p, private, search_path, true)?;
        if !private && let Some(d) = lock(&self.dumps).iter().find(|d| d.0 == version && d.1 == search_path && d.2 == path) {
            return Ok(d.3.clone());
        }
        let known = (self.roles(&mut *p, private)?, self.access(&mut *p, private)?);
        let mut d = super::pg::Dump::load(p, path.clone(), search_path, known)?;
        self.share(&mut d.sequences);
        let d = Arc::new(d);
        if !private {
            let mut kept = lock(&self.dumps);
            kept.retain(|k| k.0 == version && !(k.1 == search_path && k.2 == path));
            kept.truncate(KEPT_DUMPS - 1);
            kept.insert(0, (version, search_path.to_vec(), path, d.clone()));
        }
        Ok(d)
    }

    /// Podłącza wczytane sekwencje do stanu, którego używają wszyscy ([`Objects::sequence_in`]).
    pub fn share(&self, list: &mut [Sequence]) {
        let mut shared = lock(&self.sequences);
        for s in list {
            s.state = shared.entry(s.id).or_insert_with(|| s.state.clone()).clone();
        }
    }

    /// Szuka sekwencji według opcjonalnego schematu i `search_path`.
    pub fn resolve_sequence(&self, p: &mut dyn PageRead, private: bool, search_path: &[String], schema: Option<&str>, name: &str) -> Result<Option<Arc<Sequence>>> {
        match super::temp::real(schema, search_path) {
            Some("pg_catalog") | Some("information_schema") => Ok(None),
            Some(s) => {
                self.entered(p, private, s)?;
                self.sequence_in(p, private, s, name)
            }
            None => {
                for s in search_path {
                    if super::temp::skipped(s) || !self.usable(p, private, s)? {
                        continue;
                    }
                    if let Some(seq) = self.sequence_in(p, private, s, name)? {
                        return Ok(Some(seq));
                    }
                }
                Ok(None)
            }
        }
    }

    #[allow(clippy::type_complexity)]
    pub fn type_maps(&self, p: &mut dyn PageRead, private: bool) -> Result<(Option<Arc<EnumMap>>, Option<Arc<DomainMap>>)> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && self.no_types_version.load(Ordering::Relaxed) == version {
            return Ok((None, None));
        }
        if !private
            && let Some((em, dm)) = self.known(version, |k| Some((k.enum_map.clone()?, k.domain_map.clone()?)))
        {
            return Ok((em, dm));
        }
        let mut types = load_all_types(p)?;
        let enums = std::mem::take(&mut types.enums);
        let em = (!enums.is_empty()).then(|| Arc::new(enums.into_iter().map(|d| (d.id, Arc::new(d))).collect::<EnumMap>()));
        let dm = types.domain_map()?;
        if !private {
            self.remember(version, |k| {
                k.enum_map = Some(em.clone());
                k.domain_map = Some(dm.clone());
                self.no_types_version.store(if em.is_none() && dm.is_none() { version } else { u64::MAX }, Ordering::Relaxed);
            });
        }
        Ok((em, dm))
    }

    /// Pełna mapa typów `ENUM` (`None`, gdy baza nie ma żadnych enumów – szybka ścieżka bez alokacji).
    pub fn enum_map(&self, p: &mut dyn PageRead, private: bool) -> Result<Option<Arc<EnumMap>>> {
        Ok(self.type_maps(p, private)?.0)
    }

    /// Pełna mapa domen (`None`, gdy baza nie ma żadnych domen – szybka ścieżka bez alokacji).
    pub fn domain_map(&self, p: &mut dyn PageRead, private: bool) -> Result<Option<Arc<DomainMap>>> {
        Ok(self.type_maps(p, private)?.1)
    }

    /// Typ użytkownika o tej nazwie w podanym schemacie.
    pub fn type_in(&self, p: &mut dyn PageRead, private: bool, schema: &str, name: &str) -> Result<Option<UserType>> {
        let (version, private) = (p.header().schema_version, private || p.has_private_schema());
        if !private && let Some(found) = self.known(version, |k| k.types.get(&(schema, name) as &dyn NamePair).cloned()) {
            return Ok(found);
        }
        let found = load_type(p, schema, name)?;
        if !private {
            self.remember(version, |k| drop(k.types.insert((schema.to_string(), name.to_string()), found.clone())));
        }
        Ok(found)
    }

    /// Typ użytkownika (`ENUM` albo `DOMAIN`) według `ObjectName` i `search_path`.
    pub fn resolve_type(&self, p: &mut dyn PageRead, private: bool, search_path: &[String], name: &ObjectName) -> Result<Option<UserType>> {
        match super::temp::real(name.schema_str(), search_path) {
            Some("pg_catalog") | Some("information_schema") => Ok(None),
            Some(s) => {
                self.entered(p, private, s)?;
                self.type_in(p, private, s, &name.name.text)
            }
            None => {
                for s in search_path {
                    if super::temp::skipped(s) || !self.usable(p, private, s)? {
                        continue;
                    }
                    if let Some(d) = self.type_in(p, private, s, &name.name.text)? {
                        return Ok(Some(d));
                    }
                }
                Ok(None)
            }
        }
    }
}
