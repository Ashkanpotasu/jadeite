//! Operatory użytkownika (0.14.0, 26f3): `CREATE OPERATOR`, wybór operatora dla podanych typów i ich zapis w katalogu.
//!
//! Operator to tylko inna nazwa funkcji, więc użyty w wyrażeniu od razu zamienia się w jej wywołanie (albo w działanie wbudowane, gdy funkcja
//! jest wbudowana). Dzięki temu wykonanie, indeksy i `EXPLAIN` nic o operatorach nie wiedzą.
//!
//! W zapisanych tekstach (CHECK, DEFAULT, indeksy, widoki, polityki) operator bez schematu jest **zawsze** wbudowany, a operator użytkownika ma postać
//! `OPERATOR(schemat.znak)`: dopisują ją `names::anchor` i `view::normalize`. Inaczej nowy operator zmieniałby znaczenie wyrażeń, które już są.
//!
//! Komutator i zaprzeczenie są zapisane nazwą, bo typy wynikają z typów operatora. Nazwa, pod którą nic nie ma, znaczy to samo co
//! w PostgreSQL operator „shell”: czeka na `CREATE OPERATOR`.
//!
//! ```text
//! klucz [18] schemat 00 znak 00 typy → [wersja u8 = 1][flagi u8: 1 dwuargumentowy, 2 HASHES, 4 MERGES, 8 komutator, 16 zaprzeczenie, 32 RESTRICT, 64 JOIN]
//!   [typ lewej strony, gdy flaga 1][typ prawej][typ wyniku][schemat i nazwa funkcji][schemat i znak komutatora][schemat i znak zaprzeczenia]
//!   [nazwa RESTRICT][nazwa JOIN][komentarz][oid u32 LE]
//! ```

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ops::Bound as Limit;

use super::ast::{BinOp, CreateOperator, Expr, FunctionRef, Name, ObjectName, OperatorOptions};
use super::catalog::{self, Comment, put_str};
use super::codec::Reader;
use super::exec::{Env, set_detail};
use super::expr::{Binder, Bound, Lookup, Session, Ty, Typed, binary, coerce, comparable};
use super::pg::operators::{self as builtin, Builtin};
use super::privileges::{self, Object};
use super::roles::acting;
use super::ast::ReturnType;
use super::routine::{self, Function};
use super::types::{DataType, Value};
use super::collation::Derivation;
use super::{arrayfn, ddl, geofn, pg, temp};
use crate::btree::{BTree, Iter, Root, Source, prefix_end};
use crate::error::{Error, Result, no_match, sql_err, sql_err_at};
use crate::pager::{PageRead, PageWrite, WriteView};
use crate::sync::Arc;

pub const OPERATOR_TAG: u8 = 18;
const VERSION: u8 = 1;
const BINARY: u8 = 1;
const HASHES: u8 = 2;
const MERGES: u8 = 4;
const COMMUTATOR: u8 = 8;
const NEGATOR: u8 = 16;
const RESTRICT: u8 = 32;
const JOIN: u8 = 64;

/// Schemat i nazwa.
pub type Named = (String, String);

#[derive(Debug, Clone, PartialEq)]
pub struct Operator {
    pub schema: String,
    /// Znak, np. `===`.
    pub name: String,
    /// `None` = operator przedrostkowy.
    pub left: Option<DataType>,
    pub right: DataType,
    pub returns: DataType,
    /// Funkcja o dokładnie tych typach argumentów; schemat `pg_catalog` = wbudowana.
    pub function: Named,
    pub commutator: Option<Named>,
    pub negator: Option<Named>,
    /// Funkcje szacujące z PostgreSQL: tylko je pamiętamy.
    pub restrict: Option<String>,
    pub join: Option<String>,
    pub hashes: bool,
    pub merges: bool,
    pub comment: Comment,
    pub oid: u32,
}

impl Operator {
    pub fn types(&self) -> Vec<DataType> {
        self.left.into_iter().chain([self.right]).collect()
    }

    pub fn key(&self) -> Vec<u8> {
        key(&self.schema, &self.name, &self.types())
    }

    fn named(&self) -> Named {
        (self.schema.clone(), self.name.clone())
    }

    /// Nazwa do wstawienia w zapisany tekst.
    pub fn qualified(&self) -> String {
        reference(&self.schema, &self.name)
    }

    /// Jak w komunikatach PostgreSQL: `===(integer,integer)`, przedrostkowy `@#@(NONE,bigint)`.
    pub fn signature(&self) -> String {
        let left = self.left.map_or("NONE".into(), super::enum_type::display_type_name);
        let schema = if self.schema == catalog::DEFAULT_SCHEMA { String::new() } else { format!("{}.", super::parser::quote_ident(&self.schema)) };
        format!("{schema}{}({left},{})", self.name, super::enum_type::display_type_name(self.right))
    }

    /// Funkcja użytkownika, którą woła ten operator?
    pub fn calls(&self, f: &Function) -> bool {
        self.function.0 == f.schema && self.function.1 == f.name() && f.types().eq(self.types())
    }

    /// Typy argumentów komutatora (odwrócone) albo zaprzeczenia.
    fn other_types(&self, link: Link) -> Vec<DataType> {
        let mut t = self.types();
        if link == Link::Commutator {
            t.reverse();
        }
        t
    }

    pub fn link(&self, link: Link) -> &Option<Named> {
        if link == Link::Commutator { &self.commutator } else { &self.negator }
    }

    /// Dokąd prowadzi połączenie: nazwa i typy argumentów.
    pub fn target(&self, link: Link) -> Option<(Named, Vec<DataType>)> {
        self.link(link).clone().map(|n| (n, self.other_types(link)))
    }

    fn link_mut(&mut self, link: Link) -> &mut Option<Named> {
        if link == Link::Commutator { &mut self.commutator } else { &mut self.negator }
    }

    /// Czy to połączenie z operatorem, którego jeszcze nie było, gdy powstał ten?
    pub fn awaits(&self, other: &Operator) -> bool {
        LINKS.iter().any(|l| self.points_at(*l, other))
    }

