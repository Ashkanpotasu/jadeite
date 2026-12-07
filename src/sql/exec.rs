//! Wykonywanie instrukcji SQL na widoku stron (snapshot czytelnika albo transakcja pisarza).

use std::cmp::Ordering;
use std::ops::{Bound as Range, Index};
use std::sync::Arc;

use super::Shared;
use super::ast::*;
use super::catalog::{self, Table};
use super::codec::{decode_row, encode_row, push_key, row_key};
use super::expr::{Binder, Bound, eval, eval_bool};
use super::types::{DataType, Value, cast, compare};
use crate::btree::{BTree, Iter, MAX_KEY_SIZE, Source, prefix_end};
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::pager::{PageRead, WriteView};

/// Limit PostgreSQL.
const MAX_COLUMNS: usize = 1600;

// ---------------------------------------------------------------- wynik zapytania

/// Opis kolumny wyniku.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: DataType,
}

/// Wiersz wyniku: `row[0]` albo `row.get("nazwa")`.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    columns: Arc<[ColumnInfo]>,
    values: Vec<Value>,
}

impl Row {
    /// Wartość pierwszej kolumny o tej nazwie (dokładnej – bez zmiany wielkości liter).
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.columns.iter().position(|c| c.name == name).map(|i| &self.values[i])
    }

    pub fn values(&self) -> &[Value] {
        &self.values
    }

    pub fn into_values(self) -> Vec<Value> {
        self.values
    }

    pub fn columns(&self) -> &[ColumnInfo] {
        &self.columns
    }
}

impl Index<usize> for Row {
    type Output = Value;
    fn index(&self, i: usize) -> &Value {
        &self.values[i]
    }
}

/// Wynik SELECT: iterator, który czyta wiersze dopiero w miarę pobierania (`ORDER BY`
/// po czymś innym niż klucz główny musi najpierw zebrać i posortować wszystkie).
pub struct Rows<'a> {
    columns: Arc<[ColumnInfo]>,
    state: State<'a>,
}

enum State<'a> {
    Running(Box<Running<'a>>),
    /// Wiersze już policzone (zapytanie w transakcji piszącej).
    Ready(std::vec::IntoIter<Row>),
    Done,
}

struct Running<'a> {
    plan: SelectPlan,
    scan: Scan<'a>,
    sorted: Option<std::vec::IntoIter<Vec<Value>>>,
}

impl<'a> Rows<'a> {
    pub fn columns(&self) -> &[ColumnInfo] {
        &self.columns
    }

    /// Liczy wszystkie wiersze od razu i uwalnia źródło danych.
    pub(crate) fn into_ready<'b>(self) -> Result<Rows<'b>> {
        let columns = self.columns.clone();
        let rows: Vec<Row> = self.collect::<Result<_>>()?;
        Ok(Rows { columns, state: State::Ready(rows.into_iter()) })
    }
}

impl Iterator for Rows<'_> {
    type Item = Result<Row>;

    fn next(&mut self) -> Option<Self::Item> {
        let result = match &mut self.state {
            State::Done => return None,
            State::Ready(rows) => return rows.next().map(Ok),
            State::Running(r) => r.next().transpose(),
        };
        if !matches!(result, Some(Ok(_))) {
            self.state = State::Done; // zwalnia snapshot od razu, nie dopiero w Drop
        }
        result.map(|r| r.map(|values| Row { columns: self.columns.clone(), values }))
    }
}

