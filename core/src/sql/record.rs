//! Wiersz jako wartość (0.11.0, 23e): `ROW(1, 'a')`, `(1, 'a')`, cały wiersz tabeli (`SELECT t FROM t`), wynik funkcji
//! z kilkoma kolumnami. Typ `record` istnieje tylko w zapytaniach i funkcjach, nie może być typem kolumny tabeli.
//!
//! Sama wartość ([`Record`]) niesie nazwy pól, więc JSON i tekst powstają bez pomocy planu. Podczas wiązania pola
//! wyrażenia zna jego [`Derivation::Fields`]: dzięki temu działa `(wyrażenie).pole` i sprawdzanie typów przy porównaniu.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt::{self, Write as _};
use std::sync::Arc;

use super::array::{element_text, is_space};
use super::ast::{Expr, Name};
use super::collation::{Collation, Derivation};
use super::expr::{Binder, Bound, ScopeTable, Subqueries, TableRow, Ty, Typed, eval, output_with_derivation};
use super::sqljson::RowType;
use super::types::{DataType, Value};
use crate::error::{Result, sql_err, sql_err_at};

/// Najwięcej wierszy (i tablic z wierszami) jeden w drugim. Każdy poziom podwaja cudzysłowy w tekście wartości, więc 24 to już 16 MB,
/// a przy 40 tekst nie zmieściłby się w pamięci żadnego komputera.
pub(super) const MAX_DEPTH: u32 = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub ty: DataType,
    pub deriv: Derivation,
}

impl Field {
    /// Sortowanie pola, o ile jest inne niż domyślne.
    pub fn collation(&self) -> Option<Collation> {
        match &self.deriv {
            Derivation::Explicit(n) | Derivation::Implicit(n) if !n.collation.is_default() => Some(n.collation.clone()),
            Derivation::Fold => Some(Collation::fold()),
            _ => None,
        }
    }
}

/// Pola wiersza.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shape {
    pub fields: Vec<Field>,
    /// `false` = wiersze o różnych polach (UNION, CASE): znają je dopiero wartości.
    pub known: bool,
    /// Typ złożony użytkownika; `None` = zwykły `record`.
    pub kind: Option<Kind>,
}

/// Który to typ złożony i jakie numery mają w pliku jego atrybuty (po kolei jak [`Shape::fields`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kind {
    pub id: u32,
    pub numbers: Vec<u32>,
}

impl Shape {
    pub fn new(fields: Vec<Field>) -> Arc<Shape> {
        Arc::new(Shape { fields, known: true, kind: None })
    }

    pub fn unknown() -> Arc<Shape> {
        Arc::new(Shape { fields: Vec::new(), known: false, kind: None })
    }

    /// Z listy (nazwa, typ), np. kolumn wyniku funkcji.
    pub fn of(fields: &[(String, DataType)]) -> Arc<Shape> {
        Shape::new(fields.iter().map(|(n, t)| Field { name: n.clone(), ty: *t, deriv: Derivation::for_ty(Ty::Is(*t)) }).collect())
    }

    /// `record` albo typ złożony użytkownika.
    pub fn data_type(&self) -> DataType {
        self.kind.as_ref().map_or(DataType::Record, |k| DataType::Composite(k.id))
    }

    /// Czy każde pole da się porównać? (`json` nie ma nawet równości).
    pub fn check_comparable(&self, equality: bool) -> Result<()> {
        for f in &self.fields {
            if f.ty.require(false).is_err() {
                let what = if equality { "an equality operator" } else { "a comparison function" };
                return Err(sql_err("42883", format!("could not identify {what} for type {}", f.ty.storage_type())));
            }
            if let Derivation::Fields(s) = &f.deriv {
                s.check_comparable(equality)?;
            }
        }
        Ok(())
    }
}