    /// Czy `other` jest operatorem, na który wskazuje to połączenie?
    pub(super) fn points_at(&self, link: Link, other: &Operator) -> bool {
        self.link(link).as_ref().is_some_and(|n| n.0 == other.schema && n.1 == other.name) && self.other_types(link) == other.types()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Link {
    Commutator,
    Negator,
}

pub(super) const LINKS: [Link; 2] = [Link::Commutator, Link::Negator];

impl Link {
    fn word(self) -> &'static str {
        if self == Link::Commutator { "commutator" } else { "negator" }
    }
}

/// `OPERATOR(schemat.znak)`.
pub fn reference(schema: &str, symbol: &str) -> String {
    format!("OPERATOR({}.{symbol})", super::parser::quote_ident(schema))
}

/// `integer === integer` albo `### integer`, jak w komunikatach PostgreSQL.
fn shown(name: &str, types: &[String]) -> String {
    match types {
        [r] => format!("{name} {r}"),
        [l, r] => format!("{l} {name} {r}"),
        _ => name.into(),
    }
}

fn shown_name(schema: Option<&Name>, symbol: &str) -> String {
    schema.map_or_else(|| symbol.into(), |s| format!("{}.{symbol}", s.text))
}

// ---------------------------------------------------------------- katalog

pub fn key(schema: &str, symbol: &str, types: &[DataType]) -> Vec<u8> {
    let mut k = catalog::obj_key(OPERATOR_TAG, schema, symbol);
    k.push(0);
    types.iter().for_each(|t| catalog::put_type(&mut k, *t));
    k
}

fn encode(o: &Operator, oid: u32) -> Vec<u8> {
    let mut flags = 0;
    for (set, bit) in [
        (o.left.is_some(), BINARY),
        (o.hashes, HASHES),
        (o.merges, MERGES),
        (o.commutator.is_some(), COMMUTATOR),
        (o.negator.is_some(), NEGATOR),
        (o.restrict.is_some(), RESTRICT),
        (o.join.is_some(), JOIN),
    ] {
        flags |= if set { bit } else { 0 };
    }
    let mut out = vec![VERSION, flags];
    o.types().into_iter().chain([o.returns]).for_each(|t| catalog::put_type(&mut out, t));
    for (schema, name) in [Some(&o.function), o.commutator.as_ref(), o.negator.as_ref()].into_iter().flatten() {
        put_str(&mut out, schema);
        put_str(&mut out, name);
    }
    o.restrict.iter().chain(&o.join).for_each(|n| put_str(&mut out, n));
    catalog::put_comment(&mut out, &o.comment);
    out.extend_from_slice(&oid.to_le_bytes());
    out
}

pub(super) fn decode(k: &[u8], data: &[u8]) -> Result<Operator> {
    let corrupt = || Error::Corruption("malformed catalog entry of an operator".into());
    let (schema, rest) = catalog::parts_of_key(k).map_err(|_| corrupt())?;
    let end = rest.iter().position(|b| *b == 0).ok_or_else(corrupt)?;
    let symbol = std::str::from_utf8(&rest[..end]).map_err(|_| corrupt())?;
    let mut r = Reader(data);
    let (version, flags) = (r.u8()?, r.u8()?);
    if version != VERSION || flags > 127 {
        return Err(corrupt());
    }
    let ty = |r: &mut Reader| catalog::read_type(r).ok_or_else(corrupt);
    let left = if flags & BINARY != 0 { Some(ty(&mut r)?) } else { None };
    let (right, returns) = (ty(&mut r)?, ty(&mut r)?);
    let named = |r: &mut Reader| -> Result<Named> {
        let n = (r.string()?, r.string()?);
        if n.0.is_empty() || n.1.is_empty() { Err(corrupt()) } else { Ok(n) }
    };
    let function = named(&mut r)?;
    let commutator = if flags & COMMUTATOR != 0 { Some(named(&mut r)?) } else { None };
    let negator = if flags & NEGATOR != 0 { Some(named(&mut r)?) } else { None };
    let restrict = if flags & RESTRICT != 0 { Some(r.string()?) } else { None };
    let join = if flags & JOIN != 0 { Some(r.string()?) } else { None };
    let comment = catalog::read_comment(&mut r)?;
    let oid = catalog::read_oid(&mut r, &corrupt)?;
    let o = Operator {
        schema: schema.into(), name: symbol.into(), left, right, returns, function, commutator, negator, restrict, join,
        hashes: flags & HASHES != 0, merges: flags & MERGES != 0, comment, oid,
    };
    let signs = [Some(&o.name), o.commutator.as_ref().map(|n| &n.1), o.negator.as_ref().map(|n| &n.1)];
    let valid = signs.into_iter().flatten().all(|s| super::lexer::is_operator(s));
    if !r.0.is_empty() || schema.is_empty() || !valid || left.is_none() && (o.commutator.is_some() || o.hashes || o.merges) || o.key() != k {
        return Err(corrupt());
    }
    Ok(o)
}

/// Wszystkie operatory, w kolejności schematów i znaków.
pub fn load(p: &mut dyn PageRead) -> Result<Vec<Operator>> {
    let prefix = &[OPERATOR_TAG];
    let mut it = Iter::new(Source::Borrowed(p), Root::Catalog, Limit::Included(prefix), Limit::Unbounded);
    it.set_end(prefix_end(prefix));
    it.map(|entry| {
        let (k, v) = entry?;
        if k.first() != Some(&OPERATOR_TAG) {
            return Err(Error::Corruption("malformed catalog entry of an operator".into()));
        }
        decode(&k, &v)
    })
    .collect()
}

pub fn save<P: PageWrite>(p: &mut P, o: &Operator) -> Result<()> {
    let oid = catalog::assigned(p, o.oid)?;
    BTree::new(&mut *p, Root::Catalog).insert(&o.key(), &encode(o, oid))?;
    p.header_mut().schema_version += 1;
    Ok(())
}

fn delete<P: PageWrite>(p: &mut P, o: &Operator) -> Result<()> {
    BTree::new(&mut *p, Root::Catalog).delete(&o.key())?;
    p.header_mut().schema_version += 1;
    Ok(())
}

/// Wczytane operatory jednej wersji schematu.
#[derive(Debug)]
pub struct Operators(Vec<Arc<Operator>>);

impl Operators {
    /// `None` = baza nie ma żadnego (zwykły przypadek).
    pub fn new(list: Vec<Operator>) -> Option<Arc<Operators>> {
        (!list.is_empty()).then(|| Arc::new(Operators(list.into_iter().map(Arc::new).collect())))
    }

    pub fn has(&self, symbol: &str) -> bool {
        self.0.iter().any(|o| o.name == symbol)
    }

    fn find<'a>(&'a self, schema: &'a str, symbol: &'a str, args: usize) -> impl Iterator<Item = &'a Arc<Operator>> {
        self.0.iter().filter(move |o| o.name == symbol && o.schema == schema && usize::from(o.left.is_some()) + 1 == args)
    }
}

