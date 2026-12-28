//! Widoki (0.2.0): `CREATE [OR REPLACE] VIEW`, `DROP VIEW`, `ALTER VIEW ... RENAME` i pilnowanie zależności.
//!
//! Jak w PostgreSQL widok jest wiązany przy tworzeniu: `*` zamienia się na stałą listę kolumn, a zapisane
//! zależności (tabele, widoki i ich kolumny) blokują `DROP` i zmianę typu użytej kolumny. W pliku leży tekst
//! zapytania; zmiana nazwy tabeli albo kolumny poprawia go (tak jak teksty CHECK). Żeby poprawka była pewna,
//! przy tworzeniu każda kolumna tabeli dostaje w tekście nazwę tabeli (`a` → `t.a`) – dopisana później do innej
//! tabeli kolumna o tej samej nazwie nie zmieni znaczenia widoku.
//!
//! Gdzie stoją nazwy i do czego się odnoszą, wie planer: [`Recorder`] zbiera to w trakcie planowania zapytania
//! widoku (wołają go `plan::Context::table`, `Binder::column` i rozwijanie `*`).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::Arc;

use super::tsobject;
use super::ast::{Alter, CheckOption, Expr, From, Name, ObjectName, Select, Statement, TRIG_DELETE, TRIG_INSERT, TRIG_UPDATE, TriggerTiming, ViewChange, ViewOptions};
use super::routine::{self, Notice};
use super::catalog::{self, Column, Dependency, PolicyName, Table, View, display_object};
use super::collation::{Derivation, NamedCollation};
use super::exec::{ColumnInfo, Env, failing_row, set_detail};
use super::expand;
use super::expr::{Binder, Bound, ScopeTable, TableRow, Session, Subqueries, eval, eval_bool};
use super::sets;
use super::temp;
use super::types::Value;
use super::zone;
use super::names;
use super::operator::{self, Operator, Plain};
use super::lexer::{Tok, Token, tokenize};
use super::parser::{parse, quote_ident};
use super::policy::Rules;
use super::privileges::{self, Object, Writes};
use super::plan::{self, NodeKind};
use super::types::DataType;
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::pager::WriteView;

/// Najwięcej widoków jeden w drugim (ochrona stosu przy planowaniu i wykonaniu).
pub const MAX_DEPTH: usize = 32;

/// Tabela lub widok w FROM zapytania widoku.
struct Relation {
    table: Arc<Table>,
    schema: String,
    name: String,
    /// Widoczna nazwa (alias albo nazwa).
    visible: String,
    /// Miejsce nazwy w tekście (początek schematu, jeśli podany).
    pos: usize,
    aliased: bool,
}

/// Odwołanie do kolumny tabeli albo widoku.
struct ColumnRef {
    relation: usize,
    column: String,
    /// Miejsce nazwy kolumny; `None` = kolumna z rozwinięcia `*` (tylko zależność).
    pos: Option<usize>,
    /// Miejsce nazwy tabeli przed kropką (`t.a`).
    qualifier: Option<usize>,
    /// Kolumna w `JOIN ... USING (...)`.
    in_using: bool,
    /// Nazwa tabeli do dopisania przed kolumnę (odwołanie bez nazwy tabeli, w tym samym zapytaniu).
    qualify: Option<String>,
}

/// Zbiera w trakcie planowania zapytania widoku, z czego ono korzysta i gdzie w tekście stoją nazwy.
#[derive(Default)]
pub struct Recorder {
    /// Głębokość rozwijania innych widoków – zbieramy tylko z samego zapytania (poziom 0).
    nested: Cell<usize>,
    /// Ile warunków domen jest właśnie wiązanych: ich tekst nie należy do widoku, więc pozycje z niego nic tu nie znaczą.
    checks: Cell<usize>,
    /// Kolumny w `JOIN ... USING (...)`: zależność, ale bez dopisywania nazwy tabeli.
    in_using: Cell<bool>,
    relations: RefCell<Vec<Relation>>,
    refs: RefCell<Vec<ColumnRef>>,
    /// Nazwy kolumn, po których łączą `USING` i `NATURAL`.
    joined: RefCell<HashSet<String>>,
    /// `NATURAL JOIN`: miejsce słowa `NATURAL`, koniec prawej strony i `USING (...)`, które znaczy to samo.
    naturals: RefCell<Vec<(usize, usize, String)>>,
    /// Kolumny podzapytań i funkcji bez nazwy tabeli: (miejsce, nazwa tabeli do dopisania).
    loose: RefCell<Vec<(usize, String)>>,
    /// `*`, `t.*` albo `s.t.*`: miejsce i rozwinięcie.
    stars: RefCell<Vec<(usize, String)>>,
    /// Nazwa tabeli użyta jako cały wiersz (`row_to_json(t)`): (relacja, miejsce).
    wholes: RefCell<Vec<(usize, usize)>>,
    /// Tabele, na których typ wiersza rzutuje zapytanie (`NULL::t`).
    row_types: RefCell<Vec<(String, String)>>,
    /// Elementy listy SELECT bez aliasu nazwane od kolumny: (miejsce nazwy kolumny, koniec elementu).
    items: RefCell<Vec<(usize, usize)>>,
    /// Elementy listy SELECT bez aliasu nazwane od funkcji: (miejsce wywołania, koniec elementu).
    call_items: RefCell<Vec<(usize, usize)>>,
    /// Funkcje w FROM, od których nazwę bierze tabela albo kolumna: (miejsce wywołania, czy w `ROWS FROM`).
    scans: RefCell<Vec<(usize, bool)>>,
    /// Funkcje użytkownika, jak `schemat.nazwa(typy)`.
    functions: RefCell<HashSet<String>>,
    /// Wywołania funkcji użytkownika: (pozycja, schemat, nazwa).
    func_calls: RefCell<Vec<(usize, String, String)>>,
    /// Operatory użytkownika: (pozycja operatora, schemat, znak).
    operators: RefCell<Vec<(usize, String, String)>>,
    /// Sortowania użytkownika: (pozycja, schemat, nazwa).
    collations: RefCell<Vec<(usize, String, String)>>,
    /// Typy użytkownika (`ENUM`): (pozycja, schemat, nazwa).
    types: RefCell<Vec<(usize, String, String)>>,
}

impl Recorder {
    fn active(&self) -> bool {
        self.nested.get() == 0 && self.checks.get() == 0
    }

    /// Tabela albo widok w FROM (`schema` i `rel_name` = rzeczywisty obiekt w katalogu, nie alias).
    pub fn relation(&self, schema: &str, rel_name: &str, table: &Arc<Table>, pos: usize, visible: &str, aliased: bool) {
        if self.active() {
            let r = Relation {
                table: table.clone(),
                schema: schema.to_string(),
                name: rel_name.to_string(),
                visible: visible.into(),
                pos,
                aliased,
            };
            self.relations.borrow_mut().push(r);
        }
    }

    fn find(&self, t: &ScopeTable) -> Option<usize> {
        self.relations.borrow().iter().position(|r| std::ptr::eq(&*r.table, t.table) && r.visible == t.visible)
    }

    /// Kolumna `column` tabeli `t` wskazana nazwą `name` (`qualifier` = nazwa tabeli przed kropką).
    /// `in_view` = nazwa `t` znaczy w tym miejscu tę tabelę, więc można ją dopisać przed kolumną.
    pub fn column(&self, t: &ScopeTable, column: usize, name: &Name, qualifier: Option<&Name>, in_view: bool) {
        if !self.active() {
            return;
        }
        let in_using = self.in_using.get();
        if in_using {
            self.joined.borrow_mut().insert(name.text.clone());
        }
        let qualify = (qualifier.is_none() && in_view && !in_using && !t.visible.is_empty()).then(|| t.visible.to_string());
        let Some(relation) = self.find(t) else {
            self.loose.borrow_mut().extend(qualify.map(|q| (name.pos, q)));
            return;
        };
        let column = t.table.real().columns[column].name.clone();
        let r = ColumnRef { relation, column, pos: Some(name.pos), qualifier: qualifier.map(|q| q.pos), qualify, in_using };
        self.refs.borrow_mut().push(r);
    }

    /// `NATURAL JOIN` łączący po kolumnach `names`.
    pub fn natural(&self, start: usize, end: usize, names: &[Name]) {
        if self.active() {
            let list: Vec<_> = names.iter().map(|n| quote_ident(&n.text)).collect();
            let using = if list.is_empty() { " ON true".into() } else { format!(" USING ({})", list.join(", ")) };
            self.naturals.borrow_mut().push((start, end, using));
        }
    }

    /// Typ wiersza tabeli (`NULL::t`): widok zależy od wszystkich jej kolumn.
    pub fn row_type(&self, table: &Arc<Table>, pos: usize) {
        if !self.active() {
            return;
        }
        // z aliasem, bo nazwa typu nie jest nazwą tabeli w FROM; pusta nie zasłoni żadnej prawdziwej
        self.relation(&table.schema, &table.name, table, pos, "", true);
        let relation = self.relations.borrow().len() - 1;
        for c in &table.columns {
            let r = ColumnRef { relation, column: c.name.clone(), pos: None, qualifier: None, qualify: None, in_using: false };
            self.refs.borrow_mut().push(r);
        }
        self.row_types.borrow_mut().push((table.schema.clone(), table.name.clone()));
    }

    /// Cały wiersz tabeli `t` wskazany nazwą w miejscu `pos`.
    pub fn whole(&self, t: &ScopeTable, pos: usize) {
        if self.active()
            && let Some(relation) = self.find(t)
        {
            self.wholes.borrow_mut().push((relation, pos));
        }
    }

    /// `(wiersz).name`, gdzie nie wiadomo, z której tabeli jest wiersz: zależność od takiej kolumny każdej z możliwych.
    pub fn field(&self, name: &str) {
        if !self.active() {
            return;
        }
        for &(relation, _) in self.wholes.borrow().iter() {
            if self.relations.borrow()[relation].table.real().column(name).is_some() {
                let r = ColumnRef { relation, column: name.into(), pos: None, qualifier: None, qualify: None, in_using: false };
                self.refs.borrow_mut().push(r);
            }
        }
    }

    /// Czy zapytanie bierze gdzieś cały wiersz tabeli? Jego pola zmieniają się razem z tabelą, a kolumny widoku nie mogą.
    pub fn has_whole_rows(&self) -> bool {
        self.active() && !self.wholes.borrow().is_empty()
    }

    /// Wywołanie funkcji użytkownika.
    pub fn function(&self, f: &super::routine::Function, pos: usize) {
        if self.nested.get() == 0 {
            self.functions.borrow_mut().insert(f.qualified_signature());
        }
        if self.active() {
            self.func_calls.borrow_mut().push((pos, f.schema.clone(), f.name().to_string()));
        }
    }

    /// Użycie operatora użytkownika.
    pub fn operator(&self, o: &Operator, pos: usize) {
        if self.active() {
            self.operators.borrow_mut().push((pos, o.schema.clone(), o.name.clone()));
        }
    }

    /// Użycie sortowania w `COLLATE` (utrwalamy schemat dla sortowań spoza `pg_catalog`).
    pub fn collation(&self, c: &NamedCollation, name: &ObjectName) {
        if self.active() && c.schema != "pg_catalog" {
            self.collations.borrow_mut().push((name.pos(), c.schema.clone(), c.name.clone()));
        }
    }

    /// Użycie typu użytkownika (np. `x::mood`): utrwalamy schemat i nazwę typu.
    pub fn user_type(&self, schema: &str, name: &str, ast_name: &ObjectName) {
        if self.active() {
            self.types.borrow_mut().push((ast_name.pos(), schema.to_string(), name.to_string()));
        }
    }

