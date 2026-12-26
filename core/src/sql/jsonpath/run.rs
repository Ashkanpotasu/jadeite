//! Wykonanie ścieżek `jsonpath` jak w PostgreSQL: każdy element przechodzi przez wszystkie kroki, zanim ruszy następny. Dzięki temu przy błędzie
//! (tłumionym przez `silent`) zostaje wszystko, co znaleziono wcześniej, a samo pytanie o istnienie kończy się na pierwszym trafieniu.

use std::cell::Cell;
use std::cmp::Ordering;

use super::super::format::Moment;
use super::super::func;
use super::super::json::{self, Jsonb, Kind, Tree};
use super::super::numeric::Numeric;
use super::super::types::{DataType, Value, cast};
use super::{Bin, Expr, LEAVES, Lit, Method, Path, Step, Un, bin_name, datetime};
use crate::error::{Error, Result, sql_err};
use crate::interrupt;

/// Zmienne `$nazwa`: dokument (`jsonb_path_*`) albo lista z `PASSING`.
#[derive(Clone, Copy)]
pub enum Vars<'a> {
    None,
    Json(&'a Jsonb),
    Named(&'a [(String, Item)]),
}

impl<'a> From<Option<&'a Jsonb>> for Vars<'a> {
    fn from(v: Option<&'a Jsonb>) -> Vars<'a> {
        v.map_or(Vars::None, Vars::Json)
    }
}

impl Vars<'_> {
    fn get(self, name: &str) -> Option<Item> {
        match self {
            Vars::None => None,
            Vars::Json(v) => v.root().field(name).map(|n| Item::Jsonb(n.to_jsonb())),
            Vars::Named(list) => list.iter().find(|v| v.0 == name).map(|v| v.1.clone()),
        }
    }
}

pub(super) struct Ctx<'a> {
    root: Jsonb,
    vars: Vars<'a>,
    strict: bool,
    /// Funkcje `jsonb_path_*_tz`: wolno zamieniać i porównywać daty z użyciem strefy sesji.
    pub(super) tz: bool,
    /// Brak klucza, zły indeks albo zły rodzaj elementu nie są błędem: tryb lax i wszystko za `.**`.
    lenient: Cell<bool>,
    /// Ostatni indeks tablicy, w której nawiasach jesteśmy (`last`).
    last: Cell<i64>,
    next_id: Cell<i64>,
    /// Zgłoszono błąd, którego nie tłumi ani predykat, ani `silent`.
    failed: Cell<bool>,
}

impl Ctx<'_> {
    /// Oznacza błąd jako twardy.
    pub(super) fn hard(&self, e: Error) -> Error {
        self.failed.set(true);
        e
    }

    /// Twarde błędy (brak zmiennej, zły regex, limity zasobów, zły wzorzec daty, przerwanie) nie są tłumione ani w predykatach, ani przy `silent`.
    fn is_hard(&self, e: &Error) -> bool {
        self.failed.get() || matches!(e.sqlstate(), "42704" | "2201B" | "54000" | "54001" | "57014")
    }

    /// Brakujący element: pusty wynik albo błąd `e`.
    fn missing(&self, e: impl FnOnce() -> Error) -> Result<bool> {
        if self.lenient.get() { Ok(false) } else { Err(e()) }
    }
}

/// Ustawia `cell` na czas `f`, także gdy skończy się błędem.
fn with<T: Copy, R>(cell: &Cell<T>, value: T, f: impl FnOnce() -> R) -> R {
    let old = cell.replace(value);
    let r = f();
    cell.set(old);
    r
}

type Seq = Vec<Item>;

/// Element sekwencji SQL/JSON.
#[derive(Debug, Clone)]
pub enum Item {
    Jsonb(Jsonb),
    Boolean(bool),
    /// Data albo czas z metody `.datetime()` i podobnych; w wyniku staje się napisem.
    Moment(Moment),
}

