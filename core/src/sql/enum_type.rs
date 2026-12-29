//! Typy wyliczeniowe użytkownika (`CREATE TYPE ... AS ENUM`, 0.10.0, 22b1, format 26).
//!
//! Każda etykieta ma niezmienny identyfikator `label_id` (zapisywany w wierszu) oraz pozycję sortowania `sort_order`
//! (zapisywaną w kluczach B+drzewa jako 4-bajtowy float32 w kolejności bajtów zgodnej z porządkiem liczb).
//! Dzięki temu `ALTER TYPE ... RENAME VALUE` i zwykłe `ADD VALUE` nie przepisują żadnych tabel.
//!
//! Ponieważ `types::parse_text`, `types::cast`, `Value::Display` itd. nie przyjmują referencji do katalogu,
//! aktywna mapa enumów trafia na czas wykonania/wiązania na stos wątku (identycznie jak `zone::enter`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use super::catalog;
use super::composite;
use super::domain::{self, DomainMap};
use super::base_type;
use super::range::RangeKind;
use super::range_type::{self, RangeDef};
use super::types::{DataType, Value};
use crate::error::{Result, sql_err};

/// A single label of an `ENUM` type.
#[derive(Debug, Clone)]
pub struct EnumLabel {
    pub(crate) type_id: u32,
    pub(crate) label_id: u32,
    pub(crate) sort_order: f32,
    pub(crate) label: String,
}

impl EnumLabel {
    /// Returns the text of this enum label.
    pub fn label(&self) -> &str {
        &self.label
    }
}

impl PartialEq for EnumLabel {
    fn eq(&self, other: &Self) -> bool {
        self.type_id == other.type_id && self.label_id == other.label_id
    }
}

impl Eq for EnumLabel {}

/// Definicja typu `ENUM` w katalogu; `labels` są zawsze posortowane rosnąco według `sort_order`.
#[derive(Debug, Clone)]
pub struct EnumDef {
    pub id: u32,
    pub schema: String,
    pub name: String,
    pub next_label_id: u32,
    pub labels: Vec<Arc<EnumLabel>>,
    pub comment: catalog::Comment,
    /// Numer z `pg_catalog` ([`super::catalog::Table::oid`]).
    pub oid: u32,
}

impl EnumDef {
    pub fn by_label(&self, s: &str) -> Option<&Arc<EnumLabel>> {
        self.labels.iter().find(|l| l.label == s)
    }

    pub fn by_id(&self, id: u32) -> Option<&Arc<EnumLabel>> {
        self.labels.iter().find(|l| l.label_id == id)
    }

    pub fn display_name(&self) -> String {
        catalog::display_object(&self.schema, &self.name)
    }
}

/// Mapa `type_id -> EnumDef` aktywnego stanu bazy lub transakcji.
pub type EnumMap = HashMap<u32, Arc<EnumDef>>;

/// Zestaw nazw typów użytkownika (`ENUM` i `DOMAIN`) z wyniku zapytania (przekazywany przez FFI bez ujawniania wnętrza map).
#[derive(Clone, Default)]
pub struct RowsEnums {
    pub(crate) enums: Option<Arc<EnumMap>>,
    pub(crate) domains: Option<Arc<DomainMap>>,
}

impl std::fmt::Debug for RowsEnums {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowsEnums").finish_non_exhaustive()
    }
}

impl RowsEnums {
    pub(crate) fn new(enums: Option<Arc<EnumMap>>, domains: Option<Arc<DomainMap>>) -> Self {
        Self { enums, domains }
    }

    pub fn storage_type(&self, ty: DataType) -> DataType {
        domain::storage_type_in(self.domains.as_deref(), ty)
    }

    pub fn wire_type_name(&self, ty: DataType) -> Option<String> {
        let storage = self.storage_type(ty);
        if let DataType::Composite(id) = storage.element().unwrap_or(storage) {
            return self.domains.as_ref()?.composites.get(&id).map(|c| c.def.name.clone());
        }
        // z map wyniku, nie z wątku: opis i wiersze idą do Javy już po instrukcji
        if let Some((r, multi)) = range_type::of(self.domains.as_deref(), storage.element().unwrap_or(storage)) {
            return Some(r.def.name_of(multi).to_string());
        }
        wire_type_name_in(self.enums.as_deref(), storage)
    }
}

