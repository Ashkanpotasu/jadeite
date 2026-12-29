//! Partycje w DDL (0.13.0, 25b): podział tabeli, dołączanie i odłączanie partycji oraz przenoszenie zmian tabeli nadrzędnej w dół.
//!
//! Zmiana tabeli partycjonowanej działa zawsze tak samo: najpierw opis samej tabeli (nie ma wierszy, więc `rebuild` i `fill_index` nic nie
//! robią), potem ta sama zmiana w każdej partycji ([`follow`]). Indeksy, warunki, klucze obce i wyzwalacze przechodzą przez jedno miejsce,
//! [`inherit`]: partycja dostaje swój odpowiednik i znacznik, że pochodzi z góry. Rzeczy ze znacznikiem nie da się zmienić od dołu
//! ([`refuse_inherited`]), a odłączona partycja zatrzymuje je jako własne (poza wyzwalaczami, jak w PostgreSQL).

use super::*;
use super::super::catalog::{Origin, Trigger};
use super::super::exec::{routed, with_calls};
use super::super::expr::parse_regclass;
use super::super::parser::quote_ident;
use super::super::lexer::{Tok, tokenize};
use super::super::like::Move;
use super::super::partition::{self, Bounds, Child, Key, LeafIndex, Limit, MAX_KEYS, Scheme};

const ONLY_HINT: &str = "Do not specify the ONLY keyword.";

fn at_start(text: &str) -> Name {
    Name { text: text.to_string(), pos: 0 }
}

/// Opis partycji (razem z jej partycjami), gotowy do zmiany.
fn child(w: &mut WriteView, env: Env, c: &Child) -> Result<Table> {
    let t = load(w, &c.schema, &c.name)?;
    env.check_unused(w, &t.schema, &t.name, "ALTER TABLE")?;
    rowlock::table(t.id, &t.name)?;
    Ok(t)
}

fn load(w: &mut WriteView, schema: &str, name: &str) -> Result<Table> {
    catalog::load(&mut *w, schema, name)?.ok_or_else(|| Error::Corruption(format!("partition \"{schema}.{name}\" does not exist")))
}

fn children(t: &Table) -> Vec<Child> {
    t.scheme.as_ref().map_or_else(Vec::new, |s| s.children.clone())
}

/// Wszystkie partycje pod tabelą, każda przed swoimi partycjami.
pub fn descendants(w: &mut WriteView, t: &Table) -> Result<Vec<Table>> {
    let mut out: Vec<Table> = Vec::new();
    let mut next = children(t);
    while let Some(c) = next.pop() {
        let t = load(w, &c.schema, &c.name)?;
        next.extend(children(&t));
        out.push(t);
    }
    out.sort_by_key(|t| t.above.len());
    Ok(out)
}

// ---------------------------------------------------------------- podział

/// `PARTITION BY`: nowa, pusta tabela oddaje swoje strony i zaczyna mieć partycje.
pub(super) fn split(w: &mut WriteView, env: Env, t: &mut Table, by: &PartitionBy) -> Result<()> {
    let IndexKeys { parts, opclasses, collations, .. } = &by.keys;
    if by.strategy == Strategy::List && parts.len() != 1 {
        return Err(sql_err_at("42P17", "cannot use \"list\" partition strategy with more than one column", by.pos));
    }
    if parts.len() > MAX_KEYS {
        return Err(sql_err_at("54011", format!("cannot partition using more than {MAX_KEYS} columns"), by.pos));
    }
    let mut keys = Vec::new();
    for ((p, opclass), coll) in parts.iter().zip(opclasses).zip(collations) {
        let (part, ty, pos) = match p {
            IndexPart::Column(n) => {
                let c = t.column(&n.text).ok_or_else(|| sql_err_at("42703", format!("column \"{}\" named in partition key does not exist", n.text), n.pos))?;
                if t.columns[c].generated {
                    return Err(sql_err_at("42P17", "cannot use generated column in partition key", n.pos)
                        .with_detail(format!("Column \"{}\" is a generated column.", n.text)));
                }
                (Part::Column(c), t.columns[c].ty.storage_type(), n.pos)
            }
            IndexPart::Expr { expr, text, pos } => {
                let (expr, text) = names::anchored(w, env, &t.schema, &(expr.clone(), text.clone()))?;
                let (bound, ty) = key_expression(w, t, &expr).map_err(|e| e.or_at(*pos))?;
                (Part::Expr(IndexExpr { bound, ty, ..*IndexExpr::new(text, expr) }.into()), ty, *pos)
            }
        };
        if by.strategy == Strategy::Hash {
            storable(ty, pos)?;
            if ty.require(true).is_err() {
                return Err(sql_err_at("42704", format!("data type {} has no default operator class for access method \"hash\"", ty.shown()), pos)
                    .with_hint("You must specify a hash operator class or define a default hash operator class for the data type."));
            }
        } else {
            no_btree(ty, pos)?;
        }
        if let Some(n) = opclass {
            btree_class(ty, n)?;
        }
        let collation = resolve_index_collation(w, env.search_path(), false, ty, coll.as_ref())?;
        keys.push(Key { part, ty, collation, coll: Collation::default() });
    }
    BTree::new(&mut *w, Root::Fixed(t.root)).destroy()?;
    t.root = 0;
    for ix in &mut t.indexes {
        catalog::destroy_index_storage(&mut *w, ix)?;
        ix.root = 0;
    }
    t.scheme = Some(Arc::new(Scheme::new(by.strategy, keys, Vec::new())));
    t.bind_indexes(Some(&CatalogCollations::with_schema(w, &t.schema)))?;
    if !t.primary_key.is_empty() {
        check_covers(t, "PRIMARY KEY", &t.primary_key, &[])?;
    }
    t.indexes.iter().try_for_each(|ix| check_index(t, ix))
}

/// Wyrażenie w kluczu podziału. Jego wynik wyznacza miejsce wiersza, więc zmian w funkcjach i typach, których używa, pilnuje [`recheck`].
fn key_expression(w: &mut WriteView, t: &Table, expr: &Expr) -> Result<(Bound, DataType)> {
    let mut columns = Vec::new();
    expr.visit_columns(&mut |_, n| columns.extend(t.column(&n.text)));
    if let Some(&c) = columns.iter().find(|&&c| t.columns[c].generated) {
        return Err(sql_err("42P17", "cannot use generated column in partition key").with_detail(format!("Column \"{}\" is a generated column.", t.columns[c].name)));
    }
    let lookup = CatalogCollations::with_schema(w, &t.schema);
    let (bound, ty, _, _) = catalog::bind_index_expr(t, expr, false, false, Some(&lookup)).map_err(|e| match e {
        Error::Sql(s) if s.code == "42P17" => sql_err("42P17", "functions in partition key expression must be marked IMMUTABLE"),
        Error::Sql(s) if s.code == "0A000" && s.message.contains("subquery") => sql_err("0A000", "cannot use subquery in partition key expression"),
        e => e,
    })?;
    let mut used = Vec::new();
    bound.columns(&mut used);
    if used.is_empty() {
        return Err(sql_err("42P17", "cannot use constant expression as partition key"));
    }
    Ok((bound, ty.storage_type()))
}

/// Po zmianie funkcji, domeny albo etykiet: czy wiersze dalej leżą w partycjach, które wyznacza klucz podziału? `uses` wskazuje wyrażenia,
/// których wynik mógł się zmienić. PostgreSQL tego nie sprawdza i wiersze w złej partycji przestają się znajdować.
pub fn recheck(w: &mut WriteView, env: Env, uses: &dyn Fn(&Bound) -> bool) -> Result<()> {
    for mut t in catalog::load_all_unbound(w)?.into_iter().filter(Table::is_partitioned) {
        t.bind_indexes(Some(&CatalogCollations::with_schema(w, &t.schema)))?;
        let changed = |s: &Arc<Scheme>| s.keys.iter().any(|k| matches!(&k.part, Part::Expr(e) if uses(&e.bound)));
        if !t.scheme.as_ref().is_some_and(changed) {
            continue;
        }
        env.check_idle(w, &t.schema, &t.name, "ALTER TABLE")?;
        let t = load(w, &t.schema, &t.name)?;
        each_leaf(w, &t, &mut |w, leaf| {
            scan_rows(w, leaf, |w, _, row| match routed(w, env, leaf, |cx| partition::fits(leaf, &row, cx))? {
                true => Ok(()),
                false => Err(sql_err("55000", format!("the partition key of table \"{}\" would have a different value for some rows", t.name))
                    .with_detail(format!("A row of partition \"{}\" would belong to another partition.", leaf.name))),
            })
        })?;
    }
    Ok(())
}

/// Czy atrybuty typu złożonego można zmienić na `new`? Bez któregoś z nich granice partycji mogłyby się zrównać, a skrót zależy od wszystkich.
pub(super) fn check_attributes(w: &mut WriteView, old: &CompositeDef, new: &CompositeDef) -> Result<()> {
    match blocked(w, old, new)?.first() {
        Some(t) => Err(sql_err("0A000", format!("cannot alter type \"{}\" because the partition key of table \"{}\" uses it", old.name, t.name))),
        None => Ok(()),
    }
}

