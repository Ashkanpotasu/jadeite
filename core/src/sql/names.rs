//! Nazwy obiektów w zapisanych wyrażeniach (0.10.0, 22i): CHECK, DEFAULT, kolumny generowane, części i warunki indeksów, WHEN wyzwalaczy,
//! domeny i wartości domyślne parametrów funkcji.
//!
//! W pliku jest tylko tekst, a wiążemy go zawsze ze ścieżką [schemat obiektu, `public`] (`expr::stored_path`), nigdy ze ścieżką sesji.
//! Dlatego:
//! - przy tworzeniu [`anchor`] dopisuje schemat do nazw spoza schematu obiektu (`f(x)` → `lib.f(x)`); bez schematu zostają tylko nazwy
//!   z tego samego schematu, bo inaczej nowa funkcja `app.f` przejęłaby wywołania `public.f` zapisane w tabelach z `app`,
//! - przed przeniesieniem albo zmianą nazwy obiektu [`moved`] poprawia wszystkie zapisane teksty.
//!
//! PostgreSQL zapamiętuje w tych miejscach numery obiektów (OID), więc zmiana nazwy ich nie psuje; tekst musi dawać ten sam skutek.
//! Nazwy są rozpoznawane po słowach tekstu: w wyrażeniu miejsce nazwy wyznacza jej rodzaj (`::typ`, `COLLATE x`, `f(`, `nextval('x')`).

use super::types::DataType;
use crate::error::Result;
use crate::pager::{PageRead, WriteView};
use crate::sync::Arc;

use super::ast::Expr;
use super::catalog::{self, Part, UserType};
use super::exec::Env;
use super::expr::{parse_regclass, stored_path};
use super::geo::GeoKind;
use super::lexer::{Tok, Token, is_operator, tokenize};
use super::operator;
use super::parser::{parse_expr, quote_ident};
use super::routine::Dependent;
use super::temp;
use super::tsobject::What;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Function,
    /// Typ użytkownika.
    Type,
    Collation,
    Sequence,
    /// Operator użytkownika, także zapisany jako `OPERATOR(schemat.znak)`.
    Operator,
    /// Konfiguracja albo słownik pełnego tekstu, zapisane jako napis (`'app.moja'::regconfig`).
    Text(What),
    /// Tabela albo widok: nie występuje w wyrażeniach, ale jej teksty zależą od jej schematu.
    Relation,
}

/// Nazwa w tekście: zakres bajtów i to, co w nim stoi.
struct Found {
    kind: Kind,
    start: usize,
    end: usize,
    schema: Option<String>,
    name: String,
    /// Liczba argumentów wywołania.
    args: usize,
}

fn ident(t: Option<&Token>) -> Option<&str> {
    match &t?.tok {
        Tok::Word(w) => Some(w),
        Tok::Quoted(q) => Some(q),
        _ => None,
    }
}

fn is_op(t: Option<&Token>, op: &str) -> bool {
    matches!(t, Some(Token { tok: Tok::Op(o), .. }) if *o == op)
}

/// Liczba argumentów w nawiasie otwartym w `open`.
fn count_args(tokens: &[Token], open: usize) -> usize {
    let (mut depth, mut commas) = (0, 0);
    for (i, t) in tokens.iter().enumerate().skip(open) {
        match t.tok {
            Tok::Op("(" | "[") => depth += 1,
            Tok::Op(")" | "]") => {
                depth -= 1;
                if depth == 0 {
                    return if i == open + 1 { 0 } else { commas + 1 };
                }
            }
            Tok::Op(",") if depth == 1 => commas += 1,
            _ => {}
        }
    }
    commas + 1
}