impl Running<'_> {
    /// Następny wiersz tabeli spełniający WHERE.
    fn input(&mut self) -> Result<Option<Vec<Value>>> {
        if let Some(s) = &mut self.sorted {
            return Ok(s.next());
        }
        Ok(next_match(&mut self.scan, self.plan.table.as_deref(), self.plan.filter.as_ref())?.map(|(_, row)| row))
    }

    fn next(&mut self) -> Result<Option<Vec<Value>>> {
        if self.plan.limit == Some(0) {
            return Ok(None);
        }
        if !self.plan.order.is_empty() && self.sorted.is_none() {
            self.sort()?;
        }
        while self.plan.offset > 0 {
            self.plan.offset -= 1;
            if self.input()?.is_none() {
                return Ok(None);
            }
        }
        let Some(row) = self.input()? else { return Ok(None) };
        if let Some(n) = &mut self.plan.limit {
            *n -= 1;
        }
        self.plan.items.iter().map(|e| Ok(eval(e, &row)?.into_owned())).collect::<Result<_>>().map(Some)
    }

    fn sort(&mut self) -> Result<()> {
        let mut rows = Vec::new();
        while let Some(row) = self.input()? {
            let keys: Vec<Value> =
                self.plan.order.iter().map(|o| Ok(eval(&o.expr, &row)?.into_owned())).collect::<Result<_>>()?;
            rows.push((keys, row));
        }
        let order = &self.plan.order;
        rows.sort_by(|(a, _), (b, _)| {
            let per_key = order.iter().zip(a.iter().zip(b)).map(|(o, (a, b))| match (a.is_null(), b.is_null()) {
                (true, true) => Ordering::Equal,
                (true, false) if o.nulls_first => Ordering::Less,
                (true, false) => Ordering::Greater,
                (false, true) if o.nulls_first => Ordering::Greater,
                (false, true) => Ordering::Less,
                _ if o.desc => compare(b, a),
                _ => compare(a, b),
            });
            per_key.fold(Ordering::Equal, Ordering::then)
        });
        self.sorted = Some(rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>().into_iter());
        Ok(())
    }
}

// ---------------------------------------------------------------- dostęp do wierszy

/// Które wpisy drzewa tabeli przeczytać. Warunek WHERE jest i tak sprawdzany na każdym
/// wierszu – tu chodzi tylko o to, żeby nie czytać całej tabeli bez potrzeby.
#[derive(Debug, Clone, PartialEq)]
enum Access {
    /// Konkretne klucze, rosnąco.
    Points(Vec<Vec<u8>>),
    Range(Range<Vec<u8>>, Range<Vec<u8>>),
}

/// Rozbija warunek na części połączone AND.
fn conjuncts<'b>(e: &'b Bound, out: &mut Vec<&'b Bound>) {
    match e {
        Bound::And(list) => list.iter().for_each(|e| conjuncts(e, out)),
        e => out.push(e),
    }
}

/// Stała zapisana tak jak klucz kolumny typu `ty`. `None`, gdy porównanie wymagałoby
/// zamiany kolumny (np. kolumna INTEGER z liczbą ułamkową) – wtedy klucz nie pomoże.
fn key_value(e: &Bound, ty: DataType) -> Result<Option<Value>> {
    if !e.is_const() {
        return Ok(None);
    }
    let v = eval(e, &[])?.into_owned();
    Ok(match (ty, &v) {
        (_, Value::Null) => Some(v),
        (DataType::Double, _) => Some(cast(v, DataType::Double, false)?),
        (t, Value::Double(_)) if t.is_int() => None,
        _ => Some(v),
    })
}