    /// Funkcje wołane wprost przez zapytanie (nie przez widoki pod nim).
    pub fn functions(self) -> HashSet<String> {
        self.functions.into_inner()
    }

    /// Element listy SELECT bez aliasu, który bierze nazwę od kolumny w miejscu `name` i kończy się w `end`.
    pub fn item(&self, name: usize, end: usize) {
        if self.active() {
            self.items.borrow_mut().push((name, end));
        }
    }

    /// To samo dla elementu nazwanego od funkcji wywołanej w miejscu `call`.
    pub fn call_item(&self, call: usize, end: usize) {
        if self.active() {
            self.call_items.borrow_mut().push((call, end));
        }
    }

    /// Funkcja w FROM bez aliasu (`together` = w `ROWS FROM`, gdzie nazwę od niej bierze kolumna).
    pub fn scan(&self, call: usize, together: bool) {
        if self.active() {
            self.scans.borrow_mut().push((call, together));
        }
    }

    /// Elementy listy SELECT zebrane przez [`Recorder::item`].
    pub fn into_items(self) -> Vec<(usize, usize)> {
        self.items.into_inner()
    }

    /// `*` (albo `t.*`) w miejscu `pos`: kolumny `(tabela, numer kolumny)` albo scalone przez USING (`None`).
    pub fn star(&self, pos: usize, columns: &[(Option<(&ScopeTable, usize)>, &str)]) {
        if !self.active() {
            return;
        }
        let mut items = Vec::new();
        for (source, name) in columns {
            match source {
                Some((t, i)) if !t.visible.is_empty() => {
                    items.push(format!("{}.{}", quote_ident(t.visible), quote_ident(name)));
                    if let Some(relation) = self.find(t) {
                        let column = t.table.real().columns[*i].name.clone();
                        self.refs.borrow_mut().push(ColumnRef { relation, column, pos: None, qualifier: None, qualify: None, in_using: false });
                    }
                }
                _ => items.push(quote_ident(name)),
            }
        }
        self.stars.borrow_mut().push((pos, items.join(", ")));
    }

    /// Wykonuje `f` z kolumnami z `USING` (bez dopisywania nazw tabel).
    pub fn using<T>(&self, f: impl FnOnce() -> T) -> T {
        let was = self.in_using.replace(true);
        let out = f();
        self.in_using.set(was);
        out
    }

    /// Wykonuje `f` (wiązanie warunku domeny), zbierając same funkcje, bez miejsc w tekście.
    pub fn check<T>(&self, f: impl FnOnce() -> T) -> T {
        self.checks.set(self.checks.get() + 1);
        let out = f();
        self.checks.set(self.checks.get() - 1);
        out
    }

    /// Wykonuje `f` (planowanie innego widoku) bez zbierania.
    pub fn nested<T>(&self, f: impl FnOnce() -> T) -> T {
        self.nested.set(self.nested.get() + 1);
        let out = operator::untraced(f);
        self.nested.set(self.nested.get() - 1);
        out
    }

    /// Zależności: każda relacja z FROM z użytymi kolumnami.
    pub(super) fn deps(&self) -> Vec<Dependency> {
        let relations = self.relations.borrow();
        let mut out: Vec<Dependency> = Vec::new();
        for r in relations.iter() {
            if !out.iter().any(|d| d.schema == r.schema && d.relation == r.name) {
                out.push(Dependency { schema: r.schema.clone(), relation: r.name.clone(), columns: Vec::new() });
            }
        }
        for c in self.refs.borrow().iter() {
            let rel = &relations[c.relation];
            let d = out.iter_mut().find(|d| d.schema == rel.schema && d.relation == rel.name).expect("relacja jest na liście");
            if !d.columns.contains(&c.column) {
                d.columns.push(c.column.clone());
            }
        }
        out
    }
}

/// Zmiany tekstu: (początek, koniec, nowy tekst); zakresy rozłączne.
fn apply(text: &str, mut edits: Vec<(usize, usize, String)>) -> Result<String> {
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    edits.dedup_by_key(|e| e.0);
    let mut out = text.to_string();
    let mut limit = text.len();
    for (start, end, new) in edits {
        if start > end || end > limit || !out.is_char_boundary(start) || !out.is_char_boundary(end) {
            return Err(sql_err("XX000", "view text does not match its definition"));
        }
        out.replace_range(start..end, &new);
        limit = start;
    }
    Ok(out)
}

fn token_at(tokens: &[Token], pos: usize) -> Result<usize> {
    tokens.iter().position(|t| t.pos == pos).ok_or_else(|| sql_err("XX000", "view text does not match its definition"))
}

/// Zakres nazwy obiektu (relacji, funkcji, sortowania): `obj` albo `schema.obj`.
fn relation_span(tokens: &[Token], pos: usize) -> Result<(usize, usize)> {
    let i = token_at(tokens, pos)?;
    let is_name = |j: usize| matches!(tokens.get(j).map(|t| &t.tok), Some(Tok::Word(_) | Tok::Quoted(_)));
    let qualified = is_name(i) && matches!(tokens.get(i + 1).map(|t| &t.tok), Some(Tok::Op("."))) && is_name(i + 2);
    let last = if qualified { i + 2 } else { i };
    Ok((pos, tokens.get(last).map_or(tokens[i].end, |t| t.end)))
}

/// Formatuje pełną nazwę obiektu z cytowaniem identyfikatorów.
fn qualified_ident(schema: &str, name: &str) -> String {
    format!("{}.{}", quote_ident(schema), quote_ident(name))
}

/// Tekst do zapisania: `*` rozwinięte, kolumny tabel z nazwą tabeli, relacje/funkcje/sortowania z utrwalonym schematem.
fn normalize(text: &str, rec: &Recorder) -> Result<String> {
    let tokens = tokenize(text)?;
    let mut edits = Vec::new();
    let tok = |i: usize| tokens.get(i).map(|t| &t.tok);
    let is_name = |i: usize| matches!(tok(i), Some(Tok::Word(_) | Tok::Quoted(_)));
    let dot = |j: usize| matches!(tok(j), Some(Tok::Op(".")));
    // planer dokłada też własne `*` (np. nad UNION) – rozwijamy tylko te, które stoją w tekście
    for (pos, items) in rec.stars.borrow().iter() {
        let Some(i) = tokens.iter().position(|t| t.pos == *pos) else { continue };
        let end = match (tok(i), tok(i + 1), tok(i + 2), tok(i + 3), tok(i + 4)) {
            (Some(Tok::Op("*")), ..) => tokens[i].end,
            // `TABLE t` → `SELECT t.a, t.b FROM t`
            (Some(Tok::Word(w)), next, ..) if w == "table" => {
                let only = matches!(next, Some(Tok::Word(w)) if w == "only");
                edits.push((*pos, tokens[i + usize::from(only)].end, format!("SELECT {items} FROM")));
                continue;
            }
            (_, Some(Tok::Op(".")), _, Some(Tok::Op(".")), Some(Tok::Op("*"))) if is_name(i) && is_name(i + 2) => tokens[i + 4].end,
            (_, Some(Tok::Op(".")), Some(Tok::Op("*")), ..) if is_name(i) => tokens[i + 2].end,
            _ => continue,
        };
        edits.push((*pos, end, items.clone()));
    }
    let (refs, loose) = (rec.refs.borrow(), rec.loose.borrow());
    let bare = refs.iter().filter_map(|c| Some((c.pos?, c.qualify.as_ref()?))).chain(loose.iter().map(|(pos, q)| (*pos, q)));
    for (pos, q) in bare {
        let Some(i) = tokens.iter().position(|t| t.pos == pos) else { continue };
        if is_name(i) && !dot(i + 1) && (i == 0 || !dot(i - 1)) {
            edits.push((pos, pos, format!("{}.", quote_ident(q))));
        }
    }
    // wspólne kolumny ustalają się raz: nowa kolumna w tabeli nie może zmienić złączenia
    for (start, end, using) in rec.naturals.borrow().iter() {
        let i = token_at(&tokens, *start)?;
        edits.push((*start, tokens.get(i + 1).map_or(tokens[i].end, |t| t.pos), String::new()));
        edits.push((*end, *end, using.clone()));
    }
    for r in rec.relations.borrow().iter() {
        if let Ok((start, end)) = relation_span(&tokens, r.pos) {
            edits.push((start, end, qualified_ident(&r.schema, &r.name)));
        }
    }
    for (pos, schema, name) in rec.func_calls.borrow().iter() {
        if let Ok((start, end)) = relation_span(&tokens, *pos) {
            edits.push((start, end, qualified_ident(schema, name)));
        }
    }
    for (pos, schema, name) in rec.collations.borrow().iter() {
        if let Ok((start, end)) = relation_span(&tokens, *pos) {
            edits.push((start, end, qualified_ident(schema, name)));
        }
    }
    for (pos, schema, name) in rec.types.borrow().iter() {
        if let Ok((start, end)) = relation_span(&tokens, *pos) {
            edits.push((start, end, qualified_ident(schema, name)));
        }
    }
    let mut known = None;
    for (pos, schema, symbol) in rec.operators.borrow().iter() {
        // zapis `OPERATOR(...)` stoi w całości
        let i = token_at(&tokens, *pos)?;
        let named = matches!(tok(i), Some(Tok::Word(w)) if w == "operator");
        if !named && !matches!(tok(i), Some(Tok::Op(_) | Tok::Symbol(_))) {
            return Err(sql_err_at("0A000", format!("operator {symbol} must be written explicitly in a stored query"), *pos)
                .with_hint(format!("Write {} ANY (...) instead of IN (...).", operator::reference(schema, symbol))));
        }
        let end = if named { tokens[i..].iter().find(|t| t.tok == Tok::Op(")")).map_or(tokens[i].end, |t| t.end) } else { tokens[i].end };
        edits.push((*pos, end, operator::reference(schema, symbol)));
        if matches!(tok(i), Some(Tok::Op(_))) {
            known = Some((*pos, symbol.clone()));
        }
    }
    let new = apply(text, edits)?;
    if let Some((pos, symbol)) = known {
        // `a * b + c`: zapis `OPERATOR(lib.*)` wiąże słabiej niż `*`
        let plain = rec.operators.borrow().iter().try_fold(Vec::new(), |mut edits, (pos, schema, symbol)| {
            let i = token_at(&tokens, *pos)?;
            if matches!(tok(i), Some(Tok::Op(_))) {
                edits.push((*pos, tokens[i].end, operator::reference(schema, symbol)));
            }
            Ok::<_, crate::error::Error>(edits)
        })?;
        if super::parser::shape(text)? != super::parser::shape(&apply(text, plain)?)? {
            return Err(sql_err_at("0A000", format!("operator {symbol} must be used with parentheses in a stored query"), pos)
                .with_hint(format!("Put parentheses around the operation, for example (a {symbol} b).")));
        }
    }
    Ok(new)
}

/// Tekst zapytania do zapisania w katalogu.
pub(super) fn settled_text(w: &mut WriteView, env: Env, text: &str, rec: &Recorder) -> Result<String> {
    names::anchor_text_objects(w, env.search_path(), normalize(text, rec)?)
}

