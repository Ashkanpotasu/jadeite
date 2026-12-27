//! Zakresy użytkownika (`CREATE TYPE czas AS RANGE (subtype = time)`, 0.14.0, 26f2, format 30).
//!
//! Jedna definicja opisuje dwa typy: zakres i jego wielozakres. Mają wspólny numer ([`RangeKind::User`]), a w katalogu osobne wpisy
//! pod swoimi nazwami; wpis wielozakresu mówi tylko, do którego zakresu należy. Definicje jadą w mapie domen ([`DomainMap`]), bo końce
//! zakresu mogą być dowolnego typu, także innego typu użytkownika.

use super::catalog;
use super::collation::Collation;
use super::domain::{self, DomainMap};
use super::range::RangeKind;
use super::types::DataType;

/// Definicja zakresu w katalogu.
#[derive(Debug, Clone)]
pub struct RangeDef {
    pub id: u32,
    pub schema: String,
    pub name: String,
    /// Typ końców, bez parametrów (`varchar`, nie `varchar(10)`).
    pub subtype: DataType,
    /// Sortowanie, według którego układane są końce; `None` = domyślne typu.
    pub collation_schema: Option<String>,
    pub collation_name: Option<String>,
    pub collation: Collation,
    pub multi_schema: String,
    pub multi_name: String,
    pub comment: catalog::Comment,
    pub multi_comment: catalog::Comment,
    /// Numery z `pg_catalog` ([`super::catalog::Table::oid`]): zakres i wielozakres.
    pub oid: u32,
    pub multi_oid: u32,
}

impl RangeDef {
    pub fn kind(&self) -> RangeKind {
        RangeKind::User(self.id)
    }

    pub fn data_type(&self, multi: bool) -> DataType {
        if multi { DataType::Multirange(self.kind()) } else { DataType::Range(self.kind()) }
    }

    pub fn schema_of(&self, multi: bool) -> &str {
        if multi { &self.multi_schema } else { &self.schema }
    }

    pub fn name_of(&self, multi: bool) -> &str {
        if multi { &self.multi_name } else { &self.name }
    }

    pub fn display_name(&self, multi: bool) -> String {
        catalog::display_object(self.schema_of(multi), self.name_of(multi))
    }

    /// Miejsca na numery, w kolejności z pliku.
    pub fn oids(&mut self) -> Vec<&mut u32> {
        vec![&mut self.oid, &mut self.multi_oid]
    }
}

/// Definicja gotowa do użycia.
#[derive(Debug)]
pub struct UserRange {
    pub def: RangeDef,
    /// Czy koniec trzeba sprawdzać warunkami domeny?
    pub has_domain: bool,
    /// Ile typów jest jeden w drugim, z tym włącznie.
    pub depth: u32,
}

/// Czyta z definicji zakresu `id` w aktywnej mapie; `None` = nie ma takiego.
pub fn with<T>(id: u32, f: impl FnOnce(&UserRange) -> T) -> Option<T> {
    domain::active(|m| m.ranges.get(&id).map(|r| f(r)))
}

/// Zakres albo wielozakres użytkownika: definicja i czy to wielozakres. Bez szukania w środku tablicy czy domeny.
pub fn of(map: Option<&DomainMap>, ty: DataType) -> Option<(&UserRange, bool)> {
    let (id, multi) = match ty {
        DataType::Range(RangeKind::User(id)) => (id, false),
        DataType::Multirange(RangeKind::User(id)) => (id, true),
        _ => return None,
    };
    map?.ranges.get(&id).map(|r| (&**r, multi))
}

/// Czy typ sam jest zakresem użytkownika?
pub fn is_user(ty: DataType) -> bool {
    matches!(ty, DataType::Range(RangeKind::User(_)) | DataType::Multirange(RangeKind::User(_)))
}

/// Nazwa wielozakresu, gdy użytkownik jej nie podał: `floatrange` → `floatmultirange`, `czas` → `czas_multirange`.
pub fn default_multi_name(name: &str) -> String {
    match name.find("range") {
        Some(at) => format!("{}multi{}", &name[..at], &name[at..]),
        None => format!("{name}_multirange"),
    }
}