/// Tabele, których klucz podziału nie przeżyje takiej zmiany atrybutów.
pub(super) fn blocked(w: &mut WriteView, old: &CompositeDef, new: &CompositeDef) -> Result<Vec<Table>> {
    let lost = |a: &CompositeDef, b: &CompositeDef| a.attributes.iter().any(|x| !b.attributes.iter().any(|y| y.number == x.number));
    let (gone, added) = (lost(old, new), lost(new, old));
    let mut all = catalog::load_all_unbound(w)?;
    all.retain(|t| {
        t.scheme.as_ref().is_some_and(|s| {
            let holds = s.keys.iter().any(|k| k.ty.holds(&|t| t == DataType::Composite(old.id)));
            holds && (gone || added && s.strategy == Strategy::Hash)
        })
    });
    Ok(all)
}

/// Unikalności pilnuje każda partycja osobno, więc klucz musi mówić, w której z nich leży wiersz.
pub(super) fn check_covers(t: &Table, kind: &str, columns: &[usize], operators: &[gist::Op]) -> Result<()> {
    let Some(scheme) = &t.scheme else { return Ok(()) };
    for k in &scheme.keys {
        let Part::Column(c) = &k.part else {
            return Err(sql_err("0A000", format!("unsupported {kind} constraint with partition key definition"))
                .with_detail(format!("{kind} constraints cannot be used when partition keys include expressions.")));
        };
        let name = &t.columns[*c].name;
        let Some(i) = columns.iter().position(|x| x == c) else {
            return Err(sql_err("0A000", "unique constraint on partitioned table must include all partitioning columns")
                .with_detail(format!("{kind} constraint on table \"{}\" lacks column \"{name}\" which is part of the partition key.", t.name)));
        };
        if let Some(op) = operators.get(i).filter(|op| **op != gist::Op::Equal) {
            return Err(sql_err("0A000", format!("cannot match partition key to index on column \"{name}\" using non-equal operator \"{}\"", op.text())));
        }
    }
    Ok(())
}

/// [`check_covers`] dla indeksu; zwykłego nie dotyczy.
pub(super) fn check_index(t: &Table, ix: &Index) -> Result<()> {
    let kind = match () {
        () if ix.primary => "PRIMARY KEY",
        () if !ix.exclude.is_empty() && !ix.period => "EXCLUDE",
        () if ix.period || ix.is_unique() => "UNIQUE",
        () => return Ok(()),
    };
    let columns: Vec<usize> = ix.parts.iter().map(|p| if let Part::Column(c) = p { *c } else { usize::MAX }).collect();
    check_covers(t, kind, &columns, &ix.exclude)
}

/// Kolumny, od której zależy podział, nie można usunąć ani zmienić jej typu.
pub(super) fn check_key_column(t: &Table, c: usize, what: &str) -> Result<()> {
    let Some(s) = t.scheme.as_ref().filter(|s| s.uses_column(t, c)) else { return Ok(()) };
    let direct = s.keys.iter().any(|k| matches!(k.part, Part::Column(x) if x == c));
    let part = if direct { "is part of the partition key of" } else { "is used in the partition key expression of" };
    Err(sql_err("42P16", format!("cannot {what} column \"{}\" because it {part} relation \"{}\"", t.columns[c].name, t.name)))
}

/// Granice z SQL zamienione na wartości typu klucza.
fn bounds(w: &mut WriteView, env: Env, t: &Table, spec: &BoundSpec, pos: usize) -> Result<Bounds> {
    let Some(scheme) = &t.scheme else { return Err(not_partitioned(&t.name, pos)) };
    let bad = |msg: String| Err(sql_err_at("42P16", msg, pos));
    let invalid = |kind: &str| bad(format!("invalid bound specification for a {kind} partition"));
    Ok(match (scheme.strategy, spec) {
        (Strategy::Hash, BoundSpec::Default) => return bad("a hash-partitioned table may not have a default partition".into()),
        (_, BoundSpec::Default) => Bounds::Default,
        (Strategy::List, BoundSpec::In(list)) => {
            let mut values: Vec<Value> = Vec::new();
            for e in list {
                let v = constant(w, env, t, &scheme.keys[0], e, pos)?;
                let same = |x: &Value| x.is_null() == v.is_null() && (v.is_null() || scheme.keys[0].coll.compare_value(x, &v).is_eq());
                if !values.iter().any(same) {
                    values.push(v);
                }
            }
            Bounds::List(values)
        }
        (Strategy::Range, BoundSpec::Range(from, to)) => {
            let mut limits = |list: &[RangeLimit], word: &str| {
                if list.len() != scheme.keys.len() {
                    return Err(sql_err_at("42P16", format!("{word} must specify exactly one value per partitioning column"), pos));
                }
                let mut out = Vec::new();
                for (l, k) in list.iter().zip(&scheme.keys) {
                    let l = match l {
                        RangeLimit::Min => Limit::Min,
                        RangeLimit::Max => Limit::Max,
                        RangeLimit::Value(e) => match constant(w, env, t, k, e, pos)? {
                            Value::Null => return Err(sql_err_at("42P17", "cannot specify NULL in range bound", pos)),
                            v => Limit::Value(v),
                        },
                    };
                    let word = match out.last() {
                        Some(Limit::Min) if l != Limit::Min => "MINVALUE",
                        Some(Limit::Max) if l != Limit::Max => "MAXVALUE",
                        _ => "",
                    };
                    if !word.is_empty() {
                        return Err(sql_err_at("42804", format!("every bound following {word} must also be {word}"), pos));
                    }
                    out.push(l);
                }
                Ok(out)
            };
            let from = limits(from, "FROM")?;
            Bounds::Range(from, limits(to, "TO")?)
        }
        (Strategy::Hash, &BoundSpec::Hash { modulus, remainder }) => {
            let Some(m) = u32::try_from(modulus).ok().filter(|m| (1..=i32::MAX as u32).contains(m)) else {
                return bad("modulus for hash partition must be an integer value greater than zero".into());
            };
            let Ok(remainder) = u32::try_from(remainder) else {
                return bad("remainder for hash partition must be an integer value greater than or equal to zero".into());
            };
            if remainder >= m {
                return bad("remainder for hash partition must be less than modulus".into());
            }
            Bounds::Hash { modulus: m, remainder }
        }
        (s, _) => return invalid(s.name()),
    })
}

/// Wartość granicy: wyrażenie bez kolumn, policzone od razu.
fn constant(w: &mut WriteView, env: Env, t: &Table, key: &Key, e: &Expr, pos: usize) -> Result<Value> {
    let mut column = None;
    e.visit_columns(&mut |_, n| {
        column.get_or_insert(n.pos);
    });
    if let Some(pos) = column {
        return Err(sql_err_at("0A000", "cannot use column reference in partition bound expression", pos));
    }
    let name = match &key.part {
        Part::Column(c) => t.columns[*c].name.clone(),
        Part::Expr(e) => e.text.clone(),
    };
    let bound = {
        let session = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path());
        Binder::plain(&[], env.now, Some(&session)).assign(e, &name, key.ty).map_err(|e| match e {
            Error::Sql(s) if s.code == "42804" => {
                sql_err_at("42804", format!("specified value cannot be cast to type {} for column \"{name}\"", enum_type::display_type_name(key.ty)), pos)
            }
            e => e,
        })?
    };
    Ok(eval(&bound, &[], Some(&env.cx_read_only(Source::Borrowed(w))))?.into_owned())
}

fn not_partitioned(name: &str, pos: usize) -> Error {
    sql_err_at("42P17", format!("\"{name}\" is not partitioned"), pos)
}

// ---------------------------------------------------------------- nowa partycja

/// Miejsce nowej partycji: tabela nadrzędna, jej podział po zmianie, granice i numer partycji.
pub(super) struct Slot {
    pub parent: Table,
    scheme: Scheme,
    at: usize,
}

fn slot(w: &mut WriteView, env: Env, parent: Table, (schema, name): (&str, &str), spec: &BoundSpec, pos: usize) -> Result<Slot> {
    let bounds = bounds(w, env, &parent, spec, pos)?;
    let Some(old) = &parent.scheme else { return Err(not_partitioned(&parent.name, pos)) };
    old.check_new(name, &bounds, pos)?;
    let (scheme, at) = old.with_child(Child { schema: schema.to_string(), name: name.to_string(), bounds });
    // wiersze, które odtąd należą do nowej partycji, nie mogą leżeć w domyślnej
    if let Some(d) = scheme.default_child().filter(|&d| d != at) {
        let default = child(w, env, &scheme.children[d])?;
        each_leaf(w, &default, &mut |w, leaf| {
            scan_rows(w, leaf, |w, _, row| match with_calls(w, env, scheme.calls, |cx| scheme.route(&row, cx))? == Some(at) {
                true => Err(sql_err("23514", format!("updated partition constraint for default partition \"{}\" would be violated by some row", leaf.name))),
                false => Ok(()),
            })
        })?;
    }
    Ok(Slot { parent, scheme, at })
}

