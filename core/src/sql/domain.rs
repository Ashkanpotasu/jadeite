//! Domeny użytkownika (`CREATE DOMAIN`, 0.10.0, 22b2, format 26).
//!
//! Domena opakowuje istniejący typ bazowy (wbudowany, `ENUM`, tablicę albo inną domenę)
//! w opcjonalne: `DEFAULT`, `COLLATE`, `NOT NULL` i ograniczenia `CHECK (VALUE ...)`.
//!
//! Wartości domeny nie mają własnego wariantu w `Value` (rozmiar `Value` zostaje 32 B) —
//! zapis w wierszu, w kluczach i w protokole JDBC używa typu bazowego (`storage_type`).
//! Aktywna mapa domen leży w zmiennej wątku (identycznie jak `enum_type::enter` i `zone::enter`).

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use super::tsobject::TextObjects;
use super::catalog::{self, Column, Table};
use super::collation::{Collation, Derivation};
use super::composite::Composite;
use super::expr::{self, Binder, Bound, Lookup, ScopeTable, TableRow, Subqueries, eval};
use super::parser;
use super::privileges;
use super::range;
use super::range_type::{self, UserRange};
use super::types::{DataType, Value};
use super::zone;
use crate::error::{Result, sql_err};

/// Maksymalna głębokość łańcucha zagnieżdżonych domen (ochrona przed cyklem i przepełnieniem stosu).
pub(crate) const MAX_DOMAIN_DEPTH: usize = 64;

/// Pojedyncze ograniczenie `CHECK` domeny.
#[derive(Debug, Clone)]
pub struct DomainCheck {
    pub name: String,
    pub expr: String,
    /// `false` dla ograniczeń dodanych z `NOT VALID` (sprawdzane przy nowych zapisach i rzutowaniach,
    /// dopóki `VALIDATE CONSTRAINT` ich nie zatwierdzi).
    pub validated: bool,
    pub comment: catalog::Comment,
    /// Numer z `pg_catalog` ([`super::catalog::Table::oid`]).
    pub oid: u32,
}

/// Definicja domeny w katalogu.
#[derive(Debug, Clone)]
pub struct DomainDef {
    pub id: u32,
    pub schema: String,
    pub name: String,
    /// Bezpośredni typ bazowy podany w `CREATE DOMAIN` (może być inną domeną).
    pub base_type: DataType,
    /// Rozpakowany typ bazowy, który nie jest domeną (np. `Integer`, `Enum(id)`, `Array(Domain(e))`).
    pub root_type: DataType,
    pub collation_schema: Option<String>,
    pub collation_name: Option<String>,
    pub collation: Collation,
    pub not_null: bool,
    pub default: Option<String>,
    pub checks: Vec<DomainCheck>,
    pub comment: catalog::Comment,
    /// Numer z `pg_catalog` ([`super::catalog::Table::oid`]).
    pub oid: u32,
}

impl DomainDef {
    /// Miejsca na numery, w kolejności z pliku.
    pub fn oids(&mut self) -> Vec<&mut u32> {
        std::iter::once(&mut self.oid).chain(self.checks.iter_mut().map(|c| &mut c.oid)).collect()
    }

    pub fn display_name(&self) -> String {
        catalog::display_object(&self.schema, &self.name)
    }
}

/// Domeny (`type_id -> DomainDef`, przez [`std::ops::Deref`]), typy złożone i zakresy użytkownika aktywnego stanu bazy lub transakcji.
#[derive(Debug, Default)]
pub struct DomainMap {
    pub(super) domains: HashMap<u32, Arc<DomainDef>>,
    pub(super) composites: HashMap<u32, Arc<Composite>>,
    pub(super) ranges: HashMap<u32, Arc<UserRange>>,
    /// Typy z włączonych rozszerzeń.
    pub(super) bases: Vec<super::base_type::BaseDef>,
    /// Konfiguracje i słowniki pełnego tekstu; `None` = baza nie ma żadnych.
    pub(super) texts: Option<Arc<TextObjects>>,
}

impl std::ops::Deref for DomainMap {
    type Target = HashMap<u32, Arc<DomainDef>>;

    fn deref(&self) -> &Self::Target {
        &self.domains
    }
}

thread_local! {
    static ACTIVE: RefCell<Option<Arc<DomainMap>>> = const { RefCell::new(None) };
    /// Czy ten wątek widział już jakieś domeny? Dopóki nie, instrukcje pomijają `ACTIVE`: zmienna wątku z destruktorem kosztuje kilka
    /// nanosekund na każde sięgnięcie, a większość baz nie ma własnych typów.
    static USED: Cell<bool> = const { Cell::new(false) };
}