thread_local! {
    static ACTIVE: RefCell<Option<Arc<EnumMap>>> = const { RefCell::new(None) };
    /// Czy ten wątek widział już jakieś enumy? Dopóki nie, instrukcje pomijają `ACTIVE`: zmienna wątku z destruktorem kosztuje kilka
    /// nanosekund na każde sięgnięcie, a większość baz nie ma własnych typów.
    static USED: Cell<bool> = const { Cell::new(false) };
}

/// Strażnik przywracający poprzednią mapę enumów po wyjściu z zakresu (bezpieczny przy zagnieżdżeniu i panice).
pub struct Guard {
    previous: Option<Arc<EnumMap>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if USED.get() {
            ACTIVE.with(|slot| *slot.borrow_mut() = self.previous.take());
        }
    }
}

/// Ustawia aktywną mapę enumów na czas życia zwróconego strażnika.
pub fn enter(map: Option<Arc<EnumMap>>) -> Guard {
    if map.is_some() {
        USED.set(true);
    } else if !USED.get() {
        return Guard { previous: None };
    }
    Guard { previous: ACTIVE.with(|slot| slot.replace(map)) }
}

/// Zwraca aktualnie aktywną mapę enumów (np. do przechowania w `Rows` / `Description`).
pub fn current() -> Option<Arc<EnumMap>> {
    if USED.get() { ACTIVE.with(|slot| slot.borrow().clone()) } else { None }
}

/// Podmienia aktywną mapę enumów w bieżącym zakresie (po `CREATE/ALTER/DROP TYPE` w transakcji).
pub fn replace(map: Option<Arc<EnumMap>>) {
    USED.set(true);
    ACTIVE.with(|slot| *slot.borrow_mut() = map);
}

/// Definicja enuma z aktywnej mapy.
pub fn get(id: u32) -> Option<Arc<EnumDef>> {
    ACTIVE.with(|slot| slot.borrow().as_ref().and_then(|m| m.get(&id).cloned()))
}

/// Nazwa zakresu użytkownika (albo elementu tablicy takich).
fn range_name(ty: DataType, name: impl FnOnce(&RangeDef, bool) -> String) -> Option<String> {
    let (RangeKind::User(id), multi) = ty.element().unwrap_or(ty).range_kind()? else { return None };
    range_type::with(id, |r| name(&r.def, multi))
}

/// Nazwa typu w podanej mapie (bez schematu, np. `mood` lub `mood[]`).
pub fn type_name_in(map: Option<&EnumMap>, ty: DataType) -> String {
    if let DataType::Enum(id) = ty
        && let Some(def) = map.and_then(|m| m.get(&id))
    {
        return def.name.clone();
    }
    if let DataType::Domain(id) = ty
        && let Some(def) = domain::get(id)
    {
        return def.name.clone();
    }
    if let Some(DataType::Enum(id)) = ty.element()
        && let Some(def) = map.and_then(|m| m.get(&id))
    {
        return format!("{}[]", def.name);
    }
    if let Some(DataType::Domain(id)) = ty.element()
        && let Some(def) = domain::get(id)
    {
        return format!("{}[]", def.name);
    }
    if let DataType::Composite(id) = ty.element().unwrap_or(ty)
        && let Some(c) = composite::get(id)
    {
        return if ty.is_array() { format!("{}[]", c.def.name) } else { c.def.name.clone() };
    }
    if let Some(name) = range_name(ty, |r, multi| r.name_of(multi).to_string()) {
        return if ty.is_array() { format!("{name}[]") } else { name };
    }
    ty.base_name().to_string()
}