/// Wybiera najwęższy zakres klucza głównego wynikający z WHERE. Zwraca też, ile
/// początkowych kolumn klucza jest ustalonych przez `=`.
fn choose_access(table: &Table, filter: Option<&Bound>) -> Result<(Access, usize)> {
    let nothing = |fixed| Ok((Access::Points(Vec::new()), fixed));
    let mut parts = Vec::new();
    if let Some(f) = filter {
        conjuncts(f, &mut parts);
    }
    let mut prefix = Vec::new();
    for (n, &col) in table.primary_key.iter().enumerate() {
        let ty = table.columns[col].ty;
        let is_col = |e: &Bound| matches!(e, Bound::Column(c) if *c == col);
        let mut equal = None;
        let (mut lower, mut upper) = (None, None);
        // Z kilku granic w tę samą stronę bierzemy pierwszą; resztę załatwi filtr.
        for p in &parts {
            let mut bounds: Vec<(BinOp, &Bound)> = Vec::new();
            match p {
                Bound::Compare(op, l, r) if is_col(l) => bounds.push((*op, r)),
                Bound::Compare(op, l, r) if is_col(r) => {
                    let flipped = match op {
                        BinOp::Lt => BinOp::Gt,
                        BinOp::Le => BinOp::Ge,
                        BinOp::Gt => BinOp::Lt,
                        BinOp::Ge => BinOp::Le,
                        op => *op,
                    };
                    bounds.push((flipped, l));
                }
                Bound::Between { expr, low, high, not: false } if is_col(expr) => {
                    bounds.extend([(BinOp::Ge, &**low), (BinOp::Le, &**high)]);
                }
                Bound::In { expr, list, not: false } if table.primary_key.len() == 1 && is_col(expr) => {
                    let mut keys = Vec::with_capacity(list.len());
                    let mut usable = true;
                    for item in list {
                        match key_value(item, ty)? {
                            None => usable = false,
                            Some(Value::Null) => {}
                            Some(v) => {
                                let mut k = Vec::new();
                                push_key(&mut k, &v);
                                keys.push(k);
                            }
                        }
                    }
                    if usable {
                        keys.sort_unstable();
                        keys.dedup();
                        return Ok((Access::Points(keys), 0));
                    }
                }
                _ => {}
            }
            for (op, e) in bounds {
                let slot = match op {
                    BinOp::Eq => &mut equal,
                    BinOp::Gt | BinOp::Ge => &mut lower,
                    BinOp::Lt | BinOp::Le => &mut upper,
                    _ => continue,
                };
                if slot.is_some() {
                    continue;
                }
                match key_value(e, ty)? {
                    None => {}
                    Some(Value::Null) => return nothing(n), // porównanie z NULL nigdy nie jest prawdą
                    Some(v) => *slot = Some((op, v)),
                }
            }
        }
        if let Some((_, v)) = equal {
            push_key(&mut prefix, &v);
            continue;
        }
        // Pierwsza kolumna bez `=` może jeszcze zawęzić zakres; dalsze już nie.
        let with = |v: &Value| {
            let mut k = prefix.clone();
            push_key(&mut k, v);
            k
        };
        let start = match &lower {
            None => Range::Included(prefix.clone()),
            Some((BinOp::Ge, v)) => Range::Included(with(v)),
            Some((_, v)) => match prefix_end(&with(v)) {
                Range::Excluded(next) => Range::Included(next),
                _ => return nothing(n), // większego klucza już nie ma
            },
        };
        let end = match &upper {
            None => prefix_end(&prefix),
            Some((BinOp::Lt, v)) => Range::Excluded(with(v)),
            Some((_, v)) => prefix_end(&with(v)),
        };
        return Ok((Access::Range(start, end), n));
    }
    if table.primary_key.is_empty() {
        return Ok((Access::Range(Range::Unbounded, Range::Unbounded), 0));
    }
    Ok((Access::Points(vec![prefix]), table.primary_key.len()))
}