/// Strażnik przywracający poprzednią mapę domen po wyjściu z zakresu.
pub struct Guard {
    previous: Option<Arc<DomainMap>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if USED.get() {
            ACTIVE.with(|slot| *slot.borrow_mut() = self.previous.take());
        }
    }
}

/// Ustawia aktywną mapę domen na czas życia zwróconego strażnika.
pub fn enter(map: Option<Arc<DomainMap>>) -> Guard {
    if map.is_some() {
        USED.set(true);
    } else if !USED.get() {
        return Guard { previous: None };
    }
    Guard { previous: ACTIVE.with(|slot| slot.replace(map)) }
}

/// Czy wątek ma jakąś mapę? Tańsze niż [`active`], dopóki nie widział typów użytkownika.
pub fn has_map() -> bool {
    USED.get() && ACTIVE.with(|slot| slot.borrow().is_some())
}

/// Zwraca aktualnie aktywną mapę domen (np. do przechowania w `Rows` / `Description`).
pub fn current() -> Option<Arc<DomainMap>> {
    if USED.get() { ACTIVE.with(|slot| slot.borrow().clone()) } else { None }
}

/// Podmienia aktywną mapę domen w bieżącym zakresie (po `CREATE/ALTER/DROP DOMAIN` w transakcji).
pub fn replace(map: Option<Arc<DomainMap>>) {
    USED.set(true);
    ACTIVE.with(|slot| *slot.borrow_mut() = map);
}

/// Czyta z aktywnej mapy; `None` także wtedy, gdy mapy nie ma.
pub(super) fn active<T>(f: impl FnOnce(&DomainMap) -> Option<T>) -> Option<T> {
    ACTIVE.with(|slot| slot.borrow().as_deref().and_then(f))
}

/// Definicja domeny z aktywnej mapy.
pub fn get(id: u32) -> Option<Arc<DomainDef>> {
    ACTIVE.with(|slot| slot.borrow().as_ref().and_then(|m| m.get(&id).cloned()))
}

/// Rozpakowany typ bazowy domeny z aktywnej mapy (zostawia `DataType::Domain(id)`, gdy brak mapy).
pub fn root_type(id: u32) -> DataType {
    ACTIVE.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|m| m.get(&id))
            .map_or(DataType::Domain(id), |d| d.root_type)
    })
}

/// Rozpakowuje `DataType::Domain` i `Array(Domain)` przy użyciu podanej mapy.
pub fn storage_type_in(map: Option<&DomainMap>, ty: DataType) -> DataType {
    let Some(map) = map else { return ty };
    match ty {
        DataType::Domain(id) => match map.get(&id) {
            Some(def) => {
                let root = def.root_type;
                if matches!(root, DataType::Domain(_)) {
                    root
                } else {
                    storage_type_in(Some(map), root)
                }
            }
            None => ty,
        },
        DataType::Array(a) => match a.element() {
            DataType::Domain(id) => match map.get(&id) {
                Some(def) => {
                    let root = def.root_type;
                    if matches!(root, DataType::Domain(_)) {
                        ty
                    } else {
                        root.array_of()
                    }
                }
                None => ty,
            },
            _ => ty,
        },
        t => t,
    }
}

/// Łańcuch domen od rodzica (korzenia) do dziecka (`id`), najwyżej [`MAX_DOMAIN_DEPTH`].
pub fn chain(map: &DomainMap, id: u32) -> Vec<Arc<DomainDef>> {
    let mut rev = Vec::new();
    let mut cur = id;
    for _ in 0..MAX_DOMAIN_DEPTH {
        let Some(def) = map.get(&cur) else { break };
        let next = match def.base_type {
            DataType::Domain(pid) => Some(pid),
            _ => None,
        };
        rev.push(Arc::clone(def));
        match next {
            Some(pid) => cur = pid,
            None => break,
        }
    }
    rev.reverse();
    rev
}

/// Czy domena `id` dziedziczy po domenie `ancestor` (albo jest nią samą)?
pub fn is_or_descends_from(map: &DomainMap, id: u32, ancestor: u32) -> bool {
    let mut cur = id;
    for _ in 0..MAX_DOMAIN_DEPTH {
        if cur == ancestor {
            return true;
        }
        let Some(def) = map.get(&cur) else { return false };
        match def.base_type {
            DataType::Domain(pid) => cur = pid,
            _ => return false,
        }
    }
    false
}