fn each_leaf(w: &mut WriteView, t: &Table, f: &mut dyn FnMut(&mut WriteView, &Table) -> Result<()>) -> Result<()> {
    match t.is_partitioned() {
        false => f(w, t),
        true => t.loaded_leaves()?.list.iter().try_for_each(|leaf| f(w, leaf)),
    }
}

/// Początek `CREATE TABLE ... PARTITION OF`: sprawdza tabelę nadrzędną i granice.
pub(super) fn place_for(w: &mut WriteView, env: Env, schema: &str, name: &Name, of: &PartitionOf) -> Result<Slot> {
    let missing = || sql_err_at("42P01", format!("relation \"{}\" does not exist", of.parent.name.text), of.parent.pos());
    let parent = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), &of.parent)?;
    let parent = match parent {
        Some(p) => catalog::load(&mut *w, &p.schema, &p.name)?.ok_or_else(missing)?,
        None if env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), &of.parent)?.is_some() => {
            return Err(not_partitioned(&of.parent.name.text, of.parent.pos()));
        }
        None => return Err(missing()),
    };
    if !parent.is_partitioned() {
        return Err(not_partitioned(&parent.name, of.parent.pos()));
    }
    env.check_unused(w, &parent.schema, &parent.name, "CREATE TABLE .. PARTITION OF")?;
    rowlock::table(parent.id, &parent.name)?;
    let words = match (temp::is_temp_schema(schema), temp::is_temp_schema(&parent.schema)) {
        (false, true) => "a permanent relation as partition of temporary",
        (true, false) => "a temporary relation as partition of permanent",
        _ => "",
    };
    if !words.is_empty() {
        return Err(sql_err_at("42809", format!("cannot create {words} relation \"{}\"", parent.name), of.parent.pos()));
    }
    slot(w, env, parent, (schema, &name.text), &of.bounds, of.pos)
}

/// Kolumny nowej partycji: takie jak w tabeli nadrzędnej, z dopisanymi NOT NULL i wartościami domyślnymi.
pub(super) fn columns(w: &mut WriteView, env: Env, p: &Table, (schema, table): (&str, &str), specs: &[ColumnSpec]) -> Result<Vec<Column>> {
    let to = Move { from: p, schema, table };
    let mut out = Vec::with_capacity(p.columns.len());
    for old in &p.columns {
        let default = match &old.default {
            Some((_, text)) => Some(to.expr(w, text)?),
            None => shared_numbers(p, old)?,
        };
        out.push(Column { default, identity: None, sequence: None, comment: None, ..old.clone() });
    }
    for s in specs {
        let Some(c) = out.iter_mut().find(|c| c.name == s.name.text) else {
            return Err(sql_err_at("42703", format!("column \"{}\" does not exist", s.name.text), s.name.pos));
        };
        c.not_null |= s.not_null;
        if let Some(e) = &s.default {
            if c.generated {
                return Err(sql_err_at("42P16", format!("column \"{}\" inherits from generated column but specifies default", c.name), s.name.pos));
            }
            let e = names::anchored(w, env, schema, e)?;
            check_default(w, env, &e.0, &c.name, c.ty, true, schema)?;
            c.default = Some(e);
        }
    }
    Ok(out)
}

/// `IDENTITY` i `serial` tabeli nadrzędnej: partycja bierze numery z tej samej sekwencji (przy zapisie wprost do niej).
pub(super) fn shared_numbers(p: &Table, c: &Column) -> Result<Option<(Expr, String)>> {
    let Some(seq) = c.sequence.as_ref().filter(|_| c.default.is_none()) else { return Ok(None) };
    let full = format!("{}.{}", quote_ident(&p.schema), quote_ident(seq)).replace('\'', "''");
    let text = format!("nextval('{full}'::regclass)");
    Ok(Some((parse_expr(&text)?, text)))
}

/// Koniec tworzenia partycji: wiąże ją z tabelą nadrzędną i dokłada to, co ta już ma.
pub(super) fn finish(w: &mut WriteView, env: Env, t: &mut Table, slot: Slot) -> Result<()> {
    let parent = link(w, t, slot)?;
    *t = load(w, &t.schema, &t.name)?;
    inherit(w, env, None, &parent, t, How::Create)
}

fn link(w: &mut WriteView, t: &mut Table, slot: Slot) -> Result<Table> {
    let Slot { mut parent, scheme, .. } = slot;
    if parent.above.len() + 2 >= partition::MAX_LEVELS {
        return Err(sql_err("54001", format!("partitions can be nested at most {} levels deep", partition::MAX_LEVELS)));
    }
    t.parent = Some(Box::new((parent.schema.clone(), parent.name.clone())));
    catalog::save_table(w, t)?;
    parent.scheme = Some(Arc::new(scheme));
    catalog::save_table(w, &parent)?;
    load(w, &parent.schema, &parent.name)
}

// ---------------------------------------------------------------- to, co partycja dostaje z góry

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum How {
    /// Nowa partycja: własnych indeksów nie dzieli z tabelą nadrzędną.
    Create,
    /// `ATTACH PARTITION`: musi już mieć te same warunki CHECK.
    Attach,
    /// Coś nowego w tabeli nadrzędnej.
    Add,
}

/// Te same wyrażenia bez względu na odstępy, zewnętrzne nawiasy i dopisany schemat `schema`, w którym oba są zapisane?
pub(super) fn same_text(schema: &str, a: &str, b: &str) -> bool {
    let words = |s: &str| -> Option<Vec<Tok>> {
        let all: Vec<Tok> = tokenize(s).ok()?.into_iter().map(|t| t.tok).filter(|t| *t != Tok::Eof).collect();
        let named = |t: &Tok| matches!(t, Tok::Word(w) | Tok::Quoted(w) if w == schema);
        let mut out = Vec::with_capacity(all.len());
        for (i, t) in all.iter().enumerate() {
            let own = |i: usize| named(&all[i]) && all.get(i + 1) == Some(&Tok::Op(".")) && (i == 0 || all[i - 1] != Tok::Op("."));
            if !own(i) && !(i > 0 && own(i - 1)) {
                out.push(t.clone());
            }
        }
        Some(out)
    };
    let bare = |mut t: Vec<Tok>| {
        while t.len() > 2 && t[0] == Tok::Op("(") && t[t.len() - 1] == Tok::Op(")") {
            let mut depth = 0i32;
            let closes = t.iter().position(|x| {
                depth += i32::from(*x == Tok::Op("(")) - i32::from(*x == Tok::Op(")"));
                depth == 0
            });
            if closes != Some(t.len() - 1) {
                break;
            }
            t = t[1..t.len() - 1].to_vec();
        }
        t
    };
    match (words(a), words(b)) {
        (Some(a), Some(b)) => bare(a) == bare(b),
        _ => false,
    }
}

/// Czy indeks `b` partycji może być częścią indeksu `a` tabeli nadrzędnej?
fn same_index(schema: &str, a: &Index, b: &Index) -> bool {
    let expr = |a: &IndexExpr, b: &IndexExpr| same_text(schema, &a.text, &b.text);
    let part = |(a, b): (&Part, &Part)| match (a, b) {
        (Part::Column(a), Part::Column(b)) => a == b,
        (Part::Expr(a), Part::Expr(b)) => expr(a, b),
        _ => false,
    };
    let predicate = match (&a.predicate, &b.predicate) {
        (None, None) => true,
        (Some(a), Some(b)) => expr(a, b),
        _ => false,
    };
    a.parts.len() == b.parts.len()
        && a.parts.iter().zip(&b.parts).all(part)
        && predicate
        && (a.is_unique(), a.primary, a.defer, a.nulls_equal, a.gist, a.period) == (b.is_unique(), b.primary, b.defer, b.nulls_equal, b.gist, b.period)
        && (!a.constraint || b.constraint)
        && a.options == b.options
        && a.include == b.include
        && a.gin == b.gin
        && a.exclude == b.exclude
        && a.part_collations == b.part_collations
        && a.hnsw == b.hnsw
}

fn same_foreign(a: &ForeignKey, b: &ForeignKey) -> bool {
    (&a.columns, &a.schema, &a.table, &a.target, a.period, a.on_delete, a.on_update) == (&b.columns, &b.schema, &b.table, &b.target, b.period, b.on_delete, b.on_update)
}

