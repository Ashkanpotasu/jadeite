//! Typy i wartości SQL: konwersje z/na tekst, rzutowania, porównania – jak w PostgreSQL.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use super::array::{self, Array};
use super::base_type::BaseKind;
use super::hstore::Hstore;
use super::ltree::{Lquery, Ltree, Ltxtquery};
use super::datetime::{self, DAY, TimeTz};
use super::money::Money;
use super::geo::{GeoKind, Geometry};
use super::mac::Mac;
use super::net::Inet;
use super::composite;
use super::domain;
use super::enum_type::{self, EnumLabel};
use super::xml::Xml;
use super::zone;
use super::interval::{self, Interval, IntervalFields};
use super::json::{self, Json, Jsonb};
use super::bits::{self, BitString};
use super::range::{self, Multirange, Range, RangeKind};
use super::range_type;
use super::tsearch::{TsQuery, TsVector};
use super::vector::{self as vecs, HalfVec, SparseVec, Vector};
use super::numeric::Numeric;
use super::oid::{Reg, RegKind};
use super::record::Record;
use crate::error::{Error, Result, sql_err};

/// Typ kolumny.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DataType {
    Boolean,
    SmallInt,
    Integer,
    BigInt,
    /// `DOUBLE PRECISION`
    Double,
    /// `REAL` (`float4`): liczba zmiennoprzecinkowa 32-bitowa.
    Real,
    Text,
    /// `CHAR(n)` (`bpchar`): tekst dopełniony spacjami do `n` znaków; spacje na końcu nie liczą się
    /// w porównaniach. `None` = `bpchar` bez długości (bez dopełniania).
    Char(Option<u32>),
    /// `VARCHAR` albo `VARCHAR(n)` – najwyżej `n` znaków (nie bajtów).
    Varchar(Option<u32>),
    Bytea,
    /// `NUMERIC` albo `NUMERIC(precyzja, skala)`.
    Numeric(Option<(u16, u16)>),
    Date,
    /// Godzina bez strefy; liczba = cyfry ułamka sekundy (0–6).
    Time(u8),
    /// `TIMESTAMP` bez strefy; liczba = cyfry ułamka sekundy (0–6).
    Timestamp(u8),
    /// `TIMESTAMP WITH TIME ZONE`, trzymany w UTC; liczba = cyfry ułamka sekundy (0–6).
    Timestamptz(u8),
    Uuid,
    /// JSON jako sprawdzony tekst (zachowany co do znaku).
    Json,
    /// JSON w postaci binarnej.
    Jsonb,
    /// Ścieżka SQL/JSON (`'$.a ? (@ > 1)'::jsonpath`); wartość to kanoniczny tekst ścieżki.
    Jsonpath,
    /// `INTERVAL [pola] [(dokładność)]`: pola obcinają wartość (`INTERVAL HOUR` gubi minuty), dokładność –
    /// cyfry ułamka sekundy (`None` = 6, ale nazwa typu bez nawiasu).
    Interval(IntervalFields, Option<u8>),
    /// Dokument do wyszukiwania pełnotekstowego: posortowane słowa z pozycjami i wagami.
    TsVector,
    /// Zapytanie pełnotekstowe (`'fat' & 'rat'`).
    TsQuery,
    /// Nazwa kursora (`refcursor`); wartość to `Value::Text`. Tylko w wyrażeniach i funkcjach.
    RefCursor,
    /// Wektor pgvector (`f32`); liczba = wymagany wymiar (`vector(3)`), `None` = dowolny.
    Vector(Option<u32>),
    /// Wektor pgvector z liczbami połowicznej precyzji (`f16`).
    HalfVec(Option<u32>),
    /// Wektor rzadki pgvector (`{1:1.5,3:2}/5`).
    SparseVec(Option<u32>),
    /// `bit(n)`: dokładnie `n` bitów (kolumna `bit` = `bit(1)`); `None` = bez długości (`B'101'`, wynik `&`).
    Bit(Option<u32>),
    /// `bit varying(n)`: najwyżej `n` bitów; `None` = bez limitu.
    VarBit(Option<u32>),
    /// Typ wyliczeniowy użytkownika (`CREATE TYPE ... AS ENUM`), identyfikowany numerem z katalogu.
    Enum(u32),
    /// Domena użytkownika (`CREATE DOMAIN`), identyfikowana numerem z katalogu.
    Domain(u32),
    /// Wiersz (`ROW(1, 'a')`, cały wiersz tabeli). Tylko w wyrażeniach, nie może być typem kolumny.
    Record,
    /// Typ złożony użytkownika (`CREATE TYPE ... AS (...)`), identyfikowany numerem z katalogu. Wartością jest [`Value::Record`].
    Composite(u32),
    /// Zakres (`int4range`, `daterange`...).
    Range(RangeKind),
    /// Lista rozłącznych zakresów (`int4multirange`, `datemultirange`...).
    Multirange(RangeKind),
    /// Typ z rozszerzenia (`citext`).
    Base(BaseKind),
    /// `time with time zone` z liczbą cyfr po sekundach.
    TimeTz(u8),
    /// Adres IPv4/IPv6 z maską.
    Inet,
    /// Sieć IPv4/IPv6 (adres bez bitów za maską).
    Cidr,
    /// Adres karty sieciowej, 6 bajtów.
    MacAddr,
    /// Adres karty sieciowej, 8 bajtów.
    MacAddr8,
    /// Kwota z dwoma miejscami po przecinku.
    Money,
    /// Dokument XML albo jego fragment.
    Xml,
    Geo(GeoKind),
    /// `oid`: numer obiektu w `pg_catalog`.
    Oid,
    /// `regclass`, `regtype`...: numer obiektu pokazywany jako jego nazwa. Tylko w wyrażeniach i widokach.
    Reg(RegKind),
    /// Tablica (`integer[]`, `varchar(10)[]`): typ elementów z parametrami. Liczba wymiarów nie należy do typu
    /// (jak w PostgreSQL `int[]` = `int[][]`). Tworzy go [`DataType::array_of`].
    Array(ArrayType),
}

/// Typ elementów tablicy (każdy typ poza samą tablicą, bo w PostgreSQL `int[]` = `int[][]`).
/// Trzymany wprost w [`DataType::Array`] – bez globalnego mutexu ani wycieków pamięci.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScalarType {
    Boolean,
    SmallInt,
    Integer,
    BigInt,
    Double,
    Real,
    Text,
    Char(Option<u32>),
    Varchar(Option<u32>),
    Bytea,
    Numeric(Option<(u16, u16)>),
    Date,
    Time(u8),
    Timestamp(u8),
    Timestamptz(u8),
    Uuid,
    Json,
    Jsonb,
    Jsonpath,
    Interval(IntervalFields, Option<u8>),
    TsVector,
    TsQuery,
    RefCursor,
    Vector(Option<u32>),
    HalfVec(Option<u32>),
    SparseVec(Option<u32>),
    Bit(Option<u32>),
    VarBit(Option<u32>),
    Enum(u32),
    Domain(u32),
    Record,
    Composite(u32),
    Range(RangeKind),
    Multirange(RangeKind),
    Base(BaseKind),
    TimeTz(u8),
    Inet,
    Cidr,
    MacAddr,
    MacAddr8,
    Money,
    Xml,
    Geo(GeoKind),
    Oid,
    Reg(RegKind),
}

/// Typ tablicy: typ elementów z parametrami (np. `varchar(10)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArrayType(ScalarType);

impl ArrayType {
    pub const TEXT: ArrayType = ArrayType(ScalarType::Text);
    pub const LTREE: ArrayType = ArrayType(ScalarType::Base(BaseKind::Ltree));
    pub const LQUERY: ArrayType = ArrayType(ScalarType::Base(BaseKind::Lquery));

    /// Typ elementów (z parametrami, np. `varchar(10)`).
    pub fn element(self) -> DataType {
        match self.0 {
            ScalarType::Boolean => DataType::Boolean,
            ScalarType::SmallInt => DataType::SmallInt,
            ScalarType::Integer => DataType::Integer,
            ScalarType::BigInt => DataType::BigInt,
            ScalarType::Double => DataType::Double,
            ScalarType::Real => DataType::Real,
            ScalarType::Text => DataType::Text,
            ScalarType::Char(n) => DataType::Char(n),
            ScalarType::Varchar(n) => DataType::Varchar(n),
            ScalarType::Bytea => DataType::Bytea,
            ScalarType::Numeric(p) => DataType::Numeric(p),
            ScalarType::Date => DataType::Date,
            ScalarType::Time(p) => DataType::Time(p),
            ScalarType::Timestamp(p) => DataType::Timestamp(p),
            ScalarType::Timestamptz(p) => DataType::Timestamptz(p),
            ScalarType::Uuid => DataType::Uuid,
            ScalarType::TimeTz(p) => DataType::TimeTz(p),
            ScalarType::Inet => DataType::Inet,
            ScalarType::Cidr => DataType::Cidr,
            ScalarType::MacAddr => DataType::MacAddr,
            ScalarType::MacAddr8 => DataType::MacAddr8,
            ScalarType::Money => DataType::Money,
            ScalarType::Xml => DataType::Xml,
            ScalarType::Geo(k) => DataType::Geo(k),
            ScalarType::Oid => DataType::Oid,
            ScalarType::Reg(k) => DataType::Reg(k),
            ScalarType::Json => DataType::Json,
            ScalarType::Jsonb => DataType::Jsonb,
            ScalarType::Jsonpath => DataType::Jsonpath,
            ScalarType::Interval(f, p) => DataType::Interval(f, p),
            ScalarType::TsVector => DataType::TsVector,
            ScalarType::TsQuery => DataType::TsQuery,
            ScalarType::RefCursor => DataType::RefCursor,
            ScalarType::Vector(n) => DataType::Vector(n),
            ScalarType::HalfVec(n) => DataType::HalfVec(n),
            ScalarType::SparseVec(n) => DataType::SparseVec(n),
            ScalarType::Bit(n) => DataType::Bit(n),
            ScalarType::VarBit(n) => DataType::VarBit(n),
            ScalarType::Enum(id) => DataType::Enum(id),
            ScalarType::Domain(id) => DataType::Domain(id),
            ScalarType::Record => DataType::Record,
            ScalarType::Composite(id) => DataType::Composite(id),
            ScalarType::Range(k) => DataType::Range(k),
            ScalarType::Multirange(k) => DataType::Multirange(k),
            ScalarType::Base(k) => DataType::Base(k),
        }
    }