/// Zgodność operatorów z typami i funkcjami w pliku (dla `check_integrity`).
pub fn check(p: &mut dyn PageRead) -> Result<()> {
    let list = load(p)?;
    if list.is_empty() {
        return Ok(());
    }
    let types = catalog::load_all_types(p)?;
    let functions = catalog::load_all_functions(p)?;
    for o in &list {
        for t in o.types().into_iter().chain([o.returns]) {
            types.check_reference(t, &|what| format!("operator {} references {what}", o.signature()))?;
        }
        let bad = |what: &str| Err(Error::Corruption(format!("operator {} {what}", o.signature())));
        if o.function.0 != pg::PG_CATALOG {
            match functions.iter().find(|f| o.calls(f)) {
                None => return bad("uses a missing function"),
                Some(f) if returned(f) != Some(o.returns) => return bad("does not match the result of its function"),
                Some(_) => {}
            }
        }
        // połączenia są wzajemne: drugi operator, jeśli jest, wskazuje na ten
        for link in LINKS {
            if let Some(other) = list.iter().find(|x| o.points_at(link, x))
                && !other.points_at(link, o)
            {
                return bad(&format!("has a one-sided {}", link.word()));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- wybór operatora

thread_local! {
    /// Ścieżka sesji, gdy instrukcja zapisuje wyrażenie ze zwykłym znakiem (`+`), który ma też operator użytkownika ([`remember_path`]).
    static FRESH: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    static IS_FRESH: Cell<bool> = const { Cell::new(false) };
    /// Klucze operatorów użytych w wiązaniu, gdy ktoś o nie pyta ([`traced`]).
    static TRACE: RefCell<Option<HashSet<Vec<u8>>>> = const { RefCell::new(None) };
}

/// Wyrażenie z tej instrukcji trafi do katalogu, a ma w sobie `symbol`, który ma też operator użytkownika. Jeśli to on pasuje do typów, wiązanie
/// zgłosi błąd: z samego znaku później nikt by już nie wiedział, że nie chodziło o operator wbudowany.
pub fn remember_path(path: &[String]) {
    FRESH.replace(Some(path.to_vec()));
    IS_FRESH.set(true);
}

/// Koniec instrukcji.
pub fn forget_path() {
    if IS_FRESH.replace(false) {
        FRESH.replace(None);
    }
}

/// Wykonuje `f` i oddaje klucze operatorów, które przy tym związano (bez tych z warunków domen).
pub fn traced<T>(f: impl FnOnce() -> T) -> (T, HashSet<Vec<u8>>) {
    let before = TRACE.replace(Some(HashSet::new()));
    let out = f();
    (out, TRACE.replace(before).unwrap_or_default())
}

/// Zgłasza użycie obiektu o tym kluczu, gdy ktoś o to pyta ([`traced`]). Korzystają z tego też konfiguracje i słowniki pełnego tekstu.
pub fn trace(key: impl FnOnce() -> Vec<u8>) {
    TRACE.with_borrow_mut(|t| {
        if let Some(t) = t {
            t.insert(key());
        }
    });
}

/// Czy ktoś pyta o użyte obiekty ([`traced`])?
pub fn is_traced() -> bool {
    TRACE.with_borrow(Option::is_some)
}

/// Wykonuje `f` bez zbierania: warunek domeny to nie jest część wyrażenia, które na nią rzutuje.
pub fn untraced<T>(f: impl FnOnce() -> T) -> T {
    let before = TRACE.replace(None);
    let out = f();
    TRACE.replace(before);
    out
}

/// Znaczy, że operatory bez schematu w wiązanym tekście są wbudowane.
pub struct Plain<'a>(&'a dyn Lookup);

impl<'a> Plain<'a> {
    #[must_use]
    pub fn new(lookup: &'a dyn Lookup) -> Plain<'a> {
        lookup.plain_operators(1);
        Plain(lookup)
    }
}

impl Drop for Plain<'_> {
    fn drop(&mut self) {
        self.0.plain_operators(-1);
    }
}

/// Typy, dla których operator pasuje dokładnie: literał bez typu bierze typ drugiej strony, a przy domenie także jej typ bazowy.
fn exact(args: &[Typed]) -> Vec<Vec<DataType>> {
    let known = |a: &Typed| if let Ty::Is(t) = a.1 { Some(t.general()) } else { None };
    match args {
        [a] => known(a).map(|t| vec![t]).into_iter().collect(),
        [a, b] => match (known(a), known(b)) {
            (Some(a), Some(b)) => vec![vec![a, b]],
            (Some(t), None) | (None, Some(t)) => {
                let base = t.unwrap_domain().general();
                if base == t { vec![vec![t, t]] } else { vec![vec![t, t], vec![base, base]] }
            }
            (None, None) => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// Wybiera jak PostgreSQL (`oper()`): najpierw dokładne typy (wbudowany przed operatorem użytkownika), potem najlepiej pasujący. `None` = wbudowany
/// albo żaden. `builtin` = czy wbudowane wchodzą w grę.
fn choose(user: Vec<Arc<Operator>>, builtin: bool, symbol: &str, args: &[Typed]) -> Result<Option<Arc<Operator>>> {
    let rows = || builtin::list().iter().filter(|b| builtin && b.symbol == symbol).filter_map(|b| b.types.as_deref()).filter(|t| t.len() == args.len());
    for want in exact(args) {
        if rows().any(|t| t == want) {
            return Ok(None);
        }
        if let Some(o) = user.iter().find(|o| o.types() == want) {
            return Ok(Some(o.clone()));
        }
    }
    // operatorów pgvector nie ma na liście z PostgreSQL
    let vector = |a: &Typed| matches!(a.1, Ty::Is(DataType::Vector(_) | DataType::HalfVec(_) | DataType::SparseVec(_)));
    if builtin && BinOp::of(symbol).is_some() && args.iter().any(vector) {
        return Ok(None);
    }
    let mut left: Vec<(Option<Arc<Operator>>, Vec<DataType>)> = rows().map(|t| (None, t.to_vec())).collect();
    for o in user {
        let types = o.types();
        if !left.iter().any(|l| l.1 == types) {
            left.push((Some(o), types));
        }
    }
    left.retain(|l| routine::fits(&l.1, args));
    if left.iter().all(|l| l.0.is_none()) {
        return Ok(None);
    }
    routine::narrow(&mut left, |l| l.1.as_slice(), args);
    if left.len() > 1 && left.iter().any(|l| l.0.is_some()) {
        let types: Vec<_> = args.iter().map(|a| a.1.name().into_owned()).collect();
        return Err(sql_err("42725", format!("operator is not unique: {}", shown(symbol, &types)))
            .with_hint("Could not choose a best candidate operator. You might need to add explicit type casts."));
    }
    Ok(left.pop().and_then(|l| l.0))
}

/// Znak operatora przedrostkowego, który parser zapisuje jako wywołanie funkcji o tej nazwie.
pub fn prefix_sign(function: &str) -> Option<&'static str> {
    match function {
        "~" => Some("~"),
        "|/" => Some("|/"),
        "||/" => Some("||/"),
        "tsquery_not" => Some("!!"),
        _ => None,
    }
}

impl Binder<'_> {
    /// [`comparable`] w miejscu, w którym operator wynika ze składni.
    pub fn comparable(&self, symbol: &str, l: Typed, r: Typed) -> Result<(Typed, Typed)> {
        self.only_standard(symbol, &l, &r)?;
        comparable(symbol, l, r)
    }

    /// `x OPERATOR(schemat.znak) y`.
    #[inline(never)]
    pub fn named_operator(&self, name: &ObjectName, left: Option<&Expr>, right: &Expr, pos: usize) -> Result<Typed> {
        let mut args = Vec::with_capacity(2);
        for e in left.into_iter().chain([right]) {
            args.push(self.bind(e)?);
        }
        self.operate(name.schema.as_ref(), &name.name.text, args, pos).map_err(|e| e.or_at(pos))
    }

    /// Operator z `x op ANY/ALL`, jeśli jest zwykłym wbudowanym ([`BinOp`]); `None` = operator użytkownika albo nieznany.
    pub fn standard_operator(&self, op: BinOp, named: Option<&ObjectName>, l: &Typed, r: &Typed) -> Result<Option<BinOp>> {
        let symbol = named.map_or(op.symbol(), |n| &n.name.text);
        let schema = named.and_then(|n| n.schema.as_ref());
        if named.is_none() && !self.overloaded(symbol)? {
            return Ok(Some(op));
        }
        if self.user_operator(schema, symbol, &[l.clone(), r.clone()])?.is_some() {
            return Ok(None);
        }
        Ok(if schema.is_none_or(|s| s.text == pg::PG_CATALOG) { BinOp::of(symbol) } else { None })
    }

    /// Działanie wybrane przez [`Binder::standard_operator`], do zastosowania na parze wartości.
    pub fn operation<'x>(&'x self, standard: Option<BinOp>, named: Option<&'x ObjectName>, op: BinOp, pos: usize) -> impl Fn(Typed, Typed) -> Result<Typed> + 'x {
        move |l, r| match standard {
            Some(op) => binary(op, l, r),
            None => self.operate(named.and_then(|n| n.schema.as_ref()), named.map_or(op.symbol(), |n| &n.name.text), vec![l, r], pos),
        }
    }

    /// `x op ANY/ALL (tablica)`.
    #[inline(never)]
    pub fn quantified_array(&self, (op, named): (BinOp, Option<&ObjectName>), all: bool, left: Typed, right: Typed, pos: usize) -> Result<Typed> {
        let elem = (Bound::Column(1), if let Ty::Is(t) = right.1 { Ty::Is(t.element().unwrap_or(t)) } else { Ty::Unknown }, right.2.clone());
        let standard = self.standard_operator(op, named, &left, &elem)?;
        // literał bez typu jest tablicą wartości, których spodziewa się operator
        let right = match right.1 {
            Ty::Unknown if standard.is_none() => {
                let (schema, symbol) = (named.and_then(|n| n.schema.as_ref()), named.map_or(op.symbol(), |n| &n.name.text));
                match self.user_operator(schema, symbol, &[left.clone(), elem])? {
                    Some(o) => coerce(right, o.right.array_of())?,
                    None => right,
                }
            }
            _ => right,
        };
        arrayfn::quantify(standard, &self.operation(standard, named, op, pos), all, left, right)
    }

    /// Czy ten znak może tu znaczyć operator użytkownika? Zwykle od razu nie, bo baza nie ma żadnego.
    pub fn overloaded(&self, symbol: &str) -> Result<bool> {
        Ok(match self.session {
            Some(s) => s.operators()?.is_some_and(|o| o.has(symbol)),
            None => false,
        })
    }

    /// Operator użytkownika dla tych argumentów; `None` = wbudowany albo żaden.
    #[inline(never)]
    pub fn user_operator(&self, schema: Option<&Name>, symbol: &str, args: &[Typed]) -> Result<Option<Arc<Operator>>> {
        let Some(session) = self.session else { return Ok(None) };
        if let Some(s) = schema {
            if s.text == pg::PG_CATALOG {
                return Ok(None);
            }
            let real = session.enter(s)?;
            let Some(all) = session.operators()? else { return Ok(None) };
            return choose(all.find(&real, symbol, args.len()).cloned().collect(), false, symbol, args);
        }
        let Some(all) = session.operators()? else { return Ok(None) };
        let plain = session.plain_operators(0);
        let path = match plain {
            true if !IS_FRESH.get() => return Ok(None),
            true => FRESH.with_borrow(|p| p.clone().unwrap_or_default()),
            false => session.schemas(),
        };
        let mut found: Vec<Arc<Operator>> = Vec::new();
        for s in path.iter().filter(|s| !temp::skipped(s)) {
            for o in all.find(s, symbol, args.len()) {
                if session.usable(s)? && !found.iter().any(|f| f.types() == o.types()) {
                    found.push(o.clone());
                }
            }
        }
        let found = choose(found, true, symbol, args)?;
        match &found {
            Some(o) if plain => Err(sql_err("0A000", format!("operator {} must be written with its schema in a stored expression", o.signature()))
                .with_hint(format!("Write {} instead of {symbol}.", o.qualified()))),
            _ => Ok(found),
        }
    }

    /// Miejsce, w którym znak wynika ze składni (`IN`, `BETWEEN`, `USING`): operatora użytkownika tu nie wołamy, a użycie wbudowanego dałoby
    /// inny wynik niż w PostgreSQL.
    pub fn only_standard(&self, symbol: &str, l: &Typed, r: &Typed) -> Result<()> {
        if !self.overloaded(symbol)? {
            return Ok(());
        }
        match self.user_operator(None, symbol, &[l.clone(), r.clone()])? {
            Some(o) => Err(sql_err("0A000", format!("operator {} is supported only when it is written explicitly", o.signature()))
                .with_hint(format!("Compare the values with {} instead.", o.qualified()))),
            None => Ok(()),
        }
    }

    /// Działanie na związanych już argumentach (jeden = operator przedrostkowy).
    #[inline(never)]
    pub fn operate(&self, schema: Option<&Name>, symbol: &str, args: Vec<Typed>, pos: usize) -> Result<Typed> {
        if let Some(o) = self.user_operator(schema, symbol, &args)? {
            if let Some(r) = self.session.and_then(|s| s.recorder()) {
                r.operator(&o, pos);
            }
            return self.apply(&o, args);
        }
        let types: Vec<_> = args.iter().map(|a| a.1.name().into_owned()).collect();
        let missing = || no_match(format!("operator does not exist: {}", shown(&shown_name(schema, symbol), &types)));
        let vector = |a: &Typed| matches!(a.1, Ty::Is(DataType::Vector(_) | DataType::HalfVec(_) | DataType::SparseVec(_) | DataType::Bit(_) | DataType::VarBit(_)));
        // rozszerzenie `vector` ma swoje operatory zwykle w `public`, a u nas są wbudowane
        let ours = schema.is_none_or(|s| s.text == pg::PG_CATALOG || s.text == catalog::DEFAULT_SCHEMA && args.iter().any(vector));
        if !ours {
            return Err(missing());
        }
        self.standard(symbol, args, pos)?.ok_or_else(|| match builtin::list().iter().any(|b| b.symbol == symbol && b.args() == types.len()) {
            true if BinOp::of(symbol).is_none() => sql_err("0A000", format!("operator {symbol} is not supported")),
            _ => missing(),
        })
    }

    /// Operator wbudowany; `None` = takiego znaku nie mamy.
    fn standard(&self, symbol: &str, mut args: Vec<Typed>, pos: usize) -> Result<Option<Typed>> {
        if args.len() == 2 {
            let Some(op) = BinOp::of(symbol) else {
                return if geofn::is_symbol(symbol, 2) { geofn::bind(symbol, args).map(Some) } else { Ok(None) };
            };
            let r = args.remove(1);
            return binary(op, args.remove(0), r).map(Some);
        }
        let function = match symbol {
            "-" | "+" => {
                let (e, t) = super::expr::sign_of(args.remove(0), symbol, pos)?;
                let e = if symbol == "-" { Bound::Neg(t, Box::new(e)) } else { e };
                return Ok(Some((e, Ty::Is(t), Derivation::None)));
            }
            "~" | "|/" | "||/" => symbol,
            "!!" => "tsquery_not",
            "@" => "abs",
            _ if geofn::is_symbol(symbol, 1) => return geofn::bind(symbol, args).map(Some),
            _ => return Ok(None),
        };
        self.call_with(None, function, args, false, pos).map(Some)
    }

    /// Wywołanie funkcji operatora `o`.
    fn apply(&self, o: &Operator, args: Vec<Typed>) -> Result<Typed> {
        trace(|| o.key());
        if self.only_builtin {
            return Err(sql_err("0A000", "generation expression uses user-defined function")
                .with_detail("Virtual generated columns that make use of user-defined functions are not yet supported."));
        }
        if o.function.0 == pg::PG_CATALOG {
            return self.builtin_function(&o.function.1, &o.types(), args);
        }
        let missing = || sql_err("XX000", format!("operator {} uses a missing function", o.signature()));
        let session = self.session.ok_or_else(missing)?;
        // schemat funkcji wybrał twórca operatora, więc o prawo do niego nikogo nie pytamy; o samą funkcję tak
        let list = {
            let _guard = privileges::trusted();
            session.functions(Some(&o.function.0), &o.function.1)?
        };
        let f = list.iter().find(|f| o.calls(f)).ok_or_else(missing)?;
        privileges::check_execute(session, f)?;
        if f.body == super::extension::hstore::POPULATE_ID {
            self.uses(f, 0);
            return self.populate_hstore(args, "#=");
        }
        let variadic = f.params.iter().any(|p| p.mode == super::ast::ArgMode::Variadic);
        let call = routine::CallArgs { args, names: Vec::new(), variadic };
        let chosen = routine::choose(f.name(), std::slice::from_ref(f), &call)?;
        let bind = || {
            self.uses(f, 0);
            chosen.bind(self, call.args)
        };
        // miejsce wywołania w tekście to operator, nie nazwa funkcji
        let (f, args) = match session.recorder() {
            Some(r) => r.check(bind),
            None => bind(),
        }?;
        Ok(routine::value(f, args))
    }

    /// Wbudowana funkcja z PostgreSQL podana nazwą, np. `int4eq`. Te, które stoją za operatorami, zwykle nie dają się u nas zawołać, więc idą
    /// przez sam operator.
    fn builtin_function(&self, name: &str, types: &[DataType], args: Vec<Typed>) -> Result<Typed> {
        let args = args.into_iter().zip(types).map(|(a, t)| {
            let d = if a.1 == Ty::Unknown { Derivation::for_ty(Ty::Is(*t)) } else { a.2.clone().fit(*t) };
            Ok((routine::to_parameter(self, a, *t)?, Ty::Is(*t), d))
        });
        let args = args.collect::<Result<Vec<_>>>()?;
        if let Some(b) = builtin::list().iter().find(|b| b.function == name && b.types.as_deref() == Some(types))
            && let Some(e) = self.standard(b.symbol, args.clone(), 0)?
        {
            return Ok(e);
        }
        self.call_with(None, name, args, false, 0)
    }
}

// ---------------------------------------------------------------- CREATE, ALTER, DROP

/// Operator z instrukcji.
enum Place {
    Builtin(&'static Builtin),
    User(Box<Operator>),
}

/// Typ, którego funkcja może użyć jako operator; `None` = `void` i podobne.
pub(super) fn returned(f: &Function) -> Option<DataType> {
    match f.return_type {
        ReturnType::Value(t) => Some(t),
        ReturnType::Record => Some(f.row_shape().data_type()).filter(|t| matches!(t, DataType::Composite(_))),
        _ => None,
    }
}

fn type_names(types: &[DataType]) -> Vec<String> {
    types.iter().map(|t| super::enum_type::display_type_name(*t)).collect()
}

/// Operator o dokładnie tych typach: wbudowany albo pierwszy ze ścieżki.
fn locate(w: &mut WriteView, env: Env, name: &ObjectName, types: &[DataType]) -> Result<Option<Place>> {
    let symbol = &name.name.text;
    if name.schema_str().is_none_or(|s| s == pg::PG_CATALOG)
        && let Some(b) = builtin::list().iter().find(|b| b.symbol == *symbol && b.types.as_deref() == Some(types))
    {
        return Ok(Some(Place::Builtin(b)));
    }
    let session = Session::new(&mut *w, &env.shared.objects, true, false).with_search_path(env.search_path());
    let path = match &name.schema {
        Some(s) if s.text == pg::PG_CATALOG => return Ok(None),
        Some(s) => vec![session.enter(s)?],
        None => session.schemas(),
    };
    let Some(all) = session.operators()? else { return Ok(None) };
    for s in path.iter().filter(|s| !temp::skipped(s)) {
        if let Some(o) = all.find(s, symbol, types.len()).find(|o| o.types() == types)
            && (name.schema.is_some() || session.usable(s)?)
        {
            return Ok(Some(Place::User(Box::new((**o).clone()))));
        }
    }
    Ok(None)
}

fn target_types(w: &mut WriteView, env: Env, target: &FunctionRef) -> Result<Vec<DataType>> {
    target.args.iter().flatten().map(|t| Ok(routine::resolve_type_name_in(w, env, t)?.general())).collect()
}

fn missing(name: &ObjectName, types: &[DataType]) -> Error {
    let e = no_match(format!("operator does not exist: {}", shown(&shown_name(name.schema.as_ref(), &name.name.text), &type_names(types))));
    e.or_at(name.pos())
}

/// Operator użytkownika z `ALTER`, `DROP` albo `COMMENT ON`; `Ok(None)` = nie ma go.
pub fn resolve(w: &mut WriteView, env: Env, target: &FunctionRef) -> Result<Option<Operator>> {
    let types = target_types(w, env, target)?;
    match locate(w, env, &target.name, &types)? {
        Some(Place::User(o)) => Ok(Some(*o)),
        Some(Place::Builtin(b)) => {
            let shown = format!("{}({})", b.symbol, type_names(&types).join(","));
            Err(sql_err_at("0A000", format!("cannot change built-in operator {shown}"), target.name.pos()))
        }
        None => Ok(None),
    }
}

/// To samo, ale brak operatora jest błędem.
pub fn required(w: &mut WriteView, env: Env, target: &FunctionRef) -> Result<Operator> {
    match resolve(w, env, target)? {
        Some(o) => Ok(o),
        None => {
            let types = target_types(w, env, target)?;
            Err(missing(&target.name, &types))
        }
    }
}

/// Funkcja operatora: jej nazwa i typ wyniku.
fn find_function(w: &mut WriteView, env: Env, name: &ObjectName, types: &[DataType]) -> Result<(Named, DataType)> {
    let text = &name.name.text;
    let missing = || {
        let full = shown_name(name.schema.as_ref(), text);
        no_match(format!("function {full}({}) does not exist", type_names(types).join(", "))).or_at(name.pos())
    };
    if name.schema_str().is_none_or(|s| s == pg::PG_CATALOG) {
        let names: Vec<_> = types.iter().map(|t| t.udt_name()).collect();
        let vector = types.iter().any(|t| matches!(t, DataType::Vector(_) | DataType::HalfVec(_) | DataType::SparseVec(_)));
        let known = pg::builtin_function(text, &names).is_some()
            || builtin::list().iter().any(|b| b.function == text && b.types.as_deref() == Some(types))
            || vector && routine::is_builtin(text);
        if known {
            let now = std::cell::OnceCell::new();
            let session = Session::new(&mut *w, &env.shared.objects, true, false).with_search_path(env.search_path());
            let args = types.iter().map(|t| (Bound::Const(Value::Null), Ty::Is(*t), Derivation::for_ty(Ty::Is(*t)))).collect();
            return match Binder::plain(&[], &now, Some(&session)).builtin_function(text, types, args) {
                Ok((_, Ty::Is(t), _)) => Ok(((pg::PG_CATALOG.into(), text.clone()), t.general())),
                _ => Err(sql_err_at("0A000", format!("function {text}({}) is not supported", type_names(types).join(", ")), name.pos())),
            };
        }
    }
    let list = env.shared.objects.resolve_functions(&mut *w, true, env.search_path(), name.schema_str(), text)?;
    let f = list.iter().find(|f| f.types().eq(types.iter().copied()) && !f.is_procedure() && !f.is_aggregate()).ok_or_else(missing)?;
    {
        let session = Session::new(&mut *w, &env.shared.objects, true, false).with_search_path(env.search_path());
        privileges::check_execute(&session, f)?;
    }
    match returned(f) {
        Some(t) if !f.set => Ok(((f.schema.clone(), f.name().into()), t.general())),
        _ => Err(sql_err_at("0A000", format!("function {} cannot be used in an operator because of its result type", f.display_signature()), name.pos())),
    }
}

/// Funkcja szacująca z PostgreSQL. U nas niczego nie liczy, więc wystarczy, że istnieje taka nazwa.
fn estimator(name: &ObjectName, join: bool) -> Result<String> {
    let text = &name.name.text;
    let known = builtin::list().iter().any(|b| if join { b.join == text } else { b.restrict == text });
    if known && name.schema_str().is_none_or(|s| s == pg::PG_CATALOG) {
        return Ok(text.clone());
    }
    let args = if join { "internal, oid, internal, smallint, internal" } else { "internal, oid, internal, integer" };
    Err(no_match(format!("function {}({args}) does not exist", shown_name(name.schema.as_ref(), text))).or_at(name.pos()))
}

/// Które cechy mają sens przy tych typach (`OperatorValidateParams` w PostgreSQL).
fn validate(left: Option<DataType>, returns: DataType, [commutator, negator, restrict, join, merges, hashes]: [bool; 6]) -> Result<()> {
    let refused = |what: &str| Err(sql_err("42P13", what));
    if left.is_none() {
        for (set, what) in [(commutator, "have commutators"), (join, "have join selectivity"), (merges, "merge join"), (hashes, "hash")] {
            if set {
                return refused(&format!("only binary operators can {what}"));
            }
        }
    }
    if returns != DataType::Boolean {
        let list = [(negator, "have negators"), (restrict, "have restriction selectivity"), (join, "have join selectivity"), (merges, "merge join"), (hashes, "hash")];
        for (set, what) in list {
            if set {
                return refused(&format!("only boolean operators can {what}"));
            }
        }
    }
    Ok(())
}

/// Czy bieżąca rola jest właścicielem operatora? Wbudowane należą do administratorów.
fn check_owner(w: &mut WriteView, env: Env, place: &Place, shown: &str) -> Result<()> {
    let me = acting().current;
    let roles = env.shared.objects.roles(&mut *w, true)?;
    let owns = roles.is_superuser(me)
        || match place {
            Place::Builtin(_) => false,
            Place::User(o) => env.shared.objects.access(&mut *w, true)?.owns(&roles, me, &Object::operator(o)),
        };
    if owns { Ok(()) } else { Err(sql_err("42501", format!("must be owner of operator {shown}"))) }
}

/// Dopisuje połączenie z `other` do `o` i odwrotnie. `other` już jest w katalogu.
fn connect(w: &mut WriteView, o: &mut Operator, link: Link, other: Place) -> Result<()> {
    let word = link.word();
    let refuse = |message: String| Err(sql_err("42P13", message));
    let taken = |name: &str, by: &str| refuse(format!("{word} operator {name} is already the {word} of operator {by}"));
    let result = |name: &str| refuse(format!("{word} operator {name} does not return the same data type as operator {}", o.name));
    match other {
        Place::Builtin(b) => {
            if b.result() != Some(o.returns) {
                return result(b.symbol);
            }
            let id = if link == Link::Commutator { b.commutator } else { b.negator };
            match builtin::list().iter().find(|x| x.oid == id) {
                Some(x) => taken(b.symbol, x.symbol),
                None => Err(sql_err("0A000", format!("cannot change built-in operator {}", b.symbol))),
            }
        }
        Place::User(mut other) => {
            if other.returns != o.returns {
                return result(&other.name);
            }
            if let Some(n) = other.link(link)
                && !other.points_at(link, o)
            {
                return taken(&other.name, &n.1);
            }
            *o.link_mut(link) = Some(other.named());
            // sam dla siebie jest komutatorem
            if other.key() != o.key() && other.link(link).is_none() {
                *other.link_mut(link) = Some(o.named());
                save(w, &other)?;
            }
            Ok(())
        }
    }
}

pub fn create(w: &mut WriteView, env: Env, c: &CreateOperator) -> Result<()> {
    let schema = ddl::target_schema(w, env, &c.name)?;
    let symbol = c.name.name.text.clone();
    let mut ty = |t: &Option<super::ast::TypeName>| t.as_ref().map(|t| Ok::<_, Error>(routine::resolve_type_name_in(w, env, t)?.general())).transpose();
    let (left, right) = (ty(&c.left)?, ty(&c.right)?);
    let Some(function) = &c.function else { return Err(sql_err("42P13", "operator function must be specified")) };
    let right = match (left, right) {
        (_, Some(r)) => r,
        (None, None) => return Err(sql_err("42P13", "operator argument types must be specified")),
        (Some(_), None) => {
            let e = sql_err("42P13", "operator right argument type must be specified");
            return Err(e.with_detail("Postfix operators are not supported."));
        }
    };
    let types: Vec<_> = left.into_iter().chain([right]).collect();
    let (function, returns) = find_function(w, env, function, &types)?;
    let options = &c.options;
    let restrict = options.restrict.iter().flatten().next().map(|n| estimator(n, false)).transpose()?;
    let join = options.join.iter().flatten().next().map(|n| estimator(n, true)).transpose()?;
    let mut o = Operator {
        schema, name: symbol, left, right, returns, function, commutator: None, negator: None, restrict, join,
        hashes: options.hashes == Some(true), merges: options.merges == Some(true), comment: None, oid: 0,
    };
    let list = load(&mut *w)?;
    if list.iter().any(|x| x.key() == o.key()) {
        return Err(sql_err_at("42723", format!("operator {} already exists", o.name), c.name.pos()));
    }
    let mut others = Vec::new();
    for (link, name) in [(Link::Commutator, &options.commutator), (Link::Negator, &options.negator)] {
        // ktoś mógł już wskazać na ten operator, zanim powstał
        let waiting = list.iter().find(|x| x.points_at(link, &o));
        let Some(name) = name else {
            others.extend(waiting.map(|x| (link, Place::User(Box::new(x.clone())))));
            continue;
        };
        let place = locate(w, env, name, &o.other_types(link))?;
        let same = |p: &Place| matches!(p, Place::User(x) if waiting.is_some_and(|y| y.key() == x.key()));
        if let Some(p) = place {
            check_owner(w, env, &p, &shown_name(name.schema.as_ref(), &name.name.text))?;
            if let Some(x) = waiting.filter(|_| !same(&p)) {
                return Err(sql_err("42P13", format!("{0} operator {1} is already the {0} of operator {2}", link.word(), x.name, o.name)));
            }
            others.push((link, p));
            continue;
        }
        let named = (ddl::target_schema(w, env, name)?, name.name.text.clone());
        let own = named == o.named() && o.other_types(link) == types;
        if own && link == Link::Negator {
            return Err(sql_err("42P13", "operator cannot be its own negator"));
        }
        if let Some(x) = waiting {
            return Err(sql_err("42P13", format!("{0} operator {1} is already the {0} of operator {2}", link.word(), x.name, o.name)));
        }
        // drugi operator powstanie później
        *o.link_mut(link) = Some(named);
    }
    let linked = |link: Link| o.link(link).is_some() || others.iter().any(|x| x.0 == link);
    validate(left, returns, [linked(Link::Commutator), linked(Link::Negator), o.restrict.is_some(), o.join.is_some(), o.merges, o.hashes])?;
    for (link, place) in others {
        connect(w, &mut o, link, place)?;
    }
    save(w, &o)?;
    privileges::created(w, &o.key())
}

pub fn alter(w: &mut WriteView, env: Env, target: &FunctionRef, options: &OperatorOptions) -> Result<()> {
    let mut o = required(w, env, target)?;
    let restrict = options.restrict.as_ref().map(|n| n.as_ref().map(|n| estimator(n, false)).transpose()).transpose()?;
    let join = options.join.as_ref().map(|n| n.as_ref().map(|n| estimator(n, true)).transpose()).transpose()?;
    let mut others = Vec::new();
    for (link, name) in [(Link::Commutator, &options.commutator), (Link::Negator, &options.negator)] {
        let Some(name) = name else { continue };
        let types = o.other_types(link);
        let place = locate(w, env, name, &types)?.ok_or_else(|| missing(name, &types))?;
        check_owner(w, env, &place, &shown_name(name.schema.as_ref(), &name.name.text))?;
        let itself = matches!(&place, Place::User(x) if x.key() == o.key());
        if itself && link == Link::Negator {
            return Err(sql_err("42P13", "operator cannot be its own negator"));
        }
        others.push((link, place));
    }
    let fixed = |what: &str| Err(sql_err("42P13", format!("operator attribute \"{what}\" cannot be changed if it has already been set")));
    for (link, place) in &others {
        let same = matches!(place, Place::User(x) if o.points_at(*link, x));
        if o.link(*link).is_some() && !same {
            return fixed(link.word());
        }
    }
    if options.merges == Some(false) && o.merges {
        return fixed("merges");
    }
    if options.hashes == Some(false) && o.hashes {
        return fixed("hashes");
    }
    let given = |link: Link| others.iter().any(|x| x.0 == link);
    let sets = |f: &Option<Option<String>>| matches!(f, Some(Some(_)));
    let flags = [given(Link::Commutator), given(Link::Negator), sets(&restrict), sets(&join), options.merges == Some(true), options.hashes == Some(true)];
    validate(o.left, o.returns, flags)?;
    for (link, place) in others {
        connect(w, &mut o, link, place)?;
    }
    if let Some(f) = restrict {
        o.restrict = f;
    }
    if let Some(f) = join {
        o.join = f;
    }
    o.merges |= options.merges == Some(true);
    o.hashes |= options.hashes == Some(true);
    save(w, &o)
}

/// Usuwa sam operator; pozostałe przestają na niego wskazywać.
pub fn remove(w: &mut WriteView, o: &Operator) -> Result<()> {
    delete(w, o)?;
    for mut x in load(&mut *w)? {
        let mut changed = false;
        for link in LINKS {
            if x.points_at(link, o) {
                *x.link_mut(link) = None;
                changed = true;
            }
        }
        if changed {
            save(w, &x)?;
        }
    }
    Ok(())
}

/// Usuwa operator razem z tym, co go używa (`CASCADE`), albo odmawia.
pub fn drop_with_dependents(w: &mut WriteView, env: Env, o: &Operator, cascade: bool) -> Result<()> {
    let list = routine::dependents(w, env, routine::Target::Operator(o))?;
    if !list.is_empty() && !cascade {
        let mut e = sql_err("2BP01", format!("cannot drop operator {} because other objects depend on it", o.signature()));
        let lines: Vec<String> = list.iter().map(|d| format!("{d} depends on operator {}", o.signature())).collect();
        set_detail(&mut e, lines.join("\n"));
        return Err(e.with_hint(ddl::CASCADE_HINT));
    }
    routine::drop_list(w, env, &list)?;
    // zależny obiekt mógł być funkcją, z którą zniknął też ten operator
    if catalog::has_key(&mut *w, &o.key())? { remove(w, o) } else { Ok(()) }
}

pub fn drop_operators(w: &mut WriteView, env: Env, list: &[FunctionRef], if_exists: bool, cascade: bool) -> Result<()> {
    for target in list {
        match required(w, env, target) {
            Ok(o) => {
                super::extension::check_drop_member(&mut *w, super::extension::Member::Operator, o.oid, || format!("operator {}", o.signature()))?;
                drop_with_dependents(w, env, &o, cascade)?;
            }
            Err(Error::Sql(e)) if if_exists && matches!(e.code, "42883" | "42704" | "3F000") => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Przenosi operator do innego schematu albo zmienia nazwę tego, w którym leży; połączenia pozostałych idą za nim.
fn relocate(w: &mut WriteView, moved: &dyn Fn(&Operator) -> bool, to: &str) -> Result<()> {
    let old = load(&mut *w)?;
    let gone: Vec<&Operator> = old.iter().filter(|o| moved(o)).collect();
    for o in &old {
        let mut new = o.clone();
        for link in LINKS {
            if gone.iter().any(|g| o.points_at(link, g))
                && let Some(n) = new.link_mut(link)
            {
                n.0 = to.into();
            }
        }
        if moved(o) {
            new.schema = to.into();
        }
        if new != *o {
            if new.schema != o.schema {
                delete(w, o)?;
            }
            save(w, &new)?;
        }
    }
    Ok(())
}

/// `ALTER OPERATOR ... SET SCHEMA` po sprawdzeniu schematu docelowego.
pub fn set_schema(w: &mut WriteView, env: Env, o: &Operator, to: &str) -> Result<()> {
    set_schema_batch(w, env, std::slice::from_ref(o), to)
}

/// Przenosi grupę operatorów (np. całego rozszerzenia) naraz, żeby przeciążone znaki w tym samym schemacie nie blokowały siebie nawzajem.
pub fn set_schema_batch(w: &mut WriteView, env: Env, ops: &[Operator], to: &str) -> Result<()> {
    if ops.is_empty() {
        return Ok(());
    }
    let list = load(&mut *w)?;
    let moving: std::collections::HashSet<_> = ops.iter().filter(|o| o.schema != to).map(Operator::key).collect();
    if moving.is_empty() {
        return Ok(());
    }
    for o in ops.iter().filter(|o| o.schema != to) {
        if list.iter().any(|x| x.schema == to && x.name == o.name && x.types() == o.types()) {
            return Err(sql_err("42723", format!("operator {} already exists in schema \"{to}\"", o.signature())));
        }
        // w zapisanym tekście jest sam schemat i znak, bez typów
        if list.iter().any(|x| x.schema == o.schema && x.name == o.name && !moving.contains(&x.key()))
            && let Some(d) = routine::dependents(w, env, routine::Target::Operator(o))?.first()
        {
            let e = sql_err("0A000", format!("cannot move operator {} because {d} uses it", o.signature()));
            return Err(e.with_detail(format!("There is another operator {} with different argument types in the same schema.", o.name)));
        }
    }
    let mut moved_names: Vec<(String, String)> = Vec::new();
    let mut moves = super::names::Moves::default();
    for o in ops.iter().filter(|o| o.schema != to) {
        if moved_names.iter().any(|(s, n)| s == &o.schema && n == &o.name) {
            continue;
        }
        moved_names.push((o.schema.clone(), o.name.clone()));
        moves.objects.push((super::names::Kind::Operator, [o.schema.clone(), o.name.clone()], [to.to_string(), o.name.clone()]));
    }
    super::names::moved(w, &moves)?;
    for (schema, name) in &moved_names {
        super::view::operator_moved(w, schema, name, to)?;
    }
    relocate(w, &|x| moving.contains(&x.key()), to)?;
    for o in ops.iter().filter(|o| o.schema != to) {
        privileges::moved(w, &o.key(), &key(to, &o.name, &o.types()))?;
    }
    Ok(())
}

/// Nowa nazwa schematu: operatory z niego i te, których funkcja w nim leży. Teksty poprawiają `names` i `view`, a uprawnienia `privileges`.
pub fn schema_renamed(w: &mut WriteView, old: &str, new: &str) -> Result<()> {
    for mut o in load(&mut *w)? {
        let mut changed = false;
        // połączenie z operatorem, który jeszcze nie powstał
        for n in [Some(&mut o.function), o.commutator.as_mut(), o.negator.as_mut()].into_iter().flatten().filter(|n| n.0 == old) {
            n.0 = new.into();
            changed = true;
        }
        if o.schema == old {
            delete(w, &o)?;
            o.schema = new.into();
            changed = true;
        }
        if changed {
            save(w, &o)?;
        }
    }
    Ok(())
}

/// Funkcja `f` zmienia schemat albo nazwę na `to`.
pub fn function_moved(w: &mut WriteView, f: &Function, to: [&str; 2]) -> Result<()> {
    for mut o in load(&mut *w)?.into_iter().filter(|o| o.calls(f)) {
        o.function = (to[0].into(), to[1].into());
        save(w, &o)?;
    }
    Ok(())
}