enum Scan<'a> {
    /// SELECT bez FROM: jeden pusty wiersz.
    Once(bool),
    Points(BTree<Source<'a>>, std::vec::IntoIter<Vec<u8>>),
    Range(Box<Iter<'a>>),
}

impl<'a> Scan<'a> {
    fn new(source: Source<'a>, table: &Table, access: Access) -> Scan<'a> {
        match access {
            Access::Points(keys) => Scan::Points(BTree::new(source, table.tree()), keys.into_iter()),
            Access::Range(start, end) => {
                let mut it = Iter::new(source, table.tree(), start.as_ref().map(Vec::as_slice), Range::Unbounded);
                it.set_end(end);
                Scan::Range(Box::new(it))
            }
        }
    }

    fn next(&mut self) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        match self {
            Scan::Once(done) => Ok((!std::mem::replace(done, true)).then(Default::default)),
            Scan::Range(it) => it.next().transpose(),
            Scan::Points(tree, keys) => {
                for k in keys.by_ref() {
                    if let Some(v) = tree.get(&k)? {
                        return Ok(Some((k, v)));
                    }
                }
                Ok(None)
            }
        }
    }
}

/// Następny wpis spełniający warunek: (klucz, wiersz).
fn next_match(scan: &mut Scan, table: Option<&Table>, filter: Option<&Bound>) -> Result<Option<(Vec<u8>, Vec<Value>)>> {
    while let Some((key, value)) = scan.next()? {
        let row = match table {
            Some(t) => decode_row(t, &key, &value)?,
            None => Vec::new(),
        };
        if match filter {
            Some(f) => eval_bool(f, &row)? == Some(true),
            None => true,
        } {
            return Ok(Some((key, row)));
        }
    }
    Ok(None)
}

/// Opis tabeli: z pamięci, a gdy go tam nie ma – z katalogu w pliku.
/// `private`: transakcja zmieniła schemat, więc nie może używać wspólnej pamięci.
fn find_table<P: PageRead>(p: &mut P, shared: &Shared, private: bool, name: &str) -> Result<Option<Arc<Table>>> {
    let version = p.header().schema_version;
    if !private && let Some(t) = shared.schema.get(version, name) {
        return Ok(Some(t));
    }
    let table = catalog::load(p, name)?.map(Arc::new);
    if let (Some(t), false) = (&table, private) {
        shared.schema.put(version, t);
    }
    Ok(table)
}

fn require_table<P: PageRead>(p: &mut P, shared: &Shared, private: bool, name: &Name) -> Result<Arc<Table>> {
    find_table(p, shared, private, &name.text)?
        .ok_or_else(|| sql_err_at("42P01", format!("relation \"{}\" does not exist", name.text), name.pos))
}

fn visible(t: &TableRef) -> &str {
    t.alias.as_deref().unwrap_or(&t.name.text)
}

// ---------------------------------------------------------------- SELECT

struct SortKey {
    expr: Bound,
    desc: bool,
    nulls_first: bool,
}

struct SelectPlan {
    table: Option<Arc<Table>>,
    filter: Option<Bound>,
    items: Vec<Bound>,
    /// Puste także wtedy, gdy kolejność klucza głównego już jest właściwa.
    order: Vec<SortKey>,
    limit: Option<u64>,
    offset: u64,
}

/// Nazwa kolumny wyniku bez aliasu (reguły PostgreSQL).
fn output_name(e: &Expr) -> String {
    match e {
        Expr::Column { name, .. } => name.text.clone(),
        Expr::Boolean(_) => "bool".into(),
        Expr::Cast { expr, to, .. } => match output_name(expr) {
            n if n == "?column?" => to.internal_name().into(),
            n => n,
        },
        _ => "?column?".into(),
    }
}

/// Wartość LIMIT lub OFFSET; NULL = brak.
fn row_count(b: &Binder, e: Option<&Expr>, what: &str, code: &'static str) -> Result<Option<u64>> {
    let Some(e) = e else { return Ok(None) };
    let b = Binder { table: None, visible: "", params: b.params };
    let n = b.bind(e).map_err(|err| match err {
        Error::Sql(s) if s.code == "42703" => sql_err("42P10", format!("argument of {what} must not contain variables")),
        err => err,
    })?;
    let mismatch = |t: DataType| {
        sql_err("42804", format!("argument of {what} must be type bigint, not type {}", t.base_name()))
    };
    let v = match n {
        (Bound::Const(Value::Null), _) => return Ok(None),
        (Bound::Const(Value::Text(s)), super::expr::Ty::Unknown) => super::types::parse_text(&s, DataType::BigInt)?,
        n => {
            let (e, t) = super::expr::output(n)?;
            if !t.is_number() {
                return Err(mismatch(t));
            }
            cast(eval(&e, &[])?.into_owned(), DataType::BigInt, false)?
        }
    };
    match v.as_i64() {
        None => Ok(None),
        Some(n) => u64::try_from(n).map(Some).map_err(|_| sql_err(code, format!("{what} must not be negative"))),
    }
}

pub(crate) fn select<'a>(
    mut source: Source<'a>,
    shared: &Shared,
    private: bool,
    s: &Select,
    params: &[Value],
) -> Result<Rows<'a>> {
    let table = match &s.from {
        Some(t) => Some(require_table(&mut source, shared, private, &t.name)?),
        None => None,
    };
    let b = Binder { table: table.as_deref(), visible: s.from.as_ref().map_or("", visible), params };

    let mut items = Vec::new();
    let mut columns = Vec::new();
    for item in &s.items {
        match item {
            SelectItem::All { table: q, pos } => {
                if let Some(q) = q {
                    b.check_qualifier(q)?;
                }
                let Some(t) = b.table else {
                    return Err(sql_err_at("42601", "SELECT * with no tables specified is not valid", *pos));
                };
                for (i, c) in t.columns.iter().enumerate() {
                    items.push(Bound::Column(i));
                    columns.push(ColumnInfo { name: c.name.clone(), data_type: c.ty });
                }
            }
            SelectItem::Expr { expr, alias } => {
                let (e, data_type) = b.output(expr)?;
                items.push(e);
                columns.push(ColumnInfo { name: alias.clone().unwrap_or_else(|| output_name(expr)), data_type });
            }
        }
    }
    let filter = s.filter.as_ref().map(|f| b.boolean(f, "WHERE")).transpose()?;

    let mut order = Vec::new();
    for o in &s.order {
        let expr = order_expr(&b, o, &items, &columns)?;
        order.push(SortKey { expr, desc: o.desc, nulls_first: o.nulls_first });
    }
    let limit = row_count(&b, s.limit.as_ref(), "LIMIT", "2201W")?;
    let offset = row_count(&b, s.offset.as_ref(), "OFFSET", "2201X")?.unwrap_or(0);

    let scan = match &table {
        None => Scan::Once(false),
        Some(t) => {
            let (access, fixed) = choose_access(t, filter.as_ref())?;
            if key_order_suffices(t, fixed, &order) {
                order.clear();
            }
            Scan::new(source, t, access)
        }
    };
    let plan = SelectPlan { table, filter, items, order, limit, offset };
    Ok(Rows { columns: columns.into(), state: State::Running(Box::new(Running { plan, scan, sorted: None })) })
}