/// Operator, który może być tylko operatorem użytkownika (`===`), albo zapis `OPERATOR(...)`: co w nim stoi i numer następnego słowa.
fn operator_at(tokens: &[Token], i: usize) -> Option<(Option<Found>, usize)> {
    let sign = |t: Option<&Token>| match &t?.tok {
        Tok::Symbol(s) => Some(s.clone()),
        Tok::Op(o) if is_operator(o) => Some(o.to_string()),
        _ => None,
    };
    let found = |schema: Option<&str>, name: String, first: usize, last: usize| {
        Found { kind: Kind::Operator, start: tokens[first].pos, end: tokens[last].end, schema: schema.map(String::from), name, args: 0 }
    };
    match &tokens[i].tok {
        Tok::Symbol(s) => Some((Some(found(None, s.clone(), i, i)), i + 1)),
        Tok::Word(w) if w == "operator" && is_op(tokens.get(i + 1), "(") => {
            if is_op(tokens.get(i + 3), ".")
                && let (Some(schema), Some(name)) = (ident(tokens.get(i + 2)), sign(tokens.get(i + 4)))
            {
                return Some((Some(found(Some(schema), name, i + 2, i + 4)), i + 6));
            }
            let name = sign(tokens.get(i + 2)).filter(|_| is_op(tokens.get(i + 3), ")"))?;
            // `OPERATOR(+)` to zwykły zapis `+`, tylko z inną mocą
            let unknown = matches!(tokens[i + 2].tok, Tok::Symbol(_));
            Some((unknown.then(|| found(None, name, i, i + 3)), i + 4))
        }
        _ => None,
    }
}

/// Nowe miejsce obiektu: rodzaj, schemat, nazwa → schemat i nazwa.
pub type NewPlace<'a> = dyn Fn(Kind, &str, &str) -> Option<[String; 2]> + 'a;

/// Tekst, w którym operatory i obiekty pełnego tekstu podane ze schematem mają miejsce, które odda `to`.
/// `None` = bez zmian.
pub fn move_references(text: &str, to: &NewPlace) -> Result<Option<String>> {
    let mut edits = Vec::new();
    for f in find(text)?.into_iter().filter(|f| matches!(f.kind, Kind::Operator | Kind::Text(_))) {
        if let Some([schema, name]) = f.schema.as_deref().and_then(|s| to(f.kind, s, &f.name)) {
            edits.push((f.start, f.end, shown(f.kind, Some(&schema), &name)));
        }
    }
    Ok(replace(text, edits))
}

/// Rodzaj obiektu pełnego tekstu, którego nazwą jest napis `tokens[i]`. W wątpliwych miejscach wolno odpowiedzieć „tak”: liczą się tylko nazwy obiektów,
/// które istnieją.
fn text_object_at(tokens: &[Token], i: usize) -> Option<What> {
    let named = |t: Option<&Token>| match ident(t)? {
        "regconfig" => Some(What::Configuration),
        "regdictionary" => Some(What::Dictionary),
        _ => None,
    };
    let word = |t: Option<&Token>, w: &str| matches!(t, Some(Token { tok: Tok::Word(x), .. }) if x == w);
    if is_op(tokens.get(i + 1), "::") || word(tokens.get(i + 1), "as") {
        // typ może być podany ze schematem
        return named(tokens.get(i + 2)).or_else(|| if is_op(tokens.get(i + 3), ".") { named(tokens.get(i + 4)) } else { None });
    }
    let before = i.checked_sub(1)?;
    if !is_op(tokens.get(before), "(") || !is_op(tokens.get(i + 1), ",") {
        return named(tokens.get(before));
    }
    // pierwszy z kilku argumentów
    let configuration = Some(What::Configuration);
    match ident(tokens.get(before.checked_sub(1)?))? {
        "to_tsvector" | "to_tsquery" | "plainto_tsquery" | "phraseto_tsquery" | "websearch_to_tsquery" | "ts_debug" => configuration,
        "json_to_tsvector" | "jsonb_to_tsvector" if count_args(tokens, before) == 3 => configuration,
        "ts_headline" => match count_args(tokens, before) {
            4 => configuration,
            // (konfiguracja, dokument, zapytanie) albo (dokument, zapytanie, opcje), a opcje są prawie zawsze napisem
            3 => configuration.filter(|_| !matches!(tokens.get(closing(tokens, before) - 1), Some(Token { tok: Tok::String(_), .. }))),
            _ => None,
        },
        "ts_lexize" => Some(What::Dictionary),
        "unaccent" if count_args(tokens, before) == 2 => Some(What::Dictionary),
        _ => None,
    }
}

