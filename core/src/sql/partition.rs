//! Partycje (0.13.0, 25b). Tabela partycjonowana nie ma własnych wierszy: jej opis mówi, według czego ([`Scheme::keys`]) i na jakie
//! partycje ([`Child`]) są podzielone, a każda partycja to zwykła [`Table`] z własnym drzewem i indeksami. Partycja też może być
//! podzielona, więc całość jest drzewem, a jego liście ([`Leaves`]) trzymają dane.
//!
//! Partycja ma **zawsze te same kolumny w tej samej kolejności** co tabela nadrzędna, więc wiersza nie trzeba nigdzie przestawiać.
//! Własne może mieć tylko dodatkowe NOT NULL, wartości domyślne, warunki, indeksy, klucz główny i wyzwalacze. Dlatego wiersz czyta
//! i zapisuje się zawsze według opisu liścia.
//!
//! Klucze wierszy z różnych partycji mogą być takie same, więc klucz wiersza przeczytanego przez tabelę partycjonowaną ma na początku
//! numer liścia ([`joined_key`]). Taki klucz istnieje tylko w pamięci, w obrębie jednej instrukcji.

use std::cmp::Ordering;

use super::ast::Strategy;
use super::catalog::{Part, Table};
use super::codec::push_key_collated;
use super::collation::Collation;
use super::exec::{failing_row, set_detail, shown};
use super::expr::{Subqueries, eval};
use super::inherit::Kin;
use super::types::{DataType, Value};
use crate::error::{Error, Result, sql_err};
use crate::sync::Arc;

/// Najwięcej kolumn w kluczu podziału (jak w PostgreSQL).
pub const MAX_KEYS: usize = 32;
/// Najgłębsze zagnieżdżenie partycji; chroni stos przy uszkodzonym katalogu.
pub const MAX_LEVELS: usize = 32;

/// Część klucza podziału: kolumna albo wyrażenie.
#[derive(Debug, Clone)]
pub struct Key {
    pub part: Part,
    /// Typ wartości, taki jak w zapisanych granicach.
    pub ty: DataType,
    /// Jawne `COLLATE`: (schemat, nazwa).
    pub collation: Option<(String, String)>,
    pub coll: Collation,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Limit {
    Min,
    Value(Value),
    Max,
}

/// Które wiersze należą do partycji.
#[derive(Debug, Clone, PartialEq)]
pub enum Bounds {
    /// Wszystkie, których nie bierze żadna inna.
    Default,
    /// Wartości jedynej części klucza (także NULL).
    List(Vec<Value>),
    /// Od (włącznie) do (wyłącznie); granic jest tyle, co części klucza.
    Range(Vec<Limit>, Vec<Limit>),
    Hash { modulus: u32, remainder: u32 },
}

#[derive(Debug, Clone)]
pub struct Child {
    pub schema: String,
    pub name: String,
    pub bounds: Bounds,
}

/// Podział tabeli: jeden poziom.
#[derive(Debug, Clone)]
pub struct Scheme {
    pub strategy: Strategy,
    pub keys: Vec<Key>,
    /// W kolejności granic, partycja domyślna na końcu ([`Scheme::arrange`]).
    pub children: Vec<Child>,
    /// LIST: wartości rosnąco z numerem partycji.
    listed: Vec<(Value, usize)>,
    /// Któreś wyrażenie klucza woła funkcję użytkownika, więc do wyboru partycji potrzebny jest dostęp do bazy ([`calls`]).
    pub calls: bool,
}

/// Partycja widziana z dołu: tabela nadrzędna i miejsce w jej podziale.
#[derive(Debug, Clone)]
pub struct Above {
    pub id: u32,
    pub schema: String,
    pub name: String,
    pub scheme: Arc<Scheme>,
    /// Numer w `scheme.children`.
    pub at: usize,
    /// Indeksy (i klucz główny) tej tabeli z nazwami indeksów poziom wyżej, których są częścią.
    pub indexes: Arc<[(String, Option<String>)]>,
}

/// Partycje tabeli z danymi, w kolejności granic, i droga do nich.
#[derive(Debug, Clone)]
pub struct Leaves {
    pub list: Vec<Arc<Table>>,
    /// `None` = liśćmi są tabele rodziny ([`Leaves::family`]), a nie partycje.
    top: Option<Level>,
    kin: Option<Arc<Kin>>,
    /// [`Scheme::calls`] na którymś poziomie.
    calls: bool,
}

#[derive(Debug, Clone)]
pub struct Level {
    pub name: String,
    pub scheme: Arc<Scheme>,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone)]