/// Czy wolno porównać wiersze o tych polach? Jak w PostgreSQL liczba pól i ich typy muszą być takie same.
pub fn check_shapes(a: &Derivation, b: &Derivation) -> Result<()> {
    let (Derivation::Fields(a), Derivation::Fields(b)) = (a, b) else { return Ok(()) };
    if !a.known || !b.known {
        return Ok(());
    }
    for (i, (x, y)) in a.fields.iter().zip(&b.fields).enumerate() {
        let (tx, ty) = (x.ty.storage_type(), y.ty.storage_type());
        if tx.general() != ty.general() {
            let msg = format!("cannot compare dissimilar column types {} and {} at record column {}", tx.general(), ty.general(), i + 1);
            return Err(sql_err("42804", msg));
        }
    }
    if a.fields.len() != b.fields.len() {
        return Err(sql_err("42804", "cannot compare record types with different numbers of columns"));
    }
    Ok(())
}

/// Composite row value (`ROW(...)` or table row).
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    shape: Arc<Shape>,
    values: Vec<Value>,
    depth: u32,
}

/// Ile wierszy leży jeden w drugim w tej wartości (także w tablicy).
fn depth(v: &Value) -> u32 {
    match v {
        Value::Record(r) => r.depth,
        Value::Array(a) if a.element_type().is_row() => 1 + a.elements().iter().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

impl Record {
    pub(crate) fn new(shape: Arc<Shape>, values: Vec<Value>) -> Result<Record> {
        let depth = 1 + values.iter().map(depth).max().unwrap_or(0);
        if depth > MAX_DEPTH {
            return Err(sql_err("54001", format!("row values are nested too deeply (maximum {MAX_DEPTH} levels)")));
        }
        Ok(Record { shape, values, depth })
    }

    pub fn values(&self) -> &[Value] {
        &self.values
    }

    /// Field names and values in order (`ROW(...)` fields are named `f1`, `f2`, ...).
    pub fn fields(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.shape.fields.iter().map(|f| f.name.as_str()).zip(&self.values)
    }

    pub(crate) fn shape(&self) -> &Arc<Shape> {
        &self.shape
    }

    pub fn data_type(&self) -> DataType {
        self.shape.data_type()
    }

    pub(crate) fn into_values(self) -> Vec<Value> {
        self.values
    }

    /// `IS NULL` (`not = false`): każde pole jest NULL. `IS NOT NULL`: żadne nie jest, więc to nie jest zaprzeczenie.
    pub(crate) fn is_null_test(&self, not: bool) -> bool {
        self.values.iter().all(|v| v.is_null() != not)
    }

    /// Jak `record_cmp`: pola po kolei, NULL równy NULL i największy; przy równych krótszy wiersz jest mniejszy.
    pub(crate) fn compare(&self, o: &Record) -> Ordering {
        for (i, (a, b)) in self.values.iter().zip(&o.values).enumerate() {
            let order = match (a.is_null(), b.is_null()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                _ => self.collation(i).unwrap_or_else(|| o.collation(i).unwrap_or_default()).compare_value(a, b),
            };
            if order.is_ne() {
                return order;
            }
        }
        self.values.len().cmp(&o.values.len())
    }

    /// Sortowanie pola, o ile jest inne niż domyślne.
    pub(crate) fn collation(&self, i: usize) -> Option<Collation> {
        self.shape.fields.get(i)?.collation()
    }

    /// Bajty równe dokładnie wtedy, gdy wiersze są równe.
    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        for (i, v) in self.values.iter().enumerate() {
            match v {
                Value::Null => out.push(2),
                v => {
                    out.push(1);
                    super::codec::push_key_collated(out, v, &self.collation(i).unwrap_or_default());
                }
            }
        }
        out.push(0);
    }
}

/// Formatted as `record_out`: `(1,"a b",)`; `NULL` is an empty field.
impl fmt::Display for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(")?;
        for (i, v) in self.values.iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            if v.is_null() {
                continue;
            }
            let s = element_text(v);
            if !s.is_empty() && !s.contains(|c: char| matches!(c, '"' | '\\' | '(' | ')' | ',') || is_space(c)) {
                f.write_str(&s)?;
                continue;
            }
            f.write_str("\"")?;
            for c in s.chars() {
                if matches!(c, '"' | '\\') {
                    f.write_char(c)?;
                }
                f.write_char(c)?;
            }
            f.write_str("\"")?;
        }
        f.write_str(")")
    }
}

