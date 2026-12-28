//! Typy złożone użytkownika (`CREATE TYPE adres AS (ulica text, numer int)`, 0.12.0, 24b, format 28).
//!
//! Wartość to zwykły wiersz ([`Record`]), którego [`Shape::kind`] mówi, jaki to typ. W pliku każdy atrybut leży pod swoim numerem,
//! a numery się nie powtarzają, więc `ADD ATTRIBUTE`, `DROP ATTRIBUTE` i `RENAME ATTRIBUTE` nie przepisują tabel: brakujący atrybut
//! czyta się jako NULL, a usunięty jest pomijany.
//!
//! Definicje są w tej samej mapie co domeny ([`DomainMap`]), bo jedne mogą zawierać drugie i tak samo wędrują przez zmienną wątku.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

use super::catalog::{self, Types};
use super::codec::{Reader, put_value, put_varint};
use super::collation::{Collation, Derivation};
use super::domain::{self, DomainMap};
use super::expr::{Bound, Ty, Typed, coerce};
use super::range::RangeKind;
use super::range_type::{self, RangeDef, UserRange};
use super::record::{Field, Kind, Record, RecordOp, Shape, build_as};
use super::types::{DataType, Value, can_cast, cast, parse_text};
use crate::error::{Error, Result, sql_err};

/// Najwięcej atrybutów w jednym typie (jak kolumn w tabeli PostgreSQL).
pub const MAX_ATTRIBUTES: usize = 1600;
/// Najwięcej atrybutów po rozwinięciu typów zagnieżdżonych. Bez tego dwa atrybuty typu z dwoma atrybutami typu z dwoma... rosną
/// wykładniczo, a wszystko, co chodzi po typie (sprawdzanie domen, porównywanie), razem z nimi.
const MAX_EXPANDED: usize = 10_000;

#[derive(Debug, Clone)]
pub struct Attribute {
    /// Stały numer w pliku, niezależny od miejsca na liście.
    pub number: u32,
    pub name: String,
    pub ty: DataType,
    pub collation_schema: Option<String>,
    pub collation_name: Option<String>,
    pub collation: Collation,
    pub comment: catalog::Comment,
}

impl Attribute {
    /// Atrybut bez własnego sortowania i komentarza.
    pub fn plain(number: u32, name: &str, ty: DataType) -> Attribute {
        Attribute { number, name: name.into(), ty, collation_schema: None, collation_name: None, collation: Collation::default(), comment: None }
    }

    fn derivation(&self) -> Derivation {
        if self.ty.is_collatable() {
            Derivation::from_column(self.collation_schema.as_deref(), self.collation_name.as_deref(), &self.collation)
        } else {
            Derivation::for_ty(Ty::Is(self.ty))
        }
    }
}

/// Definicja typu złożonego w katalogu.
#[derive(Debug, Clone)]
pub struct CompositeDef {
    pub id: u32,
    pub schema: String,
    pub name: String,
    pub attributes: Vec<Attribute>,
    /// Numer dla następnego dodanego atrybutu.
    pub next_number: u32,
    pub comment: catalog::Comment,
    /// Numer z `pg_catalog` ([`super::catalog::Table::oid`]).
    pub oid: u32,
}

impl CompositeDef {
    pub fn display_name(&self) -> String {
        catalog::display_object(&self.schema, &self.name)
    }

    /// Nazwy i typy atrybutów, jak kolumny wyniku.
    pub fn columns(&self) -> Vec<(String, DataType)> {
        self.attributes.iter().map(|a| (a.name.clone(), a.ty)).collect()
    }

    pub fn position(&self, name: &str) -> Option<usize> {
        self.attributes.iter().position(|a| a.name == name)
    }
}

/// Definicja gotowa do użycia.
#[derive(Debug)]
pub struct Composite {
    pub def: CompositeDef,
    pub shape: Arc<Shape>,
    has_domain: bool,
    /// Ile typów złożonych jest jeden w drugim (z tym włącznie) i ile mają razem atrybutów po rozwinięciu.
    depth: u32,
    expanded: usize,
}