/// Nazwa typu do komunikatów błędów / sygnatur (z prefiksem schematu spoza `public`).
pub fn display_type_name_in(map: Option<&EnumMap>, ty: DataType) -> String {
    if let DataType::Enum(id) = ty
        && let Some(def) = map.and_then(|m| m.get(&id))
    {
        return def.display_name();
    }
    if let DataType::Domain(id) = ty
        && let Some(def) = domain::get(id)
    {
        return def.display_name();
    }
    if let Some(DataType::Enum(id)) = ty.element()
        && let Some(def) = map.and_then(|m| m.get(&id))
    {
        return format!("{}[]", def.display_name());
    }
    if let Some(DataType::Domain(id)) = ty.element()
        && let Some(def) = domain::get(id)
    {
        return format!("{}[]", def.display_name());
    }
    if let DataType::Composite(id) = ty.element().unwrap_or(ty)
        && let Some(c) = composite::get(id)
    {
        return if ty.is_array() { format!("{}[]", c.def.display_name()) } else { c.def.display_name() };
    }
    if let Some(name) = range_name(ty, |r, multi| r.display_name(multi)) {
        return if ty.is_array() { format!("{name}[]") } else { name };
    }
    if let Some(k) = base_type::kind_of(ty)
        && let Some(name) = domain::current().and_then(|m| m.bases.iter().find(|b| b.kind == k).map(|b| b.display_name()))
    {
        return if ty.is_array() { format!("{name}[]") } else { name };
    }
    ty.base_name().to_string()
}

/// Nazwa typu do komunikatów błędów z aktywnej mapy.
pub fn display_type_name(ty: DataType) -> String {
    ACTIVE.with(|slot| display_type_name_in(slot.borrow().as_deref(), ty))
}

/// Nazwa bazowa typu w protokole JDBC / `information_schema` (`mood` lub `_mood`).
fn wire_type_name_in(map: Option<&EnumMap>, ty: DataType) -> Option<String> {
    if let t @ (DataType::Range(_) | DataType::Multirange(_) | DataType::Inet | DataType::Cidr | DataType::MacAddr | DataType::MacAddr8 | DataType::Money | DataType::Xml | DataType::Geo(_) | DataType::RefCursor | DataType::Reg(_) | DataType::Base(_)) = ty.element().unwrap_or(ty) {
        return Some(t.base_name().into());
    }
    let id = match ty {
        DataType::Enum(id) => id,
        _ => match ty.element() {
            Some(DataType::Enum(id)) => id,
            _ => return None,
        },
    };
    map.and_then(|m| m.get(&id)).map(|d| d.name.clone())
}

/// Napis, którym [`probe`] sprawdza, czy dane miejsce wyrażenia jest etykietą.
pub(crate) const MARK: &str = "\u{1}jadeite label\u{1}";

thread_local! {
    /// Sprawdzany typ i to, czy ktoś już przeczytał [`MARK`] jako jego etykietę.
    static PROBED: Cell<Option<(u32, bool)>> = const { Cell::new(None) };
}

/// Czy w trakcie `f` napis [`MARK`] został przeczytany jako etykieta typu `id`?
pub(crate) fn probe(id: u32, f: impl FnOnce()) -> bool {
    PROBED.set(Some((id, false)));
    f();
    PROBED.take().is_some_and(|(_, hit)| hit)
}

thread_local! {
    /// Teksty czytane jako typ złożony, zakres albo tablica w trakcie [`literals`].
    static READ: RefCell<Option<Vec<(String, DataType)>>> = const { RefCell::new(None) };
}

/// Teksty, które w trakcie `f` zostały przeczytane jako typ złożony, zakres albo tablica, i ich typy.
pub(crate) fn literals(f: impl FnOnce()) -> Vec<(String, DataType)> {
    READ.set(Some(Vec::new()));
    f();
    READ.take().unwrap_or_default()
}

#[inline]
pub(crate) fn note_literal(s: &str, t: DataType) {
    READ.with_borrow_mut(|read| {
        if let Some(list) = read {
            list.push((s.to_string(), t));
        }
    });
}

/// Parsuje tekstową etykietę enuma przy użyciu aktywnej mapy.
pub fn parse_enum(id: u32, s: &str) -> Result<Value> {
    let Some(def) = get(id) else {
        return Err(sql_err("42704", format!("type with id {id} does not exist")));
    };
    let Some(lbl) = def.by_label(s) else {
        if s == MARK && PROBED.get().is_some_and(|(probed, _)| probed == id) {
            PROBED.set(Some((id, true)));
        }
        return Err(sql_err("22P02", format!("invalid input value for enum {}: \"{s}\"", def.display_name())));
    };
    Ok(Value::Enum(Arc::clone(lbl)))
}