/// Planuje zapytanie widoku i zbiera, z czego korzysta. `stored` = tekst jest już znormalizowany.
pub(super) fn plan_recorded(w: &mut WriteView, env: Env, query: &Select, stored: bool) -> Result<(Vec<ColumnInfo>, Vec<Derivation>, Recorder)> {
    let _guard = privileges::names();
    let mut session = Session::new(w, &env.shared.objects, env.private, false).with_search_path(env.search_path()).with_recorder();
    let _fresh = (!stored).then(tsobject::first_reading);
    if stored {
        session = session.with_plain_operators();
    }
    // poziom 1: tak głęboko będzie leżało to zapytanie, gdy ktoś przeczyta widok
    let _literals = zone::literals(zone::Literals::Stored);
    let (plan, columns) = plan::select(plan::Context { level: 1, ..env.context(&session) }, query, &[])?;
    Ok((columns, plan.item_derivations, session.into_recorder()))
}

pub(super) fn parse_query(text: &str) -> Result<Select> {
    match parse(text)?.stmt {
        Statement::Select(s) => Ok(*s),
        _ => Err(sql_err("XX000", "view text is not a query")),
    }
}

/// Typy wyniku zapytania widoku: literał bez typu staje się tekstem (jak w PostgreSQL od wersji 10).
/// `too_many` = komunikat, gdy nazw kolumn jest więcej niż kolumn (inny dla widoku zmaterializowanego).
pub(super) fn view_columns(columns: Vec<ColumnInfo>, names: &[Name], too_many: &str) -> Result<Vec<ColumnInfo>> {
    if names.len() > columns.len() {
        return Err(sql_err("42601", too_many));
    }
    let mut out: Vec<ColumnInfo> = Vec::with_capacity(columns.len());
    for (i, c) in columns.into_iter().enumerate() {
        let name = names.get(i).map_or(c.name, |n| n.text.clone());
        if out.iter().any(|o| o.name == name) {
            return Err(sql_err("42701", format!("column \"{name}\" specified more than once")));
        }
        if c.data_type == DataType::Record || c.data_type.element() == Some(DataType::Record) {
            return Err(sql_err("42P16", format!("column \"{name}\" has pseudo-type {}", c.data_type.shown())));
        }
        out.push(ColumnInfo { name, data_type: c.data_type });
    }
    Ok(out)
}

/// Planujemy `text` sparsowany osobno, a nie zapytanie z instrukcji – pozycje nazw liczą się wtedy
/// od początku tekstu, który trafi do katalogu.
#[allow(clippy::too_many_arguments)]
pub fn create_view(
    w: &mut WriteView,
    env: Env,
    name: &ObjectName,
    or_replace: bool,
    temporary: bool,
    names: &[Name],
    text: &str,
    options: ViewOptions,
) -> Result<()> {
    let rel = &name.name.text;
    let (columns, _, rec) = plan_recorded(w, env, &parse_query(text)?, false)?;
    let mut schema = temp::relation_schema(w, env, name, temporary)?;
    if !temp::is_temp_schema(&schema) && rec.deps().iter().any(|d| temp::is_temp_schema(&d.schema)) {
        schema = temp::relation_schema(w, env, name, true)?;
        routine::emit_notice(Notice { code: "00000", message: format!("view \"{rel}\" will be a temporary view"), detail: None, hint: None });
    }
    let old = catalog::load_view(&mut *w, &schema, rel)?;
    if old.is_none() && catalog::name_taken(&mut *w, &schema, rel)? {
        if or_replace && catalog::load(&mut *w, &schema, rel)?.is_some() {
            return Err(sql_err_at("42809", format!("\"{rel}\" is not a view"), name.name.pos));
        }
        return Err(sql_err_at("42P07", format!("relation \"{rel}\" already exists"), name.name.pos));
    }
    if old.is_none() && catalog::type_exists(&mut *w, &schema, rel)? {
        return Err(sql_err_at("42710", format!("type \"{rel}\" already exists"), name.name.pos));
    }
    if old.is_some() && !or_replace {
        return Err(sql_err_at("42P07", format!("relation \"{rel}\" already exists"), name.name.pos));
    }
    let columns = view_columns(columns, names, "CREATE VIEW specifies more column names than columns")?;
    // zapisany tekst planujemy jeszcze raz: tak samo będzie wiązany przy każdym użyciu
    let text = settled_text(w, env, text, &rec)?;
    let (again, _, rec) = plan_recorded(w, env, &parse_query(&text)?, true)?;
    if again.len() != columns.len() || again.iter().zip(&columns).any(|(a, c)| a.data_type != c.data_type) {
        return Err(sql_err("XX000", format!("view \"{rel}\" changed its columns when its text was normalized")));
    }
    let deps = rec.deps();
    if let Some(old) = &old {
        env.check_unused(w, &schema, rel, "CREATE OR REPLACE VIEW")?;
        replace_rules(old, &columns)?;
        for c in &columns[old.columns.len()..] {
            before_add_column(w, env, &schema, rel, &c.name)?;
        }
        if depends_on(w, &deps, &schema, rel)? {
            return Err(sql_err("42P17", format!("infinite recursion detected in rules for relation \"{rel}\"")));
        }
    }
    let view = View::new(schema, rel.clone(), text, columns, deps, options, false).ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
    let view = match &old {
        Some(old) => view.replacing(old),
        None => {
            privileges::created(w, &catalog::view_key(&view.schema, &view.name))?;
            view
        }
    };
    check_options(w, env, &view)?;
    catalog::save_view(w, &view)
}

/// `CHECK OPTION` ma sens tylko w widoku, przez który można pisać.
fn check_options(w: &mut WriteView, env: Env, view: &View) -> Result<()> {
    if view.options.check.is_none() {
        return Ok(());
    }
    // jak w PostgreSQL sprawdzany jest tylko ten poziom (widok pod spodem – dopiero przy zapisie)
    let _guard = privileges::names();
    let session = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_plain_operators();
    let b = Binder::plain(&[], env.now, Some(&session));
    match bind_level(&b, &view.query, true, false)? {
        Err(reason) => Err(sql_err("0A000", "WITH CHECK OPTION is supported only on automatically updatable views").with_hint(reason)),
        Ok(_) => Ok(()),
    }
}

/// Widok do zmiany opisu; `None` = nie ma go, a instrukcja ma `IF EXISTS`.
fn to_alter(w: &mut WriteView, env: Env, name: &ObjectName, if_exists: bool) -> Result<Option<View>> {
    let v = match env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), name) {
        Ok(v) => v,
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some(v) = v.filter(|v| !v.materialized) else {
        if env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), name)?.is_some() {
            return Err(not_a(&name.name, "view"));
        }
        return match if_exists {
            true => Ok(None),
            false => Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", name.name.text), name.pos())),
        };
    };
    env.check_unused(w, &v.schema, &v.name, "ALTER VIEW")?;
    Ok(Some((*v).clone()))
}

/// `ALTER VIEW ... ALTER COLUMN ... SET DEFAULT` i `DROP DEFAULT`.
pub fn alter_default(w: &mut WriteView, env: Env, name: &ObjectName, if_exists: bool, column: &Name, default: Option<&(Expr, String)>) -> Result<()> {
    let Some(mut view) = to_alter(w, env, name, if_exists)? else { return Ok(()) };
    let Some(i) = view.columns.iter().position(|c| c.name == column.text) else {
        return Err(sql_err_at("42703", format!("column \"{}\" of relation \"{}\" does not exist", column.text, view.name), column.pos));
    };
    let ty = view.columns[i].data_type;
    let default = default.map(|e| names::anchored_default(w, env, &view.schema, e, ty)).transpose()?;
    if let Some((e, _)) = &default {
        super::ddl::check_default(w, env, e, &column.text, view.columns[i].data_type, true, &view.schema)?;
    }
    view.defaults[i] = default;
    catalog::save_view(w, &view)
}

/// `ALTER VIEW ... SET (...)` i `RESET (...)`.
pub fn alter_options(w: &mut WriteView, env: Env, name: &ObjectName, if_exists: bool, change: ViewChange) -> Result<()> {
    let Some(mut view) = to_alter(w, env, name, if_exists)? else { return Ok(()) };
    view.options.check = change.check.unwrap_or(view.options.check);
    view.options.invoker = change.invoker.unwrap_or(view.options.invoker);
    check_options(w, env, &view)?;
    catalog::save_view(w, &view)
}

/// `CREATE OR REPLACE VIEW` może tylko dopisać kolumny na końcu (jak w PostgreSQL).
fn replace_rules(old: &View, new: &[ColumnInfo]) -> Result<()> {
    if new.len() < old.columns.len() {
        return Err(sql_err("42P16", "cannot drop columns from view"));
    }
    for (o, n) in old.columns.iter().zip(new) {
        if o.name != n.name {
            return Err(sql_err("42P16", format!("cannot change name of view column \"{}\" to \"{}\"", o.name, n.name)));
        }
        if o.data_type != n.data_type {
            let msg = format!("cannot change data type of view column \"{}\" from {} to {}", o.name, o.data_type, n.data_type);
            return Err(sql_err("42P16", msg));
        }
    }
    Ok(())
}

type RelKey = (String, String);

/// Czy któraś z zależności prowadzi (także przez inne widoki) do relacji `(schema, name)`?
fn depends_on(w: &mut WriteView, deps: &[Dependency], schema: &str, name: &str) -> Result<bool> {
    let views = catalog::load_all_views(&mut *w)?;
    let mut seen: HashSet<RelKey> = HashSet::new();
    let mut todo: Vec<(&str, &str)> = deps.iter().map(|d| (d.schema.as_str(), d.relation.as_str())).collect();
    while let Some((s, r)) = todo.pop() {
        if s == schema && r == name {
            return Ok(true);
        }
        if seen.insert((s.to_string(), r.to_string()))
            && let Some(v) = views.iter().find(|v| v.schema == s && v.name == r)
        {
            todo.extend(v.deps.iter().map(|d| (d.schema.as_str(), d.relation.as_str())));
        }
    }
    Ok(false)
}

/// Widoki i polityki zależne od relacji `(schema, relation)` (od kolumny `column`), a potem od nich – w kolejności, w jakiej
/// trzeba je usuwać (najpierw najdalsze).
fn dependents(w: &mut WriteView, schema: &str, relation: &str, column: Option<&str>) -> Result<Vec<(RelKey, RelKey)>> {
    let views = catalog::load_queries(&mut *w)?;
    // (widok, od czego zależy)
    let mut out: Vec<(RelKey, RelKey)> = Vec::new();
    let mut todo = vec![((schema.to_string(), relation.to_string()), column)];
    while let Some(((s, r), c)) = todo.pop() {
        for v in views.iter().filter(|v| v.uses(&s, &r, c)) {
            let key = (v.schema.clone(), v.name.clone());
            if !out.iter().any(|(x, _)| *x == key) {
                out.push((key.clone(), (s.clone(), r.clone())));
                todo.push((key, None));
            }
        }
    }
    Ok(out)
}

/// Kogo opisuje nazwa w komunikacie: „table t”, „view v” albo „materialized view m”.
fn kind(w: &mut WriteView, schema: &str, name: &str) -> Result<&'static str> {
    Ok(match catalog::load_view(&mut *w, schema, name)? {
        Some(v) if v.policy.is_some() => "policy",
        Some(v) if v.materialized => "materialized view",
        Some(_) => "view",
        None => "table",
    })
}

/// Opis zależności jak w PostgreSQL: każda linia „view v depends on table t”.
fn describe(w: &mut WriteView, list: &[(RelKey, RelKey)], column: Option<(&str, &str, &str)>) -> Result<String> {
    let mut lines = Vec::new();
    for ((vs, vn), (os, on)) in list {
        let what = kind(w, vs, vn)?;
        let vshown = display_object(vs, vn);
        let oshown = display_object(os, on);
        lines.push(match column {
            Some((c, ts, tn)) if os == ts && on == tn => format!("{what} {vshown} depends on column {c} of table {oshown}"),
            _ => format!("{what} {vshown} depends on {} {oshown}", kind(w, os, on)?),
        });
    }
    Ok(lines.join("\n"))
}