impl Item {
    fn null() -> Item {
        Item::Jsonb(Tree::Null.encode())
    }

    fn number(n: Numeric) -> Item {
        Item::Jsonb(Tree::Number(n).encode())
    }

    fn string(s: impl Into<String>) -> Item {
        Item::Jsonb(Tree::String(s.into()).encode())
    }

    /// Budowa dokumentu; `None` dla wartości logicznej i daty, które nią nie są.
    fn kind(&self) -> Option<Kind<'_>> {
        match self {
            Item::Jsonb(j) => Some(j.root().kind()),
            _ => None,
        }
    }

    fn as_number(&self) -> Option<Numeric> {
        match self.kind()? {
            Kind::Number(b) => Some(json::number(b)),
            _ => None,
        }
    }

    fn as_text(&self) -> Option<&str> {
        match self.kind()? {
            Kind::String(s) => Some(s),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Item::Boolean(b) => Some(*b),
            _ => match self.kind()? {
                Kind::Bool(b) => Some(b),
                _ => None,
            },
        }
    }

    /// Elementy tablicy; `None`, gdy to nie tablica.
    fn elements(&self) -> Option<Seq> {
        match self.kind()? {
            Kind::Array(a) => Some((0..a.n).map(|i| Item::Jsonb(a.get(i).to_jsonb())).collect()),
            _ => None,
        }
    }

    /// Wartości obiektu albo elementy tablicy.
    fn children(&self) -> Option<Seq> {
        match self.kind()? {
            Kind::Object(o) => Some((0..o.n).map(|i| Item::Jsonb(o.value(i).to_jsonb())).collect()),
            _ => self.elements(),
        }
    }
}

/// Element wyniku jako `jsonb`.
pub fn item_jsonb(v: Item) -> Jsonb {
    match v {
        Item::Jsonb(j) => j,
        Item::Boolean(b) => Tree::Bool(b).encode(),
        Item::Moment(m) => Tree::String(datetime::text(m)).encode(),
    }
}

/// Miejsce na wynik. Gdy liczy się tylko to, czy coś jest, pierwszy element kończy pracę.
struct Found {
    items: Seq,
    first: bool,
}

// ---------------------------------------------------------------- wejścia

fn context<'a>(path: &Path, root: Jsonb, vars: Vars<'a>, tz: bool) -> Ctx<'a> {
    Ctx {
        root,
        vars,
        strict: path.strict,
        tz,
        lenient: Cell::new(!path.strict),
        last: Cell::new(0),
        next_id: Cell::new(0),
        failed: Cell::new(false),
    }
}

/// Elementy wyniku. Z `silent` błąd kończy pracę, ale zostawia to, co znaleziono przed nim.
pub fn eval(path: &Path, root: Jsonb, vars: Option<&Jsonb>, silent: bool, tz: bool) -> Result<Seq> {
    let ctx = context(path, root, vars.into(), tz);
    let mut found = Found { items: Vec::new(), first: false };
    match item(&path.expr, &Item::Jsonb(ctx.root.clone()), &ctx, &mut found) {
        Err(e) if !silent || ctx.is_hard(&e) => Err(e),
        _ => Ok(found.items),
    }
}

/// `@?` i `jsonb_path_exists`: czy ścieżka coś zwraca; `None` (NULL), gdy `silent` stłumił błąd.
pub fn path_exists(path: &Path, root: Jsonb, vars: Option<&Jsonb>, silent: bool, tz: bool) -> Result<Option<bool>> {
    let ctx = context(path, root, vars.into(), tz);
    match exists(&path.expr, &Item::Jsonb(ctx.root.clone()), &ctx) {
        Err(e) if !silent || ctx.is_hard(&e) => Err(e),
        r => Ok(r.ok()),
    }
}