pub enum Step {
    Leaf(usize),
    Down(Box<Level>),
}

impl Strategy {
    pub fn name(self) -> &'static str {
        match self {
            Strategy::Range => "range",
            Strategy::List => "list",
            Strategy::Hash => "hash",
        }
    }
}

fn compare(coll: &Collation, a: &Value, b: &Value) -> Ordering {
    coll.compare_value(a, b)
}

impl Scheme {
    pub fn new(strategy: Strategy, keys: Vec<Key>, children: Vec<Child>) -> Scheme {
        Scheme { strategy, keys, children, listed: Vec::new(), calls: false }
    }

    /// Układa partycje w kolejności granic. Wołaj po związaniu części klucza (kolejność zależy od ich sortowań).
    pub fn arrange(&mut self) {
        let keys = &self.keys;
        let least = |list: &[Value]| list.iter().filter(|v| !v.is_null()).min_by(|a, b| compare(&keys[0].coll, a, b)).cloned();
        self.children.sort_by(|a, b| match (&a.bounds, &b.bounds) {
            (Bounds::Default, Bounds::Default) => Ordering::Equal,
            (Bounds::Default, _) => Ordering::Greater,
            (_, Bounds::Default) => Ordering::Less,
            (Bounds::Range(a, _), Bounds::Range(b, _)) => compare_limits(keys, a, b),
            (Bounds::List(a), Bounds::List(b)) => match (least(a), least(b)) {
                (Some(a), Some(b)) => compare(&keys[0].coll, &a, &b),
                (a, b) => b.is_some().cmp(&a.is_some()), // sam NULL na końcu, jak w PostgreSQL
            },
            (Bounds::Hash { modulus: m, remainder: r }, Bounds::Hash { modulus: n, remainder: s }) => (m, r).cmp(&(n, s)),
            _ => Ordering::Equal,
        });
        let mut listed = Vec::new();
        for (i, c) in self.children.iter().enumerate() {
            if let Bounds::List(values) = &c.bounds {
                listed.extend(values.iter().filter(|v| !v.is_null()).map(|v| (v.clone(), i)));
            }
        }
        listed.sort_by(|a, b| compare(&keys[0].coll, &a.0, &b.0));
        self.listed = listed;
    }

    pub fn default_child(&self) -> Option<usize> {
        self.children.iter().position(|c| c.bounds == Bounds::Default)
    }

    pub fn child(&self, schema: &str, name: &str) -> Option<usize> {
        self.children.iter().position(|c| c.schema == schema && c.name == name)
    }

    /// Wartości klucza podziału dla wiersza.
    pub fn values(&self, row: &[Value], cx: Subqueries) -> Result<Vec<Value>> {
        let value = |k: &Key| match &k.part {
            Part::Column(c) => Ok(row[*c].clone()),
            Part::Expr(e) => Ok(eval(&e.bound, row, cx)?.into_owned()),
        };
        self.keys.iter().map(value).collect()
    }

    /// `cx` jest potrzebne tylko, gdy [`Scheme::calls`].
    pub fn route(&self, row: &[Value], cx: Subqueries) -> Result<Option<usize>> {
        Ok(match (self.strategy, &self.keys[..]) {
            // częsty przypadek bez kopiowania wartości
            (Strategy::Range | Strategy::List, [Key { part: Part::Column(c), .. }]) => self.find(std::slice::from_ref(&row[*c])),
            _ => self.find(&self.values(row, cx)?),
        })
    }