fn blocked(w: &mut WriteView, what: String, list: &[(RelKey, RelKey)], column: Option<(&str, &str, &str)>) -> Result<()> {
    let mut e = sql_err("2BP01", format!("cannot drop {what} because other objects depend on it"));
    set_detail(&mut e, describe(w, list, column)?);
    Err(e.with_hint(super::ddl::CASCADE_HINT))
}

/// Przed usunięciem relacji (albo jej kolumny): z `cascade` usuwa zależne widoki, bez – zgłasza 2BP01.
/// `going` = relacje usuwane tą samą instrukcją (zależność od nich nie przeszkadza).
pub fn before_drop(w: &mut WriteView, env: Env, schema: &str, relation: &str, column: Option<&str>, cascade: bool, going: &[RelKey]) -> Result<()> {
    if column.is_none() {
        let kind = kind(w, schema, relation)?;
        routine::before_relation_drop(w, env, schema, relation, kind, cascade)?;
    }
    // polityki usuwanej tabeli znikają razem z nią
    let own = |s: &str, t: &str| (column.is_none() && s == schema && t == relation) || going.iter().any(|(gs, gt)| gs == s && gt == t);
    let goes = |v: &RelKey| going.contains(v) || PolicyName::of(&v.0, &v.1).is_some_and(|p| own(p.schema, p.table));
    let list: Vec<_> = dependents(w, schema, relation, column)?.into_iter().filter(|(v, _)| !goes(v)).collect();
    let position = match column {
        Some(c) => catalog::load(&mut *w, schema, relation)?.and_then(|t| t.column(c)),
        None => None,
    };
    let renumber = |w: &mut WriteView| position.map_or(Ok(()), |p| before_drop_column(w, env, schema, relation, p));
    if list.is_empty() {
        return renumber(w);
    }
    if !cascade {
        let shown = display_object(schema, relation);
        let what = match column {
            Some(c) => format!("column {c} of table {shown}"),
            None => format!("{} {shown}", kind(w, schema, relation)?),
        };
        return blocked(w, what, &list, column.map(|c| (c, schema, relation)));
    }
    for ((vs, vn), _) in list.iter().rev() {
        let kind = kind(w, vs, vn)?;
        routine::before_relation_drop(w, env, vs, vn, kind, true)?;
        drop_relation(w, vs, vn)?;
    }
    renumber(w)
}

/// Usuwa widok; zmaterializowany – razem z jego tabelą.
fn drop_relation(w: &mut WriteView, schema: &str, name: &str) -> Result<()> {
    if let Some(t) = catalog::load(&mut *w, schema, name)?.filter(|t| t.materialized.is_some()) {
        catalog::drop_table(w, &t)?;
    }
    catalog::drop_view(w, schema, name)
}

/// `ALTER COLUMN ... TYPE` kolumny używanej przez widok – w PostgreSQL błąd.
pub fn before_type_change(w: &mut WriteView, schema: &str, table: &str, column: &str) -> Result<()> {
    let Some(((vs, vn), _)) = dependents(w, schema, table, Some(column))?.into_iter().next() else { return Ok(()) };
    if let Some(p) = PolicyName::of(&vs, &vn) {
        let mut e = sql_err("0A000", "cannot alter type of a column used in a policy definition");
        let on = display_object(p.schema, p.table);
        set_detail(&mut e, format!("policy {} on table {on} depends on column \"{column}\"", quote_ident(p.policy)));
        return Err(e);
    }
    let mut e = sql_err("0A000", "cannot alter type of a column used by a view or rule");
    set_detail(&mut e, format!("rule _RETURN on {} {} depends on column \"{column}\"", kind(w, &vs, &vn)?, display_object(&vs, &vn)));
    Err(e)
}

/// Schemat i nazwa.
type RelRef<'a> = (&'a str, &'a str);

/// Tekst widoku przeczytany jeszcze raz: co i gdzie w nim stoi.
struct Reread {
    tokens: Vec<Token>,
    rec: Recorder,
    /// Relacja, która nie może dostać aliasu: tabela polityki (stoi na końcu jej tekstu, a warunki czytają ją także przy zapisie wiersza).
    /// Kolumny tej tabeli mają w tekście zawsze jej nazwę, więc nowe nazwy i tak jej nie szkodzą.
    fixed: Option<usize>,
}

fn reread(w: &mut WriteView, env: Env, v: &View) -> Result<Reread> {
    let _guard = privileges::trusted();
    let session = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_plain_operators().with_recorder();
    let _literals = zone::literals(zone::Literals::Utc);
    plan::select(env.context(&session), &v.query, &[])?;
    let rec = session.into_recorder();
    let last = rec.relations.borrow().iter().enumerate().max_by_key(|(_, r)| r.pos).map(|(i, _)| i);
    Ok(Reread { tokens: tokenize(&v.text)?, rec, fixed: last.filter(|_| v.policy.is_some()) })
}

/// Widok z tekstem, w którym nowa nazwa kolumny `new` niczego nie zmieni: każda kolumna ma nazwę tabeli, a `NATURAL` jest zamienione
/// na `USING`. Nowe widoki takie są od razu; te ze starszych wersji poprawiamy tutaj.
fn settled(w: &mut WriteView, env: Env, v: &View, new: &str) -> Result<(View, Reread)> {
    let read = reread(w, env, v)?;
    let word = |t: &Token, word: &str| matches!(&t.tok, Tok::Word(w) | Tok::Quoted(w) if w == word);
    if read.rec.naturals.borrow().is_empty() && !read.tokens.iter().any(|t| word(t, new)) {
        return Ok((v.clone(), read));
    }
    let text = normalize(&v.text, &read.rec)?;
    if text == v.text {
        return Ok((v.clone(), read));
    }
    let v = with_text(v, text, v.deps.clone())?;
    let read = reread(w, env, &v)?;
    Ok((v, read))
}

/// Ten sam widok z innym tekstem i zależnościami.
fn with_text(v: &View, text: String, deps: Vec<Dependency>) -> Result<View> {
    let new = View::new(v.schema.clone(), v.name.clone(), text, v.columns.clone(), deps, v.options, v.materialized)
        .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
    Ok(new.replacing(v))
}

/// Podaje kolumnom relacji `r` nazwy `names` za aliasem (`FROM t AS x(a, b)`), jak robi to PostgreSQL. Reszta tekstu widoku widzi
/// wtedy stare nazwy, cokolwiek stanie się z kolumnami tabeli.
fn name_columns(read: &Reread, relation: usize, names: &[String], edits: &mut Vec<(usize, usize, String)>) -> Result<()> {
    let r = &read.rec.relations.borrow()[relation];
    let tokens = &read.tokens;
    let (_, mut end) = relation_span(tokens, r.pos)?;
    let mut next = tokens.iter().position(|t| t.pos >= end).unwrap_or(tokens.len());
    let is_op = |i: usize, op: &str| matches!(tokens.get(i).map(|t| &t.tok), Some(Tok::Op(o)) if *o == op);
    if is_op(next, "*") {
        end = tokens[next].end;
        next += 1;
    }
    let list = match names {
        [] => String::new(),
        _ => format!("({})", names.iter().map(|n| quote_ident(n)).collect::<Vec<_>>().join(", ")),
    };
    if !r.aliased {
        edits.push((end, end, format!(" AS {}{list}", quote_ident(&r.visible))));
        // z aliasem tabeli nie da się już wskazać przez schemat
        let refs = read.rec.refs.borrow();
        for q in refs.iter().filter(|c| c.relation == relation).filter_map(|c| c.qualifier) {
            let i = token_at(tokens, q)?;
            if i >= 2 && is_op(i - 1, ".") {
                edits.push((tokens[i - 2].pos, q, String::new()));
            }
        }
        return Ok(());
    }
    if matches!(tokens.get(next).map(|t| &t.tok), Some(Tok::Word(w)) if w == "as") {
        next += 1;
    }
    let after = tokens.get(next).map(|t| t.end).ok_or_else(|| sql_err("XX000", "view text does not match its definition"))?;
    let close = if is_op(next + 1, "(") { (next + 1..tokens.len()).find(|&i| is_op(i, ")")).map(|i| tokens[i].end) } else { None };
    edits.push((after, close.unwrap_or(after), list));
    Ok(())
}

/// Relacje widoku, które są tabelą albo widokiem `(schema, name)`: numer, nazwy widocznych kolumn i ile z nich podaje alias.
fn occurrences(rec: &Recorder, schema: &str, name: &str) -> Vec<(usize, Vec<String>, usize)> {
    let relations = rec.relations.borrow();
    let same = relations.iter().enumerate().filter(|(_, r)| r.schema == schema && r.name == name && !r.visible.is_empty());
    same.map(|(i, r)| (i, r.table.columns.iter().map(|c| c.name.clone()).collect(), r.table.renamed.as_ref().map_or(0, |x| x.1))).collect()
}

/// Przed dopisaniem kolumny `new` do relacji: widok, w którym ta nazwa już coś znaczy (jest w `USING` albo za aliasem), dostaje dla nowej
/// kolumny inną nazwę.
pub fn before_add_column(w: &mut WriteView, env: Env, schema: &str, relation: &str, new: &str) -> Result<()> {
    for v in catalog::load_queries(&mut *w)?.iter().filter(|v| v.uses(schema, relation, None)) {
        let (settled, read) = settled(w, env, v, new)?;
        let mut edits = Vec::new();
        for (i, mut names, _) in occurrences(&read.rec, schema, relation) {
            let taken = |n: &str, names: &[String]| read.rec.joined.borrow().contains(n) || names.iter().any(|x| x == n);
            if read.fixed != Some(i) && taken(new, &names) {
                let free = (1..).map(|k| format!("{new}_{k}")).find(|n| !taken(n, &names)).expect("some number is free");
                names.push(free);
                name_columns(&read, i, &names, &mut edits)?;
            }
        }
        if !edits.is_empty() || settled.text != v.text {
            let text = apply(&settled.text, edits)?;
            catalog::save_view(w, &with_text(&settled, text, settled.deps.clone())?)?;
        }
    }
    Ok(())
}

/// Przed usunięciem kolumny numer `column`: znika też jej nazwa z list za aliasami, bo te idą po kolei.
fn before_drop_column(w: &mut WriteView, env: Env, schema: &str, relation: &str, column: usize) -> Result<()> {
    for v in catalog::load_queries(&mut *w)?.iter().filter(|v| v.uses(schema, relation, None)) {
        let read = reread(w, env, v)?;
        let mut edits = Vec::new();
        for (i, mut names, given) in occurrences(&read.rec, schema, relation) {
            if column < given {
                names.truncate(given);
                names.remove(column);
                name_columns(&read, i, &names, &mut edits)?;
            }
        }
        if !edits.is_empty() {
            catalog::save_view(w, &with_text(v, apply(&v.text, edits)?, v.deps.clone())?)?;
        }
    }
    Ok(())
}