/// Daje partycji `c` odpowiedniki indeksów, warunków, kluczy obcych i wyzwalaczy tabeli `p`, których nie było w `old` (`None` = wszystkich),
/// a potem to samo jej partycjom. Zapisuje opisy.
pub fn inherit(w: &mut WriteView, env: Env, old: Option<&Table>, p: &Table, c: &mut Table, how: How) -> Result<()> {
    let before = c.clone();
    checks(w, env, old, p, c, how)?;
    primary_key(w, env, old, p, c, how)?;
    for ix in p.indexes.iter().filter(|ix| old.is_none_or(|o| !o.indexes.iter().any(|x| x.name == ix.name))) {
        index(w, env, p, ix, c, how)?;
    }
    for f in p.foreign.iter().filter(|f| old.is_none_or(|o| !o.foreign.iter().any(|x| x.name == f.name))) {
        foreign(w, f, c)?;
    }
    for tr in p.triggers.iter().filter(|tr| tr.level == TriggerLevel::Row && old.is_none_or(|o| !o.triggers.iter().any(|x| x.name == tr.name))) {
        let tr = clone_trigger(w, p, c, tr)?;
        c.triggers.push(tr);
        c.triggers.sort_by(|a, b| a.name.cmp(&b.name));
    }
    catalog::save_table(w, c)?;
    for next in children(c) {
        let mut next = child(w, env, &next)?;
        inherit(w, env, Some(&before), c, &mut next, how)?;
    }
    *c = load(w, &c.schema, &c.name)?;
    Ok(())
}

fn checks(w: &mut WriteView, env: Env, old: Option<&Table>, p: &Table, c: &mut Table, how: How) -> Result<()> {
    for k in p.checks.iter().filter(|k| old.is_none_or(|o| !o.checks.iter().any(|x| x.name == k.name))) {
        let (expr, text) = Move { from: p, schema: &c.schema.clone(), table: &c.name.clone() }.expr(w, &k.text)?;
        if let Some(own) = c.checks.iter_mut().find(|x| x.name == k.name) {
            if !same_text(&c.schema, &own.text, &text) {
                return Err(sql_err("42804", format!("child table \"{}\" has different definition for check constraint \"{}\"", c.name, k.name)));
            }
            if own.not_valid && !k.not_valid {
                return Err(sql_err("55000", format!("constraint \"{}\" conflicts with NOT VALID constraint on child table \"{}\"", k.name, c.name)));
            }
            own.origin = Origin::Both;
            continue;
        }
        if how == How::Attach {
            return Err(sql_err("42804", format!("child table is missing constraint \"{}\"", k.name)));
        }
        add_check(w, env, c, Some(&at_start(&k.name)), &[], (expr, text), zone::Literals::Utc, !k.not_valid, false)?;
        c.checks.iter_mut().filter(|x| x.name == k.name).for_each(|x| x.origin = Origin::Parent);
    }
    Ok(())
}

fn primary_key(w: &mut WriteView, env: Env, old: Option<&Table>, p: &Table, c: &mut Table, how: How) -> Result<()> {
    if p.primary_key.is_empty() || old.is_some_and(|o| o.pk_name == p.pk_name) {
        return Ok(());
    }
    if how != How::Create && c.primary_key == p.primary_key && c.pk_parent.is_none() {
        c.pk_parent = Some(p.pk_name.clone());
        return Ok(());
    }
    only_key(c)?;
    if how == How::Attach && let Some(&i) = p.primary_key.iter().find(|&&i| !c.columns[i].not_null) {
        return Err(unmarked(c, i));
    }
    let columns = p.primary_key.iter().map(|&i| at_start(&p.columns[i].name)).collect();
    let mut new = c.clone();
    (new.primary_key, new.pk_name) = new_primary_key(w, &c.schema, &c.name, &mut new.columns, &PrimaryKey { name: None, columns, period: false, defer: Deferral::Never })?;
    new.pk_parent = Some(p.pk_name.clone());
    check_covers(&new, "PRIMARY KEY", &new.primary_key, &[])?;
    catalog::register_index(w, &c.schema, &new.pk_name, &c.name)?;
    rebuild(w, env, c, new, |_, row| Ok(row.to_vec()))
}

fn only_key(c: &Table) -> Result<()> {
    match has_primary_key(c) {
        true => Err(sql_err("42P16", format!("multiple primary keys for table \"{}\" are not allowed", c.name))),
        false => Ok(()),
    }
}

pub(super) fn unmarked(c: &Table, i: usize) -> Error {
    sql_err("42804", format!("column \"{}\" in child table \"{}\" must be marked NOT NULL", c.columns[i].name, c.name))
}

fn index(w: &mut WriteView, env: Env, p: &Table, ix: &Index, c: &mut Table, how: How) -> Result<()> {
    let schema = c.schema.clone();
    if how != How::Create && let Some(own) = c.indexes.iter_mut().find(|x| x.parent.is_none() && same_index(&schema, ix, x)) {
        own.parent = Some(ix.name.clone());
        return Ok(());
    }
    if ix.primary {
        only_key(c)?;
        for i in ix.key_columns() {
            if !c.columns[i].not_null {
                if how == How::Attach {
                    return Err(unmarked(c, i));
                }
                scan_rows(w, c, |_, _, row| if row[i].is_null() { Err(contains_nulls(c, i)) } else { Ok(()) })?;
                c.columns[i].not_null = true;
            }
        }
    }
    let mut new = Index { root: 0, compact: ix.is_btree() || !ix.gin.is_empty(), comment: None, constraint_comment: None, oid: 0, constraint_oid: 0, parent: Some(ix.name.clone()), ..ix.clone() };
    let to = Move { from: p, schema: &c.schema.clone(), table: &c.name.clone() };
    for part in &mut new.parts {
        if let Part::Expr(e) = part {
            *e = to.index_expr(w, e)?;
        }
    }
    new.predicate = new.predicate.as_ref().map(|e| to.index_expr(w, e)).transpose()?;
    let base = match () {
        () if ix.primary => c.name.clone(),
        () => format!("{}_{}", c.name, like::labels(c, ix)),
    };
    new.name = pick_name(w, &c.schema, &c.name, &base, ix.name_label())?;
    let new = bound_index(w, c, new)?;
    build_index(w, env, c, new)
}

fn foreign(w: &mut WriteView, f: &ForeignKey, c: &mut Table) -> Result<()> {
    if let Some(own) = c.foreign.iter_mut().find(|x| !x.inherited && same_foreign(x, f) && x.defer == f.defer && x.not_valid == f.not_valid) {
        own.inherited = true;
        return Ok(());
    }
    let name = match has_constraint(c, &f.name) {
        false => f.name.clone(),
        true => constraint_name(c, None, &[], &format!("{}_{}", c.name, join_names(&c.columns, &f.columns, "_")), "fkey")?,
    };
    let new = ForeignKey { name, inherited: true, comment: None, oid: 0, ..f.clone() };
    if !new.not_valid {
        let parent = load(w, &f.schema, &f.table)?;
        each_leaf(w, c, &mut |w, leaf| check_references(w, leaf, &parent, &new))?;
    }
    c.foreign.push(new);
    Ok(())
}

/// Kopia wyzwalacza wierszowego dla partycji.
pub fn clone_trigger(w: &mut WriteView, p: &Table, c: &Table, tr: &Trigger) -> Result<Trigger> {
    if c.triggers.iter().any(|x| x.name == tr.name) {
        return Err(sql_err("42710", format!("trigger \"{}\" for relation \"{}\" already exists", tr.name, c.name)));
    }
    let when = match &tr.when {
        Some((_, text)) => Some(Move { from: p, schema: &c.schema, table: &c.name }.expr(w, text)?),
        None => None,
    };
    Ok(Trigger { when, inherited: true, comment: None, oid: 0, constraint_oid: 0, ..tr.clone() })
}

// ---------------------------------------------------------------- ALTER TABLE

/// Jedna zmiana z `ALTER TABLE` razem z partycjami.
pub(super) fn alter_family(w: &mut WriteView, env: Env, t: &mut Table, a: &Alter, only: bool) -> Result<()> {
    if inheritance::alter_family(w, env, t, a, only)?.is_some() {
        return Ok(());
    }
    match a {
        Alter::Attach { name, bounds, pos } => return attach(w, env, t, name, bounds, *pos),
        Alter::Detach(name) => return detach(w, env, t, name),
        _ => {}
    }
    if t.parent.is_some() {
        refuse_inherited(w, t, a)?;
    }
    let mut only = only && !children(t).is_empty();
    if only {
        refuse_only(t, a)?;
    }
    if let (Alter::DropConstraint { name, .. }, true) = (a, only) {
        // jak w PostgreSQL: warunek CHECK zostaje w partycjach jako ich własny, a klucze i tak znikają z całej rodziny
        only = t.checks.iter().any(|k| k.name == name.text);
        for c in children(t).iter().filter(|_| only) {
            let mut c = child(w, env, c)?;
            c.checks.iter_mut().filter(|k| k.name == name.text).for_each(|k| k.origin = Origin::Own);
            catalog::save_table(w, &c)?;
        }
    }
    step(w, env, t, a, only)
}

/// Kolumna, która znika z powodu `CASCADE` innego obiektu, znika naraz z całej rodziny. Dla partycji nic nie robi: robi to tabela nadrzędna.
pub fn cascade_column(w: &mut WriteView, env: Env, t: &mut Table, name: &str) -> Result<()> {
    if t.inherits() {
        return inheritance::cascade_column(w, env, t, name);
    }
    if t.parent.is_some() {
        return Ok(());
    }
    catalog::save_table(w, t)?;
    step(w, env, t, &Alter::DropColumn { name: at_start(name), if_exists: true, cascade: true }, false)
}