    /// Partycja dla wartości klucza (muszą mieć typy z [`Key::ty`]).
    pub fn find(&self, values: &[Value]) -> Option<usize> {
        let found = match self.strategy {
            Strategy::List if values[0].is_null() => {
                self.children.iter().position(|c| matches!(&c.bounds, Bounds::List(l) if l.iter().any(Value::is_null)))
            }
            Strategy::List => {
                let at = self.listed.binary_search_by(|(v, _)| compare(&self.keys[0].coll, v, &values[0]));
                at.ok().map(|i| self.listed[i].1)
            }
            Strategy::Range if values.iter().any(Value::is_null) => None,
            Strategy::Range => {
                let starts = |c: &Child| matches!(&c.bounds, Bounds::Range(from, _) if self.against(values, from) != Ordering::Less);
                let after = self.children.partition_point(starts);
                let ends = |c: &Child| matches!(&c.bounds, Bounds::Range(_, to) if self.against(values, to) == Ordering::Less);
                after.checked_sub(1).filter(|&i| ends(&self.children[i]))
            }
            Strategy::Hash => {
                let h = row_hash(&self.keys, values);
                return self.children.iter().position(|c| {
                    matches!(c.bounds, Bounds::Hash { modulus, remainder } if h % u64::from(modulus) == u64::from(remainder))
                });
            }
        };
        found.or_else(|| self.default_child())
    }