/// Poprawia teksty i zależności widoków przed zmianą nazwy relacji (`column = None`) albo jej kolumny.
pub fn before_rename(w: &mut WriteView, env: Env, schema: &str, relation: &str, column: Option<&str>, new: &str) -> Result<()> {
    let views = catalog::load_queries(&mut *w)?;
    for old in views.iter().filter(|v| v.uses(schema, relation, None)) {
        let (v, read) = match column {
            None => (old.clone(), reread(w, env, old)?),
            Some(_) => settled(w, env, old, new)?,
        };
        let mut edits = Vec::new();
        match column {
            None => rename_relation(&read, schema, relation, new, &mut edits)?,
            Some(c) => rename_column(&read, &v.name, (schema, relation), c, new, &mut edits)?,
        }
        if edits.is_empty() && v.text == old.text && !v.uses(schema, relation, column) {
            continue;
        }
        let text = apply(&v.text, edits)?;
        let mut deps = v.deps.clone();
        for d in deps.iter_mut().filter(|d| d.schema == schema && d.relation == relation) {
            match column {
                None => d.relation = new.to_string(),
                Some(old) => d.columns.iter_mut().filter(|c| *c == old).for_each(|c| *c = new.to_string()),
            }
        }
        catalog::save_view(w, &with_text(&v, text, deps)?)?;
    }
    if column.is_none() {
        routine::before_relation_rename(w, schema, relation, new)?;
    }
    Ok(())
}

fn rename_relation(read: &Reread, schema: &str, old: &str, new: &str, edits: &mut Vec<(usize, usize, String)>) -> Result<()> {
    let Reread { tokens, rec, .. } = read;
    let relations = rec.relations.borrow();
    // nowa nazwa stoi już w tekście (inna tabela, alias, WITH...): relacja zachowuje starą jako alias, żeby się nie pomyliły
    let taken = tokens.iter().any(|t| matches!(&t.tok, Tok::Word(w) | Tok::Quoted(w) if w == new));
    for (i, r) in relations.iter().enumerate().filter(|(_, r)| r.schema == schema && r.name == old) {
        let (start, end) = relation_span(tokens, r.pos)?;
        edits.push((start, end, qualified_ident(schema, new)));
        if taken && !r.aliased {
            name_columns(read, i, &[], edits)?;
        }
    }
    if taken {
        return Ok(());
    }
    for c in rec.refs.borrow().iter() {
        let r = &relations[c.relation];
        if let (Some(q), true, false) = (c.qualifier, r.schema == schema && r.name == old, r.aliased) {
            edits.push((q, tokens[token_at(tokens, q)?].end, quote_ident(new)));
        }
    }
    for &(relation, pos) in rec.wholes.borrow().iter() {
        let r = &relations[relation];
        if r.schema == schema && r.name == old && !r.aliased {
            edits.push((pos, tokens[token_at(tokens, pos)?].end, quote_ident(new)));
        }
    }
    Ok(())
}

fn rename_column(read: &Reread, view: &str, (schema, relation): RelRef, old: &str, new: &str, edits: &mut Vec<(usize, usize, String)>) -> Result<()> {
    let Reread { tokens, rec, .. } = read;
    let relations = rec.relations.borrow();
    let whole = rec.wholes.borrow().iter().any(|&(r, _)| relations[r].schema == schema && relations[r].name == relation);
    if whole && field_by_name(tokens, old, rec) {
        let msg = format!("renaming column \"{old}\" is not supported yet: view \"{view}\" reads it from a whole-row value");
        return Err(sql_err("0A000", msg));
    }
    if rec.row_types.borrow().iter().any(|(s, n)| s == schema && n == relation) {
        let msg = format!("renaming column \"{old}\" is not supported yet: view \"{view}\" uses the row type of \"{relation}\"");
        return Err(sql_err("0A000", msg));
    }
    let refs = rec.refs.borrow();
    for (i, mut names, given) in occurrences(rec, schema, relation) {
        let Some(at) = relations[i].table.real().column(old) else { continue };
        if at < given {
            continue; // alias i tak podaje własną nazwę
        }
        let own = || refs.iter().filter(|c| c.relation == i && c.column == old);
        // Kolumna z `USING` musi się nazywać tak samo po obu stronach, a nowa nazwa mogłaby się z czymś pomylić: tabela dostaje wtedy
        // alias ze starymi nazwami.
        let clash = own().any(|c| c.in_using) || rec.joined.borrow().contains(new) || names.iter().any(|n| n == new);
        if clash && read.fixed != Some(i) {
            names.truncate(at + 1);
            name_columns(read, i, &names, edits)?;
            continue;
        }
        for pos in own().filter_map(|c| c.pos) {
            edits.push((pos, tokens[token_at(tokens, pos)?].end, quote_ident(new)));
            // element listy SELECT nazwany od tej kolumny zachowuje nazwę (jak w PostgreSQL: `t.nowa AS stara`)
            if let Some(&(_, end)) = rec.items.borrow().iter().find(|(p, _)| *p == pos) {
                edits.push((end, end, format!(" AS {}", quote_ident(old))));
            }
        }
    }
    Ok(())
}

/// Czy w tekście jest `(wyrażenie).nazwa`, którego nie rozpoznaliśmy jako kolumny tabeli?
fn field_by_name(tokens: &[Token], name: &str, rec: &Recorder) -> bool {
    tokens.windows(3).any(|t| {
        matches!(&t[0].tok, Tok::Op(")" | "]"))
            && matches!(&t[1].tok, Tok::Op("."))
            && matches!(&t[2].tok, Tok::Word(w) | Tok::Quoted(w) if w == name)
            && !rec.refs.borrow().iter().any(|c| c.pos == Some(t[2].pos))
    })
}

/// Poprawia teksty i zależności widoków przed przeniesieniem relacji `(old_schema, relation)` do `new_schema`.
pub fn before_set_schema(w: &mut WriteView, env: Env, old_schema: &str, relation: &str, new_schema: &str) -> Result<()> {
    let views = catalog::load_queries(&mut *w)?;
    for v in views.iter().filter(|v| v.uses(old_schema, relation, None)) {
        let _guard = privileges::trusted();
        let session = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_plain_operators().with_recorder();
        let _literals = zone::literals(zone::Literals::Utc);
        plan::select(env.context(&session), &v.query, &[])?;
        let rec = session.into_recorder();
        let tokens = tokenize(&v.text)?;
        let relations = rec.relations.borrow();
        let mut edits = Vec::new();
        for r in relations.iter().filter(|r| r.schema == old_schema && r.name == relation) {
            if let Ok((start, end)) = relation_span(&tokens, r.pos) {
                edits.push((start, end, qualified_ident(new_schema, relation)));
            }
        }
        for c in rec.refs.borrow().iter().filter(|c| relations[c.relation].schema == old_schema && relations[c.relation].name == relation) {
            let Some(i) = c.qualifier.map(|q| token_at(&tokens, q)).transpose()? else { continue };
            if i >= 2 && matches!(&tokens[i - 1].tok, Tok::Op(".")) {
                edits.push((tokens[i - 2].pos, tokens[i - 2].end, quote_ident(new_schema)));
            }
        }
        let text = apply(&v.text, edits)?;
        let mut deps = v.deps.clone();
        for d in deps.iter_mut().filter(|d| d.schema == old_schema && d.relation == relation) {
            d.schema = new_schema.to_string();
        }
        let view = View::new(v.schema.clone(), v.name.clone(), text, v.columns.clone(), deps, v.options, v.materialized)
            .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
        catalog::save_view(w, &view.replacing(v))?;
    }
    routine::before_relation_set_schema(w, old_schema, relation, new_schema)?;
    Ok(())
}

/// Poprawia teksty i zależności widoków przed zmianą nazwy schematu `old_schema` → `new_schema`.
/// Wołać, zanim obiekty zostaną przeniesione pod nową nazwę schematu (gdy `v.query` wciąż się planuje).
pub fn before_schema_rename(w: &mut WriteView, env: Env, old_schema: &str, new_schema: &str) -> Result<()> {
    let views = catalog::load_queries(&mut *w)?;
    for v in &views {
        let _guard = privileges::trusted();
        let session = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_plain_operators().with_recorder();
        let _literals = zone::literals(zone::Literals::Utc);
        let Ok(_) = plan::select(env.context(&session), &v.query, &[]) else {
            // Jeśli widok nie zależy od tego schematu, nie ruszamy go; w przeciwnym razie błąd
            if v.deps.iter().any(|d| d.schema == old_schema) {
                plan::select(env.context(&session), &v.query, &[])?;
            }
            continue;
        };
        let rec = session.into_recorder();
        let tokens = tokenize(&v.text)?;
        let mut edits = Vec::new();
        for r in rec.relations.borrow().iter().filter(|r| r.schema == old_schema) {
            if let Ok((start, end)) = relation_span(&tokens, r.pos) {
                edits.push((start, end, qualified_ident(new_schema, &r.name)));
            }
        }
        for (pos, _s, n) in rec.func_calls.borrow().iter().filter(|(_, s, _)| s == old_schema) {
            if let Ok((start, end)) = relation_span(&tokens, *pos) {
                edits.push((start, end, qualified_ident(new_schema, n)));
            }
        }
        for (pos, _s, n) in rec.collations.borrow().iter().filter(|(_, s, _)| s == old_schema) {
            if let Ok((start, end)) = relation_span(&tokens, *pos) {
                edits.push((start, end, qualified_ident(new_schema, n)));
            }
        }
        for (pos, _s, n) in rec.types.borrow().iter().filter(|(_, s, _)| s == old_schema) {
            if let Ok((start, end)) = relation_span(&tokens, *pos) {
                edits.push((start, end, qualified_ident(new_schema, n)));
            }
        }
        let dep_changed = v.deps.iter().any(|d| d.schema == old_schema);
        if edits.is_empty() && !dep_changed {
            continue;
        }
        let text = apply(&v.text, edits)?;
        let mut deps = v.deps.clone();
        for d in deps.iter_mut().filter(|d| d.schema == old_schema) {
            d.schema = new_schema.to_string();
        }
        let view = View::new(v.schema.clone(), v.name.clone(), text, v.columns.clone(), deps, v.options, v.materialized)
            .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
        catalog::save_view(w, &view.replacing(v))?;
    }
    Ok(())
}

/// Poprawia w widokach i politykach operatory `OPERATOR(from.znak)`, które zaraz znajdą się w schemacie `to`.
pub fn operator_moved(w: &mut WriteView, from: &str, symbol: &str, to: &str) -> Result<()> {
    references_moved(w, &|k, s, n| (k == names::Kind::Operator && s == from && n == symbol).then(|| [to.into(), n.into()]))
}

/// To samo dla konfiguracji albo słownika (`[schemat, nazwa]`).
pub fn reference_moved(w: &mut WriteView, kind: names::Kind, from: [&str; 2], to: [&str; 2]) -> Result<()> {
    references_moved(w, &|k, s, n| (k == kind && [s, n] == from).then(|| to.map(String::from)))
}

/// To samo dla wszystkiego ze schematu, który zmienia nazwę.
pub fn references_renamed(w: &mut WriteView, from: &str, to: &str) -> Result<()> {
    references_moved(w, &|_, s, n| (s == from).then(|| [to.into(), n.into()]))
}

fn references_moved(w: &mut WriteView, to: &names::NewPlace) -> Result<()> {
    for v in catalog::load_queries(&mut *w)? {
        let Some(text) = names::move_references(&v.text, to)? else { continue };
        let view = View::new(v.schema.clone(), v.name.clone(), text, v.columns.clone(), v.deps.clone(), v.options, v.materialized)
            .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
        catalog::save_view(w, &view.replacing(&v))?;
    }
    Ok(())
}