/// ORDER BY: numer kolumny wyniku, nazwa kolumny wyniku albo dowolne wyrażenie.
fn order_expr(b: &Binder, o: &OrderItem, items: &[Bound], columns: &[ColumnInfo]) -> Result<Bound> {
    match &o.expr {
        Expr::Number(n) => {
            let Ok(n) = n.parse::<i64>() else {
                return Err(sql_err_at("42601", "non-integer constant in ORDER BY", o.pos));
            };
            let i = usize::try_from(n).ok().and_then(|n| n.checked_sub(1));
            i.and_then(|i| items.get(i).cloned())
                .ok_or_else(|| sql_err_at("42P10", format!("ORDER BY position {n} is not in select list"), o.pos))
        }
        Expr::String(_) | Expr::Boolean(_) | Expr::Null => {
            Err(sql_err_at("42601", "non-integer constant in ORDER BY", o.pos))
        }
        Expr::Column { table: None, name } if columns.iter().any(|c| c.name == name.text) => {
            let mut hits = columns.iter().zip(items).filter(|(c, _)| c.name == name.text).map(|(_, e)| e);
            let first = hits.next().cloned().unwrap_or(Bound::Const(Value::Null));
            // ta sama kolumna wybrana dwa razy nie jest niejednoznaczna
            if hits.any(|e| format!("{e:?}") != format!("{first:?}")) {
                return Err(sql_err_at("42702", format!("ORDER BY \"{}\" is ambiguous", name.text), o.pos));
            }
            Ok(first)
        }
        e => Ok(b.output(e)?.0),
    }
}

/// Czy wiersze czytane w kolejności klucza głównego są już posortowane tak, jak trzeba?
fn key_order_suffices(t: &Table, fixed: usize, order: &[SortKey]) -> bool {
    let follows = |key: &[usize]| {
        order.len() <= key.len()
            && order.iter().zip(key).all(|(o, k)| !o.desc && matches!(o.expr, Bound::Column(c) if c == *k))
    };
    follows(&t.primary_key) || follows(&t.primary_key[fixed..])
}