// ---------------------------------------------------------------- wyrażenia

/// Działania na wierszach w planie.
#[derive(Debug, Clone, PartialEq)]
pub enum RecordOp {
    /// `ROW(...)` albo cały wiersz tabeli. `nullable`: tabela stoi po stronie uzupełnianej NULL-ami w złączeniu zewnętrznym, więc wiersz
    /// z samych NULL-i to brak wiersza. `literals`: które pola to literały bez typu (dostaną go przy rzutowaniu na typ złożony).
    Build { parts: Vec<Bound>, shape: Arc<Shape>, nullable: bool, literals: Vec<usize> },
    /// `(wiersz).pole`
    Field { expr: Bound, index: usize },
    /// Wiersz ze zmienionym jednym polem (`SET kolumna.pole = x`); NULL zmienia się w wiersz z samych NULL-i.
    Set { expr: Bound, index: usize, value: Bound, shape: Arc<Shape> },
    /// `kolumna IS [NOT] NULL` dla typu złożonego: pyta o pola, więc planer nie może tego pomylić z brakiem wartości.
    IsNull { expr: Bound, not: bool },
    /// `wiersz::tabela`
    Cast { expr: Bound, row: Arc<RowType> },
}

impl RecordOp {
    pub fn children_mut(&mut self) -> Vec<&mut Bound> {
        match self {
            RecordOp::Build { parts, .. } => parts.iter_mut().collect(),
            RecordOp::Field { expr, .. } | RecordOp::Cast { expr, .. } | RecordOp::IsNull { expr, .. } => vec![expr],
            RecordOp::Set { expr, value, .. } => vec![expr, value],
        }
    }

    pub fn columns(&self, out: &mut Vec<usize>) {
        match self {
            RecordOp::Build { parts, .. } => parts.iter().for_each(|p| p.columns(out)),
            RecordOp::Field { expr, .. } | RecordOp::Cast { expr, .. } | RecordOp::IsNull { expr, .. } => expr.columns(out),
            RecordOp::Set { expr, value, .. } => {
                expr.columns(out);
                value.columns(out);
            }
        }
    }
}

#[inline(never)]
pub fn eval_record<'a>(op: &'a RecordOp, row: &'a [Value], cx: Subqueries<'a>) -> Result<Value> {
    match op {
        RecordOp::Build { parts, shape, nullable, .. } => {
            let mut values = Vec::with_capacity(parts.len());
            for p in parts {
                values.push(eval(p, row, cx)?.into_owned());
            }
            if *nullable && values.iter().all(Value::is_null) {
                return Ok(Value::Null);
            }
            Ok(Value::Record(Box::new(Record::new(shape.clone(), values)?)))
        }
        RecordOp::Field { expr, index } => Ok(match eval(expr, row, cx)? {
            Cow::Borrowed(Value::Record(r)) => r.values.get(*index).cloned().unwrap_or(Value::Null),
            Cow::Owned(Value::Record(mut r)) if *index < r.values.len() => r.values.swap_remove(*index),
            _ => Value::Null,
        }),
        RecordOp::Set { expr, index, value, shape } => {
            let mut values = match eval(expr, row, cx)?.into_owned() {
                Value::Record(r) => r.into_values(),
                _ => vec![Value::Null; shape.fields.len()],
            };
            if let Some(slot) = values.get_mut(*index) {
                *slot = eval(value, row, cx)?.into_owned();
            }
            Ok(Value::Record(Box::new(Record::new(shape.clone(), values)?)))
        }
        RecordOp::IsNull { expr, not } => Ok(Value::Boolean(match &*eval(expr, row, cx)? {
            Value::Record(r) => r.is_null_test(*not),
            v => v.is_null() != *not,
        })),
        RecordOp::Cast { expr, row: to } => to.cast(eval(expr, row, cx)?.into_owned(), cx),
    }
}

/// Wiersz z gotowych wyrażeń.
pub fn build(parts: Vec<Bound>, fields: Vec<Field>, nullable: bool) -> Typed {
    build_as(parts, Shape::new(fields), nullable, Vec::new())
}