/// Definicja, która czeka na typy ze swojego środka.
enum Waiting {
    Composite(CompositeDef),
    Range(RangeDef),
}

impl DomainMap {
    /// Mapa wszystkich domen, typów złożonych i zakresów użytkownika; `None`, gdy baza nie ma żadnych.
    pub fn build(types: Types) -> Result<Option<Arc<DomainMap>>> {
        let Types { domains, composites, ranges, bases, texts, .. } = types;
        if domains.is_empty() && composites.is_empty() && ranges.is_empty() && bases.is_empty() && texts.is_empty() {
            return Ok(None);
        }
        let mut map = DomainMap { domains: domains.into_iter().map(|d| (d.id, Arc::new(d))).collect(), bases, texts: (!texts.is_empty()).then(|| Arc::new(texts)), ..DomainMap::default() };
        let mut waiting: HashMap<u32, Waiting> = composites.into_iter().map(|d| (d.id, Waiting::Composite(d))).collect();
        waiting.extend(ranges.into_iter().map(|d| (d.id, Waiting::Range(d))));
        let too_deep = |name: &str| sql_err("54001", format!("type \"{name}\" is nested too deeply (maximum {} levels)", super::record::MAX_DEPTH));
        // typ w typie: najpierw ten wewnętrzny, żeby znać jego pola
        while !waiting.is_empty() {
            let ready = |def: &Waiting| match def {
                Waiting::Composite(def) => def.attributes.iter().all(|a| map.is_ready(a.ty)),
                Waiting::Range(def) => map.is_ready(def.subtype),
            };
            let Some(id) = waiting.iter().filter(|(_, d)| ready(d)).map(|(id, _)| *id).min() else {
                return Err(Error::Corruption("composite types contain each other or a missing type".into()));
            };
            match waiting.remove(&id) {
                Some(Waiting::Composite(def)) => {
                    let done = map.prepare(def);
                    if done.depth > super::record::MAX_DEPTH {
                        return Err(too_deep(&done.def.name));
                    }
                    if done.expanded > MAX_EXPANDED {
                        return Err(sql_err("54011", format!("type \"{}\" has too many nested attributes (maximum {MAX_EXPANDED})", done.def.name)));
                    }
                    map.composites.insert(id, Arc::new(done));
                }
                Some(Waiting::Range(def)) => {
                    let depth = 1 + map.depth_of(def.subtype);
                    if depth > super::record::MAX_DEPTH {
                        return Err(too_deep(&def.name));
                    }
                    map.ranges.insert(id, Arc::new(UserRange { has_domain: map.is_checked(def.subtype), depth, def }));
                }
                None => {}
            }
        }
        Ok(Some(Arc::new(map)))
    }

    /// Typ, z którego składa się `ty`, bez domen i tablicy.
    fn core(&self, ty: DataType) -> DataType {
        let root = |t: DataType| match t {
            DataType::Domain(id) => self.domains.get(&id).map_or(t, |d| d.root_type),
            t => t,
        };
        match root(ty) {
            DataType::Array(a) => root(a.element()),
            t => t,
        }
    }

    /// Typ złożony, z którego składa się `ty` (przez tablicę albo domenę).
    fn inner(&self, ty: DataType) -> Option<u32> {
        if let DataType::Composite(id) = self.core(ty) { Some(id) } else { None }
    }

    fn range(&self, ty: DataType) -> Option<&Arc<UserRange>> {
        match self.core(ty) {
            DataType::Range(RangeKind::User(id)) | DataType::Multirange(RangeKind::User(id)) => self.ranges.get(&id),
            _ => None,
        }
    }

    /// Czy definicja typu użytkownika w środku `ty` jest już w mapie?
    fn is_ready(&self, ty: DataType) -> bool {
        match self.core(ty) {
            DataType::Composite(id) => self.composites.contains_key(&id),
            t if range_type::is_user(t) => self.range(t).is_some(),
            _ => true,
        }
    }

    fn depth_of(&self, ty: DataType) -> u32 {
        let composite = self.inner(ty).and_then(|id| self.composites.get(&id)).map(|c| c.depth);
        composite.or(self.range(ty).map(|r| r.depth)).unwrap_or(0)
    }