/// Usuwa kolumnę (i jej zależności widokowe) z całej rodziny partycji: najpierw walidacja i poprawa widoków
/// przy jeszcze zgodnych kolumnach wszystkich partycji, potem samo usuwanie bez `join_family` w połowie drogi.
fn before_drop_column_family(w: &mut WriteView, env: Env, t: &Table, col_name: &str, cascade: bool) -> Result<()> {
    let mut all = vec![t.clone()];
    all.extend(descendants(w, t)?);
    for node in &all {
        let Some(mut c) = node.column(col_name) else { continue };
        let mut sim = node.clone();
        for g in sim.generated_from(c).into_iter().rev() {
            let other = sim.columns[g].name.clone();
            if !cascade {
                return Err(sql_err("2BP01", format!("cannot drop column {col_name} of table {} because other objects depend on it", sim.name))
                    .with_detail(format!("column {other} of table {0} depends on column {col_name} of table {0}", sim.name))
                    .with_hint(CASCADE_HINT));
            }
            view::before_drop(w, env, &sim.schema, &sim.name, Some(&other), true, &[])?;
            sim.columns.remove(g);
            c -= usize::from(g < c);
        }
        view::before_drop(w, env, &node.schema, &node.name, Some(col_name), cascade, &[])?;
    }
    Ok(())
}

fn drop_column_family(w: &mut WriteView, env: Env, t: &mut Table, col_name: &str, cascade: bool) -> Result<()> {
    let kids = children(t);
    if let Some(c) = t.column(col_name) {
        drop_column_checked(w, env, t, c, cascade, false)?;
        catalog::save_table(w, t)?;
    }
    for kid in kids {
        let mut c = catalog::load_one(&mut *w, &kid.schema, &kid.name)?
            .ok_or_else(|| Error::Corruption(format!("table \"{}\" is not a partition of \"{}\"", kid.name, t.name)))?;
        env.check_unused(w, &c.schema, &c.name, "ALTER TABLE")?;
        rowlock::table(c.id, &c.name)?;
        drop_column_family(w, env, &mut c, col_name, cascade)?;
    }
    Ok(())
}

fn step(w: &mut WriteView, env: Env, t: &mut Table, a: &Alter, only: bool) -> Result<()> {
    if !t.is_partitioned() {
        return alter(w, env, t, a);
    }
    if !only && let Alter::DropColumn { name, if_exists, cascade } = a {
        if t.column(&name.text).is_none() && *if_exists {
            return Ok(());
        }
        let _ = column(t, name)?;
        before_drop_column_family(w, env, t, &name.text, *cascade)?;
        drop_column_family(w, env, t, &name.text, *cascade)?;
        if let Some(new) = catalog::load(&mut *w, &t.schema, &t.name)? {
            *t = new;
        }
        return Ok(());
    }
    let old = t.clone();
    alter(w, env, t, a)?;
    if !only {
        for c in children(t) {
            let mut c = child(w, env, &c)?;
            follow(w, env, (&old, t), &mut c, a)?;
        }
    }
    if let Some(new) = catalog::load(&mut *w, &t.schema, &t.name)? {
        *t = new;
    }
    Ok(())
}

/// Zmiana `a` tabeli nadrzędnej (`old` → `p`) w partycji `c`.
fn follow(w: &mut WriteView, env: Env, (old, p): (&Table, &Table), c: &mut Table, a: &Alter) -> Result<()> {
    let same = |w: &mut WriteView, c: &mut Table| step(w, env, c, a, false);
    match a {
        Alter::Add { element, not_valid, .. } => {
            let added = p.columns.len() > old.columns.len();
            if let Some(col) = element.columns.first().filter(|_| added) {
                let new = &p.columns[old.columns.len()];
                let numbers = shared_numbers(p, new)?;
                let default = numbers.or_else(|| col.default.clone());
                let mut alone = CreateTable::new(ObjectName::unqualified(at_start(&c.name)));
                alone.columns.push(ColumnSpec { default, sequence: None, ..col.clone() });
                step(w, env, c, &Alter::Add { if_not_exists: false, element: Box::new(alone), not_valid: *not_valid }, false)?;
            }
            inherit(w, env, Some(old), p, c, How::Add)
        }
        Alter::DropColumn { name, cascade, .. } => step(w, env, c, &Alter::DropColumn { name: name.clone(), if_exists: true, cascade: *cascade }, false),
        Alter::DropConstraint { name, cascade, .. } => lose(w, env, old, c, &name.text, *cascade),
        Alter::AddIdentity { column: name, .. } => {
            let i = column(c, name)?;
            c.columns[i].default = shared_numbers(p, &p.columns[i])?;
            catalog::save_table(w, c)?;
            pass_default(w, env, c, i)
        }
        Alter::DropIdentity { column: name, .. } => {
            let i = column(c, name)?;
            if let Some(seq) = &old.columns[i].sequence {
                forget_numbers(w, env, c, i, (&old.schema, seq))?;
            }
            Ok(())
        }
        Alter::RenameConstraint(from, _) => {
            if old.checks.iter().any(|k| k.name == from.text) {
                return same(w, c);
            }
            Ok(()) // nazwy indeksów poprawia `index_renamed`, a klucz obcy partycji ma własną
        }
        Alter::Constraint { name, .. } | Alter::Validate(name) => {
            let own = match old.foreign.iter().find(|f| f.name == name.text) {
                Some(f) => c.foreign.iter().find(|x| x.inherited && same_foreign(x, f)).map(|x| x.name.clone()),
                None => Some(name.text.clone()),
            };
            let Some(own) = own.map(|text| Name { text, pos: name.pos }) else { return Ok(()) };
            let a = match a {
                Alter::Constraint { defer, .. } => Alter::Constraint { name: own, defer: *defer },
                _ => Alter::Validate(own),
            };
            step(w, env, c, &a, false)
        }
        Alter::Trigger { target: TriggerTarget::Name(n), .. } => match c.triggers.iter().any(|tr| tr.inherited && tr.name == n.text) {
            true => same(w, c),
            false => Ok(()),
        },
        Alter::NotNull { column: name, set: false } => match column(c, name)? {
            i if c.primary_key.contains(&i) || c.indexes.iter().any(|ix| ix.primary && ix.key_columns().contains(&i)) => Ok(()),
            _ => same(w, c),
        },
        Alter::Trigger { .. } | Alter::NotNull { .. } | Alter::Type { .. } | Alter::Default { .. } | Alter::Expression { .. } | Alter::RenameColumn(..) => same(w, c),
        Alter::NoEffect { .. }
        | Alter::Owner(_)
        | Alter::ViewOptions(_)
        | Alter::Identity { .. }
        | Alter::SetSchema(_)
        | Alter::RenameTable(_)
        | Alter::RowSecurity { .. }
        | Alter::Attach { .. }
        | Alter::Inherit(_)
        | Alter::NoInherit(_)
        | Alter::Detach(_) => Ok(()),
    }
}

/// Wartość domyślna kolumny `i` partycji `c` trafia też do jej partycji.
fn pass_default(w: &mut WriteView, env: Env, c: &Table, i: usize) -> Result<()> {
    for next in children(c) {
        let mut next = child(w, env, &next)?;
        next.columns[i].default = c.columns[i].default.clone();
        catalog::save_table(w, &next)?;
        pass_default(w, env, &next, i)?;
    }
    Ok(())
}

/// Czy wyrażenie to `nextval` tej sekwencji, zapisane przez [`shared_numbers`]?
fn takes(text: &str, (schema, seq): (&str, &str)) -> bool {
    let Ok(tokens) = tokenize(text) else { return false };
    names::takes_from(text, schema, seq)
        && tokens.iter().any(|t| matches!(&t.tok, Tok::String(s) if parse_regclass(s).is_ok_and(|(s, _)| s.as_deref() == Some(schema))))
}

fn forget_numbers(w: &mut WriteView, env: Env, c: &mut Table, i: usize, seq: (&str, &str)) -> Result<()> {
    if c.columns[i].default.as_ref().is_some_and(|(_, text)| takes(text, seq)) {
        c.columns[i].default = None;
        catalog::save_table(w, c)?;
    }
    for next in children(c) {
        let mut next = child(w, env, &next)?;
        forget_numbers(w, env, &mut next, i, seq)?;
    }
    Ok(())
}