/// Miejsce nawiasu, który zamyka `tokens[open]`.
fn closing(tokens: &[Token], open: usize) -> usize {
    let mut depth = 0;
    for (i, t) in tokens.iter().enumerate().skip(open) {
        match t.tok {
            Tok::Op("(" | "[") => depth += 1,
            Tok::Op(")" | "]") => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return i;
        }
    }
    tokens.len()
}

/// Czy nazwa `tokens[first..=last]` stoi przed literałem jako jego typ (`mood 'ok'`)? Wątpliwości rozstrzyga to, czy taki typ istnieje.
fn names_literal(tokens: &[Token], before: Option<&Token>, first: usize, last: usize) -> bool {
    if !matches!(tokens.get(last + 1), Some(Token { tok: Tok::String(_), .. })) {
        return false;
    }
    match &tokens[first].tok {
        // `AT TIME ZONE 'x'`, `LIKE 'x' ESCAPE 'y'` i słowa kluczowe
        Tok::Word(w) if first == last => {
            let zone = w == "zone" && matches!(before, Some(Token { tok: Tok::Word(b), .. }) if b == "time");
            !zone && w != "escape" && quote_ident(w) == *w
        }
        _ => true,
    }
}

fn find(text: &str) -> Result<Vec<Found>> {
    let tokens = tokenize(text)?;
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let before = i.checked_sub(1).map(|b| &tokens[b]);
        let first = i;
        i += 1;
        if let Some((found, next)) = operator_at(&tokens, first) {
            out.extend(found);
            i = next;
            continue;
        }
        if let Tok::String(s) = &tokens[first].tok
            && let Some(what) = text_object_at(&tokens, first)
            && let Ok((schema, name)) = parse_regclass(s)
        {
            out.push(Found { kind: Kind::Text(what), start: tokens[first].pos, end: tokens[first].end, schema, name, args: 0 });
            continue;
        }
        let Some(name) = ident(tokens.get(first)) else { continue };
        if is_op(before, ".") {
            continue;
        }
        let qualified = if is_op(tokens.get(first + 1), ".") { ident(tokens.get(first + 2)) } else { None };
        let last = if qualified.is_some() { first + 2 } else { first };
        let word = |t: Option<&Token>, w: &str| matches!(t, Some(Token { tok: Tok::Word(x), .. }) if x == w);
        let (schema, name) = match qualified {
            Some(n) => (Some(name.to_string()), n.to_string()),
            None => (None, name.to_string()),
        };
        let kind = if is_op(before, "::") || word(before, "as") || word(before, "returning") {
            Kind::Type
        } else if word(before, "collate") {
            Kind::Collation
        } else if is_op(tokens.get(last + 1), "(") {
            if schema.is_none() && matches!(name.as_str(), "nextval" | "currval" | "setval") {
                if let Some(Token { tok: Tok::String(s), pos, end }) = tokens.get(last + 2)
                    && let Ok((schema, name)) = parse_regclass(s)
                {
                    out.push(Found { kind: Kind::Sequence, start: *pos, end: *end, schema, name, args: 0 });
                }
                continue;
            }
            // `IN (`, `AND (` to słowa kluczowe, chyba że w cudzysłowie
            if schema.is_none() && matches!(tokens[first].tok, Tok::Word(_)) && quote_ident(&name) != name {
                continue;
            }
            Kind::Function
        } else if names_literal(&tokens, before, first, last) {
            Kind::Type
        } else {
            continue;
        };
        let args = if kind == Kind::Function { count_args(&tokens, last + 1) } else { 0 };
        out.push(Found { kind, start: tokens[first].pos, end: tokens[last].end, schema, name, args });
        i = last + 1;
    }
    Ok(out)
}