    /// Czy wartość typu `ty` trzeba sprawdzać warunkami domeny?
    fn is_checked(&self, ty: DataType) -> bool {
        let domain = match ty {
            DataType::Domain(_) => true,
            DataType::Array(a) => matches!(a.element(), DataType::Domain(_)),
            _ => false,
        };
        domain || self.inner(ty).and_then(|id| self.composites.get(&id)).is_some_and(|c| c.has_domain) || self.range(ty).is_some_and(|r| r.has_domain)
    }

    fn prepare(&self, def: CompositeDef) -> Composite {
        let field = |a: &Attribute| {
            let deriv = match self.inner(a.ty).and_then(|id| self.composites.get(&id)) {
                Some(c) => Derivation::Fields(c.shape.clone()),
                None => a.derivation(),
            };
            Field { name: a.name.clone(), ty: a.ty, deriv }
        };
        let fields: Vec<Field> = def.attributes.iter().map(field).collect();
        let numbers = def.attributes.iter().map(|a| a.number).collect();
        let inside: Vec<&Arc<Composite>> = def.attributes.iter().filter_map(|a| self.composites.get(&self.inner(a.ty)?)).collect();
        let has_domain = def.attributes.iter().any(|a| self.is_checked(a.ty));
        let depth = 1 + def.attributes.iter().map(|a| self.depth_of(a.ty)).max().unwrap_or(0);
        let expanded = def.attributes.len() + inside.iter().map(|c| c.expanded).sum::<usize>();
        Composite { shape: Arc::new(Shape { fields, known: true, kind: Some(Kind { id: def.id, numbers }) }), def, has_domain, depth, expanded }
    }
}

impl Types {
    pub fn len(&self) -> usize {
        self.enums.len() + self.domains.len() + self.composites.len() + self.ranges.len() + self.bases.len()
    }

    /// Sprawdza, że typ `ty` z opisu innego obiektu istnieje; `message` dostaje opis brakującego typu.
    pub fn check_reference(&self, ty: DataType, message: &dyn Fn(String) -> String) -> Result<()> {
        let missing = match ty {
            DataType::Array(a) => return self.check_reference(a.element(), message),
            DataType::Enum(id) if !self.enums.iter().any(|e| e.id == id) => format!("missing enum type id {id}"),
            DataType::Domain(id) if !self.domains.iter().any(|d| d.id == id) => format!("missing domain id {id}"),
            DataType::Composite(id) if !self.composites.iter().any(|c| c.id == id) => format!("missing composite type id {id}"),
            DataType::Range(RangeKind::User(id)) | DataType::Multirange(RangeKind::User(id)) if !self.ranges.iter().any(|r| r.id == id) => format!("missing range type id {id}"),
            DataType::Base(k) if !self.bases.iter().any(|b| b.kind == k) => format!("type {} of a missing extension", k.name()),
            _ => return Ok(()),
        };
        Err(Error::Corruption(message(missing)))
    }

    /// Mapa domen, typów złożonych i zakresów z tej listy.
    pub fn domain_map(self) -> Result<Option<Arc<DomainMap>>> {
        DomainMap::build(self)
    }
}

/// Nazwa, którą [`probe`] wstawia w miejsce sprawdzanego atrybutu.
pub const MARK: &str = "\u{1}jadeite attribute\u{1}";

thread_local! {
    static PROBED: Cell<Option<(u32, bool)>> = const { Cell::new(None) };
}

/// Czy w trakcie `f` ktoś szukał atrybutu [`MARK`] w typie `id`?
pub fn probe(id: u32, f: impl FnOnce()) -> bool {
    PROBED.set(Some((id, false)));
    f();
    PROBED.take().is_some_and(|(_, hit)| hit)
}

/// Wywoływane, gdy wiersz nie ma pola o tej nazwie.
#[cold]
pub fn missing_field(shape: &Shape, name: &str) {
    if name == MARK && PROBED.get().is_some_and(|(id, _)| shape.kind.as_ref().is_some_and(|k| k.id == id)) {
        PROBED.set(PROBED.get().map(|(id, _)| (id, true)));
    }
}