    fn base_name(self) -> &'static str {
        match self.0 {
            ScalarType::Boolean => "boolean[]",
            ScalarType::SmallInt => "smallint[]",
            ScalarType::Integer => "integer[]",
            ScalarType::BigInt => "bigint[]",
            ScalarType::Double => "double precision[]",
            ScalarType::Real => "real[]",
            ScalarType::Text => "text[]",
            ScalarType::Char(_) => "character[]",
            ScalarType::Varchar(_) => "character varying[]",
            ScalarType::Bytea => "bytea[]",
            ScalarType::Numeric(_) => "numeric[]",
            ScalarType::Date => "date[]",
            ScalarType::Time(_) => "time without time zone[]",
            ScalarType::Timestamp(_) => "timestamp without time zone[]",
            ScalarType::Timestamptz(_) => "timestamp with time zone[]",
            ScalarType::Uuid => "uuid[]",
            ScalarType::TimeTz(_) => "time with time zone[]",
            ScalarType::Inet => "inet[]",
            ScalarType::Cidr => "cidr[]",
            ScalarType::MacAddr => "macaddr[]",
            ScalarType::MacAddr8 => "macaddr8[]",
            ScalarType::Money => "money[]",
            ScalarType::Xml => "xml[]",
            ScalarType::Geo(k) => k.names().1,
            ScalarType::Oid => "oid[]",
            ScalarType::Reg(k) => k.array_name(),
            ScalarType::Json => "json[]",
            ScalarType::Jsonb => "jsonb[]",
            ScalarType::Jsonpath => "jsonpath[]",
            ScalarType::Interval(..) => "interval[]",
            ScalarType::TsVector => "tsvector[]",
            ScalarType::TsQuery => "tsquery[]",
            ScalarType::RefCursor => "refcursor[]",
            ScalarType::Vector(_) => "vector[]",
            ScalarType::HalfVec(_) => "halfvec[]",
            ScalarType::SparseVec(_) => "sparsevec[]",
            ScalarType::Bit(_) => "bit[]",
            ScalarType::VarBit(_) => "bit varying[]",
            ScalarType::Enum(_) => "enum[]",
            ScalarType::Domain(_) => "domain[]",
            ScalarType::Record => "record[]",
            ScalarType::Composite(_) => "composite[]",
            ScalarType::Range(k) => k.array_name(false),
            ScalarType::Multirange(k) => k.array_name(true),
            ScalarType::Base(BaseKind::Citext) => "citext[]",
            ScalarType::Base(BaseKind::Hstore) => "hstore[]",
            ScalarType::Base(BaseKind::Ltree) => "ltree[]",
            ScalarType::Base(BaseKind::Lquery) => "lquery[]",
            ScalarType::Base(BaseKind::Ltxtquery) => "ltxtquery[]",
        }
    }

    fn udt_name(self) -> &'static str {
        match self.0 {
            ScalarType::Boolean => "_bool",
            ScalarType::SmallInt => "_int2",
            ScalarType::Integer => "_int4",
            ScalarType::BigInt => "_int8",
            ScalarType::Double => "_float8",
            ScalarType::Real => "_float4",
            ScalarType::Text => "_text",
            ScalarType::Char(_) => "_bpchar",
            ScalarType::Varchar(_) => "_varchar",
            ScalarType::Bytea => "_bytea",
            ScalarType::Numeric(_) => "_numeric",
            ScalarType::Date => "_date",
            ScalarType::Time(_) => "_time",
            ScalarType::Timestamp(_) => "_timestamp",
            ScalarType::Timestamptz(_) => "_timestamptz",
            ScalarType::Uuid => "_uuid",
            ScalarType::TimeTz(_) => "_timetz",
            ScalarType::Inet => "_inet",
            ScalarType::Cidr => "_cidr",
            ScalarType::MacAddr => "_macaddr",
            ScalarType::MacAddr8 => "_macaddr8",
            ScalarType::Money => "_money",
            ScalarType::Xml => "_xml",
            ScalarType::Geo(k) => k.names().2,
            ScalarType::Oid => "_oid",
            ScalarType::Reg(k) => k.array_udt(),
            ScalarType::Json => "_json",
            ScalarType::Jsonb => "_jsonb",
            ScalarType::Jsonpath => "_jsonpath",
            ScalarType::Interval(..) => "_interval",
            ScalarType::TsVector => "_tsvector",
            ScalarType::TsQuery => "_tsquery",
            ScalarType::RefCursor => "_refcursor",
            ScalarType::Vector(_) => "_vector",
            ScalarType::HalfVec(_) => "_halfvec",
            ScalarType::SparseVec(_) => "_sparsevec",
            ScalarType::Bit(_) => "_bit",
            ScalarType::VarBit(_) => "_varbit",
            ScalarType::Enum(_) => "_enum",
            ScalarType::Domain(_) => "_domain",
            ScalarType::Record => "_record",
            ScalarType::Composite(_) => "_composite",
            ScalarType::Range(k) => k.array_udt(false),
            ScalarType::Multirange(k) => k.array_udt(true),
            ScalarType::Base(BaseKind::Citext) => "_citext",
            ScalarType::Base(BaseKind::Hstore) => "_hstore",
            ScalarType::Base(BaseKind::Ltree) => "_ltree",
            ScalarType::Base(BaseKind::Lquery) => "_lquery",
            ScalarType::Base(BaseKind::Ltxtquery) => "_ltxtquery",
        }
    }
}

impl fmt::Display for DataType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DataType::Varchar(Some(n)) => write!(f, "character varying({n})"),
            DataType::Char(Some(n)) => write!(f, "character({n})"),
            DataType::Numeric(Some((p, s))) => write!(f, "numeric({p},{s})"),
            DataType::Vector(Some(n)) | DataType::HalfVec(Some(n)) | DataType::SparseVec(Some(n)) | DataType::Bit(Some(n))
            | DataType::VarBit(Some(n)) => write!(f, "{}({n})", self.base_name()),
            DataType::Array(a) => write!(f, "{}[]", a.element()),
            DataType::Time(p @ 0..6) => write!(f, "time({p}) without time zone"),
            DataType::TimeTz(p @ 0..6) => write!(f, "time({p}) with time zone"),
            DataType::Timestamp(p @ 0..6) => write!(f, "timestamp({p}) without time zone"),
            DataType::Timestamptz(p @ 0..6) => write!(f, "timestamp({p}) with time zone"),
            DataType::Interval(fields, p) => {
                f.write_str("interval")?;
                if *fields != IntervalFields::All {
                    write!(f, " {fields}")?;
                }
                match p {
                    Some(p) => write!(f, "({p})"),
                    None => Ok(()),
                }
            }
            t => f.write_str(t.base_name()),
        }
    }
}

impl DataType {
    /// Typ tablicy o elementach tego typu (tablica tablic to ta sama tablica, jak w PostgreSQL).
    pub const fn array_of(self) -> DataType {
        let s = match self {
            DataType::Array(a) => return DataType::Array(a),
            DataType::Boolean => ScalarType::Boolean,
            DataType::SmallInt => ScalarType::SmallInt,
            DataType::Integer => ScalarType::Integer,
            DataType::BigInt => ScalarType::BigInt,
            DataType::Double => ScalarType::Double,
            DataType::Real => ScalarType::Real,
            DataType::Text => ScalarType::Text,
            DataType::Char(n) => ScalarType::Char(n),
            DataType::Varchar(n) => ScalarType::Varchar(n),
            DataType::Bytea => ScalarType::Bytea,
            DataType::Numeric(p) => ScalarType::Numeric(p),
            DataType::Date => ScalarType::Date,
            DataType::Time(p) => ScalarType::Time(p),
            DataType::Timestamp(p) => ScalarType::Timestamp(p),
            DataType::Timestamptz(p) => ScalarType::Timestamptz(p),
            DataType::Uuid => ScalarType::Uuid,
            DataType::TimeTz(p) => ScalarType::TimeTz(p),
            DataType::Inet => ScalarType::Inet,
            DataType::Cidr => ScalarType::Cidr,
            DataType::MacAddr => ScalarType::MacAddr,
            DataType::MacAddr8 => ScalarType::MacAddr8,
            DataType::Money => ScalarType::Money,
            DataType::Xml => ScalarType::Xml,
            DataType::Geo(k) => ScalarType::Geo(k),
            DataType::Oid => ScalarType::Oid,
            DataType::Reg(k) => ScalarType::Reg(k),
            DataType::Json => ScalarType::Json,
            DataType::Jsonb => ScalarType::Jsonb,
            DataType::Jsonpath => ScalarType::Jsonpath,
            DataType::Interval(f, p) => ScalarType::Interval(f, p),
            DataType::TsVector => ScalarType::TsVector,
            DataType::TsQuery => ScalarType::TsQuery,
            DataType::RefCursor => ScalarType::RefCursor,
            DataType::Vector(n) => ScalarType::Vector(n),
            DataType::HalfVec(n) => ScalarType::HalfVec(n),
            DataType::SparseVec(n) => ScalarType::SparseVec(n),
            DataType::Bit(n) => ScalarType::Bit(n),
            DataType::VarBit(n) => ScalarType::VarBit(n),
            DataType::Enum(id) => ScalarType::Enum(id),
            DataType::Domain(id) => ScalarType::Domain(id),
            DataType::Record => ScalarType::Record,
            DataType::Composite(id) => ScalarType::Composite(id),
            DataType::Range(k) => ScalarType::Range(k),
            DataType::Base(k) => ScalarType::Base(k),
            DataType::Multirange(k) => ScalarType::Multirange(k),
        };
        DataType::Array(ArrayType(s))
    }

    /// Czy wartość tego typu trzeba sprawdzać przy zapisie: domena, tablica domen albo typ złożony z domeną w środku?
    #[inline]
    pub(crate) fn has_domain(self) -> bool {
        match self {
            DataType::Domain(_) => true,
            DataType::Composite(id) => composite::has_domain(id),
            DataType::Array(a) => a.element().has_domain(),
            DataType::Range(RangeKind::User(id)) | DataType::Multirange(RangeKind::User(id)) => range_type::with(id, |r| r.has_domain).unwrap_or(false),
            _ => false,
        }
    }

    /// Wiersz: `record` albo typ złożony użytkownika (także domena nad nim).
    pub(crate) fn is_row(self) -> bool {
        matches!(self.unwrap_domain(), DataType::Record | DataType::Composite(_))
    }

    /// Czy typ sam albo w środku (element tablicy, domena, atrybut typu złożonego) jest taki, jak pyta `f`?
    pub(crate) fn holds(self, f: &dyn Fn(DataType) -> bool) -> bool {
        if f(self) {
            return true;
        }
        match self {
            DataType::Domain(id) => domain::get(id).is_some_and(|d| d.base_type.holds(f)),
            DataType::Array(a) => a.element().holds(f),
            DataType::Range(k) | DataType::Multirange(k) => k.element().holds(f),
            DataType::Composite(id) => composite::get(id).is_some_and(|c| c.def.attributes.iter().any(|a| a.ty.holds(f))),
            _ => false,
        }
    }

    /// Rozpakowuje najwyższy poziom domeny do `root_type` (bez alokacji dla innych typów).
    pub(crate) fn unwrap_domain(self) -> DataType {
        match self {
            DataType::Domain(id) => domain::root_type(id),
            t => t,
        }
    }

    /// Typ zapisu w wierszu, indeksie i protokole (rozpakowuje zarówno domenę, jak i element tablicy domen).
    #[inline]
    pub(crate) fn storage_type(self) -> DataType {
        match self {
            DataType::Domain(_) | DataType::Array(_) => self.stored(),
            t => t,
        }
    }

    fn stored(self) -> DataType {
        match self {
            DataType::Domain(id) => {
                let root = domain::root_type(id);
                if matches!(root, DataType::Domain(_)) {
                    root
                } else {
                    root.storage_type()
                }
            }
            DataType::Array(a) => match a.element() {
                DataType::Domain(id) => {
                    let root = domain::root_type(id);
                    if matches!(root, DataType::Domain(_)) {
                        self
                    } else {
                        root.array_of()
                    }
                }
                _ => self,
            },
            t => t,
        }
    }