// ---------------------------------------------------------------- zmiany danych

/// Wykonuje instrukcję inną niż SELECT. Zwraca liczbę zmienionych wierszy.
pub(crate) fn execute(w: &mut WriteView, shared: &Shared, stmt: &Statement, params: &[Value]) -> Result<u64> {
    match stmt {
        Statement::Empty => Ok(0),
        Statement::CreateTable(c) => create_table(w, c).map(|()| 0),
        Statement::DropTable { names, if_exists } => {
            for n in names {
                match catalog::load(&mut *w, &n.text)? {
                    Some(t) => catalog::drop_table(w, &t)?,
                    None if *if_exists => {}
                    None => return Err(sql_err_at("42P01", format!("table \"{}\" does not exist", n.text), n.pos)),
                }
            }
            Ok(0)
        }
        Statement::Insert(i) => insert(w, shared, i, params),
        Statement::Update(u) => update(w, shared, u, params),
        Statement::Delete { table, filter } => delete(w, shared, table, filter.as_ref(), params),
        Statement::Select(_) => Err(sql_err("0100E", "a result was returned when none was expected; use query()")),
    }
}

fn create_table(w: &mut WriteView, c: &CreateTable) -> Result<()> {
    let table = &c.name.text;
    if catalog::load(&mut *w, table)?.is_some() {
        if c.if_not_exists {
            return Ok(());
        }
        return Err(sql_err_at("42P07", format!("relation \"{table}\" already exists"), c.name.pos));
    }
    if c.columns.len() > MAX_COLUMNS {
        return Err(sql_err("54011", format!("tables can have at most {MAX_COLUMNS} columns")));
    }
    let b = Binder { table: None, visible: "", params: &[] };
    let mut columns: Vec<catalog::Column> = Vec::with_capacity(c.columns.len());
    for col in &c.columns {
        let name = &col.name.text;
        if columns.iter().any(|x| x.name == *name) {
            return Err(sql_err_at("42701", format!("column \"{name}\" specified more than once"), col.name.pos));
        }
        if let Some((e, _)) = &col.default {
            // sprawdzamy typ od razu, a nie dopiero przy pierwszym INSERT
            b.assign(e, name, col.ty).map_err(|err| match err {
                Error::Sql(s) if s.code == "42703" => {
                    sql_err_at("0A000", "cannot use column reference in DEFAULT expression", s.position.unwrap_or(0))
                }
                err => err,
            })?;
        }
        columns.push(catalog::Column {
            name: name.clone(),
            ty: col.ty,
            not_null: col.not_null,
            default: col.default.clone(),
        });
    }
    let mut key = Vec::new();
    let mut pk_name = String::new();
    if let Some((name, cols)) = &c.primary_key {
        for n in cols {
            let Some(i) = columns.iter().position(|x| x.name == n.text) else {
                return Err(sql_err_at("42703", format!("column \"{}\" named in key does not exist", n.text), n.pos));
            };
            if key.contains(&i) {
                let msg = format!("column \"{}\" appears twice in primary key constraint", n.text);
                return Err(sql_err_at("42701", msg, n.pos));
            }
            columns[i].not_null = true;
            key.push(i);
        }
        pk_name = match name {
            Some(n) => n.text.clone(),
            None => format!("{}_pkey", &table[..table.floor_char_boundary(58)]), // razem do 63 bajtów
        };
    }
    catalog::create(w, table, columns, key, pk_name)
}

/// Sprawdza NOT NULL, w kolejności kolumn.
fn check_not_null(t: &Table, row: &[Value]) -> Result<()> {
    match t.columns.iter().zip(row).find(|(c, v)| c.not_null && v.is_null()) {
        None => Ok(()),
        Some((c, _)) => Err(sql_err(
            "23502",
            format!("null value in column \"{}\" of relation \"{}\" violates not-null constraint", c.name, t.name),
        )),
    }
}