/// Efektywne `DEFAULT` domeny (najbliższe dziecku `Some`).
pub fn effective_default(map: &DomainMap, id: u32) -> Option<(String, String)> {
    let mut cur = id;
    for _ in 0..MAX_DOMAIN_DEPTH {
        let def = map.get(&cur)?;
        if let Some(d) = &def.default {
            return Some((def.schema.clone(), d.clone()));
        }
        match def.base_type {
            DataType::Domain(pid) => cur = pid,
            _ => return None,
        }
    }
    None
}

/// Efektywne sortowanie domeny (najbliższe dziecku jawne `COLLATE`, inaczej domyślne).
pub fn effective_collation(map: &DomainMap, id: u32) -> (Option<String>, Option<String>, Collation) {
    let mut cur = id;
    for _ in 0..MAX_DOMAIN_DEPTH {
        let Some(def) = map.get(&cur) else { break };
        if def.collation_name.is_some() {
            return (def.collation_schema.clone(), def.collation_name.clone(), def.collation.clone());
        }
        match def.base_type {
            DataType::Domain(pid) => cur = pid,
            _ => break,
        }
    }
    (None, None, Collation::default())
}

/// Związany poziom ograniczeń jednej domeny w łańcuchu dziedziczenia.
/// Uwaga: w `checks` kolumna `0` oznacza zmienną `VALUE`, nie kolumnę zewnętrznego zapytania!
#[derive(Debug, Clone, PartialEq)]
pub struct BoundDomainLevel {
    pub domain_name: String,
    pub not_null: bool,
    pub checks: Vec<(String, Bound)>,
}

/// Wszystko, co trzeba sprawdzić w wartości danego typu.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TypeChecks {
    /// Ograniczenia samej domeny.
    pub levels: Vec<BoundDomainLevel>,
    /// Sprawdzenia każdego elementu tablicy albo każdego końca zakresu.
    pub element: Option<Box<TypeChecks>>,
    /// Sprawdzenia pól typu złożonego: numer pola i co sprawdzić.
    pub fields: Vec<(usize, TypeChecks)>,
}

impl TypeChecks {
    pub fn is_empty(&self) -> bool {
        self.levels.is_empty() && self.element.is_none() && self.fields.is_empty()
    }

    /// Czy któryś warunek spełnia `f`? (kolumna 0 to sprawdzana wartość).
    pub fn any(&self, f: &dyn Fn(&Bound) -> bool) -> bool {
        self.levels.iter().any(|l| l.checks.iter().any(|(_, b)| f(b)))
            || self.element.as_ref().is_some_and(|e| e.any(f))
            || self.fields.iter().any(|(_, c)| c.any(f))
    }

    /// Sprawdza wartość (bez klonowania). Najpierw części, potem całość, jak przy składaniu wartości w PostgreSQL.
    pub fn check(&self, val: &Value, cx: Subqueries) -> Result<()> {
        if let (Some(e), Value::Array(a)) = (&self.element, val) {
            for item in a.elements() {
                e.check(item, cx)?;
            }
        }
        if let (Some(e), Value::Range(_) | Value::Multirange(_)) = (&self.element, val) {
            for end in range::list(val).iter().flat_map(|r| r.lower().into_iter().chain(r.upper())) {
                e.check(end, cx)?;
            }
        }
        if let Value::Record(r) = val {
            for (i, c) in &self.fields {
                c.check(r.values().get(*i).unwrap_or(&Value::Null), cx)?;
            }
        }
        check_levels(val, &self.levels, cx)
    }
}

/// Związane sprawdzenie domeny w wyrażeniu (`CAST`, `INSERT`, `UPDATE`, argument funkcji).
#[derive(Debug, Clone, PartialEq)]
pub struct DomainCheckExpr {
    pub expr: Bound,
    /// Typ docelowy (z ewentualnymi typmodami).
    pub to: DataType,
    pub explicit: bool,
    /// Rozpakowany docelowy typ zapisu (np. `Integer`, `Enum(id)`, `Array(Integer)`).
    pub storage_type: DataType,
    pub checks: TypeChecks,
    /// Czy któreś sprawdzenie `CHECK` wywołuje funkcję użytkownika / podzapytanie.
    pub calls: bool,
}