/// Tabela nadrzędna `p` straciła ograniczenie albo indeks `name`: partycja `c` traci swój odpowiednik.
pub fn lose(w: &mut WriteView, env: Env, p: &Table, c: &mut Table, name: &str, cascade: bool) -> Result<()> {
    let mut own = None;
    if p.checks.iter().any(|k| k.name == name) {
        let Some(k) = c.checks.iter_mut().find(|k| k.name == name) else { return Ok(()) };
        if k.origin == Origin::Both {
            k.origin = Origin::Own;
            return catalog::save_table(w, c);
        }
        own = Some(name.to_string());
    } else if let Some(f) = p.foreign.iter().find(|f| f.name == name) {
        own = c.foreign.iter().find(|x| x.inherited && same_foreign(x, f)).map(|x| x.name.clone());
    } else if c.pk_parent.as_deref() == Some(name) {
        own = Some(c.pk_name.clone());
    } else if let Some(ix) = c.indexes.iter().find(|ix| ix.parent.as_deref() == Some(name)) {
        own = Some(ix.name.clone());
    }
    let Some(own) = own else { return Ok(()) };
    let before = c.clone();
    if let Some(i) = c.indexes.iter().position(|ix| ix.name == own && !ix.constraint) {
        let ix = c.indexes.remove(i);
        release_referrers(w, env, c, cascade, &format!("index {own}"))?;
        destroy_index(w, c, &ix)?;
        catalog::save_table(w, c)?;
    } else {
        alter(w, env, c, &Alter::DropConstraint { name: at_start(&own), if_exists: true, cascade })?;
    }
    for next in children(c) {
        let mut next = child(w, env, &next)?;
        lose(w, env, &before, &mut next, &own, cascade)?;
    }
    Ok(())
}

/// Czego nie da się zmienić w samej partycji, bo pochodzi z tabeli nadrzędnej.
fn refuse_inherited(w: &mut WriteView, t: &Table, a: &Alter) -> Result<()> {
    let no = |code: &'static str, msg: String, pos: usize| Err(sql_err_at(code, msg, pos));
    let known = |n: &Name| t.column(&n.text).is_some();
    let identity = |what: &str, n: &Name| no("42P16", format!("cannot {what} a partition"), n.pos);
    match a {
        Alter::Add { element, if_not_exists, .. } => match element.columns.first() {
            Some(c) if !(*if_not_exists && known(&c.name)) => no("42809", "cannot add column to a partition".into(), c.name.pos),
            _ => Ok(()),
        },
        Alter::DropColumn { name, .. } if known(name) => no("42P16", format!("cannot drop inherited column \"{}\"", name.text), name.pos),
        Alter::RenameColumn(name, _) if known(name) => no("42P16", format!("cannot rename inherited column \"{}\"", name.text), name.pos),
        Alter::Type { column: name, .. } if known(name) => no("42P16", format!("cannot alter inherited column \"{}\"", name.text), name.pos),
        Alter::Expression { column: name, expr, .. } if t.column(&name.text).is_some_and(|c| t.columns[c].generated) => match expr {
            None => no("42P16", "cannot drop generation expression from inherited column".into(), name.pos),
            Some(_) => no("0A000", format!("column \"{}\" of a partition must have the same generation expression as its parent table", name.text), name.pos),
        },
        Alter::AddIdentity { column, .. } => identity("add identity to a column of", column),
        Alter::DropIdentity { column, .. } => identity("drop identity from a column of", column),
        Alter::Identity { column, .. } => identity("change identity column of", column),
        Alter::NotNull { column: name, set: false } => {
            let Some((schema, parent)) = t.parent.as_deref() else { return Ok(()) };
            let p = catalog::load_one(&mut *w, schema, parent)?;
            match p.as_ref().and_then(|p| Some(p.columns[p.column(&name.text)?].not_null)) {
                Some(true) => no("42P16", format!("column \"{}\" is marked NOT NULL in parent table", name.text), name.pos),
                _ => Ok(()),
            }
        }
        Alter::DropConstraint { name, .. } if is_inherited(t, &name.text) => {
            no("42P16", format!("cannot drop inherited constraint \"{}\" of relation \"{}\"", name.text, t.name), name.pos)
        }
        Alter::RenameConstraint(name, _) if t.checks.iter().any(|k| k.name == name.text && k.origin != Origin::Own) => {
            no("42P16", format!("cannot rename inherited constraint \"{}\"", name.text), name.pos)
        }
        Alter::Constraint { name, .. } if t.foreign.iter().any(|f| f.name == name.text && f.inherited) => {
            no("55000", format!("cannot alter constraint \"{}\" on relation \"{}\"", name.text, t.name), name.pos)
        }
        _ => Ok(()),
    }
}

fn is_inherited(t: &Table, name: &str) -> bool {
    (t.pk_parent.is_some() && t.pk_name == name)
        || t.indexes.iter().any(|ix| ix.name == name && ix.parent.is_some())
        || t.checks.iter().any(|k| k.name == name && k.origin != Origin::Own)
        || t.foreign.iter().any(|f| f.name == name && f.inherited)
}

/// `ALTER TABLE ONLY` na tabeli z partycjami: co musi objąć też partycje.
fn refuse_only(t: &Table, a: &Alter) -> Result<()> {
    let no = |msg: String, pos: usize| Err(sql_err_at("42P16", msg, pos));
    let hinted = |msg: &str, pos: usize| Err(sql_err_at("42P16", msg, pos).with_hint(ONLY_HINT));
    match a {
        Alter::Add { element, .. } => match (element.columns.first(), element.foreign.first()) {
            (Some(c), _) => no("column must be added to child tables too".into(), c.name.pos),
            _ if !element.checks.is_empty() => Err(sql_err("42P16", "constraint must be added to child tables too").with_hint(ONLY_HINT)),
            (_, Some((_, r))) => {
                let msg = format!("cannot use ONLY for foreign key on partitioned table \"{}\" referencing relation \"{}\"", t.name, r.table.name.text);
                Err(sql_err_at("42809", msg, r.table.pos()))
            }
            _ => Ok(()),
        },
        Alter::DropColumn { name, .. } => hinted("cannot drop column from only the partitioned table when partitions exist", name.pos),
        Alter::Type { column, .. } => no(format!("type of inherited column \"{}\" must be changed in child tables too", column.text), column.pos),
        Alter::RenameColumn(name, _) => no(format!("inherited column \"{}\" must be renamed in child tables too", name.text), name.pos),
        Alter::RenameConstraint(name, _) if t.checks.iter().any(|k| k.name == name.text) => {
            no(format!("inherited constraint \"{}\" must be renamed in child tables too", name.text), name.pos)
        }
        Alter::NotNull { column, set } if t.column(&column.text).is_some_and(|c| t.columns[c].not_null != *set) => match set {
            true => hinted("constraint must be added to child tables too", column.pos),
            false => hinted("cannot remove constraint from only the partitioned table when partitions exist", column.pos),
        },
        Alter::Expression { column, expr, .. } => {
            let what = if expr.is_some() { "SET" } else { "DROP" };
            Err(sql_err_at("0A000", format!("ALTER TABLE / {what} EXPRESSION must be applied to child tables too"), column.pos))
        }
        Alter::AddIdentity { column, .. } => hinted("cannot add identity to a column of only the partitioned table", column.pos),
        Alter::DropIdentity { column, .. } => hinted("cannot drop identity from a column of only the partitioned table", column.pos),
        Alter::Validate(name) if t.checks.iter().any(|k| k.name == name.text && k.not_valid) => no("constraint must be validated on child tables too".into(), name.pos),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------- ATTACH i DETACH

fn attach(w: &mut WriteView, env: Env, p: &mut Table, name: &ObjectName, spec: &BoundSpec, pos: usize) -> Result<()> {
    if !p.is_partitioned() {
        return Err(wrong_action(p, "ATTACH PARTITION"));
    }
    let Some(found) = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), name)? else {
        if env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), name)?.is_some() {
            return Err(sql_err_at("42809", format!("ALTER action ATTACH PARTITION cannot be performed on relation \"{}\"", name.name.text), name.pos()));
        }
        return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", name.name.text), name.pos()));
    };
    let mut c = load(w, &found.schema, &found.name)?;
    env.check_unused(w, &c.schema, &c.name, "ALTER TABLE")?;
    rowlock::table(c.id, &c.name)?;
    if c.materialized.is_some() {
        return Err(view::not_a(&name.name, "table"));
    }
    if c.parent.is_some() {
        return Err(sql_err_at("42809", format!("\"{}\" is already a partition", c.name), name.pos()));
    }
    if c.id == p.id || p.above.iter().any(|a| a.id == c.id) {
        return Err(sql_err_at("42P07", "circular inheritance not allowed", name.pos()).with_detail(format!("\"{}\" is already a child of \"{}\".", p.name, c.name)));
    }
    if c.inherits() {
        let what = if c.parents.is_empty() { "parent" } else { "child" };
        return Err(sql_err_at("42809", format!("cannot attach inheritance {what} as partition"), name.pos()));
    }
    let words = match (temp::is_temp_schema(&c.schema), temp::is_temp_schema(&p.schema)) {
        (false, true) => "a permanent relation as partition of temporary",
        (true, false) => "a temporary relation as partition of permanent",
        _ => "",
    };
    if !words.is_empty() {
        return Err(sql_err_at("42809", format!("cannot attach {words} relation \"{}\"", p.name), name.pos()));
    }
    same_columns(w, p, &c)?;
    if let Some(tr) = c.triggers.iter().find(|tr| tr.level == TriggerLevel::Row && (tr.old_table.is_some() || tr.new_table.is_some())) {
        return Err(sql_err("55000", format!("trigger \"{}\" prevents table \"{}\" from becoming a partition", tr.name, c.name))
            .with_detail("ROW triggers with transition tables are not supported on partitions."));
    }
    let slot = slot(w, env, p.clone(), (&c.schema, &c.name), spec, pos)?;
    each_leaf(w, &c, &mut |w, leaf| {
        scan_rows(w, leaf, |w, _, row| match with_calls(w, env, slot.scheme.calls || partition::calls(p), |cx| Ok(slot.scheme.route(&row, cx)? == Some(slot.at) && partition::fits(p, &row, cx)?))? {
            true => Ok(()),
            false => Err(sql_err("23514", format!("partition constraint of relation \"{}\" is violated by some row", leaf.name))),
        })
    })?;
    for i in 0..c.columns.len() {
        if p.columns[i].identity.is_some() {
            c.columns[i].default = shared_numbers(p, &p.columns[i])?;
            pass_default(w, env, &c, i)?;
        }
    }
    *p = link(w, &mut c, slot)?;
    let mut c = load(w, &c.schema, &c.name)?;
    inherit(w, env, None, p, &mut c, How::Attach)?;
    *p = load(w, &p.schema, &p.name)?;
    Ok(())
}