pub fn build_as(parts: Vec<Bound>, shape: Arc<Shape>, nullable: bool, literals: Vec<usize>) -> Typed {
    let ty = Ty::Is(shape.data_type());
    let e = Bound::Record(Box::new(RecordOp::Build { parts, shape: shape.clone(), nullable, literals }));
    (e, ty, Derivation::Fields(shape))
}

/// Pole numer `index` związanego wiersza.
pub fn field_at(e: Bound, shape: &Shape, index: usize) -> Typed {
    let f = &shape.fields[index];
    let e = match e {
        // pole gotowego wiersza to po prostu to wyrażenie (indeksy i spychanie warunków działają dalej)
        Bound::Record(op) => match *op {
            RecordOp::Build { mut parts, .. } => parts.swap_remove(index),
            op => Bound::Record(Box::new(RecordOp::Field { expr: Bound::Record(Box::new(op)), index })),
        },
        Bound::Const(Value::Record(mut r)) if index < r.values.len() => Bound::Const(r.values.swap_remove(index)),
        e => Bound::Record(Box::new(RecordOp::Field { expr: e, index })),
    };
    (e, Ty::Is(f.ty), f.deriv.clone().into_implicit())
}

/// Wiersz `e` rozłożony przed przypisaniem do pola `index`: wiersz, do którego trafi nowa wartość, i dotychczasowa wartość pola.
/// Wcześniejsze przypisanie do tego samego pola (`SET p.a.x = 1, p.a.y = 2`) przechodzi do drugiej części, więc liczy się raz.
pub fn take_field(e: Bound, shape: &Arc<Shape>, index: usize) -> (Bound, Bound) {
    match e {
        Bound::Record(op) => match *op {
            RecordOp::Set { expr, index: i, value, .. } if i == index => (expr, value),
            RecordOp::Set { expr, index: i, value, shape: own } => {
                let (expr, part) = take_field(expr, shape, index);
                (Bound::Record(Box::new(RecordOp::Set { expr, index: i, value, shape: own })), part)
            }
            op => {
                let e = Bound::Record(Box::new(op));
                (e.clone(), field_at(e, shape, index).0)
            }
        },
        e => (e.clone(), field_at(e, shape, index).0),
    }
}

impl<'a> Binder<'a> {
    /// `ROW(...)`, `(a, b)`: pola nazywają się `f1`, `f2`..., jak w PostgreSQL.
    #[inline(never)]
    pub fn row_constructor(&self, items: &[Expr]) -> Result<Typed> {
        let items = self.expanded(items)?;
        let mut parts = Vec::with_capacity(items.len());
        let mut fields = Vec::with_capacity(items.len());
        let mut literals = Vec::new();
        for (i, e) in items.iter().enumerate() {
            let e = self.bind(e)?;
            if e.1 == Ty::Unknown {
                literals.push(i);
            }
            let (b, ty, deriv) = output_with_derivation(e)?;
            parts.push(b);
            fields.push(Field { name: format!("f{}", i + 1), ty, deriv: deriv.into_implicit() });
        }
        Ok(build_as(parts, Shape::new(fields), false, literals))
    }

    /// Pole numer `index` wyrażenia (rozwinięte `(wyrażenie).*`) albo pole o tej nazwie.
    #[inline(never)]
    pub fn bind_field(&self, e: &Expr) -> Result<Typed> {
        let (e, index, name) = match e {
            Expr::Field { expr, name } => (expr, None, Some(name)),
            Expr::FieldAt { expr, index, .. } => (expr, Some(*index), None),
            _ => unreachable!("called only for fields"),
        };
        let (b, shape) = self.composite(e, name)?;
        // `(t).kolumna` to zwykła kolumna tabeli
        if let (Bound::Record(op), Some(n)) = (&b, name)
            && matches!(**op, RecordOp::Build { .. })
        {
            match &**e {
                Expr::Column { schema: None, table: None, name: t } => return self.column(None, Some(t), n),
                Expr::Expand(w) if let Expr::WholeRow { schema, table } = &**w => return self.column(schema.as_ref(), Some(table), n),
                _ => {}
            }
        }
        if let (Some(r), Some(n)) = (self.session.and_then(|s| s.recorder()), name) {
            r.field(&n.text);
        }
        let index = match (index, name) {
            (Some(i), _) if i < shape.fields.len() => i,
            (_, Some(n)) => shape.fields.iter().position(|f| f.name == n.text).ok_or_else(|| {
                super::composite::missing_field(&shape, &n.text);
                let msg = match &shape.kind {
                    Some(k) => format!("column \"{}\" not found in data type {}", n.text, super::enum_type::display_type_name(DataType::Composite(k.id))),
                    None => format!("could not identify column \"{}\" in record data type", n.text),
                };
                sql_err_at("42703", msg, n.pos)
            })?,
            _ => return Err(sql_err("42809", "record type has not been registered")),
        };
        Ok(field_at(b, &shape, index))
    }