fn checked_key(t: &Table, row: &[Value]) -> Result<Vec<u8>> {
    let key = row_key(t, row);
    if key.len() > MAX_KEY_SIZE {
        let msg = format!("primary key value is {} bytes long, maximum is {MAX_KEY_SIZE}", key.len());
        return Err(sql_err("54000", msg));
    }
    Ok(key)
}

fn insert_row(tree: &mut BTree<&mut WriteView>, t: &Table, key: &[u8], row: &[Value]) -> Result<()> {
    if tree.insert_new(key, &encode_row(t, row))? {
        return Ok(());
    }
    let mut err = sql_err("23505", format!("duplicate key value violates unique constraint \"{}\"", t.pk_name));
    if let Error::Sql(e) = &mut err {
        let names: Vec<&str> = t.primary_key.iter().map(|&c| t.columns[c].name.as_str()).collect();
        let vals: Vec<String> = t.primary_key.iter().map(|&c| row[c].to_string()).collect();
        e.detail = Some(format!("Key ({})=({}) already exists.", names.join(", "), vals.join(", ")));
    }
    Err(err)
}

fn target_column(t: &Table, n: &Name) -> Result<usize> {
    t.column(&n.text).ok_or_else(|| {
        sql_err_at("42703", format!("column \"{}\" of relation \"{}\" does not exist", n.text, t.name), n.pos)
    })
}

/// Wyrażenie DEFAULT kolumny (NULL, gdy go nie ma).
fn default_expr(t: &Table, c: usize) -> Result<Bound> {
    let col = &t.columns[c];
    match &col.default {
        None => Ok(Bound::Const(Value::Null)),
        Some((e, _)) => Binder { table: None, visible: "", params: &[] }.assign(e, &col.name, col.ty),
    }
}

fn insert(w: &mut WriteView, shared: &Shared, ins: &Insert, params: &[Value]) -> Result<u64> {
    let private = w.schema_changed();
    let t = require_table(w, shared, private, &ins.table.name)?;
    let targets = match &ins.columns {
        None => (0..t.columns.len()).collect(),
        Some(names) => {
            let mut out = Vec::with_capacity(names.len());
            for n in names {
                let c = target_column(&t, n)?;
                if out.contains(&c) {
                    return Err(sql_err_at("42701", format!("column \"{}\" specified more than once", n.text), n.pos));
                }
                out.push(c);
            }
            out
        }
    };
    let given = ins.rows[0].len();
    if given > targets.len() {
        return Err(sql_err("42601", "INSERT has more expressions than target columns"));
    }
    if given < targets.len() && ins.columns.is_some() {
        return Err(sql_err("42601", "INSERT has more target columns than expressions"));
    }
    let b = Binder { table: None, visible: "", params };
    // Najpierw cała analiza, potem wykonanie: błąd typu w ostatnim wierszu wyprzedza duplikat w pierwszym.
    let mut rows = Vec::with_capacity(ins.rows.len());
    for exprs in &ins.rows {
        let mut bound = Vec::with_capacity(given);
        for (e, &c) in exprs.iter().zip(&targets) {
            bound.push(match e {
                Some(e) => b.assign(e, &t.columns[c].name, t.columns[c].ty)?,
                None => default_expr(&t, c)?,
            });
        }
        rows.push(bound);
    }
    let omitted: Vec<(usize, Bound)> = (0..t.columns.len())
        .filter(|c| !targets[..given].contains(c) && t.columns[*c].default.is_some())
        .map(|c| Ok((c, default_expr(&t, c)?)))
        .collect::<Result<_>>()?;

    let mut tree = BTree::new(w, t.tree());
    let mut next_id = if t.primary_key.is_empty() { next_row_id(&mut tree)? } else { 0 };
    let mut row = vec![Value::Null; t.columns.len()];
    for exprs in &rows {
        for (e, &c) in exprs.iter().zip(&targets) {
            row[c] = eval(e, &[])?.into_owned();
        }
        for (c, e) in &omitted {
            row[*c] = eval(e, &[])?.into_owned();
        }
        check_not_null(&t, &row)?;
        let key = if t.primary_key.is_empty() {
            next_id += 1;
            (next_id - 1).to_be_bytes().to_vec()
        } else {
            checked_key(&t, &row)?
        };
        insert_row(&mut tree, &t, &key, &row)?;
    }
    Ok(rows.len() as u64)
}