fn exists(p: &mut dyn PageRead, schema: &str, f: &Found) -> Result<bool> {
    Ok(match f.kind {
        // wariant funkcji wbudowanej z rozszerzenia znajdują typy argumentów, więc bez schematu to nadal nazwa wbudowana
        Kind::Function if f.schema.is_none() && super::extension::is_overload(&f.name) => false,
        Kind::Function => catalog::load_functions(p, schema, &f.name)?.iter().any(|x| x.accepts(f.args)),
        Kind::Type => catalog::load_type(p, schema, &f.name)?.is_some(),
        Kind::Collation => catalog::load_collation(p, schema, &f.name)?.is_some(),
        Kind::Sequence => catalog::load_sequence(p, schema, &f.name)?.is_some(),
        Kind::Operator => operator::load(p)?.iter().any(|o| o.schema == schema && o.name == f.name),
        Kind::Text(what) => catalog::has_key(p, &what.key(schema, &f.name))?,
        Kind::Relation => false,
    })
}

/// Czym jest ta nazwa w podanym schemacie. Wywołanie może być konstruktorem zakresu użytkownika (`czas(a, b)`), czyli nazwą typu.
fn kind_in(p: &mut dyn PageRead, schema: &str, f: &Found) -> Result<Option<Kind>> {
    if exists(p, schema, f)? {
        return Ok(Some(f.kind));
    }
    let constructor = f.kind == Kind::Function
        && match catalog::load_type(p, schema, &f.name)? {
            Some(UserType::Range(_) | UserType::Multirange(_)) => true,
            Some(UserType::Base(b)) => b.kind == super::base_type::BaseKind::Citext,
            _ => false,
        };
    Ok(constructor.then_some(Kind::Type))
}

/// Pierwszy schemat ze ścieżki, w którym jest ten obiekt, i jego rodzaj (`None` = nazwa wbudowana albo nieznana).
fn resolve(p: &mut dyn PageRead, path: &[String], f: &Found) -> Result<Option<(Kind, String)>> {
    if matches!(f.kind, Kind::Text(what) if what.builtin(&f.name).is_some()) {
        return Ok(None); // wbudowane mają pierwszeństwo
    }
    for s in path.iter().filter(|s| !temp::skipped(s)) {
        if let Some(kind) = kind_in(p, s, f)? {
            return Ok(Some((kind, s.clone())));
        }
    }
    Ok(None)
}

/// [`resolve`], a dla nazwy ze schematem tylko ten schemat.
fn identify(p: &mut dyn PageRead, path: &[String], f: &Found) -> Result<Option<(Kind, String)>> {
    match &f.schema {
        Some(s) => Ok(Some((kind_in(p, s, f)?.unwrap_or(f.kind), s.clone()))),
        None => resolve(p, path, f),
    }
}

/// Zapis nazwy do wstawienia w tekst (`schema` = `None`: bez schematu).
fn shown(kind: Kind, schema: Option<&str>, name: &str) -> String {
    if kind == Kind::Operator {
        return schema.map_or_else(|| name.into(), |s| format!("{}.{name}", quote_ident(s)));
    }
    let full = match schema {
        Some(s) => format!("{}.{}", quote_ident(s), quote_ident(name)),
        None => quote_ident(name),
    };
    if matches!(kind, Kind::Sequence | Kind::Text(_)) { format!("'{}'", full.replace('\'', "''")) } else { full }
}

fn replace(text: &str, edits: Vec<(usize, usize, String)>) -> Option<String> {
    if edits.is_empty() {
        return None;
    }
    let mut out = text.to_string();
    for (start, end, new) in edits.into_iter().rev() {
        out.replace_range(start..end, &new);
    }
    Some(out)
}

/// Obiekt szukany w zapisanych tekstach.
struct Wanted<'a> {
    kind: Kind,
    schema: &'a str,
    name: &'a str,
}