fn wrong_action(t: &Table, action: &str) -> Error {
    sql_err("42809", format!("ALTER action {action} cannot be performed on relation \"{}\"", t.name)).with_detail("This operation is not supported for tables.")
}

/// Partycja musi mieć takie same kolumny. PostgreSQL pozwala na inną kolejność, my nie: wiersz jest wspólny dla obu opisów.
fn same_columns(w: &mut WriteView, p: &Table, c: &Table) -> Result<()> {
    let bad = |code: &'static str, msg: String| Err(sql_err(code, msg));
    if let Some(x) = c.columns.iter().find(|x| p.column(&x.name).is_none()) {
        return Err(sql_err("42804", format!("table \"{}\" contains column \"{}\" not found in parent \"{}\"", c.name, x.name, p.name))
            .with_detail("The new partition may contain only the columns present in parent."));
    }
    if let Some(x) = c.columns.iter().find(|x| x.identity.is_some()) {
        return Err(sql_err("42P17", format!("table \"{}\" being attached contains an identity column \"{}\"", c.name, x.name))
            .with_detail("The new partition may not contain an identity column."));
    }
    for a in &p.columns {
        let Some(i) = c.column(&a.name) else { return bad("42804", format!("child table is missing column \"{}\"", a.name)) };
        let b = &c.columns[i];
        if a.ty != b.ty {
            return bad("42804", format!("child table \"{}\" has different type for column \"{}\"", c.name, a.name));
        }
        if a.collation != b.collation {
            return bad("42P21", format!("child table \"{}\" has different collation for column \"{}\"", c.name, a.name));
        }
        if a.not_null && !b.not_null {
            return Err(unmarked(c, i));
        }
        match (a.generated, b.generated) {
            (true, false) => return bad("42804", format!("column \"{}\" in child table must be a generated column", a.name)),
            (false, true) => return bad("42804", format!("column \"{}\" in child table must not be a generated column", a.name)),
            (true, true) if a.is_virtual != b.is_virtual => {
                let kind = |c: &Column| if c.is_virtual { "VIRTUAL" } else { "STORED" };
                return Err(sql_err("42804", format!("column \"{}\" inherits from generated column of different kind", a.name))
                    .with_detail(format!("Parent column is {}, child column is {}.", kind(a), kind(b))));
            }
            (true, true) => {
                let text = |c: &Column| c.default.as_ref().map(|d| d.1.clone()).unwrap_or_default();
                let (_, wanted) = Move { from: p, schema: &c.schema, table: &c.name }.expr(w, &text(a))?;
                if !same_text(&c.schema, &wanted, &text(b)) {
                    return bad("0A000", format!("column \"{}\" of a partition must have the same generation expression as its parent table", a.name));
                }
            }
            _ => {}
        }
    }
    if p.columns.iter().zip(&c.columns).any(|(a, b)| a.name != b.name) {
        return Err(sql_err("0A000", format!("table \"{}\" has the columns of \"{}\" in a different order, which is not supported yet", c.name, p.name))
            .with_hint("Create the partition with CREATE TABLE ... PARTITION OF and copy the rows with INSERT ... SELECT."));
    }
    Ok(())
}

fn detach(w: &mut WriteView, env: Env, p: &mut Table, name: &ObjectName) -> Result<()> {
    if !p.is_partitioned() {
        return Err(wrong_action(p, "DETACH PARTITION"));
    }
    let Some(found) = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), name)? else {
        return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", name.name.text), name.pos()));
    };
    let linked = found.parent.as_deref().is_some_and(|(s, n)| p.same_as(s, n));
    if !linked {
        return Err(sql_err_at("42P01", format!("relation \"{}\" is not a partition of relation \"{}\"", found.name, p.name), name.pos()));
    }
    let mut c = load(w, &found.schema, &found.name)?;
    env.check_unused(w, &c.schema, &c.name, "ALTER TABLE")?;
    rowlock::table(c.id, &c.name)?;
    check_removable(w, &[&c])?;
    unlink(w, p, &c)?;
    c.parent = None;
    c.pk_parent = None;
    c.indexes.iter_mut().for_each(|ix| ix.parent = None);
    c.checks.iter_mut().for_each(|k| k.origin = Origin::Own);
    c.foreign.iter_mut().for_each(|f| f.inherited = false);
    let gone: Vec<String> = c.triggers.iter().filter(|tr| tr.inherited).map(|tr| tr.name.clone()).collect();
    c.triggers.retain(|tr| !tr.inherited);
    catalog::save_table(w, &c)?;
    let mut c = load(w, &c.schema, &c.name)?;
    for name in &gone {
        lose_trigger(w, env, &c, name)?;
    }
    for (i, col) in p.columns.iter().enumerate() {
        if let Some(seq) = &col.sequence {
            forget_numbers(w, env, &mut c, i, (&p.schema, seq))?;
        }
    }
    *p = load(w, &p.schema, &p.name)?;
    Ok(())
}

/// Usuwa partycję z podziału tabeli nadrzędnej.
fn unlink(w: &mut WriteView, p: &mut Table, c: &Table) -> Result<()> {
    if let Some(s) = &p.scheme {
        let mut s = Scheme::clone(s);
        s.children.retain(|x| !(x.schema == c.schema && x.name == c.name));
        s.arrange();
        p.scheme = Some(Arc::new(s));
        catalog::save_table(w, p)?;
    }
    Ok(())
}

/// Partycja `c` zaraz zniknie razem z tabelą: tabela nadrzędna przestaje ją mieć.
pub(super) fn forget(w: &mut WriteView, c: &Table) -> Result<()> {
    let Some((schema, name)) = c.parent.as_deref() else { return Ok(()) };
    match catalog::load_one(&mut *w, schema, name)? {
        Some(mut p) => unlink(w, &mut p, c),
        None => Ok(()),
    }
}