    /// Typ elementów tablicy; `None` dla innych typów.
    pub fn element(self) -> Option<DataType> {
        match self {
            DataType::Array(a) => Some(a.element()),
            DataType::Domain(id) => {
                let root = domain::root_type(id);
                if matches!(root, DataType::Array(_)) { root.element() } else { None }
            }
            _ => None,
        }
    }

    /// Typ tego, co daje `x[i]`: element tablicy, część figury (`point[0]`) albo wartość `hstore['k']`.
    pub(crate) fn subscript_type(self) -> Option<DataType> {
        match self.storage_type() {
            DataType::Geo(k) => k.part(),
            DataType::Base(BaseKind::Hstore) => Some(DataType::Text),
            _ => self.element(),
        }
    }

    pub fn is_array(self) -> bool {
        matches!(self.unwrap_domain(), DataType::Array(_))
    }

    /// Nazwa do komunikatów: jak `base_name`, a typ użytkownika pod własną nazwą.
    pub(crate) fn shown(self) -> Cow<'static, str> {
        match self.element().unwrap_or(self) {
            DataType::Enum(_) | DataType::Domain(_) | DataType::Composite(_) | DataType::Range(RangeKind::User(_)) | DataType::Multirange(RangeKind::User(_)) | DataType::Base(_) => super::enum_type::display_type_name(self).into(),
            _ => self.base_name().into(),
        }
    }

    /// Nazwa bez parametrów (tak PostgreSQL pisze typ w komunikatach o niezgodności). Do komunikatów bierz `shown`.
    pub(crate) fn base_name(self) -> &'static str {
        match self {
            DataType::Boolean => "boolean",
            DataType::SmallInt => "smallint",
            DataType::Integer => "integer",
            DataType::BigInt => "bigint",
            DataType::Double => "double precision",
            DataType::Real => "real",
            DataType::Text => "text",
            DataType::Char(_) => "character",
            DataType::Varchar(_) => "character varying",
            DataType::Bytea => "bytea",
            DataType::Numeric(_) => "numeric",
            DataType::Date => "date",
            DataType::Time(_) => "time without time zone",
            DataType::TimeTz(_) => "time with time zone",
            DataType::Inet => "inet",
            DataType::Cidr => "cidr",
            DataType::MacAddr => "macaddr",
            DataType::MacAddr8 => "macaddr8",
            DataType::Money => "money",
            DataType::Xml => "xml",
            DataType::Geo(k) => k.name(),
            DataType::Oid => "oid",
            DataType::Reg(k) => k.name(),
            DataType::Timestamp(_) => "timestamp without time zone",
            DataType::Timestamptz(_) => "timestamp with time zone",
            DataType::Uuid => "uuid",
            DataType::Json => "json",
            DataType::Jsonb => "jsonb",
            DataType::Jsonpath => "jsonpath",
            DataType::Interval(..) => "interval",
            DataType::TsVector => "tsvector",
            DataType::TsQuery => "tsquery",
            DataType::RefCursor => "refcursor",
            DataType::Vector(_) => "vector",
            DataType::HalfVec(_) => "halfvec",
            DataType::SparseVec(_) => "sparsevec",
            DataType::Bit(_) => "bit",
            DataType::VarBit(_) => "bit varying",
            DataType::Enum(_) => "enum",
            DataType::Domain(_) => "domain",
            DataType::Record => "record",
            DataType::Composite(_) => "composite",
            DataType::Base(k) => k.name(),
            DataType::Range(k) => k.base_name(false),
            DataType::Multirange(k) => k.base_name(true),
            DataType::Array(a) => a.base_name(),
        }
    }

    /// Wewnętrzna nazwa PostgreSQL (nazwa kolumny wyniku dla `SELECT 1::int`).
    /// Nazwa jak `udt_name` w `information_schema` (tablica: `_` + nazwa elementu, np. `_int4`).
    pub(crate) fn udt_name(self) -> &'static str {
        match self {
            DataType::Array(a) => a.udt_name(),
            t => t.internal_name(),
        }
    }

    pub(crate) fn internal_name(self) -> &'static str {
        match self {
            DataType::Boolean => "bool",
            DataType::SmallInt => "int2",
            DataType::Integer => "int4",
            DataType::BigInt => "int8",
            DataType::Double => "float8",
            DataType::Real => "float4",
            DataType::Text => "text",
            DataType::Char(_) => "bpchar",
            DataType::Varchar(_) => "varchar",
            DataType::Bytea => "bytea",
            DataType::Numeric(_) => "numeric",
            DataType::Date => "date",
            DataType::Time(_) => "time",
            DataType::TimeTz(_) => "timetz",
            DataType::Inet => "inet",
            DataType::Cidr => "cidr",
            DataType::MacAddr => "macaddr",
            DataType::MacAddr8 => "macaddr8",
            DataType::Money => "money",
            DataType::Xml => "xml",
            DataType::Geo(k) => k.name(),
            DataType::Oid => "oid",
            DataType::Reg(k) => k.name(),
            DataType::Timestamp(_) => "timestamp",
            DataType::Timestamptz(_) => "timestamptz",
            DataType::Uuid => "uuid",
            DataType::Json => "json",
            DataType::Jsonb => "jsonb",
            DataType::Jsonpath => "jsonpath",
            DataType::Interval(..) => "interval",
            DataType::TsVector => "tsvector",
            DataType::TsQuery => "tsquery",
            DataType::RefCursor => "refcursor",
            DataType::Vector(_) => "vector",
            DataType::HalfVec(_) => "halfvec",
            DataType::SparseVec(_) => "sparsevec",
            DataType::Bit(_) => "bit",
            DataType::VarBit(_) => "varbit",
            DataType::Enum(_) => "enum",
            DataType::Domain(_) => "domain",
            DataType::Record => "record",
            DataType::Composite(_) => "composite",
            DataType::Base(k) => k.name(),
            DataType::Range(k) => k.base_name(false),
            DataType::Multirange(k) => k.base_name(true),
            // `'{1}'::int[]` ma w PostgreSQL kolumnę `int4` (nazwa z typu w rzutowaniu)
            DataType::Array(a) => a.element().internal_name(),
        }
    }

    pub(crate) fn is_int(self) -> bool {
        matches!(self.unwrap_domain(), DataType::SmallInt | DataType::Integer | DataType::BigInt)
    }

    pub(crate) fn is_number(self) -> bool {
        let t = self.unwrap_domain();
        t.is_int() || matches!(t, DataType::Double | DataType::Real | DataType::Numeric(_))
    }

    pub(crate) fn is_float(self) -> bool {
        matches!(self.unwrap_domain(), DataType::Double | DataType::Real)
    }

    /// Data lub znacznik czasu (nie sama godzina).
    pub(crate) fn is_moment(self) -> bool {
        matches!(self.unwrap_domain(), DataType::Date | DataType::Timestamp(_) | DataType::Timestamptz(_))
    }

    /// Sama godzina, bez strefy albo ze strefą.
    pub(crate) fn is_clock(self) -> bool {
        matches!(self.unwrap_domain(), DataType::Time(_) | DataType::TimeTz(_))
    }

    /// `inet` albo `cidr`.
    pub(crate) fn is_net(self) -> bool {
        matches!(self.unwrap_domain(), DataType::Inet | DataType::Cidr)
    }

    /// `macaddr` albo `macaddr8`.
    pub(crate) fn is_mac(self) -> bool {
        matches!(self.unwrap_domain(), DataType::MacAddr | DataType::MacAddr8)
    }

    /// `oid` albo `reg*`.
    pub(crate) fn is_oid(self) -> bool {
        matches!(self.unwrap_domain(), DataType::Oid | DataType::Reg(_))
    }

    /// Ten sam typ bez parametrów: `VARCHAR(5)` → `VARCHAR`, `NUMERIC(4,2)` → `NUMERIC`.
    pub(crate) fn general(self) -> DataType {
        match self {
            DataType::Varchar(_) => DataType::Varchar(None),
            DataType::Char(_) => DataType::Char(None),
            DataType::Numeric(_) => DataType::Numeric(None),
            DataType::Time(_) => DataType::Time(6),
            DataType::TimeTz(_) => DataType::TimeTz(6),
            DataType::Timestamp(_) => DataType::Timestamp(6),
            DataType::Timestamptz(_) => DataType::Timestamptz(6),
            DataType::Interval(..) => DataType::Interval(IntervalFields::All, None),
            DataType::Vector(_) => DataType::Vector(None),
            DataType::HalfVec(_) => DataType::HalfVec(None),
            DataType::SparseVec(_) => DataType::SparseVec(None),
            DataType::Bit(_) => DataType::Bit(None),
            DataType::VarBit(_) => DataType::VarBit(None),
            DataType::Array(a) => a.element().general().array_of(),
            t => t,
        }
    }

    /// Rodzaj zakresu i czy to wielozakres (także domena nad nimi).
    pub(crate) fn range_kind(self) -> Option<(RangeKind, bool)> {
        match self.unwrap_domain() {
            DataType::Range(k) => Some((k, false)),
            DataType::Multirange(k) => Some((k, true)),
            _ => None,
        }
    }

    /// `bit` albo `bit varying`.
    pub(crate) fn is_bits(self) -> bool {
        matches!(self.unwrap_domain(), DataType::Bit(_) | DataType::VarBit(_))
    }

    /// `vector`, `halfvec` albo `sparsevec`.
    pub(crate) fn is_vector(self) -> bool {
        matches!(self.unwrap_domain(), DataType::Vector(_) | DataType::HalfVec(_) | DataType::SparseVec(_))
    }

    /// Długość `bit(n)`/`bit varying(n)`.
    pub(crate) fn bit_len(self) -> Option<u32> {
        match self.unwrap_domain() {
            DataType::Bit(n) | DataType::VarBit(n) => n,
            _ => None,
        }
    }

    pub(crate) fn is_string(self) -> bool {
        matches!(self.unwrap_domain(), DataType::Text | DataType::Varchar(_) | DataType::Char(_) | DataType::Base(BaseKind::Citext))
    }

    /// Typ, który podaje [`Value::data_type`] dla wartości tego typu: `citext` jest zwykłym tekstem.
    pub(crate) fn value_type(self) -> DataType {
        if let DataType::Base(BaseKind::Citext) = self { DataType::Text } else { self }
    }

    /// `citext` albo tablica takich: porównania zawsze pomijają wielkość liter.
    pub(crate) fn folds_case(self) -> bool {
        let t = self.storage_type();
        t.element().unwrap_or(t) == DataType::Base(BaseKind::Citext)
    }

    /// Typ podlegający regułom sortowania (`text`, `varchar`, `char` oraz ich tablice). `citext` ma swoje na stałe ([`Self::folds_case`]).
    pub(crate) fn is_collatable(self) -> bool {
        (self.is_string() || self.element().is_some_and(DataType::is_string)) && !self.folds_case()
    }

    /// Sprawdza, czy typ ma kolejność (`ordering`) albo choć równość – potrzebne w ORDER BY,
    /// GROUP BY, DISTINCT, UNION itd. Nie mają ich `json`, `jsonpath`, `xml`, `refcursor` i typy geometryczne (ich `=` to
    /// tylko operator, bez klasy dla kluczy).
    pub(crate) fn require(self, ordering: bool) -> crate::error::Result<()> {
        let s = self.storage_type();
        if let DataType::Composite(id) = s.element().unwrap_or(s) {
            return composite::get(id).map_or(Ok(()), |c| c.shape.check_comparable(!ordering));
        }
        if let DataType::Range(RangeKind::User(_)) | DataType::Multirange(RangeKind::User(_)) = s.element().unwrap_or(s) {
            return s.element().unwrap_or(s).range_kind().map_or(Ok(()), |(k, _)| k.element().require(ordering));
        }
        if !matches!(s.element().unwrap_or(s), DataType::Json | DataType::Jsonpath | DataType::Xml | DataType::RefCursor | DataType::Geo(_) | DataType::Base(BaseKind::Lquery | BaseKind::Ltxtquery)) {
            return Ok(());
        }
        let what = if ordering { "an ordering" } else { "an equality" };
        Err(crate::error::sql_err("42883", format!("could not identify {what} operator for type {}", s.shown())))
    }

    /// Czy wartości obu typów można porównywać operatorami `=`, `<` itd.
    /// `json` nie ma nawet równości (jak w PostgreSQL); `jsonb` porównuje się tylko z `jsonb`.
    pub(crate) fn comparable(self, other: DataType) -> bool {
        let (a, b) = (self.storage_type(), other.storage_type());
        if let (DataType::Geo(a), DataType::Geo(b)) = (a, b) {
            return a == b;
        }
        if a.require(false).is_err() || b.require(false).is_err() {
            return false;
        }
        if let (Some(ea), Some(eb)) = (a.element(), b.element()) {
            return ea.comparable(eb);
        }
        (a.is_number() && b.is_number())
            || (a.is_string() && b.is_string())
            || (a.is_moment() && b.is_moment())
            || (a.is_bits() && b.is_bits())
            || (a.is_row() && b.is_row())
            || (a.is_clock() && b.is_clock())
            || (a.is_net() && b.is_net())
            || ((a.is_oid() || b.is_oid()) && (a.is_oid() || a.is_int()) && (b.is_oid() || b.is_int()))
            || a.general() == b.general()
    }
}