/// Definicja z aktywnej mapy.
pub fn get(id: u32) -> Option<Arc<Composite>> {
    domain::active(|m| m.composites.get(&id).cloned())
}

pub fn has_domain(id: u32) -> bool {
    domain::active(|m| m.composites.get(&id).map(|c| c.has_domain)).unwrap_or(false)
}

/// Pola typu `id`.
pub fn shape(id: u32) -> Arc<Shape> {
    domain::active(|m| m.composites.get(&id).map(|c| c.shape.clone())).unwrap_or_else(Shape::unknown)
}

fn known(id: u32) -> Result<Arc<Composite>> {
    get(id).ok_or_else(|| sql_err("42704", format!("type with id {id} does not exist")))
}

/// Parametr z typem złożonym mógł powstać, zanim ktoś zmienił atrybuty tego typu; jego pola znaczyłyby wtedy co innego.
#[inline]
pub fn check_params(params: &[Value]) -> Result<()> {
    if params.iter().any(|v| matches!(v, Value::Record(_) | Value::Array(_))) { check_current(params) } else { Ok(()) }
}

#[cold]
fn check_current(values: &[Value]) -> Result<()> {
    for v in values {
        match v {
            Value::Array(a) if a.element_type().is_row() => check_current(a.elements())?,
            Value::Record(r) => {
                if let DataType::Composite(id) = r.data_type()
                    && !get(id).is_some_and(|c| Arc::ptr_eq(&c.shape, r.shape()) || *c.shape == **r.shape())
                {
                    return Err(sql_err("0A000", "the composite type of a parameter has changed since the value was created"));
                }
                check_current(r.values())?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Tekst `(1,"a b",)` → wartość typu `id`. Warunki domen sprawdza dopiero wołający, jak przy każdym innym typie.
pub fn parse(id: u32, s: &str) -> Result<Value> {
    let c = known(id)?;
    let mut values = super::sqljson::parse_record(s, c.shape.fields.len())?;
    for (v, f) in values.iter_mut().zip(&c.shape.fields) {
        if let Value::Text(t) = v {
            *v = parse_text(t, f.ty.storage_type())?;
        }
    }
    Ok(Value::Record(Box::new(Record::new(c.shape.clone(), values)?)))
}

/// Wiersz rzutowany na typ `id`, pole po polu.
pub fn convert(r: Record, id: u32, explicit: bool) -> Result<Value> {
    let c = known(id)?;
    if **r.shape() == *c.shape {
        return Ok(Value::Record(Box::new(r)));
    }
    let from = r.data_type();
    let mut values = r.into_values();
    check_count(from, id, values.len(), c.shape.fields.len())?;
    for (i, (v, f)) in values.iter_mut().zip(&c.shape.fields).enumerate() {
        let to = f.ty.storage_type();
        if let Some(t) = v.data_type()
            && !can_cast(t, to, explicit)
        {
            return Err(mismatch(from, id, t, f.ty, i));
        }
        *v = cast(std::mem::replace(v, Value::Null), to, explicit)?;
    }
    Ok(Value::Record(Box::new(Record::new(c.shape.clone(), values)?)))
}

fn refused(from: DataType, id: u32) -> Error {
    let shown = super::enum_type::display_type_name;
    sql_err("42846", format!("cannot cast type {} to {}", shown(from), shown(DataType::Composite(id))))
}

fn check_count(from: DataType, id: u32, given: usize, expected: usize) -> Result<()> {
    if given == expected {
        return Ok(());
    }
    Err(refused(from, id).with_detail(format!("Input has too {} columns.", if given < expected { "few" } else { "many" })))
}

fn mismatch(from: DataType, id: u32, field: DataType, to: DataType, i: usize) -> Error {
    let shown = super::enum_type::display_type_name;
    refused(from, id).with_detail(format!("Cannot cast type {} to {} in column {}.", shown(field), shown(to), i + 1))
}

/// Wyrażenie typu `record` jako typ złożony `id`. `ROW(...)` zamienia od razu pole po polu, więc literały bez typu i parametry
/// dostają typ atrybutu, a niezgodność typów wychodzi już przy wiązaniu.
pub fn bind_cast(e: Typed, id: u32, explicit: bool) -> Result<Typed> {
    let (Ty::Is(from), Derivation::Fields(given)) = (e.1, &e.2) else { return Ok(e) };
    if from.storage_type() != DataType::Record || !given.known {
        return Ok(e);
    }
    let given = given.clone();
    let c = known(id)?;
    check_count(from, id, given.fields.len(), c.shape.fields.len())?;
    let literals = match &e.0 {
        Bound::Record(op) => if let RecordOp::Build { literals, .. } = &**op { literals.clone() } else { Vec::new() },
        _ => Vec::new(),
    };
    for (i, (a, b)) in given.fields.iter().zip(&c.shape.fields).enumerate() {
        if !literals.contains(&i) && !can_cast(a.ty, b.ty, explicit) {
            return Err(mismatch(from, id, a.ty, b.ty, i));
        }
        super::zone::depends_on_types(a.ty, b.ty);
    }
    let parts = match e.0 {
        Bound::Record(op) if matches!(*op, RecordOp::Build { nullable: false, .. }) => match *op {
            RecordOp::Build { parts, .. } => parts,
            _ => unreachable!("checked in the guard"),
        },
        other => return Ok((other, e.1, e.2)),
    };
    let mut out = Vec::with_capacity(parts.len());
    for (i, (p, (a, b))) in parts.into_iter().zip(given.fields.iter().zip(&c.shape.fields)).enumerate() {
        let to = b.ty.storage_type();
        let mut part = (p, Ty::Is(a.ty), a.deriv.clone());
        if literals.contains(&i) {
            part.1 = Ty::Unknown;
            part = coerce(part, to)?;
        }
        if let DataType::Composite(inner) = to {
            part = bind_cast(part, inner, explicit)?;
        }
        out.push(if part.1 == Ty::Is(to) { part.0 } else { Bound::Cast { expr: Box::new(part.0), to, explicit } });
    }
    Ok(build_as(out, c.shape.clone(), false, Vec::new()))
}

// ---------------------------------------------------------------- zapis w pliku

/// Treść wartości w wierszu tabeli: dla każdego atrybutu różnego od NULL `[numer varint][długość varint][wartość]`, numerami rosnąco.
pub fn encode(r: &Record, out: &mut Vec<u8>) {
    let Some(kind) = &r.shape().kind else { return };
    let mut order: Vec<(u32, &Value)> = kind.numbers.iter().copied().zip(r.values()).filter(|(_, v)| !v.is_null()).collect();
    order.sort_by_key(|(n, _)| *n);
    let mut one = Vec::new();
    for (n, v) in order {
        one.clear();
        put_value(&mut one, v);
        put_varint(out, n.into());
        put_varint(out, one.len() as u64);
        out.extend(&one);
    }
}

/// Czyta to, co zapisał [`encode`]; `None` = uszkodzone dane.
pub fn decode(data: &[u8], id: u32) -> Option<Value> {
    let c = get(id)?;
    let kind = c.shape.kind.as_ref()?;
    let mut values = vec![Value::Null; kind.numbers.len()];
    let mut r = Reader(data);
    let mut last = 0;
    while !r.0.is_empty() {
        let n = u32::try_from(r.varint().ok()?).ok()?;
        if n <= last || n >= c.def.next_number {
            return None;
        }
        last = n;
        let len = r.len().ok()?;
        let mut one = Reader(r.bytes(len).ok()?);
        // numer spoza listy = atrybut usunięty przez DROP ATTRIBUTE
        if let Some(i) = kind.numbers.iter().position(|x| *x == n) {
            values[i] = one.value(c.shape.fields[i].ty).ok()?;
            one.finish().ok()?;
        }
    }
    Record::new(c.shape.clone(), values).ok().map(|r| Value::Record(Box::new(r)))
}