/// Czy na wiersze partycji `gone` nie wskazuje klucz obcy przez tabelę, do której należą? Musi być sprawdzone przed ich usunięciem.
fn check_removable(w: &mut WriteView, gone: &[&Table]) -> Result<()> {
    let mut leaving: Vec<u32> = Vec::new();
    for t in gone {
        leaving.push(t.id);
        leaving.extend(descendants(w, t)?.iter().map(|t| t.id));
    }
    // klucz do tabeli, która sama znika, obsługuje DROP
    let above: Vec<_> = gone.iter().flat_map(|t| t.above.iter()).filter(|a| !leaving.contains(&a.id)).collect();
    if above.is_empty() {
        return Ok(());
    }
    for mut other in catalog::load_all(w)? {
        if leaving.contains(&other.id) || other.is_partitioned() {
            continue; // wiersze klucza z tabeli partycjonowanej są w jej partycjach, a te mają jego kopie
        }
        let affects = |f: &ForeignKey| !f.not_valid && above.iter().any(|a| a.schema == f.schema && a.name == f.table);
        if !other.foreign.iter().any(affects) {
            continue;
        }
        catalog::join_family(w, &mut other)?;
        for f in other.foreign.iter().filter(|f| affects(f)) {
            let parent = load(w, &f.schema, &f.table)?;
            scan_rows(w, &other, |w, _, row| {
                let Some(key) = key_of(&row, &f.columns) else { return Ok(()) };
                let Some((home, _)) = super::super::foreign::parent_rows(w, &parent, f, &key)? else { return Ok(()) };
                if !leaving.contains(&home.id) {
                    return Ok(());
                }
                let name = gone.iter().find(|t| t.id == home.id || home.above.iter().any(|a| a.id == t.id)).map_or(&home.name, |t| &t.name);
                let mut e = sql_err("23503", format!("removing partition \"{name}\" violates foreign key constraint \"{}\"", f.name));
                let shown = key.iter().map(exec::shown).collect::<Vec<_>>().join(", ");
                set_detail(&mut e, format!("Key ({})=({shown}) is still referenced from table \"{}\".", f.target.join(", "), other.name));
                Err(e)
            })?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- nazwy

/// Tabela zmieniła nazwę albo schemat: poprawia tabelę nad nią i jej partycje.
pub(super) fn relinked(w: &mut WriteView, (schema, name): (&str, &str), t: &Table) -> Result<()> {
    if let Some((ps, pn)) = t.parent.as_deref()
        && let Some(mut p) = catalog::load_one(&mut *w, ps, pn)?
        && let Some(s) = &p.scheme
    {
        let mut s = Scheme::clone(s);
        for c in s.children.iter_mut().filter(|c| c.schema == schema && c.name == name) {
            (c.schema, c.name) = (t.schema.clone(), t.name.clone());
        }
        p.scheme = Some(Arc::new(s));
        catalog::save_table(w, &p)?;
    }
    for c in children(t) {
        if let Some(mut c) = catalog::load_one(&mut *w, &c.schema, &c.name)? {
            c.parent = Some(Box::new((t.schema.clone(), t.name.clone())));
            catalog::save_table(w, &c)?;
        }
    }
    Ok(())
}

/// Odwołania do partycji i tabeli nadrzędnej w opisie `t` po zmianie nazwy schematu. Czy coś się zmieniło?
pub(super) fn schema_renamed(t: &mut Table, old: &str, new: &str) -> bool {
    let mut changed = false;
    if let Some(p) = t.parent.as_mut().filter(|p| p.0 == old) {
        p.0 = new.to_string();
        changed = true;
    }
    if let Some(s) = t.scheme.as_ref().filter(|s| s.children.iter().any(|c| c.schema == old)) {
        let mut s = Scheme::clone(s);
        s.children.iter_mut().filter(|c| c.schema == old).for_each(|c| c.schema = new.to_string());
        t.scheme = Some(Arc::new(s));
        changed = true;
    }
    changed
}

/// Indeks (także klucz główny) tabeli `t` zmienił nazwę: poprawia odwołania w jej partycjach.
pub(super) fn index_renamed(w: &mut WriteView, t: &Table, old: &str, new: &str) -> Result<()> {
    for c in children(t) {
        let Some(mut c) = catalog::load_one(&mut *w, &c.schema, &c.name)? else { continue };
        let own = c.indexes.iter_mut().map(|ix| &mut ix.parent).chain(Some(&mut c.pk_parent));
        own.filter(|p| p.as_deref() == Some(old)).for_each(|p| *p = Some(new.to_string()));
        catalog::save_table(w, &c)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- indeksy i wyzwalacze

/// Nowy indeks tabeli `t` (w `old` go nie było) w jej partycjach.
pub(super) fn index_added(w: &mut WriteView, env: Env, old: &Table, t: &Table) -> Result<()> {
    for c in children(t) {
        let mut c = child(w, env, &c)?;
        inherit(w, env, Some(old), t, &mut c, How::Add)?;
    }
    Ok(())
}

/// Tabela (`old` = opis sprzed zmiany) straciła zwykły indeks `name`.
pub(super) fn index_dropped(w: &mut WriteView, env: Env, old: &Table, name: &str) -> Result<()> {
    for c in children(old) {
        let mut c = child(w, env, &c)?;
        lose(w, env, old, &mut c, name, false)?;
    }
    Ok(())
}

/// Indeks partycji, który należy do indeksu wyżej, znika tylko razem z nim.
pub(super) fn refuse_index_drop(t: &Table, name: &str, pos: usize) -> Result<()> {
    let Some(p) = t.indexes.iter().find(|ix| ix.name == name).and_then(|ix| ix.parent.as_ref()) else { return Ok(()) };
    Err(sql_err_at("2BP01", format!("cannot drop index {name} because index {p} requires it"), pos).with_hint(format!("You can drop index {p} instead.")))
}

/// `ALTER INDEX nazwa ATTACH PARTITION indeks` (tak `pg_dump` odtwarza indeksy partycji).
pub fn attach_index(w: &mut WriteView, env: Env, name: &ObjectName, partition: &ObjectName) -> Result<()> {
    let mut find = |n: &ObjectName| -> Result<Table> {
        match resolve_index_owner(w, env, n)? {
            Some((s, t)) => load(w, &s, &t),
            None if env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n)?.is_some() => Err(view::not_a(&n.name, "index")),
            None => Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", n.name.text), n.pos())),
        }
    };
    let (p, mut c) = (find(name)?, find(partition)?);
    let (top, own) = (&name.name.text, &partition.name.text);
    if !p.is_partitioned() {
        return Err(sql_err_at("42809", format!("ALTER action ATTACH PARTITION cannot be performed on relation \"{top}\""), name.pos())
            .with_detail("This operation is not supported for indexes."));
    }
    env.check_unused(w, &c.schema, &c.name, "ALTER INDEX")?;
    rowlock::table(c.id, &c.name)?;
    let refused = |code: &'static str, detail: String| {
        Err(sql_err_at(code, format!("cannot attach index \"{own}\" as a partition of index \"{top}\""), partition.pos()).with_detail(detail))
    };
    let index_of = |t: &Table, n: &str| t.indexes.iter().position(|ix| ix.name == n);
    let current = match index_of(&c, own) {
        Some(i) => c.indexes[i].parent.clone(),
        None => c.pk_parent.clone(),
    };
    match current {
        Some(x) if x == *top => return Ok(()),
        Some(_) => return refused("55000", format!("Index \"{own}\" is already attached to another index.")),
        None => {}
    }
    if !c.parent.as_deref().is_some_and(|(s, n)| p.same_as(s, n)) {
        return refused("55000", format!("Index \"{own}\" is not an index on any partition of table \"{}\".", p.name));
    }
    let matches = match (index_of(&p, top), index_of(&c, own)) {
        (Some(a), Some(b)) => same_index(&c.schema, &p.indexes[a], &c.indexes[b]),
        (None, None) => p.primary_key == c.primary_key,
        _ => false,
    };
    if !matches {
        return refused("42P17", "The index definitions do not match.".into());
    }
    if c.pk_parent.as_ref() == Some(top) || c.indexes.iter().any(|ix| ix.parent.as_ref() == Some(top)) {
        return refused("55000", format!("Another index is already attached for partition \"{}\".", c.name));
    }
    match index_of(&c, own) {
        Some(i) => c.indexes[i].parent = Some(top.clone()),
        None => c.pk_parent = Some(top.clone()),
    }
    catalog::save_table(w, &c)
}

/// Indeksy partycji, które należą do indeksu `name` tabeli `t`: (partycja, nazwa).
pub(super) fn index_family(w: &mut WriteView, t: &Table, name: &str) -> Result<Vec<(Table, String)>> {
    let mut out = Vec::new();
    for c in children(t) {
        let c = load(w, &c.schema, &c.name)?;
        let own = match partition::matching_index(t, &c, name) {
            Some(LeafIndex::Index(i)) => c.indexes[i].name.clone(),
            _ => continue, // klucz główny to sama tabela
        };
        let below = index_family(w, &c, &own)?;
        out.push((c, own));
        out.extend(below);
    }
    Ok(out)
}

/// Nowy albo podmieniony wyzwalacz wierszowy tabeli `t`: kopie w partycjach.
pub fn pass_trigger(w: &mut WriteView, env: Env, t: &Table, name: &str) -> Result<()> {
    let Some(tr) = t.triggers.iter().find(|tr| tr.name == name && tr.level == TriggerLevel::Row) else { return Ok(()) };
    for c in children(t) {
        let mut c = child(w, env, &c)?;
        c.triggers.retain(|x| !(x.inherited && x.name == name));
        let new = clone_trigger(w, t, &c, tr)?;
        c.triggers.push(new);
        c.triggers.sort_by(|a, b| a.name.cmp(&b.name));
        catalog::save_table(w, &c)?;
        pass_trigger(w, env, &c, name)?;
    }
    Ok(())
}

pub fn lose_trigger(w: &mut WriteView, env: Env, t: &Table, name: &str) -> Result<()> {
    for c in children(t) {
        let mut c = child(w, env, &c)?;
        let before = c.triggers.len();
        c.triggers.retain(|x| !(x.inherited && x.name == name));
        if c.triggers.len() != before {
            catalog::save_table(w, &c)?;
            lose_trigger(w, env, &c, name)?;
        }
    }
    Ok(())
}

pub fn rename_trigger(w: &mut WriteView, env: Env, t: &Table, old: &str, new: &str) -> Result<()> {
    for c in children(t) {
        let mut c = child(w, env, &c)?;
        if c.triggers.iter().any(|x| x.name == new) {
            return Err(sql_err("42710", format!("trigger \"{new}\" for relation \"{}\" already exists", c.name)));
        }
        let Some(tr) = c.triggers.iter_mut().find(|x| x.inherited && x.name == old) else { continue };
        tr.name = new.to_string();
        c.triggers.sort_by(|a, b| a.name.cmp(&b.name));
        catalog::save_table(w, &c)?;
        rename_trigger(w, env, &c, old, new)?;
    }
    Ok(())
}