/// Dla funkcji SQL/JSON: wewnętrzny błąd wolno zastąpić klauzulą `ON ERROR`, zewnętrzny jest twardy.
pub fn try_eval(path: &Path, root: Jsonb, vars: Vars) -> Result<Result<Seq>> {
    let ctx = context(path, root, vars, true);
    let mut found = Found { items: Vec::new(), first: false };
    match item(&path.expr, &Item::Jsonb(ctx.root.clone()), &ctx, &mut found) {
        Err(e) if ctx.is_hard(&e) => Err(e),
        Err(e) => Ok(Err(e)),
        Ok(_) => Ok(Ok(found.items)),
    }
}

pub fn try_exists(path: &Path, root: Jsonb, vars: Vars) -> Result<Result<bool>> {
    let ctx = context(path, root, vars, true);
    match exists(&path.expr, &Item::Jsonb(ctx.root.clone()), &ctx) {
        Err(e) if ctx.is_hard(&e) => Err(e),
        r => Ok(r),
    }
}

/// W trybie strict liczy się wszystko, bo błąd dalej zmienia wynik; w lax wystarczy pierwszy element.
fn exists(e: &Expr, cur: &Item, ctx: &Ctx) -> Result<bool> {
    let mut found = Found { items: Vec::new(), first: !ctx.strict };
    item(e, cur, ctx, &mut found)?;
    Ok(!found.items.is_empty())
}

// ---------------------------------------------------------------- wartości