    /// Wiersz, którego pola są potrzebne (`.pole`, `.*`).
    fn composite(&self, e: &Expr, name: Option<&Name>) -> Result<(Bound, Arc<Shape>)> {
        let (b, ty, d) = self.bind(e)?;
        match (ty, d) {
            (Ty::Is(t), Derivation::Fields(s)) if t.is_row() && (s.known || name.is_some()) => Ok((b, s)),
            (Ty::Is(t), _) if t.is_row() => Err(match name {
                Some(n) => sql_err_at("42703", format!("could not identify column \"{}\" in record data type", n.text), n.pos),
                None => sql_err("42809", "record type has not been registered"),
            }),
            (t, _) => {
                let (what, pos) = name.map_or(("*", 0), |n| (n.text.as_str(), n.pos));
                let msg = format!("column notation .{what} applied to type {}, which is not a composite type", t.name());
                Err(sql_err_at("42809", msg, pos))
            }
        }
    }

    /// Rozwija `t.*` i `(wyrażenie).*` w liście wyrażeń (`ROW(...)`, VALUES).
    pub fn expanded<'e>(&self, list: &'e [Expr]) -> Result<Cow<'e, [Expr]>> {
        if !list.iter().any(|e| matches!(e, Expr::Expand(_))) {
            return Ok(Cow::Borrowed(list));
        }
        let mut out = Vec::with_capacity(list.len());
        for e in list {
            match e {
                Expr::Expand(e) => out.extend(self.expand_row(e)?.into_iter().map(|(_, e)| e)),
                e => out.push(e.clone()),
            }
        }
        Ok(Cow::Owned(out))
    }

    /// Kolumny, w które zamienia się `t.*` albo `(wyrażenie).*`: nazwa i wyrażenie.
    #[inline(never)]
    pub fn expand_row(&self, e: &Expr) -> Result<Vec<(String, Expr)>> {
        if let Expr::WholeRow { schema, table } = e
            && let Some((_, t)) = self.scope_table(schema.as_ref(), table)
            && t.row != TableRow::Stored
        {
            let columns = &t.table.columns;
            if let Some(r) = self.session.and_then(|s| s.recorder()) {
                let shown: Vec<_> = columns.iter().enumerate().map(|(i, c)| (Some((t, i)), c.name.as_str())).collect();
                r.star(schema.as_ref().unwrap_or(table).pos, &shown);
            }
            // powtórzoną nazwę (`SELECT 1 AS a, 2 AS a`) da się wskazać tylko numerem
            let repeated = columns.iter().enumerate().any(|(i, c)| t.table.column(&c.name) != Some(i));
            return Ok(columns
                .iter()
                .enumerate()
                .map(|(index, c)| {
                    let e = match repeated {
                        true => Expr::FieldAt { expr: Box::new(e.clone()), index, name: c.name.clone() },
                        false => Expr::Column { schema: schema.clone(), table: Some(table.clone()), name: Name { text: c.name.clone(), pos: table.pos } },
                    };
                    (c.name.clone(), e)
                })
                .collect());
        }
        let (_, shape) = self.composite(e, None)?;
        if self.session.and_then(|s| s.recorder()).is_some_and(|r| r.has_whole_rows()) {
            return Err(sql_err("0A000", "expanding a whole-row value with .* is not supported in a view").with_hint("Use the table name instead: table.*"));
        }
        // pola zmiennej PL/pgSQL (`NEW.*`) czytamy po nazwie, bez składania całego wiersza dla każdego z nich
        if let Expr::WholeRow { schema: None, table } = e
            && self.scope_table(None, table).is_none()
            && (1..shape.fields.len()).all(|i| shape.fields[..i].iter().all(|f| f.name != shape.fields[i].name))
        {
            let column = |f: &Field| Expr::Column { schema: None, table: Some(table.clone()), name: Name { text: f.name.clone(), pos: table.pos } };
            return Ok(shape.fields.iter().map(|f| (f.name.clone(), column(f))).collect());
        }
        let field = |(index, f): (usize, &Field)| (f.name.clone(), Expr::FieldAt { expr: Box::new(e.clone()), index, name: f.name.clone() });
        Ok(shape.fields.iter().enumerate().map(field).collect())
    }

    /// Tabela o tej nazwie w tym zapytaniu albo w zewnętrznych; liczba = ile zapytań wyżej.
    fn scope_table(&self, schema: Option<&Name>, table: &Name) -> Option<(usize, &'a ScopeTable<'a>)> {
        let mut scope = Some(self);
        let mut level = 0;
        while let Some(b) = scope {
            if let Some(t) = b.qualified(schema, table) {
                return Some((level, t));
            }
            scope = b.outer;
            level += 1;
        }
        None
    }

    /// Cały wiersz tabeli z FROM (`SELECT t FROM t`, `row_to_json(t)`).
    #[inline(never)]
    pub fn table_row(&self, schema: Option<&Name>, table: &Name) -> Result<Option<Typed>> {
        let Some((level, t)) = self.scope_table(schema, table) else { return Ok(None) };
        if t.row == TableRow::Stored {
            return Err(sql_err_at("0A000", "a whole-row reference is not supported in this expression", table.pos));
        }
        let column = |i: usize| {
            let mut e = t.value(i)?;
            if level > 0 {
                e.map_columns(0, &mut |c| Bound::Outer(level, c));
            }
            Ok::<_, crate::Error>(e)
        };
        if let Some(r) = self.session.and_then(|s| s.recorder()) {
            r.whole(t, table.pos);
        }
        // funkcja z jedną wartością (`jsonb_array_elements(x) e`): `e` to sama wartość, jak w PostgreSQL
        if t.row == TableRow::Scalar {
            let c = &t.table.columns[0];
            return Ok(Some((column(0)?, Ty::Is(c.ty), c.derivation())));
        }
        // jak w PostgreSQL: wiersz tabeli ma nazwy z tabeli, nie zza aliasu
        let fields = t.table.real().columns.iter().map(|c| Field { name: c.name.clone(), ty: c.ty, deriv: c.derivation() }).collect();
        Ok(Some(build((0..t.table.width()).map(column).collect::<Result<_>>()?, fields, t.row == TableRow::Nullable)))
    }

    /// `t.*` użyte jako jedna wartość: tabela z FROM albo zmienna wierszowa PL/pgSQL.
    #[inline(never)]
    pub fn whole_row(&self, schema: Option<&Name>, table: &Name) -> Result<Typed> {
        if let Some(found) = self.table_row(schema, table)? {
            return Ok(found);
        }
        if schema.is_none()
            && let Some(v) = self.vars
            && let Some(found) = v.find(None, table)?
        {
            return Ok(found);
        }
        Err(self.no_table(schema, table))
    }
}

/// Wartość wiersza z wyniku zapytania lub funkcji, przy kolumnach o tych nazwach i typach.
/// Nazwy i typy pól, jak kolumny.
pub fn fields_of(shape: &Shape) -> Vec<(String, DataType)> {
    shape.fields.iter().map(|f| (f.name.clone(), f.ty)).collect()
}

pub fn from_row(shape: &Arc<Shape>, values: Vec<Value>) -> Result<Value> {
    Ok(Value::Record(Box::new(Record::new(shape.clone(), values)?)))
}