/// Poprawia w widokach wywołania funkcji, która zaraz zmieni schemat albo nazwę (`[schemat, nazwa]`). Wynik widoku ma się nie
/// zmienić, więc gdy nazwa funkcji była nazwą kolumny albo tabeli w FROM, dopisujemy ją jako alias.
pub fn before_function_move(w: &mut WriteView, env: Env, moves: &[([&str; 2], [&str; 2])]) -> Result<()> {
    if moves.is_empty() {
        return Ok(());
    }
    let views = catalog::load_queries(&mut *w)?;
    for v in &views {
        let _guard = privileges::trusted();
        let session = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_plain_operators().with_recorder();
        let _literals = zone::literals(zone::Literals::Utc);
        if plan::select(env.context(&session), &v.query, &[]).is_err() {
            continue;
        }
        let rec = session.into_recorder();
        let tokens = tokenize(&v.text)?;
        let mut edits = Vec::new();
        for (pos, schema, name) in rec.func_calls.borrow().iter() {
            if let Some(&(from, to)) = moves.iter().find(|m| [schema, name] == m.0) {
                rename_call(&rec, &tokens, *pos, from, to, &v.name, &mut edits)?;
            }
        }
        if edits.is_empty() {
            continue;
        }
        let text = apply(&v.text, edits)?;
        let view = View::new(v.schema.clone(), v.name.clone(), text, v.columns.clone(), v.deps.clone(), v.options, v.materialized)
            .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
        catalog::save_view(w, &view.replacing(v))?;
    }
    Ok(())
}

/// Nowa nazwa w miejscu `pos`, a gdy od starej wzięła nazwę kolumna albo tabela z FROM, także alias ze starą.
fn rename_call(rec: &Recorder, tokens: &[Token], pos: usize, from: [&str; 2], to: [&str; 2], view: &str, edits: &mut Vec<(usize, usize, String)>) -> Result<()> {
    let Ok((start, end)) = relation_span(tokens, pos) else { return Ok(()) };
    edits.push((start, end, qualified_ident(to[0], to[1])));
    if from[1] == to[1] {
        return Ok(());
    }
    let alias = format!(" AS {}", quote_ident(from[1]));
    if let Some(&(_, end)) = rec.call_items.borrow().iter().find(|(p, _)| *p == pos) {
        edits.push((end, end, alias));
    } else if let Some((_, together)) = rec.scans.borrow().iter().find(|(p, _)| *p == pos) {
        if *together {
            let msg = format!("renaming function \"{}\" is not supported yet: view \"{view}\" uses it in ROWS FROM", from[1]);
            return Err(sql_err("0A000", msg));
        }
        let end = call_end(tokens, end)?;
        edits.push((end, end, alias));
    }
    Ok(())
}

/// Koniec wywołania w FROM, którego nazwa kończy się w `name_end`: za nawiasem i `WITH ORDINALITY`.
fn call_end(tokens: &[Token], name_end: usize) -> Result<usize> {
    let mut depth = 0;
    for (i, t) in tokens.iter().enumerate().filter(|(_, t)| t.pos >= name_end) {
        match t.tok {
            Tok::Op("(") => depth += 1,
            Tok::Op(")") => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            let numbered = matches!(tokens.get(i + 2), Some(t) if matches!(&t.tok, Tok::Word(w) if w == "ordinality"));
            return Ok(if numbered { tokens[i + 2].end } else { t.end });
        }
    }
    Err(sql_err("XX000", "view text does not match its definition"))
}

/// Poprawia odwołania do przenoszonego typu użytkownika w tekstach widoków.
pub fn before_type_set_schema(w: &mut WriteView, env: Env, old_schema: &str, name: &str, new_schema: &str) -> Result<()> {
    before_type_move(w, env, [old_schema, name], [new_schema, name])
}

/// Poprawia odwołania do przemianowanego typu użytkownika w tekstach widoków.
pub fn before_type_rename(w: &mut WriteView, env: Env, schema: &str, old_name: &str, new_name: &str) -> Result<()> {
    before_type_move(w, env, [schema, old_name], [schema, new_name])
}

/// Nowa nazwa albo schemat typu (`[schemat, nazwa]`), także tam, gdzie nazwa zakresu jest wołana jak funkcja.
pub fn before_type_move(w: &mut WriteView, env: Env, from: [&str; 2], to: [&str; 2]) -> Result<()> {
    let views = catalog::load_queries(&mut *w)?;
    for v in &views {
        let _guard = privileges::trusted();
        let session = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_plain_operators().with_recorder();
        let _literals = zone::literals(zone::Literals::Utc);
        if plan::select(env.context(&session), &v.query, &[]).is_err() {
            continue;
        }
        let rec = session.into_recorder();
        let tokens = tokenize(&v.text)?;
        let mut edits = Vec::new();
        for (pos, ..) in rec.types.borrow().iter().filter(|(_, s, n)| [s, n] == from) {
            rename_call(&rec, &tokens, *pos, from, to, &v.name, &mut edits)?;
        }
        if edits.is_empty() {
            continue;
        }
        let text = apply(&v.text, edits)?;
        let view = View::new(v.schema.clone(), v.name.clone(), text, v.columns.clone(), v.deps.clone(), v.options, v.materialized)
            .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
        catalog::save_view(w, &view.replacing(v))?;
    }
    Ok(())
}

/// Poprawia odwołania do przenoszonego sortowania w tekstach widoków.
pub fn before_collation_set_schema(w: &mut WriteView, env: Env, old_schema: &str, name: &str, new_schema: &str) -> Result<()> {
    let views = catalog::load_queries(&mut *w)?;
    for v in &views {
        let _guard = privileges::trusted();
        let session = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_plain_operators().with_recorder();
        let _literals = zone::literals(zone::Literals::Utc);
        if plan::select(env.context(&session), &v.query, &[]).is_err() {
            continue;
        }
        let rec = session.into_recorder();
        let tokens = tokenize(&v.text)?;
        let mut edits = Vec::new();
        for (pos, _s, n) in rec.collations.borrow().iter().filter(|(_, s, n)| s == old_schema && n == name) {
            if let Ok((start, end)) = relation_span(&tokens, *pos) {
                edits.push((start, end, qualified_ident(new_schema, n)));
            }
        }
        if edits.is_empty() {
            continue;
        }
        let text = apply(&v.text, edits)?;
        let view = View::new(v.schema.clone(), v.name.clone(), text, v.columns.clone(), v.deps.clone(), v.options, v.materialized)
            .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
        catalog::save_view(w, &view.replacing(v))?;
    }
    Ok(())
}

/// `DROP VIEW` albo `DROP MATERIALIZED VIEW` (`materialized`).
pub fn drop_views(w: &mut WriteView, env: Env, names: &[ObjectName], if_exists: bool, cascade: bool, materialized: bool) -> Result<()> {
    let what = if materialized { "materialized view" } else { "view" };
    let mut targets: Vec<RelKey> = Vec::new();
    for n in names {
        let v = match env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), n) {
            Ok(Some(v)) => Some(v),
            Ok(None) => None,
            Err(Error::Sql(e)) if e.code == "3F000" && if_exists => continue,
            Err(e) => return Err(e),
        };
        let t = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n).ok().flatten();
        match v {
            Some(v) if v.materialized == materialized => targets.push((v.schema.clone(), v.name.clone())),
            Some(v) if v.materialized => {
                return Err(not_a(&n.name, what).with_hint("Use DROP MATERIALIZED VIEW to remove a materialized view."));
            }
            Some(_) => return Err(not_a(&n.name, what).with_hint("Use DROP VIEW to remove a view.")),
            None if t.is_some() => {
                return Err(not_a(&n.name, what).with_hint("Use DROP TABLE to remove a table."));
            }
            None if if_exists => continue,
            None => return Err(sql_err_at("42P01", format!("{what} \"{}\" does not exist", n.name.text), n.pos())),
        }
    }
    for (s, rel) in &targets {
        if catalog::load_view(&mut *w, s, rel)?.is_none() {
            continue;
        }
        env.check_unused(w, s, rel, if materialized { "DROP MATERIALIZED VIEW" } else { "DROP VIEW" })?;
        before_drop(w, env, s, rel, None, cascade, &targets)?;
        drop_relation(w, s, rel)?;
    }
    Ok(())
}

/// `ALTER VIEW` (`materialized = Some(false)`), `ALTER MATERIALIZED VIEW` (`Some(true)`) i `ALTER TABLE ... RENAME`
/// na widoku (`None` – pasuje każdy rodzaj).
pub fn alter_view(
    w: &mut WriteView,
    env: Env,
    name: &ObjectName,
    if_exists: bool,
    rename: (Option<&Name>, &Name),
    materialized: Option<bool>,
) -> Result<()> {
    let what = if materialized == Some(true) { "materialized view" } else { "view" };
    let v = match env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), name) {
        Ok(v) => v,
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(()),
        Err(e) => return Err(e),
    };
    if let Some(v) = &v
        && materialized.is_none_or(|m| m == v.materialized)
        && v.materialized
    {
        let mut t = catalog::load(&mut *w, &v.schema, &v.name)?
            .ok_or_else(|| Error::Corruption(format!("materialized view \"{}\" has no table", v.name)))?;
        let action = match rename {
            (None, new) => Alter::RenameTable(new.clone()),
            (Some(old), new) => Alter::RenameColumn(old.clone(), new.clone()),
        };
        return super::ddl::alter_matview(w, env, &mut t, &action);
    }
    let t = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), name).ok().flatten();
    let has_v = v.is_some();
    let Some(v) = v.filter(|v| materialized.is_none_or(|m| m == v.materialized)) else {
        if t.is_some() || has_v {
            return Err(not_a(&name.name, what));
        }
        return match if_exists {
            true => Ok(()),
            false => Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", name.name.text), name.pos())),
        };
    };
    let (old, new) = rename;
    let cmd = if old.is_some() { "ALTER VIEW RENAME COLUMN" } else { "ALTER VIEW RENAME" };
    env.check_unused(w, &v.schema, &v.name, cmd)?;
    match old {
        None => {
            if catalog::name_taken(&mut *w, &v.schema, &new.text)? {
                return Err(sql_err_at("42P07", format!("relation \"{}\" already exists", new.text), new.pos));
            }
            if catalog::type_exists(&mut *w, &v.schema, &new.text)? {
                return Err(sql_err_at("42710", format!("type \"{}\" already exists", new.text), new.pos));
            }
            before_rename(w, env, &v.schema, &v.name, None, &new.text)?;
            let v = catalog::load_view(&mut *w, &v.schema, &v.name)?.ok_or_else(|| sql_err("XX000", "view disappeared"))?;
            catalog::drop_view(w, &v.schema, &v.name)?;
            privileges::moved(w, &catalog::view_key(&v.schema, &v.name), &catalog::view_key(&v.schema, &new.text))?;
            let renamed = View::new(v.schema.clone(), new.text.clone(), v.text.clone(), v.columns.clone(), v.deps.clone(), v.options, v.materialized)
                .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
            catalog::save_view(w, &renamed.replacing(&v))
        }
        Some(old) => {
            let Some(i) = v.columns.iter().position(|c| c.name == old.text) else {
                let msg = format!("column \"{}\" does not exist", old.text);
                return Err(sql_err_at("42703", msg, old.pos));
            };
            if v.columns.iter().any(|c| c.name == new.text) {
                let msg = format!("column \"{}\" of relation \"{}\" already exists", new.text, v.name);
                return Err(sql_err_at("42701", msg, new.pos));
            }
            before_rename(w, env, &v.schema, &v.name, Some(&old.text), &new.text)?;
            let v = catalog::load_view(&mut *w, &v.schema, &v.name)?.ok_or_else(|| sql_err("XX000", "view disappeared"))?;
            let mut columns = v.columns.clone();
            columns[i].name = new.text.clone();
            let renamed = View::new(v.schema.clone(), v.name.clone(), v.text.clone(), columns, v.deps.clone(), v.options, v.materialized)
                .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
            catalog::save_view(w, &renamed.replacing(&v))?;
            privileges::column_renamed(w, &catalog::view_key(&v.schema, &v.name), &old.text, &new.text)
        }
    }
}