    /// Kolejność wartości klucza wobec granicy.
    fn against(&self, values: &[Value], limits: &[Limit]) -> Ordering {
        for ((v, l), k) in values.iter().zip(limits).zip(&self.keys) {
            let o = match l {
                Limit::Min => Ordering::Greater,
                Limit::Max => Ordering::Less,
                Limit::Value(x) => compare(&k.coll, v, x),
            };
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    }

    /// Czy podział czyta kolumnę `c` (wprost albo w wyrażeniu)?
    pub fn uses_column(&self, t: &Table, c: usize) -> bool {
        self.keys.iter().any(|k| match &k.part {
            Part::Column(x) => *x == c,
            Part::Expr(e) => {
                let mut uses = false;
                e.expr.visit_columns(&mut |_, n| uses |= n.text == t.columns[c].name);
                uses
            }
        })
    }

    /// Klucz podziału tak, jak pokazuje go PostgreSQL w błędach: `(a, lower(b)) = (1, x)`.
    fn described(&self, t: &Table, values: &[Value]) -> String {
        let name = |k: &Key| match &k.part {
            Part::Column(c) => t.columns[*c].name.clone(),
            Part::Expr(e) => e.text.clone(),
        };
        let names: Vec<_> = self.keys.iter().map(name).collect();
        let values: Vec<_> = values.iter().map(shown).collect();
        format!("({}) = ({})", names.join(", "), values.join(", "))
    }

    /// Sprawdza, czy partycja o tych granicach może dojść do pozostałych; granice muszą już pasować do rodzaju podziału.
    pub fn check_new(&self, name: &str, new: &Bounds, pos: usize) -> Result<()> {
        let bad = |msg: String| crate::error::sql_err_at("42P17", msg, pos);
        let overlap = |c: &Child| bad(format!("partition \"{name}\" would overlap partition \"{}\"", c.name));
        match new {
            Bounds::Default => {
                if let Some(i) = self.default_child() {
                    return Err(bad(format!("partition \"{name}\" conflicts with existing default partition \"{}\"", self.children[i].name)));
                }
            }
            Bounds::List(values) => {
                let coll = &self.keys[0].coll;
                for v in values {
                    let same = |x: &Value| x.is_null() == v.is_null() && (v.is_null() || compare(coll, x, v) == Ordering::Equal);
                    if let Some(c) = self.children.iter().find(|c| matches!(&c.bounds, Bounds::List(l) if l.iter().any(same))) {
                        return Err(overlap(c));
                    }
                }
            }
            Bounds::Range(from, to) => {
                if compare_limits(&self.keys, from, to) != Ordering::Less {
                    let text = |l: &[Limit]| shown_limits(l);
                    return Err(bad(format!("empty range bound specified for partition \"{name}\""))
                        .with_detail(format!("Specified lower bound {} is greater than or equal to upper bound {}.", text(from), text(to))));
                }
                let clash = |c: &&Child| match &c.bounds {
                    Bounds::Range(f, t) => {
                        compare_limits(&self.keys, from, t) == Ordering::Less && compare_limits(&self.keys, f, to) == Ordering::Less
                    }
                    _ => false,
                };
                if let Some(c) = self.children.iter().find(clash) {
                    return Err(overlap(c));
                }
            }
            &Bounds::Hash { modulus, remainder } => {
                let of = |c: &Child| if let Bounds::Hash { modulus, remainder } = c.bounds { (modulus, remainder) } else { (1, 0) };
                let factor = || bad("every hash partition modulus must be a factor of the next larger modulus".into());
                // partycje stoją rosnąco według modułu
                if let Some(c) = self.children.iter().rev().find(|c| of(c).0 <= modulus)
                    && modulus % of(c).0 != 0
                {
                    return Err(factor().with_detail(format!(
                        "The new modulus {modulus} is not divisible by {}, the modulus of existing partition \"{}\".",
                        of(c).0, c.name
                    )));
                }
                if let Some(c) = self.children.iter().find(|c| of(c).0 >= modulus)
                    && of(c).0 % modulus != 0
                {
                    return Err(factor().with_detail(format!(
                        "The new modulus {modulus} is not a factor of {}, the modulus of existing partition \"{}\".",
                        of(c).0, c.name
                    )));
                }
                let clash = |c: &&Child| {
                    let (m, r) = of(c);
                    let least = m.min(modulus);
                    r % least == remainder % least
                };
                if let Some(c) = self.children.iter().find(clash) {
                    return Err(overlap(c));
                }
            }
        }
        Ok(())
    }

    /// Ten sam podział z jeszcze jedną partycją i jej numer.
    pub fn with_child(&self, child: Child) -> (Scheme, usize) {
        let (schema, name) = (child.schema.clone(), child.name.clone());
        let mut new = self.clone();
        new.children.push(child);
        new.arrange();
        let at = new.child(&schema, &name).unwrap_or_default();
        (new, at)
    }

    /// Czy zapisane granice mają sens (rodzaj, długość, brak nakładania się)? Dla uszkodzonego katalogu.
    pub fn is_sound(&self) -> bool {
        let fits = |b: &Bounds| match (self.strategy, b) {
            (Strategy::Range | Strategy::List, Bounds::Default) => true,
            (Strategy::List, Bounds::List(l)) => !l.is_empty() && self.keys.len() == 1,
            (Strategy::Range, Bounds::Range(f, t)) => f.len() == self.keys.len() && t.len() == self.keys.len(),
            (Strategy::Hash, Bounds::Hash { modulus, remainder }) => remainder < modulus,
            _ => false,
        };
        if self.keys.is_empty() || self.keys.len() > MAX_KEYS || !self.children.iter().all(|c| fits(&c.bounds)) {
            return false;
        }
        // obok siebie, bo partycje stoją w kolejności granic
        let ranges = self.children.windows(2).all(|p| match (&p[0].bounds, &p[1].bounds) {
            (Bounds::Range(_, to), Bounds::Range(from, _)) => compare_limits(&self.keys, to, from) != Ordering::Greater,
            (Bounds::Default, _) => false,
            _ => true,
        });
        let lists = self.listed.windows(2).all(|p| compare(&self.keys[0].coll, &p[0].0, &p[1].0) == Ordering::Less);
        ranges && lists
    }
}

/// Granice jako punkty: MINVALUE przed każdą wartością, MAXVALUE po każdej. Części za taką granicą nic nie znaczą.
pub fn compare_limits(keys: &[Key], a: &[Limit], b: &[Limit]) -> Ordering {
    for ((a, b), k) in a.iter().zip(b).zip(keys) {
        let o = match (a, b) {
            (Limit::Min, Limit::Min) | (Limit::Max, Limit::Max) => return Ordering::Equal,
            (Limit::Min, _) | (_, Limit::Max) => Ordering::Less,
            (Limit::Max, _) | (_, Limit::Min) => Ordering::Greater,
            (Limit::Value(a), Limit::Value(b)) => compare(&k.coll, a, b),
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    Ordering::Equal
}

fn quoted(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Boolean(b) => b.to_string(),
        Value::SmallInt(_) | Value::Integer(_) | Value::BigInt(_) | Value::Numeric(_) => v.to_string(),
        v => format!("'{}'", v.to_string().replace('\'', "''")),
    }
}

fn shown_limits(l: &[Limit]) -> String {
    let one = |l: &Limit| match l {
        Limit::Min => "MINVALUE".to_string(),
        Limit::Max => "MAXVALUE".to_string(),
        Limit::Value(v) => quoted(v),
    };
    format!("({})", l.iter().map(one).collect::<Vec<_>>().join(", "))
}

impl Bounds {
    /// Jak `pg_get_expr(relpartbound)`: `FOR VALUES FROM (1) TO (10)`, `DEFAULT`.
    pub fn text(&self) -> String {
        match self {
            Bounds::Default => "DEFAULT".into(),
            Bounds::List(l) => format!("FOR VALUES IN ({})", l.iter().map(quoted).collect::<Vec<_>>().join(", ")),
            Bounds::Range(from, to) => format!("FOR VALUES FROM {} TO {}", shown_limits(from), shown_limits(to)),
            Bounds::Hash { modulus, remainder } => format!("FOR VALUES WITH (modulus {modulus}, remainder {remainder})"),
        }
    }
}

impl Leaves {
    pub fn new(list: Vec<Arc<Table>>, top: Level) -> Leaves {
        fn any(l: &Level) -> bool {
            l.scheme.calls || l.steps.iter().any(|s| matches!(s, Step::Down(next) if any(next)))
        }
        let calls = any(&top);
        Leaves { list, top: Some(top), kin: None, calls }
    }

    /// Tabela i jej potomkowie (dziedziczenie).
    pub fn kin(list: Vec<Arc<Table>>, kin: Kin) -> Leaves {
        Leaves { list, top: None, kin: Some(Arc::new(kin)), calls: false }
    }

    pub fn family(&self) -> Option<&Kin> {
        self.kin.as_deref()
    }

    /// Żadnych partycji (`ONLY`).
    pub fn none(name: &str, scheme: &Arc<Scheme>) -> Leaves {
        let scheme = Scheme::new(scheme.strategy, scheme.keys.clone(), Vec::new());
        Leaves { list: Vec::new(), top: Some(Level { name: name.to_string(), scheme: Arc::new(scheme), steps: Vec::new() }), kin: None, calls: false }
    }

    /// Patrz [`Table::computing`].
    pub fn computing(&self) -> Leaves {
        Leaves { list: self.list.iter().map(|t| Arc::new(t.computing())).collect(), top: self.top.clone(), kin: self.kin.clone(), calls: self.calls }
    }

    pub fn top(&self) -> Option<&Level> {
        self.top.as_ref()
    }

    /// Partycja z danymi, do której należy wiersz.
    pub fn route(&self, t: &Table, row: &[Value], cx: Subqueries) -> Result<usize> {
        self.descend(row, cx)?.or_else(|level| {
            let mut e = sql_err("23514", format!("no partition of relation \"{}\" found for row", level.name));
            let key = level.scheme.described(t, &level.scheme.values(row, cx)?);
            set_detail(&mut e, format!("Partition key of the failing row contains {key}."));
            Err(e)
        })
    }

    /// Jak [`route`](Self::route), ale `None`, gdy takiej partycji nie ma.
    pub fn find(&self, row: &[Value], cx: Subqueries) -> Result<Option<usize>> {
        Ok(self.descend(row, cx)?.ok())
    }

    /// Numer partycji albo poziom, na którym zabrakło pasującej.
    fn descend(&self, row: &[Value], cx: Subqueries) -> Result<std::result::Result<usize, &Level>> {
        // nowy wiersz tabeli z potomkami trafia zawsze do niej samej
        let Some(mut level) = self.top.as_ref() else { return Ok(Ok(0)) };
        loop {
            match level.scheme.route(row, cx)?.map(|i| &level.steps[i]) {
                Some(Step::Leaf(i)) => return Ok(Ok(*i)),
                Some(Step::Down(next)) => level = next,
                None => return Ok(Err(level)),
            }
        }
    }

    /// Partycja o numerze z klucza wiersza ([`joined_key`]).
    pub fn leaf(&self, i: usize) -> Result<&Arc<Table>> {
        self.list.get(i).ok_or_else(|| Error::Corruption("row of a missing partition".into()))
    }
}

/// Klucz wiersza przeczytanego przez tabelę partycjonowaną.
pub fn joined_key(leaf: u32, key: &[u8]) -> Vec<u8> {
    [&leaf.to_be_bytes(), key].concat()
}

/// Odwrotność [`joined_key`].
pub fn split_key(key: &[u8]) -> Result<(usize, &[u8])> {
    let (leaf, rest) = key.split_first_chunk().ok_or_else(|| Error::Corruption("row key without a partition number".into()))?;
    Ok((u32::from_be_bytes(*leaf) as usize, rest))
}

/// Partycja i klucz wiersza w niej; dla zwykłej tabeli ona sama i cały klucz.
pub fn place<'t, 'k>(t: &'t Table, key: &'k [u8]) -> Result<(&'t Table, &'k [u8])> {
    match &t.leaves {
        None => Ok((t, key)),
        Some(l) => {
            let (i, key) = split_key(key)?;
            Ok((l.leaf(i)?, key))
        }
    }
}

/// Czy wybór partycji dla wiersza `t` (w dół i w górę) woła funkcje użytkownika?
pub fn calls(t: &Table) -> bool {
    t.leaves.as_ref().is_some_and(|l| l.calls) || t.above.iter().any(|a| a.scheme.calls)
}

/// Czy wiersz zapisywany wprost do partycji mieści się w jej granicach (i w granicach partycji nad nią)?
pub fn check_place(t: &Table, row: &[Value], cx: Subqueries) -> Result<()> {
    if fits(t, row, cx)? {
        return Ok(());
    }
    let mut e = sql_err("23514", format!("new row for relation \"{}\" violates partition constraint", t.name));
    set_detail(&mut e, failing_row(t, row));
    Err(e)
}

/// Czy wiersz mieści się w granicach partycji `t` na wszystkich poziomach?
pub fn fits(t: &Table, row: &[Value], cx: Subqueries) -> Result<bool> {
    for a in t.above.iter() {
        if a.scheme.route(row, cx)? != Some(a.at) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Zgodność opisów partycji i tabeli nad nimi (`t` z wczytaną rodziną); sprawdzanie całego pliku.
pub fn check_family(t: &Table) -> std::result::Result<(), String> {
    if let Some(a) = t.above.first() {
        let lost = |own: &str, up: &str| format!("index \"{own}\" of partition \"{}\" belongs to missing index \"{up}\"", t.name);
        let own = t.indexes.iter().map(|ix| (&ix.name, &ix.parent)).chain([(&t.pk_name, &t.pk_parent)]);
        let mut seen = Vec::new();
        for (name, up) in own.filter_map(|(n, up)| Some((n, up.as_ref()?))) {
            if seen.contains(&up) || !a.indexes.iter().any(|ix| ix.0 == *up) {
                return Err(lost(name, up));
            }
            seen.push(up);
        }
    }
    for leaf in t.leaves.iter().flat_map(|l| &l.list) {
        if let Some((a, _)) = leaf.columns.iter().zip(&t.columns).find(|(a, b)| a.name != b.name) {
            return Err(format!("column \"{}\" of partition \"{}\" does not match table \"{}\"", a.name, leaf.name, t.name));
        }
    }
    Ok(())
}

/// Indeks partycji `leaf`, który należy do indeksu `name` tabeli nadrzędnej `top` (przez wszystkie poziomy).
pub fn matching_index(top: &Table, leaf: &Table, name: &str) -> Option<LeafIndex> {
    // droga w dół: nazwy indeksów na kolejnych poziomach między `top` a liściem
    let levels = leaf.above.iter().position(|a| a.id == top.id)?;
    let mut name = name.to_string();
    for a in leaf.above[..levels].iter().rev() {
        name = a.indexes.iter().find(|ix| ix.1.as_ref() == Some(&name))?.0.clone();
    }
    if leaf.pk_parent.as_deref() == Some(name.as_str()) {
        return Some(LeafIndex::Primary);
    }
    leaf.indexes.iter().position(|ix| ix.parent.as_deref() == Some(name.as_str())).map(LeafIndex::Index)
}

#[derive(Clone, Copy)]
pub enum LeafIndex {
    Primary,
    /// Numer na liście indeksów partycji.
    Index(usize),
}

// ---------------------------------------------------------------- skrót

/// Skrót wartości klucza podziału HASH, **taki sam jak w PostgreSQL**: `pg_dump` zapisuje dane każdej partycji osobno, więc przy innym
/// podziale zrzutu nie dałoby się wczytać. Dotyczy to liczb, tekstów, dat, `uuid`, `bytea` i `boolean` oraz tablic i typów złożonych z nich
/// zbudowanych; pozostałe typy mają skrót własny.
fn row_hash(keys: &[Key], values: &[Value]) -> u64 {
    const SEED: u64 = 0x7A5B_2236_7996_DCFD;
    let mut hash = 0u64;
    for (k, v) in keys.iter().zip(values).filter(|(_, v)| !v.is_null()) {
        let h = value_hash(v, &k.coll, SEED);
        hash ^= h.wrapping_add(0x49a0_f4dd_15e5_a8e3).wrapping_add(hash << 54).wrapping_add(hash >> 7);
    }
    hash
}

fn value_hash(v: &Value, coll: &Collation, seed: u64) -> u64 {
    let long = |n: i64| {
        let (low, high) = (n as u32, (n >> 32) as u32);
        hash_u32(low ^ if n >= 0 { high } else { !high }, seed)
    };
    let double = |d: f64| match d {
        0.0 => seed,
        d if d.is_nan() => hash_bytes(&f64::NAN.to_le_bytes(), seed),
        d => hash_bytes(&d.to_le_bytes(), seed),
    };
    match v {
        Value::Boolean(b) => hash_u32(u32::from(*b), seed),
        Value::SmallInt(n) => hash_u32(i32::from(*n) as u32, seed),
        Value::Integer(n) => hash_u32(*n as u32, seed),
        Value::Oid(n) => hash_u32(*n, seed),
        Value::Reg(r) => hash_u32(r.oid, seed),
        // nieskończoność to w obu bazach skrajna liczba
        Value::Date(n) if !super::datetime::is_finite_date(*n) => hash_u32(*n as u32, seed),
        Value::Timestamp(n) | Value::Timestamptz(n) if !super::datetime::is_finite(*n) => long(*n),
        // PostgreSQL liczy dni i chwile od 2000-01-01, a my od 1970-01-01
        Value::Date(n) => hash_u32(n.wrapping_sub(EPOCH_DAYS) as u32, seed),
        Value::BigInt(n) | Value::Time(n) => long(*n),
        Value::Timestamp(n) | Value::Timestamptz(n) => long(n.wrapping_sub(EPOCH_MICROS)),
        Value::Double(d) => double(*d),
        Value::Real(d) => double(f64::from(*d)),
        Value::Numeric(n) if n.is_special() => seed,
        Value::Numeric(n) => match n.base_10000() {
            Some((weight, digits)) => {
                let bytes: Vec<u8> = digits.iter().flat_map(|d| d.to_le_bytes()).collect();
                hash_bytes(&bytes, seed) ^ (i64::from(weight) as u64)
            }
            None => seed.wrapping_sub(1),
        },
        Value::Text(s) if coll.is_deterministic() => hash_bytes(s.as_bytes(), seed),
        Value::Char(s) if coll.is_deterministic() => hash_bytes(s.trim_end_matches(' ').as_bytes(), seed),
        Value::Bytea(b) => hash_bytes(b, seed),
        Value::Uuid(b) => hash_bytes(b, seed),
        // numer etykiety jest stały, a jej miejsce w kolejności nie
        Value::Enum(l) => hash_u32(l.label_id, seed),
        Value::Array(a) => a.elements().iter().fold(1, |h, v| joined(h, v, coll, seed)),
        Value::Record(r) => r.values().iter().enumerate().fold(0, |h, (i, v)| joined(h, v, &r.collation(i).unwrap_or_default(), seed)),
        v => {
            let mut key = Vec::new();
            push_key_collated(&mut key, v, coll);
            hash_bytes(&key, seed)
        }
    }
}

/// Skrót tablicy albo typu złożonego po dołożeniu kolejnej wartości.
fn joined(hash: u64, v: &Value, coll: &Collation, seed: u64) -> u64 {
    hash.wrapping_mul(31).wrapping_add(if v.is_null() { 0 } else { value_hash(v, coll, seed) })
}

const EPOCH_DAYS: i32 = 10_957;
const EPOCH_MICROS: i64 = EPOCH_DAYS as i64 * 86_400_000_000;

/// Skrót lookup3 Boba Jenkinsa (własność publiczna), w odmianie z ziarnem 64-bitowym i wynikiem z dwóch słów, której używa PostgreSQL.
struct Lookup3 {
    a: u32,
    b: u32,
    c: u32,
}

impl Lookup3 {
    fn new(len: usize, seed: u64) -> Lookup3 {
        let start = 0x9e37_79b9u32.wrapping_add(len as u32).wrapping_add(3_923_095);
        let mut h = Lookup3 { a: start, b: start, c: start };
        if seed != 0 {
            h.add((seed >> 32) as u32, seed as u32, 0);
            h.mix();
        }
        h
    }

    fn add(&mut self, a: u32, b: u32, c: u32) {
        (self.a, self.b, self.c) = (self.a.wrapping_add(a), self.b.wrapping_add(b), self.c.wrapping_add(c));
    }

    fn mix(&mut self) {
        let Lookup3 { a, b, c } = self;
        for (x, y, z) in [(4, 6, 8), (16, 19, 4)] {
            *a = a.wrapping_sub(*c) ^ c.rotate_left(x);
            *c = c.wrapping_add(*b);
            *b = b.wrapping_sub(*a) ^ a.rotate_left(y);
            *a = a.wrapping_add(*c);
            *c = c.wrapping_sub(*b) ^ b.rotate_left(z);
            *b = b.wrapping_add(*a);
        }
    }

    fn finish(mut self) -> u64 {
        let Lookup3 { a, b, c } = &mut self;
        *c = (*c ^ *b).wrapping_sub(b.rotate_left(14));
        *a = (*a ^ *c).wrapping_sub(c.rotate_left(11));
        *b = (*b ^ *a).wrapping_sub(a.rotate_left(25));
        *c = (*c ^ *b).wrapping_sub(b.rotate_left(16));
        *a = (*a ^ *c).wrapping_sub(c.rotate_left(4));
        *b = (*b ^ *a).wrapping_sub(a.rotate_left(14));
        *c = (*c ^ *b).wrapping_sub(b.rotate_left(24));
        u64::from(*b) << 32 | u64::from(*c)
    }
}

fn hash_u32(k: u32, seed: u64) -> u64 {
    let mut h = Lookup3::new(4, seed);
    h.add(k, 0, 0);
    h.finish()
}

fn hash_bytes(data: &[u8], seed: u64) -> u64 {
    let mut h = Lookup3::new(data.len(), seed);
    let word = |b: &[u8]| b.iter().rev().fold(0u32, |n, b| n << 8 | u32::from(*b));
    let (blocks, rest) = data.as_chunks::<12>();
    for b in blocks {
        h.add(word(&b[..4]), word(&b[4..8]), word(&b[8..]));
        h.mix();
    }
    let part = |from: usize| word(&rest[from.min(rest.len())..(from + 4).min(rest.len())]);
    // najmłodszy bajt trzeciego słowa jest zajęty przez długość
    h.add(part(0), part(4), part(8) << 8);
    h.finish()
}