/// Wartość SQL: parametr zapytania albo komórka wyniku.
///
/// Parametr ma typ swojej wartości (`1.into()` to `INTEGER`, `1i64.into()` to `BIGINT`,
/// `"x".into()` to `TEXT`); `Value::Null` pasuje do każdego typu.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Value {
    Null,
    Boolean(bool),
    SmallInt(i16),
    Integer(i32),
    BigInt(i64),
    Double(f64),
    /// `REAL`
    Real(f32),
    /// `TEXT` i `VARCHAR`
    Text(String),
    /// `CHAR(n)`: tekst już dopełniony spacjami (tak go widać w wyniku); porównania pomijają spacje na końcu.
    Char(String),
    Bytea(Vec<u8>),
    Numeric(Numeric),
    /// Dni od 1970-01-01 (jak `LocalDate.toEpochDay()` w Javie).
    Date(i32),
    /// Mikrosekundy od północy.
    Time(i64),
    /// Mikrosekundy od 1970-01-01 00:00, bez strefy czasowej.
    Timestamp(i64),
    /// Mikrosekundy od 1970-01-01 00:00 UTC.
    Timestamptz(i64),
    Uuid([u8; 16]),
    Json(Json),
    Jsonb(Jsonb),
    /// `jsonpath`: kanoniczny tekst ścieżki (jak `to_string` z parsera).
    Jsonpath(String),
    /// `INTERVAL`: miesiące, dni i mikrosekundy (jak w PostgreSQL).
    Interval(Interval),
    TsVector(TsVector),
    TsQuery(TsQuery),
    /// `vector` (pgvector).
    Vector(Vector),
    /// `halfvec` (pgvector).
    HalfVec(HalfVec),
    /// `sparsevec` (pgvector).
    SparseVec(SparseVec),
    /// `bit(n)` i `bit varying(n)`.
    Bit(BitString),
    /// Wartość typu wyliczeniowego użytkownika (`ENUM`); etykieta i kolejność są współdzielone z katalogiem.
    Enum(Arc<EnumLabel>),
    /// Wiersz (`ROW(1, 'a')`). W `Box` jak tablica.
    Record(Box<Record>),
    /// Zakres (`int4range`, `daterange`...).
    Range(Arc<Range>),
    /// Lista rozłącznych zakresów (`int4multirange`...).
    Multirange(Arc<Multirange>),
    /// `TIME WITH TIME ZONE`
    TimeTz(TimeTz),
    /// `INET` i `CIDR`
    Inet(Inet),
    /// `MACADDR` i `MACADDR8`
    Mac(Mac),
    /// Tablica (`integer[]` itd.). W `Box`, żeby nie powiększać `Value`.
    Array(Box<Array>),
    /// `MONEY`: kwota w setnych częściach waluty.
    Money(Money),
    Xml(Xml),
    /// Typy geometryczne: `POINT`, `LSEG`, `PATH`, `BOX`, `POLYGON`, `LINE`, `CIRCLE`.
    Geo(Box<Geometry>),
    /// Numer obiektu w `pg_catalog`.
    Oid(u32),
    /// `regclass`, `regtype`...: numer i nazwa obiektu.
    Reg(Box<Reg>),
    /// `hstore`: mapa par klucz–wartość.
    Hstore(Box<Hstore>),
    /// `ltree`: ścieżka etykiet.
    Ltree(Box<Ltree>),
    /// `lquery`: wzorzec ścieżki etykiet.
    Lquery(Box<Lquery>),
    /// `ltxtquery`: zapytanie logiczne na etykietach.
    Ltxtquery(Box<Ltxtquery>),
}

// `Value` jest w każdym wierszu i wyniku: nowe warianty nie mogą go powiększać (rzadkie i duże – w `Box`).
const _: () = assert!(std::mem::size_of::<Value>() == 32);

macro_rules! value_from {
    ($($t:ty => $v:ident),*) => {$(
        impl From<$t> for Value {
            fn from(v: $t) -> Value {
                Value::$v(v.into())
            }
        }
    )*};
}
value_from!(bool => Boolean, i16 => SmallInt, i32 => Integer, i64 => BigInt, f64 => Double,
            &str => Text, String => Text, &[u8] => Bytea, Vec<u8> => Bytea, Numeric => Numeric,
            Json => Json, Jsonb => Jsonb, Interval => Interval, TsVector => TsVector, TsQuery => TsQuery,
            Vector => Vector, HalfVec => HalfVec, SparseVec => SparseVec, BitString => Bit, TimeTz => TimeTz, Inet => Inet, Mac => Mac, Money => Money, Xml => Xml);

impl From<Geometry> for Value {
    fn from(g: Geometry) -> Value {
        Value::Geo(Box::new(g))
    }
}

impl From<Array> for Value {
    fn from(a: Array) -> Value {
        Value::Array(Box::new(a))
    }
}

impl From<Hstore> for Value {
    fn from(h: Hstore) -> Value {
        Value::Hstore(Box::new(h))
    }
}

impl From<Ltree> for Value {
    fn from(l: Ltree) -> Value {
        Value::Ltree(Box::new(l))
    }
}

impl From<Lquery> for Value {
    fn from(q: Lquery) -> Value {
        Value::Lquery(Box::new(q))
    }
}

impl From<Ltxtquery> for Value {
    fn from(q: Ltxtquery) -> Value {
        Value::Ltxtquery(Box::new(q))
    }
}

/// Chwila w czasie jako `TIMESTAMPTZ`.
impl From<std::time::SystemTime> for Value {
    fn from(t: std::time::SystemTime) -> Value {
        let us = |d: std::time::Duration| i64::try_from(d.as_micros()).unwrap_or(i64::MAX);
        Value::Timestamptz(match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => us(d),
            Err(e) => -us(e.duration()),
        })
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Value {
        v.map_or(Value::Null, Into::into)
    }
}