/// `"v" is not a table` (przy DROP z podpowiedzią, np. `Use DROP VIEW to remove a view.`).
pub fn not_a(n: &Name, what: &str) -> Error {
    sql_err_at("42809", format!("\"{}\" is not {} {what}", n.text, if what == "index" { "an" } else { "a" }), n.pos)
}

/// Sprawdza zapisane widoki (dla `check_database`): tekst, zależności od istniejących relacji i kolumn.
pub fn check(p: &mut dyn crate::pager::PageRead) -> Result<()> {
    let tables = catalog::load_all(&mut *p)?;
    let views = catalog::load_all_views(&mut *p)?;
    for t in tables.iter().filter(|t| t.materialized.is_some()) {
        if !views.iter().any(|v| v.schema == t.schema && v.name == t.name && v.materialized) {
            return Err(Error::Corruption(format!("materialized view \"{}\" has no query", display_object(&t.schema, &t.name))));
        }
    }
    let policies = catalog::load_all_policies(&mut *p)?;
    for v in views.iter().chain(&policies) {
        let vshown = display_object(&v.schema, &v.name);
        if let Some(p) = v.policy_name()
            && !tables.iter().any(|t| t.schema == p.schema && t.name == p.table && t.materialized.is_none())
        {
            return Err(Error::Corruption(format!("policy {vshown} belongs to a missing table")));
        }
        if v.materialized {
            let t = tables.iter().find(|t| t.schema == v.schema && t.name == v.name && t.materialized.is_some());
            let t = t.ok_or_else(|| Error::Corruption(format!("materialized view \"{vshown}\" has no table")))?;
            let same = |(c, x): (&Column, &ColumnInfo)| c.name == x.name && c.ty == x.data_type && !c.not_null;
            if t.columns.len() != v.columns.len() || !t.columns.iter().zip(&v.columns).all(same) || !t.primary_key.is_empty() {
                return Err(Error::Corruption(format!("materialized view \"{vshown}\" does not match its table")));
            }
        } else if tables.iter().any(|t| t.schema == v.schema && t.name == v.name) {
            return Err(Error::Corruption(format!("view \"{vshown}\" has the name of a table")));
        }
        for d in &v.deps {
            let dshown = display_object(&d.schema, &d.relation);
            let columns: Vec<&str> = match (
                tables.iter().find(|t| t.schema == d.schema && t.name == d.relation),
                views.iter().find(|x| x.schema == d.schema && x.name == d.relation),
            ) {
                (Some(t), None) => t.columns.iter().map(|c| c.name.as_str()).collect(),
                (Some(t), Some(x)) if x.materialized => t.columns.iter().map(|c| c.name.as_str()).collect(),
                (None, Some(x)) => x.columns.iter().map(|c| c.name.as_str()).collect(),
                _ => return Err(Error::Corruption(format!("view \"{vshown}\" depends on a missing relation \"{dshown}\""))),
            };
            if let Some(c) = d.columns.iter().find(|c| !columns.contains(&c.as_str())) {
                return Err(Error::Corruption(format!("view \"{vshown}\" depends on a missing column \"{c}\" of \"{dshown}\"")));
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------ zapis przez widok (krok 2)

/// Rodzaj zmiany danych przez widok (do komunikatów jak w PostgreSQL).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Insert,
    Update,
    Delete,
}

impl Op {
    fn event(self) -> u8 {
        match self {
            Op::Insert => TRIG_INSERT,
            Op::Update => TRIG_UPDATE,
            Op::Delete => TRIG_DELETE,
        }
    }

    fn on_view(self) -> &'static str {
        match self {
            Op::Insert => "insert into",
            Op::Update => "update",
            Op::Delete => "delete from",
        }
    }

    /// Podpowiedź PostgreSQL przy widoku, przez który nie da się zmieniać danych.
    fn hint(self) -> &'static str {
        match self {
            Op::Insert => "To enable inserting into the view, provide an INSTEAD OF INSERT trigger or an unconditional ON INSERT DO INSTEAD rule.",
            Op::Update => "To enable updating the view, provide an INSTEAD OF UPDATE trigger or an unconditional ON UPDATE DO INSTEAD rule.",
            Op::Delete => "To enable deleting from the view, provide an INSTEAD OF DELETE trigger or an unconditional ON DELETE DO INSTEAD rule.",
        }
    }

    fn on_column(self) -> &'static str {
        match self {
            Op::Insert => "insert into",
            _ => "update",
        }
    }
}

/// Widok, przez który zmieniamy dane, sprowadzony do jego tabeli bazowej (jak przepisanie w PostgreSQL).
///
/// Wyrażenia instrukcji wiąże się z kolumnami widoku (`shape`), potem [`Writable::remap`] zamienia je na wyrażenia
/// nad „wierszem rozszerzonym”: kolumny tabeli bazowej, a za nimi kolumny liczone (`computed`) kolejnych widoków,
/// od najgłębszego. Kolumna widoku, która jest zwykłą kolumną tabeli, wskazuje na nią i tylko taką można zmieniać.
pub struct Writable {
    pub table: Arc<Table>,
    /// Kolumny widoku jako tabela (nazwa = nazwa widoku).
    pub shape: Arc<Table>,
    /// Kolumna widoku → miejsce w wierszu rozszerzonym.
    map: Vec<usize>,
    /// Kolumny liczone; każda czyta tylko wcześniejsze miejsca wiersza rozszerzonego.
    computed: Vec<Bound>,
    /// Skąd jest kolumna liczona: (widok, kolumna) – do komunikatu o kolumnie, której nie da się zmienić.
    origin: Vec<(String, String)>,
    /// Warunki WHERE widoków (wszystkich poziomów) nad wierszem rozszerzonym.
    filter: Vec<Bound>,
    /// Warunki `CHECK OPTION`: (widok, warunek), od najgłębszego widoku – w tej kolejności sprawdza je PostgreSQL.
    checks: Vec<(String, Bound)>,
    /// Zapisy przejmują wyzwalacze `INSTEAD OF`: `table` to wtedy widok, który je ma (z jego kolumnami i wyzwalaczami, bez danych),
    /// a wiersze daje to zapytanie.
    pub instead: Option<NodeKind>,
    /// Uprawnienia właścicieli widoków do relacji pod nimi: kolumna relacji → miejsce w wierszu rozszerzonym.
    writes: Vec<(Writes, Vec<usize>)>,
    /// Polityki tabeli, które obowiązują właściciela najgłębszego widoku.
    pub rules: Option<Rules>,
    /// Wartości domyślne kolumn widoków (najwyżej jedna na miejsce).
    pub defaults: Vec<ViewDefault>,
}

/// Z czego czyta zapytanie widoku.
enum Base {
    Table(Arc<Table>),
    View(Arc<View>),
}

/// Zapytanie jednego widoku związane z kolumnami jego relacji w FROM.
struct Level {
    base: Base,
    items: Vec<Bound>,
    derivs: Vec<Derivation>,
    filter: Option<Bound>,
    writes: Option<Writes>,
    rules: Option<Rules>,
}

/// Wiąże zapytanie widoku, jeśli da się przez nie zmieniać dane; `Ok(Err(powód))` = nie da się (powód jak w PostgreSQL).
/// `columns`: zmiana wymaga choć jednej kolumny, którą można zmienić (INSERT, UPDATE).
fn bind_level(b: &Binder, q: &Select, columns: bool, insert: bool) -> Result<std::result::Result<Level, &'static str>> {
    let session = b.session.ok_or_else(|| sql_err("XX000", "view binding without a session"))?;
    let reason = if !q.with.is_empty() {
        Some("Views containing WITH are not automatically updatable.")
    } else if q.set.is_some() {
        Some("Views containing UNION, INTERSECT, or EXCEPT are not automatically updatable.")
    } else if q.distinct {
        Some("Views containing DISTINCT are not automatically updatable.")
    } else if q.is_grouped() {
        Some("Views containing GROUP BY are not automatically updatable.")
    } else if q.having.is_some() {
        Some("Views containing HAVING are not automatically updatable.")
    } else if q.limit.is_some() || q.offset.is_some() {
        Some("Views containing LIMIT or OFFSET are not automatically updatable.")
    } else {
        None
    };
    if let Some(r) = reason {
        return Ok(Err(r));
    }
    const SINGLE: &str = "Views that do not select from a single table or view are not automatically updatable.";
    let Some(From::Table(r)) = &q.from else { return Ok(Err(SINGLE)) };
    if r.system() {
        return Ok(Err(SINGLE));
    }
    if r.sample.is_some() {
        return Ok(Err("Views containing TABLESAMPLE are not automatically updatable."));
    }
    let (base, shape) = match session.view(&r.name)? {
        Some(v) if v.materialized => return Ok(Err(SINGLE)),
        Some(v) => {
            let derivs: Vec<_> = b.subquery_columns(&v.query)?.1.into_iter().map(|c| c.1).collect();
            let mut shape = (*sets::derived_with(&v.name, &[], v.columns.clone(), &derivs, 0)?).clone();
            shape.schema = v.schema.clone();
            (Base::View(v), Arc::new(shape))
        }
        None => {
            let t = session.table(&r.name)?;
            // INSERT trafia zawsze do samej tabeli, a pozostałe zmiany także do jej dzieci
            let t = if insert { t } else { Table::named(t, r) };
            // kolumna wirtualna ma tu zostać kolumną (przez widok też wolno jej dać DEFAULT); na wyrażenie zamienia ją dopiero `expand`
            let shape = if t.has_virtual() { Arc::new(t.computing()) } else { t.clone() };
            (Base::Table(t), shape)
        }
    };
    let object = || match &base {
        Base::Table(t) => Object::table(t),
        Base::View(v) => Object::view(v),
    };
    let writes = Writes::of(session, object, &shape)?;
    let rules = match &base {
        Base::Table(t) => Rules::of(session, t)?,
        Base::View(_) => None,
    };
    let shape = privileges::readable(session, object, shape, false)?;
    let visible = r.alias.as_deref().unwrap_or(&r.name.name.text);
    let shape = Table::with_names(shape, visible, &r.columns, r.name.pos())?;
    let tables = [ScopeTable { schema: r.alias.is_none().then_some(shape.schema.as_str()), visible, table: &shape, offset: 0, row: TableRow::Rows }];
    let aggregates = RefCell::new(Vec::new());
    let windows = RefCell::new(Vec::new());
    let srfs = RefCell::new(Vec::new());
    let b = Binder { tables: &tables, aggregates: Some(&aggregates), windows: Ok(&windows), srfs: Ok(&srfs), named_windows: &q.windows, ..*b };
    let (items, derivs, _, _) = plan::bind_items_with_derivations(&b, &q.items, &[])?;
    if !aggregates.borrow().is_empty() {
        return Ok(Err("Views that return aggregate functions are not automatically updatable."));
    }
    if !windows.borrow().is_empty() {
        return Ok(Err("Views that return window functions are not automatically updatable."));
    }
    if !srfs.borrow().is_empty() {
        return Ok(Err("Views that return set-returning functions are not automatically updatable."));
    }
    if columns && !items.iter().any(|e| matches!(e, Bound::Column(_))) {
        return Ok(Err("Views that have no updatable columns are not automatically updatable."));
    }
    let b = Binder { aggregates: None, srfs: Err(expand::NOT_HERE), ..b };
    let filter = q.filter.as_ref().map(|f| b.boolean(f, "WHERE")).transpose()?;
    Ok(Ok(Level { base, items, derivs, filter, writes, rules }))
}