/// Ukryty numer dla nowego wiersza: o jeden większy od największego.
fn next_row_id(tree: &mut BTree<&mut WriteView>) -> Result<u64> {
    match tree.last_key()? {
        None => Ok(1),
        Some(k) => <[u8; 8]>::try_from(k.as_slice())
            .ok()
            .and_then(|b| u64::from_be_bytes(b).checked_add(1))
            .ok_or_else(|| Error::Corruption("invalid hidden row number".into())),
    }
}

/// Wszystkie pasujące wiersze naraz – dopiero potem zmieniamy drzewo. Inaczej UPDATE mógłby
/// trafić na wiersz, który sam przed chwilą przesunął, i zmienić go drugi raz.
fn matching(w: &mut WriteView, t: &Table, filter: Option<&Bound>) -> Result<Vec<(Vec<u8>, Vec<Value>)>> {
    let (access, _) = choose_access(t, filter)?;
    let mut scan = Scan::new(Source::Borrowed(w), t, access);
    let mut out = Vec::new();
    while let Some(m) = next_match(&mut scan, Some(t), filter)? {
        out.push(m);
    }
    Ok(out)
}

fn update(w: &mut WriteView, shared: &Shared, u: &Update, params: &[Value]) -> Result<u64> {
    let private = w.schema_changed();
    let t = require_table(w, shared, private, &u.table.name)?;
    let b = Binder { table: Some(&t), visible: visible(&u.table), params };
    let mut set: Vec<(usize, Bound)> = Vec::with_capacity(u.set.len());
    for (n, e) in &u.set {
        let c = target_column(&t, n)?;
        if set.iter().any(|s| s.0 == c) {
            return Err(sql_err_at("42601", format!("multiple assignments to same column \"{}\"", n.text), n.pos));
        }
        let e = match e {
            Some(e) => b.assign(e, &t.columns[c].name, t.columns[c].ty)?,
            None => default_expr(&t, c)?,
        };
        set.push((c, e));
    }
    let filter = u.filter.as_ref().map(|f| b.boolean(f, "WHERE")).transpose()?;
    let rows = matching(w, &t, filter.as_ref())?;
    let count = rows.len() as u64;
    let mut tree = BTree::new(w, t.tree());
    let mut moved = Vec::new();
    for (key, old) in rows {
        let mut new = old.clone();
        for (c, e) in &set {
            new[*c] = eval(e, &old)?.into_owned();
        }
        check_not_null(&t, &new)?;
        let new_key = if t.primary_key.is_empty() { key.clone() } else { checked_key(&t, &new)? };
        if new_key == key {
            tree.insert(&key, &encode_row(&t, &new))?;
        } else {
            tree.delete(&key)?;
            moved.push((new_key, new));
        }
    }
    // Zmienione klucze wstawiamy na końcu: `SET id = id + 1` nie zderza się sam ze sobą.
    for (key, row) in &moved {
        insert_row(&mut tree, &t, key, row)?;
    }
    Ok(count)
}

fn delete(w: &mut WriteView, shared: &Shared, table: &TableRef, filter: Option<&Expr>, params: &[Value]) -> Result<u64> {
    let private = w.schema_changed();
    let t = require_table(w, shared, private, &table.name)?;
    let Some(f) = filter else {
        return BTree::new(w, t.tree()).clear();
    };
    let f = Binder { table: Some(&t), visible: visible(table), params }.boolean(f, "WHERE")?;
    let rows = matching(w, &t, Some(&f))?;
    let mut tree = BTree::new(w, t.tree());
    for (key, _) in &rows {
        tree.delete(key)?;
    }
    Ok(rows.len() as u64)
}