impl Wanted<'_> {
    /// Czy tekst z opisu obiektu ze schematu `home` używa tego obiektu?
    fn is_in(&self, p: &mut dyn PageRead, home: &str, text: &str) -> Result<bool> {
        if !text.to_lowercase().contains(&self.name.to_lowercase()) {
            return Ok(false); // zwykły przypadek, bez dzielenia tekstu na słowa
        }
        for f in find(text)?.into_iter().filter(|f| f.name == self.name && (f.kind == self.kind || f.kind == Kind::Function)) {
            if identify(p, &stored_path(home), &f)?.is_some_and(|(kind, schema)| kind == self.kind && schema == self.schema) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Wszystko, czego zapisane wyrażenie używa typu, sortowania albo sekwencji. Funkcje szuka `routine::dependents` (tam liczą się też typy
/// argumentów), a widoki każdy rodzaj obiektu po swojemu.
pub(super) fn dependents(w: &mut WriteView, kind: Kind, schema: &str, name: &str) -> Result<Vec<Dependent>> {
    let wanted = Wanted { kind, schema, name };
    let mut out = Vec::new();
    for t in catalog::load_all_unbound(&mut *w)? {
        let part = || (t.schema.clone(), t.name.clone());
        for c in &t.columns {
            if let Some((_, text)) = &c.default
                && wanted.is_in(w, &t.schema, text)?
            {
                let ((schema, table), column) = (part(), c.name.clone());
                out.push(if c.generated { Dependent::Generated { schema, table, column } } else { Dependent::Default { schema, table, column } });
            }
        }
        for c in &t.checks {
            if wanted.is_in(w, &t.schema, &c.text)? {
                let (schema, table) = part();
                out.push(Dependent::Check { schema, table, name: c.name.clone() });
            }
        }
        for ix in &t.indexes {
            for e in ix.exprs() {
                if wanted.is_in(w, &t.schema, &e.text)? {
                    let (schema, table) = part();
                    out.push(Dependent::Index { schema, table, name: ix.name.clone() });
                    break;
                }
            }
        }
        for k in t.scheme.iter().flat_map(|s| &s.keys) {
            let named = |c: &(String, String)| kind == Kind::Collation && c.0 == schema && c.1 == name;
            let in_text = matches!(&k.part, Part::Expr(e) if wanted.is_in(w, &t.schema, &e.text)?);
            if in_text || k.collation.as_ref().is_some_and(named) {
                let (schema, table) = part();
                out.push(Dependent::Table { schema, table });
                break;
            }
        }
        for tr in &t.triggers {
            if let Some((_, text)) = &tr.when
                && wanted.is_in(w, &t.schema, text)?
            {
                let (schema, table) = part();
                out.push(Dependent::Trigger { schema, table, name: tr.name.clone() });
            }
        }
    }
    for v in catalog::load_all_views(&mut *w)? {
        for (c, d) in v.columns.iter().zip(&v.defaults) {
            if let Some((_, text)) = d
                && wanted.is_in(w, &v.schema, text)?
            {
                out.push(Dependent::ViewDefault { schema: v.schema.clone(), view: v.name.clone(), column: c.name.clone() });
            }
        }
        for tr in &v.triggers {
            if let Some((_, text)) = &tr.when
                && wanted.is_in(w, &v.schema, text)?
            {
                out.push(Dependent::ViewTrigger { schema: v.schema.clone(), view: v.name.clone(), name: tr.name.clone() });
            }
        }
    }
    for d in catalog::load_all_types(&mut *w)?.domains {
        if let Some(text) = &d.default
            && wanted.is_in(w, &d.schema, text)?
        {
            out.push(Dependent::Domain { schema: d.schema.clone(), domain: d.name.clone() });
        }
        for c in &d.checks {
            if wanted.is_in(w, &d.schema, &c.expr)? {
                out.push(Dependent::DomainCheck { schema: d.schema.clone(), domain: d.name.clone(), name: c.name.clone() });
            }
        }
    }
    for f in catalog::load_all_functions(&mut *w)? {
        for text in f.texts() {
            if wanted.is_in(w, &f.schema, text)? {
                out.push(Dependent::Function { shown: f.display_signature(), signature: f.qualified_signature() });
                break;
            }
        }
    }
    Ok(out)
}

/// Tekst wyrażenia ze schematami przy nazwach spoza schematu `schema`. `None` = bez zmian.
pub fn anchor(w: &mut WriteView, env: Env, schema: &str, text: &str) -> Result<Option<String>> {
    let path = env.search_path();
    if overloads(w, path, text)? {
        operator::remember_path(path);
    }
    anchor_from(w, path, schema, text)
}

/// [`anchor`] dla tekstu zapisanego już w opisie obiektu ze schematu `from`.
pub fn reanchored(w: &mut WriteView, from: &str, schema: &str, text: &str) -> Result<Option<String>> {
    if from == schema { Ok(None) } else { anchor_from(w, &stored_path(from), schema, text) }
}

/// Nazwa sekwencji (bez schematu) jako argument `nextval`.
pub fn sequence_literal(name: &str) -> String {
    shown(Kind::Sequence, None, name)
}

/// Wartość domyślna `nextval` z tej sekwencji.
pub fn next_value(name: &str) -> Result<(Expr, String)> {
    let text = format!("nextval({}::regclass)", sequence_literal(name));
    Ok((parse_expr(&text)?, text))
}

/// Czy wyrażenie ze schematu `schema` to dokładnie `nextval('sekwencja'[::regclass])`?
pub fn takes_from(text: &str, schema: &str, sequence: &str) -> bool {
    let Ok(tokens) = tokenize(text) else { return false };
    let mut toks = tokens.iter().map(|t| &t.tok).take_while(|t| **t != Tok::Eof).collect::<Vec<_>>();
    if let [Tok::Word(p), Tok::Op("."), ..] = toks[..]
        && p == "pg_catalog"
    {
        toks.drain(..2);
    }
    let literal = match toks[..] {
        [Tok::Word(f), Tok::Op("("), Tok::String(s), Tok::Op(")")] if f == "nextval" => s,
        [Tok::Word(f), Tok::Op("("), Tok::String(s), Tok::Op("::"), Tok::Word(t), Tok::Op(")")] if f == "nextval" && t == "regclass" => s,
        _ => return false,
    };
    matches!(parse_regclass(literal), Ok((s, name)) if name == sequence && s.as_deref().is_none_or(|s| s == schema))
}

/// Czy w tekście jest znak operatora wbudowanego (`+`), który na tej ścieżce ma też operator użytkownika?
fn overloads(w: &mut WriteView, path: &[String], text: &str) -> Result<bool> {
    let list = operator::load(w)?;
    if list.is_empty() {
        return Ok(false);
    }
    let visible = |sign: &str| list.iter().any(|o| o.name == sign && path.contains(&o.schema));
    Ok(tokenize(text)?.iter().any(|t| matches!(t.tok, Tok::Op(o) if is_operator(o) && visible(o))))
}

fn anchor_from(w: &mut WriteView, path: &[String], schema: &str, text: &str) -> Result<Option<String>> {
    let mut edits = Vec::new();
    for f in find(text)?.into_iter().filter(|f| f.schema.is_none()) {
        // Nazwę, której ścieżka sesji nie widzi, znajdzie później ścieżka zapisanych wyrażeń, więc ona też musi dostać schemat:
        // inaczej przejąłby ją obiekt o tej nazwie utworzony kiedyś w `schema`.
        let found = match resolve(w, path, &f)? {
            // sesja ma na myśli typ wbudowany, a zapisany tekst trafiłby na typ użytkownika sprzed 0.15.0 (`TypeName::geometric`)
            None if f.kind == Kind::Type && GeoKind::from_name(&f.name).is_some() => {
                if resolve(w, &stored_path(schema), &f)?.is_some() {
                    edits.push((f.start, f.end, shown(Kind::Type, Some("pg_catalog"), &f.name)));
                }
                continue;
            }
            None => resolve(w, &stored_path(schema), &f)?,
            found => found,
        };
        let Some((_, here)) = found else { continue };
        if f.kind == Kind::Operator {
            // zawsze ze schematem, także własnym: bez niego operator w zapisanym tekście jest wbudowany
            edits.push((f.start, f.end, operator::reference(&here, &f.name)));
            continue;
        }
        if let Kind::Text(_) = f.kind {
            edits.push((f.start, f.end, shown(f.kind, Some(&here), &f.name))); // tak samo
            continue;
        }
        // obiekt tymczasowy zniknie z sesją, więc trwały nie może od niego zależeć
        if here != schema && !temp::is_temp_schema(&here) {
            edits.push((f.start, f.end, shown(f.kind, Some(&here), &f.name)));
        }
    }
    Ok(replace(text, edits))
}

/// Zapytanie widoku ze schematami przy konfiguracjach i słownikach podanych napisem. Inne nazwy poprawia `view::normalize` według pozycji z planera.
pub fn anchor_text_objects(w: &mut WriteView, path: &[String], text: String) -> Result<String> {
    let mut edits = Vec::new();
    for f in find(&text)?.into_iter().filter(|f| f.schema.is_none() && matches!(f.kind, Kind::Text(_))) {
        if let Some((kind, here)) = resolve(w, path, &f)? {
            edits.push((f.start, f.end, shown(kind, Some(&here), &f.name)));
        }
    }
    Ok(replace(&text, edits).unwrap_or(text))
}

/// [`anchor`] dla wyrażenia razem z jego tekstem.
pub fn anchored(w: &mut WriteView, env: Env, schema: &str, e: &(Expr, String)) -> Result<(Expr, String)> {
    Ok(match anchor(w, env, schema, &e.1)? {
        Some(text) => (parse_expr(&text)?, text),
        None => e.clone(),
    })
}

/// To samo dla wartości domyślnej kolumny typu `ty`. Goły napis przy `regconfig` jest nazwą konfiguracji, więc dostaje rzutowanie, po którym widać to w tekście.
pub fn anchored_default(w: &mut WriteView, env: Env, schema: &str, e: &(Expr, String), ty: DataType) -> Result<(Expr, String)> {
    match (&e.0, ty.unwrap_domain()) {
        (Expr::String(_), DataType::Reg(kind)) => {
            let text = format!("{}::{}", e.1, kind.name());
            anchored(w, env, schema, &(parse_expr(&text)?, text))
        }
        _ => anchored(w, env, schema, e),
    }
}

/// Obiekty, które za chwilę zmienią schemat albo nazwę.
#[derive(Default)]
pub struct Moves {
    /// `ALTER SCHEMA stary RENAME TO nowy`.
    pub schema: Option<(String, String)>,
    /// Pojedyncze obiekty: rodzaj, dotychczasowe i nowe (schemat, nazwa).
    pub objects: Vec<(Kind, [String; 2], [String; 2])>,
}

impl Moves {
    pub fn one(kind: Kind, from: [&str; 2], to: [&str; 2]) -> Moves {
        Moves { schema: None, objects: vec![(kind, from.map(String::from), to.map(String::from))] }
    }

    fn target(&self, kind: Kind, schema: &str, name: &str) -> [String; 2] {
        if let Some((old, new)) = &self.schema
            && old == schema
        {
            return [new.clone(), name.to_string()];
        }
        let hit = self.objects.iter().find(|(k, from, _)| *k == kind && from[0] == schema && from[1] == name);
        hit.map_or_else(|| [schema.to_string(), name.to_string()], |(_, _, to)| to.clone())
    }

    /// Tekst należący do obiektu ze schematu `home`, który po zmianie będzie w `new_home`.
    pub fn text(&self, p: &mut dyn PageRead, home: &str, new_home: &str, text: &str) -> Result<Option<String>> {
        let path = stored_path(home);
        let mut edits = Vec::new();
        for f in find(text)? {
            if matches!(f.kind, Kind::Operator | Kind::Text(_)) && f.schema.is_none() {
                continue;
            }
            let Some((kind, schema)) = identify(p, &path, &f)? else { continue };
            let to = self.target(kind, &schema, &f.name);
            let same = to[0] == schema && to[1] == f.name;
            let new = if f.schema.is_some() {
                (!same).then(|| shown(f.kind, Some(&to[0]), &to[1]))
            } else if to[0] == new_home {
                (to[1] != f.name).then(|| shown(f.kind, None, &to[1]))
            } else {
                Some(shown(f.kind, Some(&to[0]), &to[1]))
            };
            edits.extend(new.map(|n| (f.start, f.end, n)));
        }
        Ok(replace(text, edits))
    }
}

/// Poprawia wszystkie zapisane wyrażenia **przed** zmianą nazw z `moves` (nazwy muszą się jeszcze dać znaleźć pod starymi).
/// Teksty widoków poprawia `view.rs`, bo to całe zapytania.
pub fn moved(w: &mut WriteView, moves: &Moves) -> Result<()> {
    for mut t in catalog::load_all_unbound(&mut *w)? {
        let home = t.schema.clone();
        let new_home = moves.target(Kind::Relation, &home, &t.name)[0].clone();
        let mut changed = false;
        let mut fix = |e: &mut Expr, text: &mut String| -> Result<()> {
            if let Some(new) = moves.text(w, &home, &new_home, text)? {
                (*e, *text) = (parse_expr(&new)?, new);
                changed = true;
            }
            Ok(())
        };
        for (e, text) in t.columns.iter_mut().filter_map(|c| c.default.as_mut()) {
            fix(e, text)?;
        }
        for c in &mut t.checks {
            fix(&mut c.expr, &mut c.text)?;
        }
        for (e, text) in t.triggers.iter_mut().filter_map(|tr| tr.when.as_mut()) {
            fix(e, text)?;
        }
        for k in t.scheme.iter_mut().flat_map(|s| &mut Arc::make_mut(s).keys) {
            if let Part::Expr(e) = &mut k.part {
                fix(&mut e.expr, &mut e.text)?;
            }
        }
        for ix in &mut t.indexes {
            for p in &mut ix.parts {
                if let Part::Expr(e) = p {
                    fix(&mut e.expr, &mut e.text)?;
                }
            }
            if let Some(e) = &mut ix.predicate {
                fix(&mut e.expr, &mut e.text)?;
            }
        }
        if changed {
            catalog::save_table(w, &t)?;
        }
    }
    let has_texts = |v: &catalog::View| !v.triggers.is_empty() || v.defaults.iter().any(Option::is_some);
    for mut v in catalog::load_all_views(&mut *w)?.into_iter().filter(has_texts) {
        let new_home = moves.target(Kind::Relation, &v.schema, &v.name)[0].clone();
        let mut changed = false;
        let defaults = v.defaults.iter_mut().filter_map(Option::as_mut);
        for (e, text) in v.triggers.iter_mut().filter_map(|tr| tr.when.as_mut()).chain(defaults) {
            if let Some(new) = moves.text(w, &v.schema, &new_home, text)? {
                (*e, *text) = (parse_expr(&new)?, new);
                changed = true;
            }
        }
        if changed {
            catalog::save_view(w, &v)?;
        }
    }
    for mut d in catalog::load_all_types(&mut *w)?.domains {
        let new_home = moves.target(Kind::Type, &d.schema, &d.name)[0].clone();
        let mut changed = false;
        for text in d.default.iter_mut().chain(d.checks.iter_mut().map(|c| &mut c.expr)) {
            if let Some(new) = moves.text(w, &d.schema, &new_home, text)? {
                *text = new;
                changed = true;
            }
        }
        if changed {
            catalog::save_domain(w, &d)?;
        }
    }
    for mut f in catalog::load_all_functions(&mut *w)? {
        let new_home = moves.target(Kind::Function, &f.schema, f.name())[0].clone();
        let home = f.schema.clone();
        if f.rewrite(|text| moves.text(w, &home, &new_home, text))? {
            catalog::save_function(w, &f)?;
        }
    }
    Ok(())
}