/// Wartość domyślna kolumny widoku, przez który idzie zapis.
pub struct ViewDefault {
    /// Miejsce w wierszu rozszerzonym (kolumna tabeli albo wartość liczona).
    pub slot: usize,
    pub column: String,
    pub expr: Expr,
    /// Schemat widoku, w którym jest zapisana.
    pub schema: String,
}

/// Jak traktować wyzwalacze `INSTEAD OF`.
#[derive(Clone, Copy)]
enum Instead {
    /// Pomijać (`information_schema`).
    Ignore,
    /// Widok z wyzwalaczami na wszystkie te zdarzenia jest celem zapisu.
    Events(u8),
    /// To samo dla zdarzeń z `MERGE`; wyzwalacze tylko na część z nich to błąd.
    Merge(u8),
}

/// `above`: widok nad tym ma `CASCADED CHECK OPTION` (albo sam jest pod takim).
fn resolve(b: &Binder, v: &View, op: Op, instead: Instead, above: bool, depth: usize) -> Result<Writable> {
    if depth >= MAX_DEPTH {
        return Err(sql_err("54001", format!("views nested more than {MAX_DEPTH} levels deep")));
    }
    if let Instead::Events(events) | Instead::Merge(events) = instead {
        let has = v.triggers.iter().filter(|tr| tr.timing == TriggerTiming::InsteadOf).fold(0, |all, tr| all | tr.events);
        if has != 0 && events & !has == 0 {
            return triggered(b, v);
        }
        if matches!(instead, Instead::Merge(_)) && events & has != 0 {
            return Err(sql_err("0A000", format!("cannot merge into view \"{}\"", v.name))
                .with_detail("MERGE is not supported for views with INSTEAD OF triggers for some actions but not all.")
                .with_hint("To enable merging into the view, either provide a full set of INSTEAD OF triggers or drop the existing INSTEAD OF triggers."));
        }
    }
    let level = {
        let _literals = zone::literals(zone::Literals::View);
        let _guard = b.session.map(|s| privileges::as_owner(s, v)).transpose()?;
        let _plain = b.session.map(Plain::new);
        bind_level(b, &v.query, op != Op::Delete, op == Op::Insert)?
    };
    let level = level.map_err(|reason| {
        let mut e = sql_err("55000", format!("cannot {} view \"{}\"", op.on_view(), v.name));
        set_detail(&mut e, reason.into());
        e.with_hint(op.hint())
    })?;
    // jak w PostgreSQL: warunek tego widoku jest sprawdzany, gdy ma on CHECK OPTION albo leży pod CASCADED
    let checked = v.options.check.is_some() || above;
    let cascaded = v.options.check == Some(CheckOption::Cascaded) || above;
    let mut w = match level.base {
        Base::Table(t) => {
            Writable { map: (0..t.columns.len()).collect(), shape: t.clone(), table: t, computed: vec![], origin: vec![], filter: vec![], checks: vec![], instead: None, writes: vec![], rules: level.rules, defaults: vec![] }
        }
        Base::View(inner) => resolve(b, &inner, op, instead, cascaded, depth + 1)?,
    };
    if level.items.len() != v.columns.len() {
        return Err(sql_err("XX000", format!("view \"{}\" has a different number of columns than its query", v.name)));
    }
    let width = w.table.columns.len();
    let below = std::mem::take(&mut w.map);
    let table = w.table.clone();
    let remap = |e: &mut Bound| e.map_columns(0, &mut |c| expand(&table, below[c]));
    if let Some(rights) = level.writes {
        w.writes.push((rights, below.clone()));
    }
    for (e, c) in level.items.into_iter().zip(&v.columns) {
        w.map.push(match e {
            Bound::Column(c) => below[c],
            mut e => {
                remap(&mut e);
                w.computed.push(e);
                w.origin.push((v.name.clone(), c.name.clone()));
                width + w.computed.len() - 1
            }
        });
    }
    // domyślna wartość widoku wyżej wygrywa z wartością widoku pod nim i tabeli
    for ((d, c), &slot) in v.defaults.iter().zip(&v.columns).zip(&w.map) {
        if let Some((expr, _)) = d {
            w.defaults.retain(|x| x.slot != slot);
            w.defaults.push(ViewDefault { slot, column: c.name.clone(), expr: expr.clone(), schema: v.schema.clone() });
        }
    }
    if let Some(mut f) = level.filter {
        remap(&mut f);
        if checked {
            w.checks.push((v.name.clone(), f.clone()));
        }
        w.filter.push(f);
    }
    w.shape = sets::derived_with(&v.name, &[], v.columns.clone(), &level.derivs, 0)?;
    Ok(w)
}

/// Widok z wyzwalaczami `INSTEAD OF` jako cel zapisu. Warunków i `CHECK OPTION` takiego widoku nikt nie pilnuje, jak w PostgreSQL.
fn triggered(b: &Binder, v: &View) -> Result<Writable> {
    let session = b.session.ok_or_else(|| sql_err("XX000", "view binding without a session"))?;
    let cx = plan::Context { session, params: &[], reusable: false, now: b.now, outer: None, ctes: None, level: b.level, deepest: None, vars: None };
    let (shape, kind) = cx.view(v, &v.name, 0)?;
    let mut table = Table { schema: v.schema.clone(), triggers: v.triggers.clone(), ..(*shape).clone() };
    table.columns.iter_mut().zip(&v.defaults).for_each(|(c, d)| c.default = d.clone());
    let table = Arc::new(table);
    let map = (0..table.columns.len()).collect();
    Ok(Writable { shape: table.clone(), table, map, computed: vec![], origin: vec![], filter: vec![], checks: vec![], instead: Some(kind), writes: vec![], rules: None, defaults: vec![] })
}

/// Widok jako cel INSERT, UPDATE albo DELETE; błąd 55000, gdy nie da się przez niego zmieniać danych. `merge` = zdarzenia z MERGE.
pub fn writable(b: &Binder, v: &View, op: Op, merge: Option<u8>) -> Result<Writable> {
    let instead = merge.map_or(Instead::Events(op.event()), Instead::Merge);
    resolve(&Binder { ctes: None, ..*b }, v, op, instead, false, 0) // zapytanie widoku nie widzi WITH instrukcji
}

/// Czy przez widok da się zmieniać dane (`None` = nie) i które kolumny można zmieniać – dla `information_schema`.
pub fn updatability(b: &Binder, v: &View) -> Result<Option<Vec<bool>>> {
    let _guard = privileges::trusted();
    match resolve(b, v, Op::Delete, Instead::Ignore, false, 0) {
        Ok(w) => Ok(Some(w.map.iter().map(|&p| p < w.table.width()).collect())),
        Err(e) if e.sqlstate() == "55000" => Ok(None),
        Err(e) => Err(e),
    }
}

/// Miejsce `p` wiersza rozszerzonego jako wyrażenie; kolumna wirtualna tabeli to jej wyrażenie.
fn expand(table: &Table, p: usize) -> Bound {
    match table.virtuals.iter().find(|v| v.0 == p) {
        Some((_, e)) if !table.computes => e.clone(),
        _ => Bound::Column(p),
    }
}

impl Writable {
    /// Kolumna tabeli dla kolumny widoku `i`; kolumna liczona → 0A000 jak w PostgreSQL.
    pub fn base_column(&self, i: usize, op: Op) -> Result<usize> {
        let p = self.map[i];
        if p < self.table.width() {
            return Ok(p);
        }
        Err(self.computed_column(p, op))
    }

    fn computed_column(&self, p: usize, op: Op) -> Error {
        let (view, column) = match p.checked_sub(self.table.columns.len()) {
            Some(i) => (&self.origin[i].0, self.origin[i].1.as_str()),
            None => (&self.shape.name, "tableoid"),
        };
        let mut e = sql_err("0A000", format!("cannot {} column \"{column}\" of view \"{view}\"", op.on_column()));
        set_detail(&mut e, "View columns that are not columns of their base relation are not updatable.".into());
        e
    }

    /// `INSERT` przez widok wpisuje wszystkie jego wartości domyślne, więc ta z kolumny liczonej jest błędem, jak w PostgreSQL.
    pub fn check_defaults(&self) -> Result<()> {
        let width = self.table.columns.len();
        match self.defaults.iter().find(|d| d.slot >= width) {
            Some(d) => Err(self.computed_column(d.slot, Op::Insert)),
            None => Ok(()),
        }
    }

    /// Czy właściciele widoków mogą zapisać kolumnę tabeli pod kolumną widoku `i`?
    pub fn may_write(&self, i: usize, right: u16) -> Result<()> {
        self.writes.iter().try_for_each(|(w, below)| match below.iter().position(|&p| p == self.map[i]) {
            Some(c) => w.column(c, right),
            None => Ok(()),
        })
    }

    /// To samo dla `DELETE` i dla `INSERT` bez kolumn.
    pub fn may(&self, right: u16) -> Result<()> {
        self.writes.iter().try_for_each(|(w, _)| if right == privileges::DELETE { w.whole(right) } else { w.any(right) })
    }

    /// Miejsce kolumny widoku `i` w wierszu rozszerzonym.
    pub fn slot(&self, i: usize) -> usize {
        self.map[i]
    }

    /// Wyrażenie nad kolumnami widoku → wyrażenie nad wierszem rozszerzonym.
    pub fn remap(&self, e: &mut Bound) {
        e.map_columns(0, &mut |c| expand(&self.table, self.map[c]));
    }

    /// Długość wiersza rozszerzonego: kolumny tabeli bazowej i kolumny liczone.
    pub fn extended_width(&self) -> usize {
        self.table.columns.len() + self.computed.len()
    }

    /// Wiersz rozszerzony: wiersz tabeli i kolumny liczone (bez nich – sam wiersz, bez kopii).
    pub fn extend<'r>(&self, row: &'r [Value], cx: Subqueries) -> Result<Cow<'r, [Value]>> {
        if self.computed.is_empty() {
            return Ok(Cow::Borrowed(row));
        }
        let mut out = row.to_vec();
        for e in &self.computed {
            let v = eval(e, &out, cx)?.into_owned();
            out.push(v);
        }
        Ok(Cow::Owned(out))
    }

    /// Warunki widoków razem z `user` (już po [`Writable::remap`]): część czytająca tylko kolumny tabeli (może
    /// użyć indeksu) i reszta, sprawdzana na wierszu rozszerzonym.
    pub fn filters(&self, user: Option<Bound>) -> (Option<Bound>, Option<Bound>) {
        let width = self.table.columns.len();
        let (mut table, mut rest) = (None, None);
        for e in self.filter.iter().cloned().chain(user) {
            for part in plan::split(e) {
                let mut used = Vec::new();
                part.columns(&mut used);
                plan::add(if used.iter().all(|&c| c < width) { &mut table } else { &mut rest }, part);
            }
        }
        (table, rest)
    }

    /// `CHECK OPTION`: nowy wiersz (rozszerzony) musi spełniać warunki; `row` = wiersz tabeli do komunikatu.
    pub fn check(&self, extended: &[Value], row: &[Value], cx: Subqueries) -> Result<()> {
        for (view, e) in &self.checks {
            if eval_bool(e, extended, cx)? != Some(true) {
                let mut e = sql_err("44000", format!("new row violates check option for view \"{view}\""));
                set_detail(&mut e, failing_row(&self.table, row));
                return Err(e);
            }
        }
        Ok(())
    }

    /// Czy kolumny liczone albo warunki widoku mają podzapytania.
    pub fn has_subquery(&self) -> bool {
        self.computed.iter().chain(&self.filter).chain(self.checks.iter().map(|c| &c.1)).any(Bound::has_subquery)
    }

    pub fn has_checks(&self) -> bool {
        !self.checks.is_empty()
    }
}