/// Liczy wyrażenie i dopisuje jego elementy do `found`; `true` = wystarczy, nie szukaj dalej.
fn item(e: &Expr, cur: &Item, ctx: &Ctx, found: &mut Found) -> Result<bool> {
    let (head, steps) = match e {
        Expr::Path(head, steps) => (&**head, &steps[..]),
        e => (e, &[][..]),
    };
    let start = match head {
        Expr::Root => Item::Jsonb(ctx.root.clone()),
        Expr::Current => cur.clone(),
        Expr::Last => Item::number(Numeric::from(ctx.last.get())),
        Expr::Var(name) => {
            ctx.vars.get(name).ok_or_else(|| sql_err("42704", format!("could not find jsonpath variable \"{name}\"")))?
        }
        Expr::Lit(l) => match l {
            Lit::Num(n) => Item::number(n.clone()),
            Lit::Str(s) => Item::string(s.as_str()),
            Lit::Bool(b) => Item::Boolean(*b),
            Lit::Null => Item::null(),
        },
        Expr::Unary(op, operand) => {
            for v in operands(operand, cur, ctx, true)? {
                let Some(n) = v.as_number() else {
                    if found.first && steps.is_empty() {
                        continue; // samo istnienie: PostgreSQL pomija tu inne elementy
                    }
                    let sign = if *op == Un::Minus { "-" } else { "+" };
                    return Err(sql_err("2203B", format!("operand of unary jsonpath operator {sign} is not a numeric value")));
                };
                if walk(steps, Item::number(if *op == Un::Minus { n.neg() } else { n }), !ctx.strict, cur, ctx, found)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        Expr::Binary(op @ (Bin::Add | Bin::Sub | Bin::Mul | Bin::Div | Bin::Mod), a, b) => Item::number(arithmetic(*op, a, b, cur, ctx)?),
        condition => match test(condition, cur, ctx)? {
            Some(b) => Item::Boolean(b),
            None => Item::null(),
        },
    };
    walk(steps, start, !ctx.strict, cur, ctx, found)
}

/// Elementy operandu; `unwrap` w trybie lax zastępuje tablice ich elementami.
fn operands(e: &Expr, cur: &Item, ctx: &Ctx, unwrap: bool) -> Result<Seq> {
    let mut found = Found { items: Vec::new(), first: false };
    item(e, cur, ctx, &mut found)?;
    if !unwrap || ctx.strict || !found.items.iter().any(|v| matches!(v.kind(), Some(Kind::Array(_)))) {
        return Ok(found.items);
    }
    Ok(found.items.into_iter().flat_map(|v| v.elements().unwrap_or_else(|| vec![v])).collect())
}

fn arithmetic(op: Bin, a: &Expr, b: &Expr, cur: &Item, ctx: &Ctx) -> Result<Numeric> {
    let (a, b) = (operands(a, cur, ctx, true)?, operands(b, cur, ctx, true)?);
    let number = |seq: &Seq, side: &str| match &seq[..] {
        [v] => v.as_number(),
        _ => None,
    }
    .ok_or_else(|| sql_err("22038", format!("{side} operand of jsonpath operator {} is not a single numeric value", bin_name(op))));
    let (a, b) = (number(&a, "left")?, number(&b, "right")?);
    let by_zero = || sql_err("22012", "division by zero");
    match op {
        Bin::Add => a.add(&b),
        Bin::Sub => a.sub(&b),
        Bin::Mul => a.mul(&b),
        Bin::Div => a.div(&b).ok_or_else(by_zero)?,
        _ => a.rem(&b).ok_or_else(by_zero)?,
    }
}

// ---------------------------------------------------------------- kroki

impl Step {
    /// Kroki, które w trybie lax działają na elementach tablicy zamiast na niej samej.
    fn unwraps(&self) -> bool {
        match self {
            Step::Member(_) | Step::AnyMember | Step::Filter(_) => true,
            Step::Method(m, _) => !matches!(m, Method::Type | Method::Size),
            Step::Index(_) | Step::AnyIndex | Step::Recursive(..) => false,
        }
    }
}

/// Przeprowadza element przez kolejne kroki. Tablica jest rozwijana tylko o jeden poziom (`unwrap`), jak w PostgreSQL.
fn walk(steps: &[Step], v: Item, unwrap: bool, cur: &Item, ctx: &Ctx, found: &mut Found) -> Result<bool> {
    interrupt::check()?;
    let Some((step, rest)) = steps.split_first() else {
        found.items.push(v);
        return Ok(found.first);
    };
    if unwrap
        && step.unwraps()
        && let Some(elements) = v.elements()
    {
        return each(elements, |v| walk(steps, v, false, cur, ctx, found));
    }
    let mut next = |v: Item| walk(rest, v, !ctx.strict, cur, ctx, found);
    match step {
        Step::Member(key) => match v.kind() {
            Some(Kind::Object(o)) => match o.find(key) {
                Some(n) => next(Item::Jsonb(n.to_jsonb())),
                None => ctx.missing(|| sql_err("2203A", format!("JSON object does not contain key \"{key}\""))),
            },
            _ => ctx.missing(|| sql_err("2203A", "jsonpath member accessor can only be applied to an object")),
        },
        Step::AnyMember => match v.kind() {
            Some(Kind::Object(_)) => each(v.children().unwrap_or_default(), next),
            _ => ctx.missing(|| sql_err("2203C", "jsonpath wildcard member accessor can only be applied to an object")),
        },
        Step::AnyIndex => match v.elements() {
            Some(elements) => each(elements, next),
            None if !ctx.strict => next(v),
            None => ctx.missing(|| sql_err("22039", "jsonpath wildcard array accessor can only be applied to an array")),
        },
        Step::Index(list) => {
            let elements = match v.elements() {
                Some(elements) => elements,
                None if !ctx.strict => vec![v], // skalar jest jak tablica z jednym elementem
                None => return ctx.missing(|| sql_err("22039", "jsonpath array accessor can only be applied to an array")),
            };
            let last = elements.len() as i64 - 1;
            with(&ctx.last, last, || {
                each(list, |(from, to)| {
                    let from = index(from, cur, ctx)?;
                    let to = to.as_ref().map_or(Ok(from), |to| index(to, cur, ctx))?;
                    if !ctx.lenient.get() && (from < 0 || from > to || to > last) {
                        return Err(sql_err("22033", "jsonpath array subscript is out of bounds"));
                    }
                    each(from.max(0)..=to.min(last), |i| next(elements[i as usize].clone()))
                })
            })
        }
        Step::Recursive(first, last) => with(&ctx.lenient, true, || descend(v, *first, *last, &mut next)),
        Step::Filter(condition) => match test(condition, &v, ctx)? {
            Some(true) => next(v),
            _ => Ok(false),
        },
        Step::Method(Method::Size, _) => match v.kind() {
            Some(Kind::Array(a)) => next(Item::number(Numeric::from(a.n as i64))),
            _ if !ctx.strict => next(Item::number(Numeric::from(1i64))),
            _ => ctx.missing(|| sql_err("22039", "jsonpath item method .size() can only be applied to an array")),
        },
        Step::Method(Method::KeyValue, _) => each(key_values(&v, ctx)?, next),
        Step::Method(m, args) => next(method(v, *m, args, ctx)?),
    }
}

fn each<T>(list: impl IntoIterator<Item = T>, mut f: impl FnMut(T) -> Result<bool>) -> Result<bool> {
    for v in list {
        if f(v)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `.**`: element i jego potomkowie z poziomów `first..=last`, rodzic przed dziećmi. `LEAVES` po obu stronach = same skalary.
fn descend(v: Item, first: u32, last: u32, next: &mut dyn FnMut(Item) -> Result<bool>) -> Result<bool> {
    let mut stack = vec![(v, 0)];
    while let Some((v, level)) = stack.pop() {
        let children = v.children();
        let leaf = first == LEAVES && last == LEAVES && level > 0 && children.is_none();
        if level < last && let Some(children) = children {
            stack.extend(children.into_iter().rev().map(|c| (c, level + 1)));
        }
        if (leaf || (first..=last).contains(&level)) && next(v)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Indeks tablicy: jedna liczba, ułamek obcięty w stronę zera.
fn index(e: &Expr, cur: &Item, ctx: &Ctx) -> Result<i64> {
    let seq = operands(e, cur, ctx, false)?;
    let n = match &seq[..] {
        [v] => v.as_number(),
        _ => None,
    };
    let n = n.ok_or_else(|| sql_err("22033", "jsonpath array subscript is not a single numeric value"))?;
    let whole = if n.is_negative() { ceiling(n) } else { floor(n) };
    let whole = whole.to_i64().filter(|n| i32::try_from(*n).is_ok());
    whole.ok_or_else(|| sql_err("22033", "jsonpath array subscript is out of integer range"))
}

// ---------------------------------------------------------------- warunki

/// Wynik warunku; `None` = `unknown`. Błędy operandów też dają `unknown`, poza twardymi.
fn test(e: &Expr, cur: &Item, ctx: &Ctx) -> Result<Option<bool>> {
    let soft = |r: Result<bool>| match r {
        Err(e) if ctx.is_hard(&e) => Err(e),
        r => Ok(r.ok()),
    };
    Ok(match e {
        Expr::And(a, b) => match test(a, cur, ctx)? {
            Some(false) => Some(false),
            a => match test(b, cur, ctx)? {
                Some(true) => a,
                b => b,
            },
        },
        Expr::Or(a, b) => match test(a, cur, ctx)? {
            Some(true) => Some(true),
            a => match test(b, cur, ctx)? {
                Some(false) => a,
                b => b,
            },
        },
        Expr::Not(a) => test(a, cur, ctx)?.map(|b| !b),
        Expr::IsUnknown(a) => Some(test(a, cur, ctx)?.is_none()),
        Expr::Exists(a) => soft(exists(a, cur, ctx))?,
        Expr::Binary(op, a, b) => pairs(a, Some((b, true)), cur, ctx, &|l, r| compare(*op, l, r, ctx))?,
        Expr::StartsWith(a, b) => pairs(a, Some((b, false)), cur, ctx, &|l, r| {
            Ok(l.as_text().zip(r.as_text()).map(|(l, r)| l.starts_with(r)))
        })?,
        Expr::LikeRegex(a, _, _, regex) => pairs(a, None, cur, ctx, &|l, _| l.as_text().map(|s| regex.is_match(s)).transpose())?,
        _ => None,
    })
}

/// Warunek na sekwencjach: wystarczy jedna pasująca para. W trybie strict para nieporównywalna psuje cały wynik.
fn pairs(
    left: &Expr,
    right: Option<(&Expr, bool)>,
    cur: &Item,
    ctx: &Ctx,
    f: &dyn Fn(&Item, &Item) -> Result<Option<bool>>,
) -> Result<Option<bool>> {
    let soft = |r: Result<Seq>| match r {
        Err(e) if ctx.is_hard(&e) => Err(e),
        r => Ok(r.ok()),
    };
    let Some(left) = soft(operands(left, cur, ctx, true))? else { return Ok(None) };
    let right = match right {
        Some((right, unwrap)) => soft(operands(right, cur, ctx, unwrap))?,
        None => Some(vec![Item::Boolean(true)]), // warunek jednoargumentowy
    };
    let Some(right) = right else { return Ok(None) };
    let (mut found, mut error) = (false, false);
    for l in &left {
        for r in &right {
            match f(l, r)? {
                None if ctx.strict => return Ok(None),
                None => error = true,
                Some(true) if !ctx.strict => return Ok(Some(true)),
                Some(b) => found |= b,
            }
        }
    }
    Ok(if found || !error { Some(found) } else { None })
}

/// Porównanie elementów SQL/JSON (jak `compareItems`); nieporównywalne → `None`.
fn compare(op: Bin, x: &Item, y: &Item, ctx: &Ctx) -> Result<Option<bool>> {
    if let (Item::Moment(a), Item::Moment(b)) = (x, y) {
        return Ok(datetime::compare(*a, *b, ctx)?.map(|ord| holds(op, ord)));
    }
    let ord = match (x.kind(), y.kind()) {
        (Some(Kind::Null), Some(Kind::Null)) => Ordering::Equal,
        // `null` różni się od wszystkiego innego i z niczym nie jest w porządku
        (Some(Kind::Null), _) | (_, Some(Kind::Null)) => return Ok(Some(op == Bin::Ne)),
        (Some(Kind::Number(a)), Some(Kind::Number(b))) => json::number(a).cmp(&json::number(b)),
        (Some(Kind::String(a)), Some(Kind::String(b))) => a.cmp(b),
        _ => match (x.as_bool(), y.as_bool()) {
            (Some(a), Some(b)) => a.cmp(&b),
            _ => return Ok(None),
        },
    };
    Ok(Some(holds(op, ord)))
}

fn holds(op: Bin, ord: Ordering) -> bool {
    match op {
        Bin::Eq => ord.is_eq(),
        Bin::Ne => ord.is_ne(),
        Bin::Lt => ord.is_lt(),
        Bin::Le => ord.is_le(),
        Bin::Gt => ord.is_gt(),
        _ => ord.is_ge(),
    }
}

// ---------------------------------------------------------------- metody

/// Metoda, która z jednego elementu robi jeden. Osobno od `walk`, żeby nie powiększać ramki stosu rekurencji.
#[inline(never)]
fn method(v: Item, m: Method, args: &[Lit], ctx: &Ctx) -> Result<Item> {
    let name = m.name();
    let only = |code: &'static str, kinds: &str| sql_err(code, format!("jsonpath item method .{name}() can only be applied to {kinds}"));
    let invalid = |text: &str, t: &str| sql_err("22036", format!("argument \"{text}\" of jsonpath item method .{name}() is invalid for type {t}"));
    let infinite = || sql_err("22036", format!("NaN or Infinity is not allowed for jsonpath item method .{name}()"));
    // napis albo liczba jako tekst, który zamieniamy na typ metody
    let source = || match v.as_number() {
        Some(n) => Ok(n.to_string()),
        None => v.as_text().map(str::to_string).ok_or_else(|| only("22036", "a string or numeric value")),
    };
    Ok(match m {
        Method::Type => Item::string(match &v {
            Item::Jsonb(j) => j.root().type_name(),
            Item::Boolean(_) => "boolean",
            Item::Moment(m) => datetime::type_name(*m),
        }),
        Method::Abs | Method::Floor | Method::Ceiling => {
            let n = v.as_number().ok_or_else(|| only("22036", "a numeric value"))?;
            Item::number(match m {
                Method::Abs => n.abs(),
                Method::Floor => floor(n),
                _ => ceiling(n),
            })
        }
        Method::Double => {
            let text = source()?;
            let Ok(Value::Double(d)) = cast(Value::Text(text.clone()), DataType::Double, true) else {
                return Err(invalid(&text, "double precision"));
            };
            if !d.is_finite() {
                return Err(infinite());
            }
            // liczba zostaje taka, jaka była, ze wszystkimi cyframi
            if v.as_number().is_some() { v } else { Item::number(Numeric::from_f64(d)?) }
        }
        Method::Number | Method::Decimal => {
            let n = match v.as_number() {
                Some(n) => n,
                None => {
                    let text = source()?;
                    match text.trim().parse::<Numeric>() {
                        Ok(n) if n.is_special() => return Err(infinite()),
                        Ok(n) => n,
                        Err(e) if e.sqlstate() == "0A000" => return Err(infinite()),
                        Err(_) => return Err(invalid(&text, "numeric")),
                    }
                }
            };
            Item::number(decimal(n, args, &|| source().map_or_else(|e| e, |text| invalid(&text, "numeric")))?)
        }
        Method::Bigint | Method::Integer => {
            let text = source()?;
            let (t, type_name) = if m == Method::Bigint { (DataType::BigInt, "bigint") } else { (DataType::Integer, "integer") };
            let n = match v.as_number() {
                Some(n) => n.to_i64(),
                None => cast(Value::Text(text.clone()), t, true).ok().and_then(|v| v.as_i64()),
            };
            let n = n.filter(|n| m == Method::Bigint || i32::try_from(*n).is_ok());
            Item::number(Numeric::from(n.ok_or_else(|| invalid(&text, type_name))?))
        }
        Method::Boolean => {
            if let Some(b) = v.as_bool() {
                return Ok(Item::Boolean(b));
            }
            let text = source().map_err(|_| only("22036", "a boolean, string, or numeric value"))?;
            let b = match v.as_number() {
                Some(_) => cast(Value::Text(text.clone()), DataType::Integer, true).ok().and_then(|v| v.as_i64()).map(|n| n != 0),
                // odstępy na brzegach są tu błędem, inaczej niż w `'...'::boolean`
                None if text.trim() != text => None,
                None => cast(Value::Text(text.clone()), DataType::Boolean, true).ok().and_then(|v| v.as_bool()),
            };
            Item::Boolean(b.ok_or_else(|| invalid(&text, "boolean"))?)
        }
        Method::String => match &v {
            Item::Boolean(b) => Item::string(b.to_string()),
            Item::Moment(m) => Item::string(datetime::text(*m)),
            Item::Jsonb(j) => match j.root().kind() {
                Kind::String(_) => v,
                Kind::Number(_) | Kind::Bool(_) => Item::string(j.root().text()),
                _ => return Err(only("22036", "a boolean, string, numeric, or datetime value")),
            },
        },
        Method::Datetime | Method::Date | Method::Time | Method::TimeTz | Method::Timestamp | Method::TimestampTz => {
            let text = v.as_text().ok_or_else(|| only("22031", "a string"))?;
            Item::Moment(datetime::convert(text, m, args.first(), ctx)?)
        }
        Method::Lower | Method::Upper | Method::Initcap | Method::Ltrim | Method::Rtrim | Method::Btrim | Method::Replace | Method::SplitPart => {
            let s = v.as_text().ok_or_else(|| only("22023", "a string"))?;
            let text = |i: usize| match args.get(i) {
                Some(Lit::Str(s)) => s.as_str(),
                _ => " ", // `.btrim()` obcina spacje
            };
            let trimmed = |c: char| text(0).contains(c);
            Item::string(match m {
                Method::Lower => s.to_lowercase(),
                Method::Upper => s.to_uppercase(),
                Method::Initcap => func::initcap(s),
                Method::Ltrim => s.trim_start_matches(trimmed).to_string(),
                Method::Rtrim => s.trim_end_matches(trimmed).to_string(),
                Method::Btrim => s.trim_matches(trimmed).to_string(),
                Method::Replace if text(0).is_empty() => s.to_string(),
                Method::Replace => s.replace(text(0), text(1)),
                _ => {
                    let n = int_arg(args.get(1)).ok_or_else(|| {
                        sql_err("22023", format!("field position of jsonpath item method .{name}() is out of range for type integer"))
                    })?;
                    if n == 0 {
                        return Err(sql_err("22023", format!("field position of jsonpath item method .{name}() must not be zero")));
                    }
                    func::split_part(s, text(0), n)?
                }
            })
        }
        Method::Size | Method::KeyValue => unreachable!("liczone w `walk`"),
    })
}

/// Liczba całkowita z argumentu metody; `None`, gdy nie mieści się w `integer`.
fn int_arg(arg: Option<&Lit>) -> Option<i64> {
    match arg? {
        Lit::Num(n) => n.to_i64().filter(|n| i32::try_from(*n).is_ok()),
        _ => None,
    }
}

/// `.decimal(precyzja, skala)` jak rzutowanie na `numeric(precyzja, skala)`; ujemna skala zaokrągla przed przecinkiem.
fn decimal(n: Numeric, args: &[Lit], invalid: &dyn Fn() -> Error) -> Result<Numeric> {
    if args.is_empty() {
        return Ok(n);
    }
    let arg = |i: usize, what: &str| {
        int_arg(args.get(i)).ok_or_else(|| sql_err("22036", format!("{what} of jsonpath item method .decimal() is out of range for type integer")))
    };
    let (precision, scale) = (arg(0, "precision")?, if args.len() > 1 { arg(1, "scale")? } else { 0 });
    if !(1..=1000).contains(&precision) {
        return Err(sql_err("22023", format!("NUMERIC precision {precision} must be between 1 and 1000")));
    }
    if !(-1000..=1000).contains(&scale) {
        return Err(sql_err("22023", format!("NUMERIC scale {scale} must be between -1000 and 1000")));
    }
    if scale >= 0 {
        return n.fit(precision as u16, scale as u16).map_err(|_| invalid());
    }
    let unit = |exponent: i64| format!("1e{exponent}").parse::<Numeric>();
    n.mul(&unit(scale)?)?.fit(precision as u16, 0).map_err(|_| invalid())?.mul(&unit(-scale)?)
}

fn key_values(v: &Item, ctx: &Ctx) -> Result<Seq> {
    let Some(Kind::Object(o)) = v.kind() else {
        return Err(sql_err("2203C", "jsonpath item method .keyvalue() can only be applied to an object"));
    };
    let id = ctx.next_id.get();
    ctx.next_id.set(id + 1);
    let pair = |i| {
        Tree::object(vec![
            ("key".to_string(), Tree::String(o.key(i).into())),
            ("value".to_string(), o.value(i).to_tree()),
            ("id".to_string(), Tree::Number(Numeric::from(id))),
        ])
    };
    Ok((0..o.n).map(|i| Item::Jsonb(pair(i).encode())).collect())
}

fn floor(n: Numeric) -> Numeric {
    let r = n.round(0).unwrap_or_else(|_| n.clone());
    if r > n { r.add(&Numeric::from(-1i64)).unwrap_or(r) } else { r }
}

fn ceiling(n: Numeric) -> Numeric {
    floor(n.neg()).neg()
}