/// Tekst wartości w formacie PostgreSQL (`NULL` jako `NULL`).
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("NULL"),
            Value::Boolean(b) => write!(f, "{b}"),
            Value::SmallInt(n) => write!(f, "{n}"),
            Value::Integer(n) => write!(f, "{n}"),
            Value::BigInt(n) => write!(f, "{n}"),
            Value::Double(d) => f.write_str(&float_to_text((*d).into(), 15)),
            Value::Real(r) => f.write_str(&float_to_text(Float::Real(*r), 6)),
            Value::Text(s) | Value::Char(s) => f.write_str(s),
            Value::Bytea(b) => {
                f.write_str("\\x")?;
                b.iter().try_for_each(|x| write!(f, "{x:02x}"))
            }
            Value::Numeric(n) => write!(f, "{n}"),
            Value::Date(d) => f.write_str(&datetime::date_text(*d)),
            Value::Time(t) => f.write_str(&datetime::time_text(*t)),
            Value::Timestamp(t) => f.write_str(&datetime::timestamp_text(*t)),
            Value::Timestamptz(t) => f.write_str(&zone::timestamptz_text(*t, false)),
            Value::Uuid(u) => u.iter().enumerate().try_for_each(|(i, x)| {
                write!(f, "{}{x:02x}", if matches!(i, 4 | 6 | 8 | 10) { "-" } else { "" })
            }),
            Value::Json(j) => write!(f, "{j}"),
            Value::Jsonb(j) => write!(f, "{j}"),
            Value::Jsonpath(p) => f.write_str(p),
            Value::Interval(i) => write!(f, "{i}"),
            Value::TsVector(v) => write!(f, "{v}"),
            Value::TsQuery(q) => write!(f, "{q}"),
            Value::Vector(v) => write!(f, "{v}"),
            Value::HalfVec(v) => write!(f, "{v}"),
            Value::SparseVec(v) => write!(f, "{v}"),
            Value::Bit(b) => write!(f, "{b}"),
            Value::Enum(e) => f.write_str(&e.label),
            Value::Array(a) => write!(f, "{a}"),
            Value::Record(r) => write!(f, "{r}"),
            Value::Range(r) => write!(f, "{r}"),
            Value::Multirange(m) => write!(f, "{m}"),
            Value::Hstore(h) => write!(f, "{h}"),
            Value::Ltree(l) => write!(f, "{l}"),
            Value::Lquery(q) => write!(f, "{q}"),
            Value::Ltxtquery(q) => write!(f, "{q}"),
            Value::TimeTz(t) => write!(f, "{t}"),
            Value::Inet(a) => write!(f, "{a}"),
            Value::Mac(a) => write!(f, "{a}"),
            Value::Money(m) => write!(f, "{m}"),
            Value::Xml(x) => write!(f, "{x}"),
            Value::Geo(g) => write!(f, "{g}"),
            Value::Oid(n) => write!(f, "{n}"),
            Value::Reg(r) => write!(f, "{r}"),
        }
    }
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Liczba całkowita dowolnej szerokości.
    #[inline] // każde działanie i porównanie liczb całkowitych
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Value::SmallInt(n) => Some(n.into()),
            Value::Integer(n) => Some(n.into()),
            Value::BigInt(n) => Some(n),
            Value::Oid(n) => Some(n.into()),
            Value::Reg(ref r) => Some(r.oid.into()),
            _ => None,
        }
    }

    /// Dowolna liczba jako `f64` (dla `NUMERIC` najbliższa).
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Double(d) => Some(*d),
            Value::Real(r) => Some((*r).into()),
            Value::Numeric(n) => Some(n.to_f64()),
            _ => self.as_i64().map(|n| n as f64),
        }
    }

    /// Tekst; dla `CHAR(n)` bez spacji na końcu – jak po rzutowaniu na `text` w PostgreSQL.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s),
            Value::Char(s) => Some(s.trim_end_matches(' ')),
            Value::Enum(e) => Some(&e.label),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Value::Boolean(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Bytea(b) => Some(b),
            _ => None,
        }
    }

    /// Liczba całkowita lub `NUMERIC` jako dokładna liczba dziesiętna.
    pub fn as_numeric(&self) -> Option<Numeric> {
        match self {
            Value::Numeric(n) => Some(n.clone()),
            _ => self.as_i64().map(Numeric::from),
        }
    }

    /// Data lub znacznik czasu w mikrosekundach od 1970-01-01.
    fn is_float(&self) -> bool {
        matches!(self, Value::Double(_) | Value::Real(_))
    }

    pub(crate) fn as_moment(&self) -> Option<i64> {
        match *self {
            Value::Date(d) => Some(datetime::midnight(d)),
            Value::Timestamp(t) | Value::Timestamptz(t) => Some(t),
            _ => None,
        }
    }

    /// Wartość z zewnątrz (parametr): tekst bez znaku zero, daty w obsługiwanym zakresie.
    pub(crate) fn validate(&self) -> Result<()> {
        match *self {
            Value::Text(ref s) | Value::Char(ref s) if s.contains('\0') => {
                Err(sql_err("22021", "invalid byte sequence for encoding \"UTF8\": 0x00"))
            }
            Value::Jsonpath(ref s) => super::jsonpath::parse(s).map(drop),
            Value::Date(d) if !datetime::is_finite_date(d) => Ok(()),
            Value::Date(d) => datetime::check_date(d.into()).map(drop),
            Value::Time(t) if !(0..=DAY).contains(&t) => Err(sql_err("22008", "time out of range")),
            Value::Timestamp(t) | Value::Timestamptz(t) => datetime::check_any_timestamp(t).map(drop),
            Value::TimeTz(t) => t.check().map(drop),
            // czy definicja typu jest nadal taka sama, sprawdza `composite::check_params` już przy wykonaniu
            Value::Record(ref r) if matches!(r.data_type(), DataType::Composite(_)) => r.values().iter().try_for_each(Value::validate),
            Value::Range(ref r) => r.validate(),
            Value::Multirange(ref m) => m.validate(),
            Value::Hstore(ref h) => {
                for (k, v) in h.pairs() {
                    if k.contains('\0') || v.as_ref().is_some_and(|s| s.contains('\0')) {
                        return Err(sql_err("22021", "invalid byte sequence for encoding \"UTF8\": 0x00"));
                    }
                }
                Ok(())
            }
            Value::Record(_) => Err(sql_err("0A000", "a row value cannot be used as a parameter")),
            Value::Array(ref a) => {
                let elem = a.element_type();
                if elem == DataType::Record {
                    return Err(sql_err("0A000", "a row value cannot be used as a parameter"));
                }
                array::check_dims(a.dims(), a.elements().len())?;
                let matches = |t: DataType| {
                    t.element().is_none()
                        && (t.general() == elem
                            || (t == DataType::Text && matches!(elem, DataType::Varchar(_) | DataType::Base(BaseKind::Citext)))
                            || (matches!(t, DataType::Bit(_)) && matches!(elem, DataType::VarBit(_))))
                };
                for v in a.elements() {
                    match v.data_type() {
                        None => {}
                        Some(t) if matches(t) => v.validate()?,
                        Some(t) => {
                            let msg = format!("array element of type {} does not match array type {}", t.shown(), elem.array_of());
                            return Err(sql_err("22023", msg));
                        }
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Typ wartości; `None` dla NULL.
    pub(crate) fn data_type(&self) -> Option<DataType> {
        Some(match self {
            Value::Null => return None,
            Value::Boolean(_) => DataType::Boolean,
            Value::SmallInt(_) => DataType::SmallInt,
            Value::Integer(_) => DataType::Integer,
            Value::BigInt(_) => DataType::BigInt,
            Value::Double(_) => DataType::Double,
            Value::Real(_) => DataType::Real,
            Value::Text(_) => DataType::Text,
            Value::Char(_) => DataType::Char(None),
            Value::Bytea(_) => DataType::Bytea,
            Value::Numeric(_) => DataType::Numeric(None),
            Value::Date(_) => DataType::Date,
            Value::Time(_) => DataType::Time(6),
            Value::Timestamp(_) => DataType::Timestamp(6),
            Value::Timestamptz(_) => DataType::Timestamptz(6),
            Value::Uuid(_) => DataType::Uuid,
            Value::TimeTz(_) => DataType::TimeTz(6),
            Value::Inet(a) => if a.is_cidr() { DataType::Cidr } else { DataType::Inet },
            Value::Mac(a) => a.data_type(),
            Value::Money(_) => DataType::Money,
            Value::Xml(_) => DataType::Xml,
            Value::Geo(g) => DataType::Geo(g.kind()),
            Value::Oid(_) => DataType::Oid,
            Value::Reg(r) => DataType::Reg(r.kind),
            Value::Json(_) => DataType::Json,
            Value::Jsonb(_) => DataType::Jsonb,
            Value::Jsonpath(_) => DataType::Jsonpath,
            Value::Interval(_) => DataType::Interval(IntervalFields::All, None),
            Value::TsVector(_) => DataType::TsVector,
            Value::TsQuery(_) => DataType::TsQuery,
            Value::Vector(_) => DataType::Vector(None),
            Value::HalfVec(_) => DataType::HalfVec(None),
            Value::SparseVec(_) => DataType::SparseVec(None),
            Value::Bit(_) => DataType::Bit(None),
            Value::Enum(e) => DataType::Enum(e.type_id),
            Value::Array(a) => a.element_type().array_of(),
            Value::Record(r) => r.data_type(),
            Value::Range(r) => DataType::Range(r.kind()),
            Value::Multirange(m) => DataType::Multirange(m.kind()),
            Value::Hstore(_) => DataType::Base(BaseKind::Hstore),
            Value::Ltree(_) => DataType::Base(BaseKind::Ltree),
            Value::Lquery(_) => DataType::Base(BaseKind::Lquery),
            Value::Ltxtquery(_) => DataType::Base(BaseKind::Ltxtquery),
        })
    }
}

/// Liczba całkowita w typie `t`, z kontrolą zakresu.
pub(crate) fn int_value(n: i64, t: DataType) -> Result<Value> {
    let v = match t {
        DataType::SmallInt => i16::try_from(n).ok().map(Value::SmallInt),
        DataType::Integer => i32::try_from(n).ok().map(Value::Integer),
        _ => Some(Value::BigInt(n)),
    };
    v.ok_or_else(|| out_of_range(t))
}

pub(crate) fn out_of_range(t: DataType) -> Error {
    sql_err("22003", format!("{} out of range", t.base_name()))
}

/// Porównanie dwóch wartości porównywalnych typów (binder sprawdził zgodność).
/// NaN jest równy sobie i większy od wszystkiego – jak w PostgreSQL. Tekst: po bajtach UTF-8.
pub(crate) fn compare(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Text(_) | Value::Char(_), Value::Text(_) | Value::Char(_)) => {
            let (a, b) = (a.as_str().unwrap_or_default(), b.as_str().unwrap_or_default());
            a.as_bytes().cmp(b.as_bytes())
        }
        (Value::Bytea(a), Value::Bytea(b)) => a.cmp(b),
        (Value::Boolean(a), Value::Boolean(b)) => a.cmp(b),
        (Value::Uuid(a), Value::Uuid(b)) => a.cmp(b),
        (Value::Jsonb(a), Value::Jsonb(b)) => json::compare(a, b),
        (Value::Time(a), Value::Time(b)) => a.cmp(b),
        (Value::TimeTz(_) | Value::Time(_), Value::TimeTz(_) | Value::Time(_)) => {
            let order = |v: &Value| as_timetz(v).order();
            order(a).cmp(&order(b))
        }
        (Value::Inet(a), Value::Inet(b)) => a.compare(b),
        (Value::Mac(a), Value::Mac(b)) => a.cmp(b),
        (Value::Geo(a), Value::Geo(b)) => a.compare(b),
        (Value::Money(a), Value::Money(b)) => a.cmp(b),
        (Value::Interval(a), Value::Interval(b)) => a.span().cmp(&b.span()),
        // kolejność postaci binarnej – nasza, nie PostgreSQL (opis w tsearch.rs); równość jak w PostgreSQL
        (Value::TsVector(a), Value::TsVector(b)) => {
            let (mut x, mut y) = (Vec::new(), Vec::new());
            a.encode(&mut x);
            b.encode(&mut y);
            x.cmp(&y)
        }
        (Value::TsQuery(a), Value::TsQuery(b)) => {
            let (mut x, mut y) = (Vec::new(), Vec::new());
            a.encode(&mut x);
            b.encode(&mut y);
            x.cmp(&y)
        }
        (Value::Numeric(a), Value::Numeric(b)) => a.cmp(b),
        (Value::Vector(a), Value::Vector(b)) => a.compare(b),
        (Value::HalfVec(a), Value::HalfVec(b)) => a.compare(b),
        (Value::SparseVec(a), Value::SparseVec(b)) => a.compare(b),
        (Value::Bit(a), Value::Bit(b)) => a.compare(b),
        (Value::Enum(a), Value::Enum(b)) => a.sort_order.total_cmp(&b.sort_order),
        (Value::Array(a), Value::Array(b)) => array::compare_arrays(a, b),
        (Value::Record(a), Value::Record(b)) => a.compare(b),
        (Value::Range(_) | Value::Multirange(_), Value::Range(_) | Value::Multirange(_)) => range::compare_lists(range::list(a), range::list(b)),
        (Value::Hstore(a), Value::Hstore(b)) => a.cmp(b),
        (Value::Ltree(a), Value::Ltree(b)) => a.cmp(b),
        (Value::Date(_) | Value::Timestamp(_) | Value::Timestamptz(_), _) => {
            let (a, b) = zone::aligned(a, b);
            a.cmp(&b)
        }
        _ => match (a.as_i64(), b.as_i64()) {
            (Some(a), Some(b)) => a.cmp(&b),
            _ if !a.is_float() && !b.is_float() => a.as_numeric().cmp(&b.as_numeric()),
            _ => compare_f64(a.as_f64().unwrap_or(f64::NAN), b.as_f64().unwrap_or(f64::NAN)),
        },
    }
}

/// Godzina ze strefą; godzina bez strefy dostaje strefę sesji.
pub(crate) fn as_timetz(v: &Value) -> TimeTz {
    match *v {
        Value::TimeTz(t) => t,
        Value::Time(t) => TimeTz::in_session(t),
        _ => TimeTz { time: 0, offset: 0 },
    }
}

pub(crate) fn compare_f64(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

/// Liczba do zapisu tekstowego: `real` zapisujemy własnymi cyframi (najkrótszymi dla `f32`), nie cyframi `f64`.
#[derive(Clone, Copy)]
enum Float {
    Double(f64),
    Real(f32),
}

impl From<f64> for Float {
    fn from(d: f64) -> Float {
        Float::Double(d)
    }
}

/// Tekst liczby `double precision`.
pub(crate) fn double_text(d: f64) -> String {
    float_to_text(d.into(), 15)
}

/// Tekst liczby zmiennoprzecinkowej: najkrótszy, który po odczytaniu daje tę samą liczbę. Postać wykładnicza,
/// gdy wykładnik < −4 albo ≥ `digits` (15 dla `double precision`, 6 dla `real` – jak w PostgreSQL).
fn float_to_text(x: Float, digits: i32) -> String {
    let d = match x {
        Float::Double(d) => d,
        Float::Real(r) => r.into(),
    };
    if d.is_nan() {
        return "NaN".into();
    }
    if d.is_infinite() {
        return if d > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    let (sci, plain) = match x {
        Float::Double(d) => (format!("{d:e}"), format!("{d}")),
        Float::Real(r) => (format!("{r:e}"), format!("{r}")),
    };
    let (mantissa, exp) = sci.split_once('e').expect("exponent form");
    let exp: i32 = exp.parse().expect("exponent");
    if (-4..digits).contains(&exp) {
        plain
    } else {
        format!("{mantissa}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    }
}

/// Tekst liczby `real` jak w PostgreSQL (najkrótszy dla `f32`).
pub(crate) fn real_to_text(r: f32) -> String {
    float_to_text(Float::Real(r), 6)
}

fn invalid_input(t: DataType, s: &str) -> Error {
    sql_err("22P02", format!("invalid input syntax for type {}: \"{s}\"", t.base_name()))
}

/// Białe znaki, które PostgreSQL pomija wokół liczb i wartości logicznych.
fn trim(s: &str) -> &str {
    s.trim_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C'])
}

/// Czyta wartość typu `t` z tekstu (literał `'...'` albo rzutowanie z tekstu).
pub(crate) fn parse_text(s: &str, t: DataType) -> Result<Value> {
    let t = t.storage_type();
    match t {
        DataType::Text | DataType::Varchar(None) => Ok(Value::Text(s.to_string())),
        DataType::Varchar(Some(_)) => fit_varchar(s.to_string(), t, false).map(Value::Text),
        DataType::Char(_) => fit_char(s.to_string(), t, false).map(Value::Char),
        DataType::SmallInt | DataType::Integer | DataType::BigInt => {
            let body = trim(s);
            let digits = body.strip_prefix(['+', '-']).unwrap_or(body);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                // `0x1F`, `1_000`
                let plain = super::lexer::plain_number(digits).ok_or_else(|| invalid_input(t, s))?;
                let sign = if body.starts_with('-') { "-" } else { "" };
                return parse_text(&format!("{sign}{plain}"), t).map_err(|_| sql_err("22003", format!("value \"{s}\" is out of range for type {}", t.base_name())));
            }
            body.parse::<i64>().ok().and_then(|n| int_value(n, t).ok()).ok_or_else(|| {
                sql_err("22003", format!("value \"{s}\" is out of range for type {}", t.base_name()))
            })
        }
        DataType::Double => parse_double(s, t).map(Value::Double),
        DataType::Real => parse_double(s, t).and_then(|d| real(d, || float_range(s, t))),
        DataType::Boolean => {
            let b = trim(s).to_ascii_lowercase();
            let is = |word: &str, min: usize| b.len() >= min && word.starts_with(b.as_str());
            if is("true", 1) || is("yes", 1) || is("on", 2) || b == "1" {
                Ok(Value::Boolean(true))
            } else if is("false", 1) || is("no", 1) || is("off", 2) || b == "0" {
                Ok(Value::Boolean(false))
            } else {
                Err(invalid_input(t, s))
            }
        }
        DataType::Bytea => parse_bytea(s).map(Value::Bytea),
        DataType::Numeric(_) => {
            let n = trim(s).parse::<Numeric>().map_err(|e| if e.sqlstate() == "22P02" { invalid_input(t, s) } else { e })?;
            fit(Value::Numeric(n), t)
        }
        DataType::TimeTz(_) => fit(Value::TimeTz(datetime::parse_timetz(s)?), t),
        // jak w PostgreSQL liczba ujemna zawija się (`-1` = 4294967295)
        DataType::Oid => {
            let bad = || sql_err("22P02", format!("invalid input syntax for type oid: \"{s}\""));
            let n = trim(s).parse::<i128>().map_err(|_| bad())?;
            let range = || sql_err("22003", format!("value \"{s}\" is out of range for type oid"));
            let n = i64::try_from(n).map_err(|_| range())?;
            u32::try_from(n).or_else(|_| i32::try_from(n).map(|n| n as u32)).map(Value::Oid).map_err(|_| range())
        }
        DataType::Reg(k) => super::pg::parse_reg(k, s),
        DataType::Inet | DataType::Cidr => Inet::parse(s, t == DataType::Cidr).map(Value::Inet),
        DataType::MacAddr | DataType::MacAddr8 => Mac::parse(s, t == DataType::MacAddr8).map(Value::Mac),
        DataType::Money => Money::parse(s).map(Value::Money),
        DataType::Xml => Xml::parse(s).map(Value::Xml),
        DataType::Geo(k) => Geometry::parse(s, k).map(Value::from),
        DataType::Uuid => parse_uuid(s).map(Value::Uuid).ok_or_else(|| invalid_input(t, s)),
        DataType::Json => Json::parse(s).map(Value::Json),
        DataType::Jsonb => Jsonb::parse(s).map(Value::Jsonb),
        DataType::Jsonpath => super::jsonpath::parse(s).map(|p| Value::Jsonpath(super::jsonpath::to_string(&p))),
        DataType::Date | DataType::Time(_) | DataType::Timestamp(_) | DataType::Timestamptz(_) => parse_moment(s, t),
        DataType::Interval(fields, p) => Ok(Value::Interval(interval::parse(s, fields)?.fit(fields, p)?)),
        DataType::TsVector => TsVector::parse(s).map(Value::TsVector),
        DataType::TsQuery => TsQuery::parse(s).map(Value::TsQuery),
        DataType::RefCursor | DataType::Base(BaseKind::Citext) => Ok(Value::Text(s.to_string())),
        DataType::Base(BaseKind::Hstore) => Hstore::parse(s).map(Value::from),
        DataType::Base(BaseKind::Ltree) => Ltree::parse(s).map(Value::from),
        DataType::Base(BaseKind::Lquery) => Lquery::parse(s).map(Value::from),
        DataType::Base(BaseKind::Ltxtquery) => Ltxtquery::parse(s).map(Value::from),
        DataType::Vector(n) => Vector::parse(s, n).map(Value::Vector),
        DataType::HalfVec(n) => HalfVec::parse(s, n).map(Value::HalfVec),
        DataType::SparseVec(n) => SparseVec::parse(s, n).map(Value::SparseVec),
        // literał nie jest obcinany: `'101'::bit(1)` to błąd (jak w PostgreSQL), `B'101'::bit(1)` – obcięcie
        DataType::Bit(_) | DataType::VarBit(_) => fit_bits(BitString::parse(s)?, t, false).map(Value::Bit),
        DataType::Enum(id) => enum_type::parse_enum(id, s),
        DataType::Domain(id) => Err(sql_err("42704", format!("type with id {id} does not exist"))),
        DataType::Composite(id) => {
            enum_type::note_literal(s, t);
            composite::parse(id, s)
        }
        DataType::Range(k) => {
            enum_type::note_literal(s, t);
            Range::parse(s, k).map(Value::from)
        }
        DataType::Multirange(k) => {
            enum_type::note_literal(s, t);
            Multirange::parse(s, k).map(Value::from)
        }
        DataType::Record => Err(sql_err("0A000", "input of anonymous composite types is not implemented")),
        DataType::Array(a) => {
            enum_type::note_literal(s, t);
            array::parse(s, a.element()).map(Value::from)
        }
    }
}

/// Dopasowuje ciąg bitów do `bit(n)`/`bit varying(n)`: jawne rzutowanie obcina lub dopełnia zerami, przypisanie – błąd.
fn fit_bits(b: BitString, t: DataType, explicit: bool) -> Result<BitString> {
    match t {
        DataType::Bit(Some(n)) if b.len() != n as usize => match explicit {
            true => Ok(b.resized(n as usize)),
            false => Err(bits::invalid_length(b.len(), n)),
        },
        DataType::VarBit(Some(n)) if b.len() > n as usize => match explicit {
            true => Ok(b.resized(n as usize)),
            false => Err(bits::too_long(n)),
        },
        _ => Ok(b),
    }
}

/// Liczby wektora w `f32` (dla rzutowań między rodzajami wektorów).
fn vector_values(v: &Value) -> Option<Vec<f32>> {
    match v {
        Value::Vector(v) => Some(v.values().to_vec()),
        Value::HalfVec(v) => Some(v.to_f32()),
        Value::SparseVec(v) => Some(v.to_dense()),
        _ => None,
    }
}

/// Rzutowanie między `vector`, `halfvec` i `sparsevec` (także zmiana wymiaru – zawsze błąd przy niezgodności).
fn cast_vector(v: Value, to: DataType) -> Result<Value> {
    let dim = match &v {
        Value::Vector(x) => x.dim(),
        Value::HalfVec(x) => x.dim(),
        Value::SparseVec(x) => x.dim(),
        _ => unreachable!("vector value"),
    };
    let expected = match to {
        DataType::Vector(n) | DataType::HalfVec(n) | DataType::SparseVec(n) => n,
        _ => None,
    };
    let out = match (v, to) {
        (v @ Value::Vector(_), DataType::Vector(_))
        | (v @ Value::HalfVec(_), DataType::HalfVec(_))
        | (v @ Value::SparseVec(_), DataType::SparseVec(_)) => v,
        (Value::Vector(x), DataType::SparseVec(_)) => Value::SparseVec(SparseVec::from_dense(x.values())?),
        (Value::HalfVec(x), DataType::SparseVec(_)) => Value::SparseVec(SparseVec::from_dense(&x.to_f32())?),
        (v, DataType::Vector(_)) => Value::Vector(Vector::new(vector_values(&v).unwrap_or_default())?),
        (v, _) => Value::HalfVec(HalfVec::from_f32(&vector_values(&v).unwrap_or_default())?),
    };
    vecs::check_expected(expected, dim)?;
    Ok(out)
}

fn parse_moment(s: &str, t: DataType) -> Result<Value> {
    let p = datetime::parse(s, t.base_name(), matches!(t, DataType::Time(_)))?;
    let invalid = || sql_err("22007", format!("invalid input syntax for type {}: \"{s}\"", t.base_name()));
    if let DataType::Time(_) = t {
        return fit(Value::Time(p.time.ok_or_else(invalid)?), t);
    }
    if let Some(negative) = p.infinite {
        let us = datetime::infinity(negative);
        return Ok(match t {
            DataType::Date => Value::Date(datetime::day_of(us)),
            DataType::Timestamp(_) => Value::Timestamp(us),
            _ => Value::Timestamptz(us),
        });
    }
    let days = datetime::check_date(p.days.ok_or_else(invalid)?)
        .map_err(|_| sql_err("22008", format!("{} out of range: \"{s}\"", if t == DataType::Date { "date" } else { "timestamp" })))?;
    let us = i64::from(days) * DAY + p.time.unwrap_or(0);
    let v = match t {
        DataType::Date => return Ok(Value::Date(days)),
        DataType::Timestamp(_) => Value::Timestamp(us), // strefa w tekście jest pomijana (reguła standardu SQL)
        _ => Value::Timestamptz(p.offset.map_or_else(|| zone::to_utc(us), |o| us - o)),
    };
    fit(v, t)
}

/// 32 cyfry szesnastkowe; kreska dozwolona po każdej czwórce, całość może być w `{}`.
fn parse_uuid(s: &str) -> Option<[u8; 16]> {
    let s = match s.strip_prefix('{') {
        Some(inner) => inner.strip_suffix('}')?,
        None => s,
    };
    let mut out = [0u8; 16];
    let mut n = 0;
    let mut dash_ok = false;
    for c in s.chars() {
        if c == '-' && dash_ok {
            dash_ok = false;
            continue;
        }
        let d = c.to_digit(16)? as u8;
        *out.get_mut(n / 2)? |= if n % 2 == 0 { d << 4 } else { d };
        n += 1;
        dash_ok = n % 4 == 0 && n < 32;
    }
    (n == 32 && !s.ends_with('-')).then_some(out)
}

/// Dopasowuje wartość do parametrów typu: skala `NUMERIC`, ułamki sekund, zakres dat.
fn fit(v: Value, t: DataType) -> Result<Value> {
    Ok(match (v, t) {
        (Value::Numeric(n), DataType::Numeric(Some((p, s)))) => Value::Numeric(n.fit(p, s)?),
        (Value::Time(us), DataType::Time(p)) => Value::Time(datetime::round_us(us, p)),
        (Value::TimeTz(t), DataType::TimeTz(p)) => Value::TimeTz(TimeTz { time: datetime::round_us(t.time, p), ..t }),
        (Value::Timestamp(us), DataType::Timestamp(p)) => {
            Value::Timestamp(datetime::check_any_timestamp(datetime::round_us(us, p))?)
        }
        (Value::Timestamptz(us), DataType::Timestamptz(p)) => {
            Value::Timestamptz(datetime::check_any_timestamp(datetime::round_us(us, p))?)
        }
        (Value::Interval(v), DataType::Interval(fields, p)) => Value::Interval(v.fit(fields, p)?),
        (v, _) => v,
    })
}

/// Tekst → `double precision` albo (dla `ty` = `real`) wartość do dalszego zawężenia przez [`real`].
pub(crate) fn parse_double(s: &str, ty: DataType) -> Result<f64> {
    let t = trim(s);
    let d: f64 = t.parse().map_err(|_| invalid_input(ty, s))?;
    // Rust po cichu zamienia za duże liczby na nieskończoność, a za małe na zero.
    let mantissa = t.split(['e', 'E']).next().unwrap_or("");
    let overflow = d.is_infinite() && t.contains(|c: char| c.is_ascii_digit());
    let underflow = d == 0.0 && mantissa.contains(|c: char| ('1'..='9').contains(&c));
    if overflow || underflow {
        return Err(float_range(s, ty));
    }
    Ok(d)
}

fn float_range(s: &str, ty: DataType) -> Error {
    sql_err("22003", format!("\"{}\" is out of range for type {}", trim(s), ty.base_name()))
}

/// `double` → `real`: wynik za duży albo niezerowy, który znika, to błąd (`range`).
pub(crate) fn real(d: f64, range: impl Fn() -> Error) -> Result<Value> {
    let r = d as f32;
    if (r.is_infinite() && d.is_finite()) || (r == 0.0 && d != 0.0) {
        return Err(range());
    }
    Ok(Value::Real(r))
}

/// Błąd wyniku działania na liczbach zmiennoprzecinkowych, jak w PostgreSQL.
pub(crate) fn float_overflow(d: f64) -> Error {
    sql_err("22003", if d == 0.0 { "value out of range: underflow" } else { "value out of range: overflow" })
}

/// `\x48656c` (szesnastkowo) albo starszy format „escape”: `abc\000\\`.
fn parse_bytea(s: &str) -> Result<Vec<u8>> {
    s.strip_prefix("\\x").map_or_else(|| parse_escape(s), parse_hex)
}

/// Pary cyfr szesnastkowych; odstępy wolno wstawić tylko między parami.
pub fn parse_hex(hex: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(hex.len() / 2);
    let mut high = None;
    for c in hex.chars() {
        if high.is_none() && c.is_ascii_whitespace() {
            continue;
        }
        let d = c.to_digit(16).ok_or_else(|| sql_err("22023", format!("invalid hexadecimal digit: \"{c}\"")))?;
        match high.take() {
            None => high = Some(d),
            Some(h) => out.push((h * 16 + d) as u8),
        }
    }
    if high.is_some() {
        return Err(sql_err("22023", "invalid hexadecimal data: odd number of digits"));
    }
    Ok(out)
}

pub fn parse_escape(s: &str) -> Result<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            out.push(b[i]);
            i += 1;
        } else if b.get(i + 1) == Some(&b'\\') {
            out.push(b'\\');
            i += 2;
        } else {
            match b.get(i + 1..i + 4) {
                Some(&[x @ b'0'..=b'3', y @ b'0'..=b'7', z @ b'0'..=b'7']) => {
                    out.push((x - b'0') * 64 + (y - b'0') * 8 + (z - b'0'));
                    i += 4;
                }
                _ => return Err(invalid_input(DataType::Bytea, s)),
            }
        }
    }
    Ok(out)
}

/// Dopasowuje tekst do `VARCHAR(n)`. Jawne rzutowanie obcina po cichu; przypisanie do
/// kolumny zgłasza błąd, chyba że nadmiar to same spacje (tak każe standard SQL).
fn fit_varchar(mut s: String, t: DataType, explicit: bool) -> Result<String> {
    let DataType::Varchar(Some(max)) = t else { return Ok(s) };
    if let Some((cut, _)) = s.char_indices().nth(max as usize) {
        if !explicit && s[cut..].contains(|c| c != ' ') {
            return Err(sql_err("22001", format!("value too long for type {t}")));
        }
        s.truncate(cut);
    }
    Ok(s)
}

/// Dopasowuje tekst do `CHAR(n)`: jak [`fit_varchar`], a krótszy dopełnia spacjami do `n` znaków.
fn fit_char(s: String, t: DataType, explicit: bool) -> Result<String> {
    let DataType::Char(Some(max)) = t else { return Ok(s) };
    let mut s = fit_varchar(s, DataType::Varchar(Some(max)), explicit)
        .map_err(|_| sql_err("22001", format!("value too long for type {t}")))?;
    let len = s.chars().count();
    s.extend(std::iter::repeat_n(' ', max as usize - len));
    Ok(s)
}

/// Czy istnieje rzutowanie `from` → `to`? `explicit`: `CAST`/`::`; inaczej przypisanie
/// do kolumny (INSERT/UPDATE), które dopuszcza mniej.
pub(crate) fn can_cast(from: DataType, to: DataType, explicit: bool) -> bool {
    let (from, to) = (from.unwrap_domain(), to.unwrap_domain());
    let int4_bool = matches!((from, to), (DataType::Integer, DataType::Boolean) | (DataType::Boolean, DataType::Integer));
    let moments = from.is_moment() && (to.is_moment() || matches!(to, DataType::Time(_)) && from != DataType::Date);
    let json = |t: DataType| matches!(t, DataType::Json | DataType::Jsonb);
    // time → interval niejawnie, interval → time przy przypisaniu (jak w PostgreSQL)
    let interval = matches!(
        (from, to),
        (DataType::Time(_), DataType::Interval(..)) | (DataType::Interval(..), DataType::Time(_))
    );
    // jsonb → liczba lub wartość logiczna tylko jawnie (PostgreSQL 11+)
    let from_jsonb = from == DataType::Jsonb && explicit && (to.is_number() || to == DataType::Boolean);
    // vector ↔ halfvec ↔ sparsevec (niejawnie w stronę halfvec i sparsevec, przy przypisaniu z powrotem – jak w pgvector)
    let vectors = from.is_vector() && to.is_vector();
    // bit ↔ bit varying; liczby całkowite ↔ bit tylko jawnie
    let bit_family = from.is_bits() && to.is_bits();
    let bit_int = explicit
        && ((matches!(from, DataType::Integer | DataType::BigInt) && to == DataType::Bit(to.bit_len()))
            || (from.is_bits() && matches!(to, DataType::Integer | DataType::BigInt)));
    // tablica → tablica: rzutowanie każdego elementu
    let arrays = matches!((from.element(), to.element()), (Some(f), Some(t)) if can_cast(f, t, explicit));
    // vector/halfvec → real[] oraz tablica liczb → wektor (jak w pgvector: jawnie i przy przypisaniu)
    let vec_array = (matches!(from, DataType::Vector(_) | DataType::HalfVec(_)) && to.element() == Some(DataType::Real))
        || (from.element().is_some_and(DataType::is_number) && to.is_vector());
    let clocks = (from.is_clock() || matches!(from, DataType::Timestamptz(_))) && matches!(to, DataType::TimeTz(_)) || (from.is_clock() && to.is_clock());
    let rows = matches!((from, to), (DataType::Record, DataType::Composite(_)) | (DataType::Composite(_), DataType::Record));
    let exact = |t: DataType| t.is_int() || matches!(t, DataType::Numeric(_));
    let money = matches!((from, to), (DataType::Money, DataType::Numeric(_))) || (exact(from) && to == DataType::Money);
    from.general() == to.general()
        || money
        || arrays
        || rows
        || clocks
        || (from.is_net() && to.is_net())
        || (from.is_mac() && to.is_mac())
        || matches!((from, to), (DataType::Geo(f), DataType::Geo(t)) if f.cast_to(t).is_some_and(|assignment| assignment || explicit))
        || (from.is_oid() && (to.is_oid() || matches!(to, DataType::Integer | DataType::BigInt)))
        || (from.is_int() && to.is_oid())
        || vec_array
        || moments
        || to.is_string()
        || (from.is_number() && to.is_number())
        || (json(from) && json(to))
        || (from == DataType::Base(BaseKind::Hstore) && json(to))
        || from_jsonb
        || interval
        || vectors
        || bit_family
        || bit_int
        || (explicit && matches!((from, to), (DataType::Range(a), DataType::Multirange(b)) if a == b))
        || (explicit && (from.is_string() || int4_bool))
}

/// Wykonuje rzutowanie dozwolone przez [`can_cast`].
pub(crate) fn cast(v: Value, to: DataType, explicit: bool) -> Result<Value> {
    let to = to.storage_type();
    match (v, to) {
        (Value::Null, _) => Ok(Value::Null),
        (v, t) if t.is_string() => {
            let s = match v {
                Value::Text(s) => s,
                // char → text gubi spacje na końcu (jak w PostgreSQL)
                Value::Char(mut s) => {
                    s.truncate(s.trim_end_matches(' ').len());
                    s
                }
                // jak funkcja `text(inet)`: maska także przy pojedynczym adresie
                Value::Inet(a) => a.full_text(),
                // z deklaracją, której wynik zapytania nie pokazuje
                Value::Xml(x) => x.as_str().into(),
                v => v.to_string(),
            };
            match t {
                DataType::Char(_) => fit_char(s, t, explicit).map(Value::Char),
                _ => fit_varchar(s, t, explicit).map(Value::Text),
            }
        }
        (Value::Text(s), t) => parse_text(&s, t),
        (Value::Char(s), t) => parse_text(s.trim_end_matches(' '), t),
        (Value::Range(r), DataType::Multirange(k)) => Multirange::new(k, vec![(*r).clone()]).map(Value::from),
        (Value::Record(r), DataType::Composite(id)) => composite::convert(*r, id, explicit),
        (Value::Array(a), DataType::Array(t)) => {
            let to = t.element();
            Ok(Value::from(a.map(to, |v| cast(v, to, explicit))?))
        }
        (Value::Vector(v), DataType::Array(t)) if t.element() == DataType::Real => {
            Ok(Value::from(Array::new(DataType::Real, v.values().iter().copied().map(Value::Real).collect())))
        }
        (Value::HalfVec(v), DataType::Array(t)) if t.element() == DataType::Real => {
            Ok(Value::from(Array::new(DataType::Real, v.to_f32().into_iter().map(Value::Real).collect())))
        }
        (Value::Array(a), t) if t.is_vector() => super::vecfn::array_to_vector(*a, t),
        (Value::Json(j), DataType::Jsonb) => Jsonb::parse(j.as_str()).map(Value::Jsonb),
        (Value::Jsonb(j), DataType::Json) => Ok(Value::Json(Json::from_stored(j.to_string()))),
        (Value::Hstore(h), DataType::Jsonb) => Ok(Value::Jsonb(h.to_json_tree(false).encode())),
        (Value::Hstore(h), DataType::Json) => {
            let mut out = String::new();
            h.write_json(&mut out, false);
            Ok(Value::Json(Json::from_stored(out)))
        }
        (Value::Jsonb(j), t) if t != DataType::Jsonb => {
            let root = j.root();
            match root.kind() {
                json::Kind::Number(_) if t.is_number() => {
                    cast(Value::Numeric(root.to_tree().number().unwrap_or_default()), t, explicit)
                }
                json::Kind::Bool(b) if t == DataType::Boolean => Ok(Value::Boolean(b)),
                _ => Err(sql_err("22023", format!("cannot cast jsonb {} to type {}", root.type_name(), t.base_name()))),
            }
        }
        (v, DataType::Oid) if v.as_i64().is_some() => {
            let n = v.as_i64().unwrap_or_default();
            // `int4` zawija się, `int8` musi się zmieścić
            let small = matches!(v, Value::SmallInt(_) | Value::Integer(_));
            u32::try_from(n).ok().or(small.then_some(n as u32)).map(Value::Oid).ok_or_else(|| sql_err("22003", "OID out of range"))
        }
        (v, DataType::Reg(k)) if v.as_i64().is_some() => super::pg::shown_reg(k, v.as_i64().unwrap_or_default()),
        (Value::Oid(n), DataType::Integer) => Ok(Value::Integer(n as i32)),
        (Value::Reg(r), DataType::Integer) => Ok(Value::Integer(r.oid as i32)),
        (Value::Oid(n), DataType::BigInt) => Ok(Value::BigInt(n.into())),
        (Value::Reg(r), DataType::BigInt) => Ok(Value::BigInt(r.oid.into())),
        (Value::Money(m), DataType::Numeric(_)) => fit(m.to_numeric()?, to),
        (v, DataType::Money) if v.as_i64().is_some() => Money::from_int(v.as_i64().unwrap_or_default()).map(Value::Money),
        (v @ Value::Numeric(_), DataType::Money) => Money::from_numeric(v).map(Value::Money),
        (Value::Inet(a), DataType::Cidr) => Ok(Value::Inet(a.network())),
        (Value::Inet(a), DataType::Inet) => Ok(Value::Inet(a.as_inet())),
        (Value::Geo(g), DataType::Geo(k)) => g.convert(k).map(Value::from),
        (Value::Mac(a), DataType::MacAddr | DataType::MacAddr8) => a.convert(to == DataType::MacAddr8).map(Value::Mac),
        (v @ (Value::Time(_) | Value::TimeTz(_)), DataType::TimeTz(_)) => fit(Value::TimeTz(as_timetz(&v)), to),
        // jak w PostgreSQL nieskończoność nie ma godziny
        (Value::Timestamp(us) | Value::Timestamptz(us), DataType::Time(_) | DataType::TimeTz(_)) if !datetime::is_finite(us) => Ok(Value::Null),
        (Value::Date(d), DataType::Time(_) | DataType::TimeTz(_)) if !datetime::is_finite_date(d) => Ok(Value::Null),
        (Value::Timestamptz(us), DataType::TimeTz(_)) => fit(Value::TimeTz(TimeTz::at(us)), to),
        (Value::TimeTz(v), DataType::Time(_)) => fit(Value::Time(v.time), to),
        (Value::Interval(v), DataType::Interval(fields, p)) => Ok(Value::Interval(v.fit(fields, p)?)),
        (Value::Interval(v), DataType::Time(_)) if !v.is_finite() => Err(sql_err("22008", "cannot convert infinite interval to time")),
        (Value::Interval(v), t @ DataType::Time(_)) => fit(Value::Time(v.to_time()), t),
        (Value::Time(us), DataType::Interval(fields, p)) => Ok(Value::Interval(Interval::new(0, 0, us).fit(fields, p)?)),
        (v @ (Value::Vector(_) | Value::HalfVec(_) | Value::SparseVec(_)), t) if t.is_vector() => cast_vector(v, t),
        (Value::Bit(b), t) if t.is_bits() => fit_bits(b, t, explicit).map(Value::Bit),
        (Value::Bit(b), DataType::Integer) => Ok(Value::Integer(b.to_int(32, "integer")? as i32)),
        (Value::Bit(b), DataType::BigInt) => Ok(Value::BigInt(b.to_int(64, "bigint")?)),
        (v @ (Value::Integer(_) | Value::BigInt(_)), DataType::Bit(n)) => {
            let width = if matches!(v, Value::Integer(_)) { 32 } else { 64 };
            Ok(Value::Bit(BitString::from_int(v.as_i64().unwrap_or_default(), n.map_or(width, |n| n as usize))))
        }
        (Value::Integer(n), DataType::Boolean) => Ok(Value::Boolean(n != 0)),
        (Value::Boolean(b), DataType::Integer) => Ok(Value::Integer(b.into())),
        (Value::Real(r), t) if t.is_int() => cast(Value::Double(r.into()), t, explicit),
        (Value::Double(d), t) if t.is_int() => {
            let r = d.round_ties_even();
            // 2^63 nie mieści się w i64, a -2^63 tak
            if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&r) {
                return Err(out_of_range(t));
            }
            int_value(r as i64, t)
        }
        (Value::Numeric(n), t) if t.is_int() => n.to_i64().ok_or_else(|| n.not_an_integer(t.base_name()).unwrap_or_else(|| out_of_range(t))).and_then(|n| int_value(n, t)),
        (Value::Numeric(n), DataType::Double) => parse_double(&n.to_string(), to).map(Value::Double),
        (Value::Numeric(n), DataType::Real) => {
            let text = n.to_string();
            parse_double(&text, to).and_then(|d| real(d, || float_range(&text, to)))
        }
        (Value::Double(d), DataType::Numeric(_)) => fit(Value::Numeric(Numeric::from_f64(d)?), to),
        (Value::Real(r), DataType::Numeric(_)) => fit(Value::Numeric(Numeric::from_f32(r)?), to),
        (Value::Double(d), DataType::Real) => real(d, || float_overflow(if d.abs() < 1.0 { 0.0 } else { d })),
        (v, DataType::Real) if v.as_f64().is_some() => Ok(Value::Real(v.as_f64().unwrap_or_default() as f32)),
        (v, DataType::Numeric(_)) => fit(Value::Numeric(v.as_numeric().unwrap_or_default()), to),
        (v, DataType::Double) if v.as_f64().is_some() => Ok(Value::Double(v.as_f64().unwrap_or_default())),
        (v, t) if t.is_moment() || matches!(t, DataType::Time(_)) => {
            let us = v.as_moment().unwrap_or_default();
            let us = match (matches!(v, Value::Timestamptz(_)), matches!(t, DataType::Timestamptz(_))) {
                (true, false) => zone::to_local(us),
                (false, true) => zone::to_utc(us),
                _ => us,
            };
            let v = match t {
                DataType::Date => Value::Date(datetime::day_of(us)),
                DataType::Timestamp(_) => Value::Timestamp(us),
                DataType::Timestamptz(_) => Value::Timestamptz(us),
                _ if matches!(v, Value::Time(_)) => v,
                _ => Value::Time(us.rem_euclid(DAY)),
            };
            fit(v, t)
        }
        (v, t) => match v.as_i64() {
            Some(n) if t.is_int() => int_value(n, t),
            _ => Ok(v), // ten sam typ
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_text_matches_postgres() {
        for (d, s) in [
            (0.0, "0"), (-0.0, "-0"), (1.0, "1"), (0.1, "0.1"), (1e14, "100000000000000"), (1e15, "1e+15"),
            (0.0001, "0.0001"), (0.00001, "1e-05"), (1.5e300, "1.5e+300"), (f64::NAN, "NaN"),
            (f64::NEG_INFINITY, "-Infinity"), (1234567890123456.0, "1.234567890123456e+15"),
        ] {
            assert_eq!(float_to_text(d.into(), 15), s);
        }
    }

    #[test]
    fn text_input() {
        use DataType::*;
        assert_eq!(parse_text(" -42 ", Integer).unwrap(), Value::Integer(-42));
        assert_eq!(parse_text("-9223372036854775808", BigInt).unwrap(), Value::BigInt(i64::MIN));
        assert_eq!(parse_text("YE", Boolean).unwrap(), Value::Boolean(true));
        assert_eq!(parse_text("of", Boolean).unwrap(), Value::Boolean(false));
        assert_eq!(parse_text("\\x00fF 10", Bytea).unwrap(), Value::Bytea(vec![0, 255, 16]));
        assert_eq!(parse_text("a\\001\\\\", Bytea).unwrap(), Value::Bytea(vec![b'a', 1, b'\\']));
        assert_eq!(parse_text("ąę  ", Varchar(Some(2))).unwrap(), Value::Text("ąę".into()));
        for (s, t, code) in [
            ("", Integer, "22P02"), ("1.5", Integer, "22P02"), ("40000", SmallInt, "22003"),
            ("99999999999999999999", BigInt, "22003"), ("o", Boolean, "22P02"), ("", Boolean, "22P02"),
            ("1e999", Double, "22003"), ("1e-999", Double, "22003"), ("abc", Double, "22P02"),
            ("\\x1", Bytea, "22023"), ("\\9", Bytea, "22P02"), ("\\x0g", Bytea, "22023"), ("ąęć", Varchar(Some(2)), "22001"),
        ] {
            assert_eq!(parse_text(s, t).unwrap_err().sqlstate(), code, "{s:?} as {t}");
        }
    }
}