/// Parsuje i wiąże wyrażenie `CHECK` domeny (`VALUE` jako kolumna `0`). Jak w PostgreSQL `VALUE` ma typ bazowy, więc i jego sortowanie:
/// `COLLATE` samej domeny obowiązuje dopiero w domenach zbudowanych na niej.
pub(crate) fn bind_check_expr(
    lookup: Option<&dyn Lookup>,
    def: &DomainDef,
    sql: &str,
    literals: zone::Literals,
) -> Result<Bound> {
    let e = parser::parse_expr(sql)?;
    let _guard = privileges::stored();
    let _zone = zone::literals(literals);
    let value_ty = storage_type_in(current().as_deref(), def.root_type);
    let mut col = Column::plain("value".into(), value_ty);
    if let DataType::Domain(parent) = def.base_type
        && let Some(map) = current()
    {
        (col.collation_schema, col.collation_name, col.collation) = effective_collation(&map, parent);
    }
    let table = Table::in_schema(0, 0, String::new(), String::new(), vec![col], Vec::new(), String::new(), Vec::new(), Vec::new());
    let scope = [ScopeTable { schema: None, visible: "", table: &table, offset: 0, row: TableRow::Stored }];
    let now = OnceCell::new();
    let b = Binder { tables: &scope, ..Binder::plain(&[], &now, lookup) };
    let bind = || expr::in_schema(lookup, &def.schema, || b.bind(&e));
    let (bound, ty, _) = match lookup.and_then(|l| l.recorder()) {
        Some(r) => r.check(bind)?,
        None => bind()?,
    };
    match expr::coerce((bound, ty, Derivation::None), DataType::Boolean)? {
        (bound, expr::Ty::Is(DataType::Boolean), _) => Ok(bound),
        (_, ty, _) => Err(sql_err("42804", format!("argument of CHECK must be type boolean, not type {}", ty.name()))),
    }
}

/// Wiąże ograniczenia całego łańcucha domeny `id` (od rodzica do dziecka).
pub(crate) fn bind_levels(
    lookup: Option<&dyn Lookup>,
    map: &DomainMap,
    id: u32,
) -> Result<(Vec<BoundDomainLevel>, bool)> {
    let mut levels = Vec::new();
    let mut calls = false;
    for def in chain(map, id) {
        if !def.not_null && def.checks.is_empty() {
            continue;
        }
        let mut checks = Vec::with_capacity(def.checks.len());
        for chk in &def.checks {
            let bound = bind_check_expr(lookup, &def, &chk.expr, zone::Literals::Utc)?;
            calls |= bound.has_subquery();
            checks.push((chk.name.clone(), bound));
        }
        levels.push(BoundDomainLevel { domain_name: def.display_name(), not_null: def.not_null, checks });
    }
    Ok((levels, calls))
}

/// Co sprawdzać w wartości typu `ty` i czy któryś warunek czyta bazę.
pub(crate) fn bind_target(lookup: Option<&dyn Lookup>, map: &DomainMap, ty: DataType) -> Result<(TypeChecks, bool)> {
    let mut out = TypeChecks::default();
    let mut calls = false;
    let inner = match ty {
        DataType::Domain(id) => {
            (out.levels, calls) = bind_levels(lookup, map, id)?;
            map.get(&id).map_or(ty, |d| d.root_type)
        }
        t => t,
    };
    match inner {
        DataType::Array(a) => {
            let (c, used) = bind_target(lookup, map, a.element())?;
            calls |= used;
            out.element = (!c.is_empty()).then(|| Box::new(c));
        }
        t if let Some((r, _)) = range_type::of(Some(map), t) => {
            let (c, used) = bind_target(lookup, map, r.def.subtype)?;
            calls |= used;
            out.element = (!c.is_empty()).then(|| Box::new(c));
        }
        DataType::Composite(id) => {
            for (i, f) in map.composites.get(&id).iter().flat_map(|c| c.shape.fields.iter().enumerate()) {
                let (c, used) = bind_target(lookup, map, f.ty)?;
                calls |= used;
                if !c.is_empty() {
                    out.fields.push((i, c));
                }
            }
        }
        _ => {}
    }
    Ok((out, calls))
}

fn check_levels(val: &Value, levels: &[BoundDomainLevel], cx: Subqueries) -> Result<()> {
    for lvl in levels {
        if lvl.not_null && val.is_null() {
            return Err(sql_err("23502", format!("domain {} does not allow null values", lvl.domain_name)));
        }
        for (name, bound) in &lvl.checks {
            if matches!(eval(bound, std::slice::from_ref(val), cx)?.as_ref(), Value::Boolean(false)) {
                return Err(sql_err("23514", format!("value for domain {} violates check constraint \"{name}\"", lvl.domain_name)));
            }
        }
    }
    Ok(())
}

/// Pomocnicza funkcja sprawdzająca wartość dla typu z domeną w czasie wykonania (PL/pgSQL, funkcje SQL).
pub(crate) fn check_value_for_type(lookup: Option<&dyn Lookup>, val: &Value, ty: DataType, cx: Subqueries) -> Result<()> {
    if !ty.has_domain() {
        return Ok(());
    }
    let Some(map) = current() else { return Ok(()) };
    bind_target(lookup, &map, ty)?.0.check(val, cx)
}
