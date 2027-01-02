//! Funkcje skalarne PostgreSQL: tekst (`substring`, `position`, `trim`, `lpad`...), liczby (`mod`, `power`, `floor`...),
//! daty (`extract`, `date_part`, `date_trunc`) oraz `greatest`/`least`. Wiązanie typów (`bind`) wybiera wariant funkcji jak
//! PostgreSQL (np. `floor` liczby całkowitej daje `double precision`), a `eval` liczy wynik. NULL w argumencie daje NULL,
//! poza `concat`, `concat_ws` (po separatorze), `greatest` i `least`, które pomijają NULL-e.

use super::collation::{Collation, Derivation};
use super::datetime::{self, DAY};
use super::interval::{self, Interval, IntervalFields, MINUTE, SECOND};
use super::json::Jsonb;
use super::expr::{Bound, Subqueries, Ty, Typed, coerce, common_type, eval, output, output_with_derivation, typed};
use super::numeric::Numeric;
use super::types::{DataType, Value};
use super::array::Array;
use super::zone::{self, Dependence, Zone};
use crate::error::{Error, Result, no_match, sql_err};
use std::borrow::Cow;
use std::cell::Cell;

/// Wywołanie funkcji z tego modułu (w `Bound` w `Box`, żeby nie powiększać węzła wyrażenia).
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub f: Scalar,
    pub args: Vec<Bound>,
    pub collation: Collation,
    /// Wynik zależy od ustawień sesji (w PostgreSQL STABLE, nie IMMUTABLE) – nie wolno jej użyć w indeksie.
    pub stable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scalar {
    /// Zakresy ([`super::rangefn`]).
    Range(super::rangefn::RangeFn),
    /// Funkcja rozszerzenia; `volatile` bierze się z jej opisu w katalogu.
    Native { def: &'static super::extension::Def, volatile: bool },
    Substring,
    /// `position(napis, szukany)` = `strpos`; składnia `position(a IN b)` daje `position(b, a)`.
    Position,
    Btrim,
    Ltrim,
    Rtrim,
    Replace,
    Left,
    Right,
    Lpad,
    Rpad,
    Repeat,
    Reverse,
    Initcap,
    Concat,
    ConcatWs,
    ConcatVariadic,
    ConcatWsVariadic,
    SplitPart,
    StartsWith,
    /// Funkcja z tabeli w `builtin.rs`.
    Table(super::builtin::F),
    FormatVariadic,
    /// `encode(bytea, format)`, `decode(tekst, format)`.
    Encode,
    Decode,
    /// `md5(text)` albo `md5(bytea)`.
    Md5,
    /// `version()`: nazwa i wersja Jadeite (PostgreSQL nie udajemy).
    Version,
    Chr,
    Ascii,
    OctetLength,
    BitLength,
    Overlay,
    Greatest,
    Least,
    /// `ceil`, `floor`, `trunc`, `sign` – dla `numeric` dokładnie, inaczej na `double precision`.
    Ceil,
    Floor,
    Trunc,
    Sign,
    /// Na `double precision`; pierwiastek, `exp` i logarytmy także dokładnie na `numeric`.
    Float(FloatFn),
    /// Na `double precision` albo `numeric` (oba argumenty tego samego typu).
    Power,
    /// `log(podstawa, x)` na `numeric`.
    Log,
    /// `width_bucket(x, od, do, ile)` – na `double precision` albo `numeric`.
    WidthBucket,
    Random,
    /// Wynik `numeric` (`extract`) albo `double precision` (`date_part`).
    Extract { double: bool },
    /// `date_trunc(pole, chwila [, strefa])`.
    DateTrunc,
    /// `timezone(strefa, chwila)` = `chwila AT TIME ZONE strefa`; strefa to tekst albo interwał.
    Timezone,
    /// `timetz AT TIME ZONE strefa`; bez strefy = strefa sesji (`AT LOCAL`).
    TimezoneOfClock,
    /// `date_add`/`date_subtract(timestamptz, interval [, strefa])`.
    DateAdd { subtract: bool },
    JustifyHours,
    JustifyDays,
    JustifyInterval,
    /// `age(a, b)`; jednoargumentowe `age(x)` binder zamienia na `age(dzisiaj o północy, x)`.
    Age,
    /// `make_interval(lata, miesiące, tygodnie, dni, godziny, minuty, sekundy)` – brakujące na końcu = 0.
    MakeInterval,
    /// `to_char` chwili (data/czas/znacznik) i interwału albo liczby; `to_date`/`to_timestamp` z wzorca; `format`.
    ToCharMoment,
    ToCharNumber,
    ToDate,
    ToTimestamp,
    ToTimestampEpoch,
    Format,
    /// Operatory wyrażeń regularnych `~`/`~*`/`!~`/`!~*` na tekstach.
    Regex { ic: bool, neg: bool },
    /// Funkcje `regexp_*` i `substring(x FROM wzorzec)` (0.5.0, 16e2).
    RegexpReplace,
    /// `regexp_replace` z początkiem i numerem dopasowania.
    RegexpReplaceNth,
    RegexpMatch,
    RegexpSplitArray,
    RegexpCount,
    RegexpInstr,
    RegexpLike,
    RegexpSubstr,
    SubstringRegex,
    /// `x SIMILAR TO wzorzec` (SQL:2003 → ARE) i `substring(x FROM wzorzec FOR escape)`.
    SimilarTo { neg: bool, ic: bool },
    SubstringEscape,
    /// Operatory `jsonb @? jsonpath` / `jsonb @@ jsonpath` i funkcje `jsonb_path_*` (0.5.0, 16f); `tz` = wariant `*_tz` (0.6.0, 18m).
    JsonpathExistsOp,
    JsonpathMatchOp,
    PathExists { tz: bool },
    PathMatch { tz: bool },
    PathFirst { tz: bool },
    PathArray { tz: bool },
}

/// Funkcje `double precision` → `double precision`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FloatFn {
    Sqrt,
    Cbrt,
    Exp,
    Ln,
    Log10,
    Degrees,
    Radians,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
}

pub fn is_function(name: &str) -> bool {
    matches!(
        name,
        "substring"
            | "substr"
            | "position"
            | "strpos"
            | "btrim"
            | "ltrim"
            | "rtrim"
            | "replace"
            | "left"
            | "right"
            | "lpad"
            | "rpad"
            | "repeat"
            | "reverse"
            | "initcap"
            | "concat"
            | "concat_ws"
            | "split_part"
            | "starts_with"
            | "encode"
            | "decode"
            | "md5"
            | "version"
            | "chr"
            | "ascii"
            | "octet_length"
            | "bit_length"
            | "overlay"
            | "greatest"
            | "least"
            | "ceil"
            | "ceiling"
            | "floor"
            | "trunc"
            | "sign"
            | "sqrt"
            | "cbrt"
            | "exp"
            | "ln"
            | "log"
            | "log10"
            | "degrees"
            | "radians"
            | "sin"
            | "cos"
            | "tan"
            | "asin"
            | "acos"
            | "atan"
            | "atan2"
            | "power"
            | "pow"
            | "|/"
            | "||/"
            | "width_bucket"
            | "mod"
            | "pi"
            | "random"
            | "extract"
            | "date_part"
            | "date_trunc"
            | "timezone"
            | "date_add"
            | "date_subtract"
            | "justify_hours"
            | "justify_days"
            | "justify_interval"
            | "age"
            | "make_interval"
            | "to_char"
            | "to_date"
            | "to_timestamp"
            | "format"
            | "regexp_replace"
            | "regexp_match"
            | "regexp_split_to_array"
            | "regexp_count"
            | "regexp_instr"
            | "regexp_like"
            | "regexp_substr"
            | "jsonb_path_exists"
            | "jsonb_path_match"
            | "jsonb_path_query_first"
            | "jsonb_path_query_array"
            | "jsonb_path_exists_tz"
            | "jsonb_path_match_tz"
            | "jsonb_path_query_first_tz"
            | "jsonb_path_query_array_tz"
    )
}

const TEXT: DataType = DataType::Text;
const INT: DataType = DataType::Integer;
const DOUBLE: DataType = DataType::Double;
const NUMERIC: DataType = DataType::Numeric(None);
const INTERVAL: DataType = DataType::Interval(IntervalFields::All, None);

/// Argument `interval` (literał bez typu też; pola typu są bez znaczenia).
fn interval_arg(fail: &Fail, a: Typed) -> Option<Bound> {
    match fail.keep(coerce(a, INTERVAL))? {
        (e, Ty::Is(DataType::Interval(..)), _) => Some(e),
        _ => None,
    }
}

/// Argument `timestamptz`: także literał bez typu, data i `timestamp`.
fn timestamptz_arg(fail: &Fail, a: Typed) -> Option<Bound> {
    const TO: DataType = DataType::Timestamptz(6);
    match fail.keep(coerce(a, TO))? {
        (e, Ty::Is(DataType::Timestamptz(_)), _) => Some(e),
        (e, Ty::Is(t), _) if t.is_moment() => {
            zone::depends_on_types(t, TO);
            Some(Bound::Cast { expr: Box::new(e), to: TO, explicit: false })
        }
        _ => None,
    }
}

/// Nazwa strefy w argumencie: skrót (albo nazwa nieznana przy wiązaniu) może zależeć od strefy sesji.
fn zone_arg(a: Typed) -> Option<Bound> {
    let e = text(a)?;
    if !matches!(&e, Bound::Const(Value::Text(name)) if zone::abbreviation(name).is_none()) {
        zone::depends(Dependence::Abbreviation);
    }
    Some(e)
}


/// Argument `age`: chwila; literał bez typu i data idą jak `timestamptz` (typ preferowany w PostgreSQL).
fn moment_arg(fail: &Fail, a: Typed) -> Option<(Bound, bool)> {
    match fail.keep(coerce(a, DataType::Timestamptz(6)))? {
        (e, Ty::Is(DataType::Timestamp(_)), _) => Some((e, false)),
        (e, Ty::Is(t), _) if t.is_moment() => Some((e, true)),
        _ => None,
    }
}

fn call_with(f: Scalar, args: Vec<Bound>, t: DataType, collation: Collation, deriv: Derivation) -> Result<Typed> {
    let stable = matches!(f, Scalar::Concat | Scalar::ConcatWs | Scalar::ConcatVariadic | Scalar::ConcatWsVariadic);
    Ok((Bound::Call(Box::new(Call { f, args, collation, stable })), Ty::Is(t), deriv))
}

fn call(f: Scalar, args: Vec<Bound>, t: DataType) -> Result<Typed> {
    call_with(f, args, t, Collation::default(), Derivation::for_ty(Ty::Is(t)))
}

/// Wynik `text[]` (regexp_match, regexp_split_to_array).
fn text_array() -> DataType {
    DataType::Text.array_of()
}

/// Argumenty `jsonb_path_*`: jsonb, jsonpath [, jsonb vars [, bool silent]].
/// Błędy parsowania literałów (np. zły JSON lub `jsonpath`) trafiają do `fail` zamiast znikać jako `42883`.
fn path_args(fail: &Fail, args: Vec<Typed>) -> Option<Vec<Bound>> {
    if !(2..=4).contains(&args.len()) {
        return None;
    }
    let mut it = args.into_iter();
    let of_type = |a: Typed, t: DataType| match a.1 {
        Ty::Is(x) if x == t => Some(a.0),
        Ty::Unknown => fail.keep(coerce(a, t)).map(|(e, _, _)| e),
        _ => None,
    };
    let mut out = vec![of_type(it.next().unwrap(), DataType::Jsonb)?, of_type(it.next().unwrap(), DataType::Jsonpath)?];
    if let Some(v) = it.next() {
        out.push(of_type(v, DataType::Jsonb)?);
    }
    if let Some(s) = it.next() {
        out.push(of_type(s, DataType::Boolean)?);
    }
    super::jsonpath::watch_zone(&out[1]);
    Some(out)
}

/// Jak `path_args`, ale zwraca ewentualny błąd parsowania literału bezpośrednio jako `Err` (dla SRF).
pub(crate) fn path_args_checked(args: Vec<Typed>) -> Result<Option<Vec<Bound>>> {
    let fail = Fail(Cell::new(None));
    match path_args(&fail, args) {
        Some(v) => Ok(Some(v)),
        None => match fail.0.take() {
            Some(e) => Err(e),
            None => Ok(None),
        },
    }
}

/// Rozparsowanie ścieżki i argumentów wykonania `jsonb_path_*`.
fn path_of(v: &[Value]) -> Result<(Jsonb, super::jsonpath::Path, Option<Jsonb>, bool)> {
    let Value::Jsonb(root) = &v[0] else { unreachable!("jsonb argument") };
    let text = match &v[1] {
        Value::Jsonpath(p) => p.as_str(),
        other => other.as_str().unwrap_or_default(),
    };
    let path = super::jsonpath::parse(text)?;
    let vars = match v.get(2) {
        Some(Value::Jsonb(j)) => Some(j.clone()),
        _ => None,
    };
    super::jsonpath::check_vars(vars.as_ref())?;
    let silent = v.get(3).and_then(Value::as_bool).unwrap_or(false);
    Ok((root.clone(), path, vars, silent))
}

/// Jak `call`, ale dla funkcji STABLE (daty ze strefą czasową).
fn stable_call(f: Scalar, args: Vec<Bound>, t: DataType) -> Result<Typed> {
    Ok((Bound::Call(Box::new(Call { f, args, collation: Collation::default(), stable: true })), Ty::Is(t), Derivation::for_ty(Ty::Is(t))))
}

/// Argument tekstowy z zachowaniem reguły sortowania; inny typ – brak takiej funkcji.
pub(crate) fn text_with(a: Typed) -> Option<(Bound, Derivation)> {
    match output_with_derivation(a).ok()? {
        (e, t, d) if t.is_string() => Some((e, d.into_text())),
        _ => None,
    }
}

/// Argument tekstowy: literał bez typu staje się tekstem; inny typ – brak takiej funkcji.
pub(crate) fn text(a: Typed) -> Option<Bound> {
    text_with(a).map(|(e, _)| e)
}

fn combine_texts(args: Vec<Typed>) -> Result<Option<(Vec<Bound>, Derivation)>> {
    let mut out = Vec::with_capacity(args.len());
    let mut d = Derivation::None;
    for a in args {
        let Some((b, ad)) = text_with(a) else { return Ok(None) };
        d = d.combine(&ad)?;
        out.push(b);
    }
    Ok(Some((out, d)))
}

fn reject_nondet_regex(d: &Derivation) -> Result<()> {
    if !d.resolve("regular expression")?.is_deterministic() {
        return Err(sql_err("0A000", "nondeterministic collations are not supported for regular expressions"));
    }
    Ok(())
}

/// Pierwszy błąd literału (np. `left('a', 'b')` → 22P02): wiązanie przerywa się przez `None`,
/// a `bind` zgłasza ten błąd zamiast „nie ma takiej funkcji”.
struct Fail(Cell<Option<Error>>);

impl Fail {
    fn keep<T>(&self, r: Result<T>) -> Option<T> {
        r.map_err(|e| {
            let first = self.0.take().unwrap_or(e);
            self.0.set(Some(first));
        })
        .ok()
    }
}

/// Argument typu `t` (liczba całkowita przyjmie mniejszą, literał – dowolną pasującą).
fn of(fail: &Fail, a: Typed, t: DataType) -> Option<Bound> {
    let (e, ty, _) = fail.keep(coerce(a, t))?;
    match ty {
        Ty::Is(from) if from == t => Some(e),
        Ty::Is(from) if from.is_int() && (t.is_int() || t.is_number()) || from.is_number() && t == DOUBLE => {
            Some(Bound::Cast { expr: Box::new(e), to: t, explicit: false })
        }
        _ => None,
    }
}

/// Liczba: `numeric` zostaje `numeric`, reszta idzie jako `double precision` (tak wybiera PostgreSQL).
fn number(fail: &Fail, a: Typed) -> Option<(Bound, bool)> {
    match fail.keep(coerce(a, DOUBLE))? {
        (e, Ty::Is(DataType::Numeric(_)), _) => Some((e, true)),
        (e, Ty::Is(t), _) if t == DOUBLE => Some((e, false)),
        (e, Ty::Is(t), _) if t.is_int() || t == DataType::Real => {
            Some((Bound::Cast { expr: Box::new(e), to: DOUBLE, explicit: false }, false))
        }
        _ => None,
    }
}

/// Argument `numeric` (dowolna precyzja; liczba całkowita i literał są zamieniane, `double precision` nie pasuje).
fn exact_arg(fail: &Fail, a: Typed) -> Option<Bound> {
    match a.1 {
        Ty::Is(DataType::Numeric(_)) => Some(a.0),
        _ => of(fail, a, NUMERIC),
    }
}

/// Argumenty jednego typu: `numeric`, gdy któryś nim jest, a żaden nie jest zmiennoprzecinkowy (wtedy `true`);
/// inaczej wszystkie na `double precision`.
fn numbers(fail: &Fail, args: Vec<Typed>) -> Option<(Vec<Bound>, bool)> {
    let has = |f: fn(DataType) -> bool| args.iter().any(|a| matches!(a.1, Ty::Is(t) if f(t)));
    if has(|t| matches!(t, DataType::Numeric(_))) && !has(|t| matches!(t, DataType::Real | DataType::Double)) {
        return Some((args.into_iter().map(|a| exact_arg(fail, a)).collect::<Option<_>>()?, true));
    }
    let mut out = Vec::with_capacity(args.len() + 1);
    for a in args {
        out.push(match number(fail, a)? {
            (e, false) => e,
            (e, true) => Bound::Cast { expr: Box::new(e), to: DOUBLE, explicit: false },
        });
    }
    Some((out, false))
}

/// Wiązanie wywołania. `None` = nie ma takiego wariantu (wołający zgłasza 42883 z typami argumentów).
pub fn bind(name: &str, args: Vec<Typed>) -> Option<Result<Typed>> {
    let fail = Fail(Cell::new(None));
    bind_with(&fail, name, args).or_else(|| fail.0.take().map(Err))
}

/// Wywołanie z `VARIADIC` (tylko `concat(VARIADIC arr)` i `concat_ws(sep, VARIADIC arr)`).
pub fn bind_variadic(name: &str, mut args: Vec<Typed>) -> Option<Result<Typed>> {
    let is_arr = |t: Ty| matches!(t, Ty::Is(t) if t.is_array());
    match (name, args.len()) {
        ("concat", 1) => {
            if !is_arr(args[0].1) {
                return Some(Err(sql_err("42804", "VARIADIC argument must be an array")));
            }
            Some(call(Scalar::ConcatVariadic, vec![args.remove(0).0], TEXT))
        }
        ("concat_ws", 2) => {
            let sep = text(args.remove(0))?;
            if !is_arr(args[0].1) {
                return Some(Err(sql_err("42804", "VARIADIC argument must be an array")));
            }
            Some(call(Scalar::ConcatWsVariadic, vec![sep, args.remove(0).0], TEXT))
        }
        ("format", 2) => {
            let (_, t, _) = &args[1];
            if !is_arr(*t) {
                return Some(Err(sql_err("42804", "VARIADIC argument must be an array")));
            }
            let e = args.pop()?.0;
            Some(stable_call(Scalar::FormatVariadic, vec![text(args.remove(0))?, e], TEXT))
        }
        _ => None,
    }
}

fn bind_with(fail: &Fail, name: &str, mut args: Vec<Typed>) -> Option<Result<Typed>> {
    use Scalar as S;
    let n = args.len();
    let texts = |args: Vec<Typed>| args.into_iter().map(text).collect::<Option<Vec<_>>>();
    let r = match (name, n) {
        ("substring" | "substr", 2 | 3) => {
            // substring(x FROM 'wzorzec'): literał bez typu PostgreSQL też wybiera wariant z wyrażeniem regularnym;
            // przy 3 argumentach wariant `FOR escape` tylko gdy 3. argument też jest napisem/Unknown (nie liczbą).
            let str_like = |t: Ty| t == Ty::Unknown || matches!(t, Ty::Is(t) if t.is_string());
            if name == "substring" && str_like(args[1].1) && (n == 2 || str_like(args[2].1)) {
                let (out, d) = fail.keep(combine_texts(args))??;
                fail.keep(reject_nondet_regex(&d))?;
                let f = if n == 3 { S::SubstringEscape } else { S::SubstringRegex };
                return Some(call_with(f, out, TEXT, Collation::default(), d));
            }
            let (s, d) = text_with(args.remove(0))?;
            let mut out = vec![s];
            for a in args {
                out.push(of(fail, a, INT)?);
            }
            call_with(S::Substring, out, TEXT, Collation::default(), d)
        }
        ("md5", 1) => {
            let a = args.remove(0);
            let e = if a.1 == Ty::Is(DataType::Bytea) { a.0 } else { text(a)? };
            call(S::Md5, vec![e], TEXT)
        }
        ("version", 0) => stable_call(S::Version, vec![], TEXT),
        ("position" | "strpos", 2) => {
            let (out, d) = fail.keep(combine_texts(args))??;
            let coll = fail.keep(d.resolve(name))?;
            call_with(S::Position, out, INT, coll, Derivation::None)
        }
        ("btrim" | "ltrim" | "rtrim", 1 | 2) => {
            let f = match name {
                "btrim" => S::Btrim,
                "ltrim" => S::Ltrim,
                _ => S::Rtrim,
            };
            let (out, d) = fail.keep(combine_texts(args))??;
            call_with(f, out, TEXT, Collation::default(), d)
        }
        ("replace", 3) => {
            let (out, d) = fail.keep(combine_texts(args))??;
            let coll = fail.keep(d.resolve(name))?;
            call_with(S::Replace, out, TEXT, coll, d)
        }
        ("left" | "right" | "repeat", 2) => {
            let (s, d) = text_with(args.remove(0))?;
            let k = of(fail, args.remove(0), INT)?;
            let f = match name {
                "left" => S::Left,
                "right" => S::Right,
                _ => S::Repeat,
            };
            call_with(f, vec![s, k], TEXT, Collation::default(), d)
        }
        ("lpad" | "rpad", 2 | 3) => {
            let (s, mut d) = text_with(args.remove(0))?;
            let len = of(fail, args.remove(0), INT)?;
            let mut out = vec![s, len];
            if let Some(fill) = args.pop() {
                let (fb, fd) = text_with(fill)?;
                d = fail.keep(d.combine(&fd))?;
                out.push(fb);
            }
            call_with(if name == "lpad" { S::Lpad } else { S::Rpad }, out, TEXT, Collation::default(), d)
        }
        ("reverse" | "initcap" | "ascii", 1) => {
            let (s, d) = text_with(args.remove(0))?;
            match name {
                "reverse" => call_with(S::Reverse, vec![s], TEXT, Collation::default(), d),
                "initcap" => call_with(S::Initcap, vec![s], TEXT, Collation::default(), d),
                _ => call(S::Ascii, vec![s], INT),
            }
        }
        ("chr", 1) => call(S::Chr, vec![of(fail, args.remove(0), INT)?], TEXT),
        ("octet_length" | "bit_length", 1) => {
            let a = match output(args.remove(0)).ok()? {
                (e, t) if t.is_string() || t == DataType::Bytea => e,
                _ => return None,
            };
            call(if name == "octet_length" { S::OctetLength } else { S::BitLength }, vec![a], INT)
        }
        ("concat", 1..) | ("concat_ws", 2..) => {
            let mut out = Vec::with_capacity(n);
            if name == "concat_ws" {
                out.push(text(args.remove(0))?);
            }
            for a in args {
                let (e, t) = output(a).ok()?;
                // tekst każdej wartości jak w wyniku zapytania; boolean to `t`/`f` (a `true::text` = `true`),
                // więc zostaje bez rzutowania i zamienia się w `piece`
                let keep = is_own_piece(t);
                out.push(if keep { e } else { Bound::Cast { expr: Box::new(e), to: TEXT, explicit: true } });
            }
            call(if name == "concat" { S::Concat } else { S::ConcatWs }, out, TEXT)
        }
        ("split_part", 3) => {
            let k = of(fail, args.pop()?, INT)?;
            let (mut out, d) = fail.keep(combine_texts(args))??;
            let coll = fail.keep(d.resolve(name))?;
            out.push(k);
            call_with(S::SplitPart, out, TEXT, coll, d)
        }
        ("starts_with", 2) => {
            let (out, d) = fail.keep(combine_texts(args))??;
            let coll = fail.keep(d.resolve(name))?;
            if !coll.is_deterministic() {
                return Some(Err(sql_err("0A000", "nondeterministic collations are not supported for substring searches")));
            }
            call(S::StartsWith, out, DataType::Boolean)
        }
        ("encode", 2) => {
            let format = text(args.pop()?)?;
            let data = match fail.keep(coerce(args.pop()?, DataType::Bytea))? {
                (e, Ty::Is(DataType::Bytea), _) => e,
                _ => return None,
            };
            call(S::Encode, vec![data, format], TEXT)
        }
        ("decode", 2) => call(S::Decode, texts(args)?, DataType::Bytea),
        ("overlay", 3 | 4) => {
            let (s, sd) = text_with(args.remove(0))?;
            let (r, rd) = text_with(args.remove(0))?;
            let d = fail.keep(sd.combine(&rd))?;
            let mut out = vec![s, r];
            for a in args {
                out.push(of(fail, a, INT)?);
            }
            call_with(S::Overlay, out, TEXT, Collation::default(), d)
        }
        ("greatest" | "least", 1..) => {
            let what = if name == "greatest" { "GREATEST" } else { "LEAST" };
            let (list, t, d) = fail.keep(common_type(args, what))?;
            fail.keep(t.require(true))?;
            let coll = fail.keep(d.resolve(name))?;
            call_with(if name == "greatest" { S::Greatest } else { S::Least }, list, t, coll, d)
        }
        // `trunc(macaddr)` jest w tabeli (`builtin.rs`)
        ("trunc", 1) if matches!(args[0].1, Ty::Is(t) if t.is_mac()) => return None,
        ("ceil" | "ceiling" | "floor" | "sign", 1) | ("trunc", 1 | 2) => {
            let f = match name {
                "ceil" | "ceiling" => S::Ceil,
                "floor" => S::Floor,
                "sign" => S::Sign,
                _ => S::Trunc,
            };
            if n == 2 {
                // trunc(x, n) jest tylko dla numeric
                let digits = of(fail, args.pop()?, INT)?;
                let x = exact_arg(fail, args.pop()?)?;
                return Some(call(f, vec![x, digits], NUMERIC));
            }
            let (x, exact) = number(fail, args.remove(0))?;
            call(f, vec![x], if exact { NUMERIC } else { DOUBLE })
        }
        ("sqrt" | "cbrt" | "exp" | "ln" | "log" | "log10" | "degrees" | "radians" | "sin" | "cos" | "tan" | "asin"
        | "acos" | "atan", 1)
        | ("atan2", 2) => {
            let f = match name {
                "sqrt" => FloatFn::Sqrt,
                "cbrt" => FloatFn::Cbrt,
                "exp" => FloatFn::Exp,
                "ln" => FloatFn::Ln,
                "log" | "log10" => FloatFn::Log10,
                "degrees" => FloatFn::Degrees,
                "radians" => FloatFn::Radians,
                "sin" => FloatFn::Sin,
                "cos" => FloatFn::Cos,
                "tan" => FloatFn::Tan,
                "asin" => FloatFn::Asin,
                "acos" => FloatFn::Acos,
                "atan" => FloatFn::Atan,
                _ => FloatFn::Atan2,
            };
            let mut out = Vec::with_capacity(n);
            for a in args {
                match number(fail, a)? {
                    (e, false) => out.push(e),
                    // te cztery mają w PostgreSQL osobne wersje dla numeric, z własną precyzją wyniku
                    (e, true) if matches!(f, FloatFn::Sqrt | FloatFn::Exp | FloatFn::Ln | FloatFn::Log10) => {
                        return Some(call(S::Float(f), vec![e], NUMERIC));
                    }
                    (e, true) => out.push(Bound::Cast { expr: Box::new(e), to: DOUBLE, explicit: false }),
                }
            }
            call(S::Float(f), out, DOUBLE)
        }
        // operatory `|/ x` i `||/ x` są w PostgreSQL tylko na double precision (numeric jest rzutowany)
        ("|/" | "||/", 1) => {
            let t = args[0].1;
            let Some((e, exact)) = number(fail, args.remove(0)) else {
                return fail.0.take().map(Err).or_else(|| Some(Err(no_match(format!("operator does not exist: {name} {}", t.name())))));
            };
            let e = if exact { Bound::Cast { expr: Box::new(e), to: DOUBLE, explicit: false } } else { e };
            call(S::Float(if name == "|/" { FloatFn::Sqrt } else { FloatFn::Cbrt }), vec![e], DOUBLE)
        }
        // bigint nie zwęża się niejawnie do integer, więc jako liczba przedziałów nie pasuje
        ("width_bucket", 4) if args[3].1 != Ty::Is(DataType::BigInt) => {
            let count = of(fail, args.pop()?, INT)?;
            let mut out = numbers(fail, args)?.0;
            out.push(count);
            call(S::WidthBucket, out, INT)
        }
        // dwa argumenty: tylko numeric (podstawa, liczba)
        ("log", 2) => {
            let out = args.into_iter().map(|a| exact_arg(fail, a)).collect::<Option<_>>()?;
            call(S::Log, out, NUMERIC)
        }
        ("power" | "pow", 2) => {
            let (out, exact) = numbers(fail, args)?;
            call(S::Power, out, if exact { NUMERIC } else { DOUBLE })
        }
        ("pi", 0) => return Some(Ok(typed(Bound::Const(Value::Double(std::f64::consts::PI)), Ty::Is(DOUBLE)))),
        ("random", 0) => call(S::Random, vec![], DOUBLE),
        ("extract" | "date_part", 2) => {
            let field = text(args.remove(0))?;
            let (e, t) = output(args.remove(0)).ok()?;
            if !matches!(t, DataType::Date | DataType::Time(_) | DataType::TimeTz(_) | DataType::Timestamp(_) | DataType::Timestamptz(_) | DataType::Interval(..)) {
                return None;
            }
            let double = name == "date_part";
            let make = if matches!(t, DataType::Timestamptz(_)) { stable_call } else { call };
            make(S::Extract { double }, vec![field, e], if double { DOUBLE } else { NUMERIC })
        }
        ("date_trunc", 2) if matches!(args[1].1, Ty::Is(DataType::Interval(..))) => {
            let field = text(args.remove(0))?;
            call(S::DateTrunc, vec![field, args.remove(0).0], INTERVAL)
        }
        ("justify_hours" | "justify_days" | "justify_interval", 1) => {
            let f = match name {
                "justify_hours" => S::JustifyHours,
                "justify_days" => S::JustifyDays,
                _ => S::JustifyInterval,
            };
            call(f, vec![interval_arg(fail, args.remove(0))?], INTERVAL)
        }
        ("age", 2) => {
            let (a, tz_a) = moment_arg(fail, args.remove(0))?;
            let (b, tz_b) = moment_arg(fail, args.remove(0))?;
            if tz_a || tz_b { stable_call(S::Age, vec![a, b], INTERVAL) } else { call(S::Age, vec![a, b], INTERVAL) }
        }
        ("make_interval", 0..=7) => {
            let mut out = Vec::with_capacity(n);
            for (i, a) in args.into_iter().enumerate() {
                out.push(of(fail, a, if i == 6 { DOUBLE } else { INT })?);
            }
            call(S::MakeInterval, out, INTERVAL)
        }
        ("date_trunc", 2) => {
            let field = text(args.remove(0))?;
            let (e, t, _) = fail.keep(coerce(args.remove(0), super::exec::preferred_moment()))?;
            let t = match t {
                Ty::Is(DataType::Timestamp(_)) => DataType::Timestamp(6),
                Ty::Is(DataType::Timestamptz(_)) => DataType::Timestamptz(6),
                // jak w PostgreSQL: data idzie jako timestamptz
                Ty::Is(DataType::Date) => {
                    let e = Bound::Cast { expr: Box::new(e), to: DataType::Timestamptz(6), explicit: false };
                    return Some(stable_call(S::DateTrunc, vec![field, e], DataType::Timestamptz(6)));
                }
                _ => return None,
            };
            if t == DataType::Timestamptz(6) { stable_call(S::DateTrunc, vec![field, e], t) } else { call(S::DateTrunc, vec![field, e], t) }
        }
        ("date_trunc", 3) => {
            let zone = text(args.pop()?)?;
            let e = timestamptz_arg(fail, args.pop()?)?;
            stable_call(S::DateTrunc, vec![text(args.pop()?)?, e, zone], DataType::Timestamptz(6))
        }
        // AT LOCAL: zwykłe rzutowanie, bo ono też używa strefy sesji
        ("timezone", 1) => {
            let a = args.pop()?;
            let (e, t) = if a.1 == Ty::Unknown { (timestamptz_arg(fail, a)?, DataType::Timestamptz(6)) } else { output(a).ok()? };
            let to = match t {
                DataType::Timestamp(_) => DataType::Timestamptz(6),
                DataType::Timestamptz(_) => DataType::Timestamp(6),
                // `time` idzie niejawnie jako `timetz`
                DataType::Time(_) | DataType::TimeTz(_) => return Some(stable_call(S::TimezoneOfClock, vec![e], DataType::TimeTz(6))),
                _ => return None,
            };
            zone::depends_on_types(t, to);
            Ok(typed(Bound::Cast { expr: Box::new(e), to, explicit: false }, Ty::Is(to)))
        }
        ("timezone", 2) => {
            let moment = args.pop()?;
            let zone = match args.pop()? {
                (e, Ty::Is(DataType::Interval(..)), _) => e,
                a => zone_arg(a)?,
            };
            match moment.1 {
                Ty::Is(DataType::Timestamp(_)) => call(S::Timezone, vec![zone, moment.0], DataType::Timestamptz(6)),
                Ty::Is(DataType::Time(_) | DataType::TimeTz(_)) => return Some(stable_call(S::TimezoneOfClock, vec![moment.0, zone], DataType::TimeTz(6))),
                // data idzie jako timestamptz (typ preferowany), więc zależy od strefy sesji
                Ty::Is(DataType::Date) => stable_call(S::Timezone, vec![zone, timestamptz_arg(fail, moment)?], DataType::Timestamp(6)),
                _ => call(S::Timezone, vec![zone, timestamptz_arg(fail, moment)?], DataType::Timestamp(6)),
            }
        }
        ("date_add" | "date_subtract", 2 | 3) => {
            let zone = if n == 3 { Some(zone_arg(args.pop()?)?) } else { None };
            let step = interval_arg(fail, args.pop()?)?;
            let mut out = vec![timestamptz_arg(fail, args.pop()?)?, step];
            let f = S::DateAdd { subtract: name == "date_subtract" };
            match zone {
                Some(z) => {
                    out.push(z);
                    call(f, out, DataType::Timestamptz(6))
                }
                None => stable_call(f, out, DataType::Timestamptz(6)),
            }
        }
        ("to_char", 2) => {
            let pattern = text(args.pop()?)?;
            let (e, t) = output(args.remove(0)).ok()?;
            match t {
                DataType::Timestamp(_) => call(S::ToCharMoment, vec![e, pattern], TEXT),
                DataType::Timestamptz(_) => stable_call(S::ToCharMoment, vec![e, pattern], TEXT),
                DataType::Date => {
                    let e = Bound::Cast { expr: Box::new(e), to: DataType::Timestamp(6), explicit: false };
                    call(S::ToCharMoment, vec![e, pattern], TEXT)
                }
                DataType::Time(_) => call(S::ToCharMoment, vec![e, pattern], TEXT),
                DataType::Interval(..) => stable_call(S::ToCharMoment, vec![e, pattern], TEXT),
                t if t.is_int() || matches!(t, DataType::Numeric(_) | DataType::Double | DataType::Real) => call(S::ToCharNumber, vec![e, pattern], TEXT),
                _ => return None,
            }
        }
        ("to_date", 2) => stable_call(S::ToDate, texts(args)?, DataType::Date),
        ("to_timestamp", 2) => stable_call(S::ToTimestamp, texts(args)?, DataType::Timestamptz(6)),
        ("to_timestamp", 1) => {
            let (e, _) = number(fail, args.remove(0))?;
            stable_call(S::ToTimestampEpoch, vec![e], DataType::Timestamptz(6))
        }
        ("format", 1..) => {
            let mut out = Vec::with_capacity(n);
            out.push(text(args.remove(0))?);
            for a in args {
                let (e, t) = output(a).ok()?;
                // %s podaje tekst jak concat: boolean zostaje (`t`/`f`), reszta rzutowana na text
                zone::depends_on_types(t, TEXT);
                out.push(if is_own_piece(t) { e } else { Bound::Cast { expr: Box::new(e), to: TEXT, explicit: true } });
            }
            call(S::Format, out, TEXT)
        }
        // czwarty argument liczbowy to początek, każdy inny to opcje
        ("regexp_replace", _) if n > 4 && n < 7 || n == 4 && matches!(args[3].1, Ty::Is(t) if matches!(t.storage_type(), DataType::SmallInt | INT)) => {
            let mut rest = args.split_off(3).into_iter();
            let (mut out, mut d) = fail.keep(combine_texts(args))??;
            for a in rest.by_ref().take(2) {
                out.push(of(fail, a, INT)?);
            }
            if let Some(a) = rest.next() {
                let (fb, fd) = text_with(a)?;
                d = fail.keep(d.combine(&fd))?;
                out.push(fb);
            }
            fail.keep(reject_nondet_regex(&d))?;
            call_with(S::RegexpReplaceNth, out, TEXT, Collation::default(), d)
        }
        ("regexp_replace", 3 | 4) => {
            let (out, d) = fail.keep(combine_texts(args))??;
            fail.keep(reject_nondet_regex(&d))?;
            call_with(S::RegexpReplace, out, TEXT, Collation::default(), d)
        }
        ("regexp_match", 2 | 3) => {
            let (out, d) = fail.keep(combine_texts(args))??;
            fail.keep(reject_nondet_regex(&d))?;
            call_with(S::RegexpMatch, out, text_array(), Collation::default(), d)
        }
        ("regexp_split_to_array", 2 | 3) => {
            let (out, d) = fail.keep(combine_texts(args))??;
            fail.keep(reject_nondet_regex(&d))?;
            call_with(S::RegexpSplitArray, out, text_array(), Collation::default(), d)
        }
        ("regexp_like", 2 | 3) => {
            let (out, d) = fail.keep(combine_texts(args))??;
            fail.keep(reject_nondet_regex(&d))?;
            call(S::RegexpLike, out, DataType::Boolean)
        }
        ("regexp_count", 2..=4) => {
            let mut it = args.into_iter();
            let (s, sd) = text_with(it.next().unwrap())?;
            let (p, pd) = text_with(it.next().unwrap())?;
            let mut d = fail.keep(sd.combine(&pd))?;
            let mut out = vec![s, p];
            if let Some(a) = it.next() {
                out.push(of(fail, a, INT)?);
            }
            if let Some(a) = it.next() {
                let (fb, fd) = text_with(a)?;
                d = fail.keep(d.combine(&fd))?;
                out.push(fb);
            }
            fail.keep(reject_nondet_regex(&d))?;
            call(S::RegexpCount, out, INT)
        }
        ("regexp_instr", 2..=7) => {
            let mut it = args.into_iter();
            let (s, sd) = text_with(it.next().unwrap())?;
            let (p, pd) = text_with(it.next().unwrap())?;
            let mut d = fail.keep(sd.combine(&pd))?;
            let mut out = vec![s, p];
            if let Some(a) = it.next() {
                out.push(of(fail, a, INT)?);
            }
            if let Some(a) = it.next() {
                out.push(of(fail, a, INT)?);
            }
            if let Some(a) = it.next() {
                out.push(of(fail, a, INT)?);
            }
            if let Some(a) = it.next() {
                let (fb, fd) = text_with(a)?;
                d = fail.keep(d.combine(&fd))?;
                out.push(fb);
            }
            if let Some(a) = it.next() {
                out.push(of(fail, a, INT)?);
            }
            fail.keep(reject_nondet_regex(&d))?;
            call(S::RegexpInstr, out, INT)
        }
        ("regexp_substr", 2..=6) => {
            let mut it = args.into_iter();
            let (s, sd) = text_with(it.next().unwrap())?;
            let (p, pd) = text_with(it.next().unwrap())?;
            let mut d = fail.keep(sd.combine(&pd))?;
            let mut out = vec![s, p];
            if let Some(a) = it.next() {
                out.push(of(fail, a, INT)?);
            }
            if let Some(a) = it.next() {
                out.push(of(fail, a, INT)?);
            }
            if let Some(a) = it.next() {
                let (fb, fd) = text_with(a)?;
                d = fail.keep(d.combine(&fd))?;
                out.push(fb);
            }
            if let Some(a) = it.next() {
                out.push(of(fail, a, INT)?);
            }
            fail.keep(reject_nondet_regex(&d))?;
            call_with(S::RegexpSubstr, out, TEXT, Collation::default(), d)
        }
        (name, 2..=4) if name.starts_with("jsonb_path_") => {
            let tz = name.ends_with("_tz");
            let (f, t) = match name.trim_end_matches("_tz") {
                "jsonb_path_exists" => (S::PathExists { tz }, DataType::Boolean),
                "jsonb_path_match" => (S::PathMatch { tz }, DataType::Boolean),
                "jsonb_path_query_first" => (S::PathFirst { tz }, DataType::Jsonb),
                "jsonb_path_query_array" => (S::PathArray { tz }, DataType::Jsonb),
                _ => return None,
            };
            let args = path_args(fail, args)?;
            if tz { stable_call(f, args, t) } else { call(f, args, t) }
        }
        _ => return None,
    };
    Some(r)
}

pub fn is_volatile(c: &Call) -> bool {
    match c.f {
        Scalar::Random => true,
        Scalar::Table(f) => super::builtin::is_volatile(f),
        Scalar::Native { volatile, .. } => volatile,
        _ => false,
    }
}

// ---------------------------------------------------------------- obliczanie

/// Typ, którego tekst w wyniku różni się od rzutowania na `text`, więc `concat` i `format` dostają samą wartość.
fn is_own_piece(t: DataType) -> bool {
    t.is_string() || t == DataType::Boolean || t.is_net() || t == DataType::Xml
}

/// Kawałek wyniku `concat`: tekst albo boolean (`t`/`f`); NULL jest pomijany. `char(n)` ze spacjami
/// (postać wyjściowa), a nie jak po rzutowaniu na text.
fn piece(v: &Value) -> Option<Cow<'_, str>> {
    match v {
        Value::Boolean(b) => Some(if *b { "t" } else { "f" }.into()),
        Value::Char(s) => Some(s.into()),
        Value::Inet(_) | Value::Xml(_) => Some(v.to_string().into()),
        v => v.as_str().map(Cow::Borrowed),
    }
}

pub fn eval_call(c: &Call, row: &[Value], cx: Subqueries) -> Result<Value> {
    let mut v = Vec::with_capacity(c.args.len());
    for a in &c.args {
        v.push(eval(a, row, cx)?.into_owned());
    }
    match c.f {
        Scalar::Concat => return Ok(Value::Text(v.iter().filter_map(piece).collect())),
        Scalar::ConcatWs => {
            let Some(sep) = v[0].as_str() else { return Ok(Value::Null) };
            return Ok(Value::Text(v[1..].iter().filter_map(piece).collect::<Vec<_>>().join(sep)));
        }
        Scalar::ConcatVariadic => {
            let Value::Array(arr) = &v[0] else { return Ok(Value::Null) };
            return Ok(Value::Text(arr.to_string_with("", None)));
        }
        Scalar::ConcatWsVariadic => {
            let Some(sep) = v[0].as_str() else { return Ok(Value::Null) };
            let Value::Array(arr) = &v[1] else { return Ok(Value::Null) };
            return Ok(Value::Text(arr.to_string_with(sep, None)));
        }
        Scalar::Greatest | Scalar::Least => {
            let want = if c.f == Scalar::Greatest { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less };
            let mut best: Option<Value> = None;
            for x in v.into_iter().filter(|x| !x.is_null()) {
                best = match best {
                    Some(b) if c.collation.compare_value(&x, &b) != want => Some(b),
                    _ => Some(x),
                };
            }
            return Ok(best.unwrap_or(Value::Null));
        }
        Scalar::Random => return Ok(Value::Double(random()?)),
        Scalar::Table(super::builtin::F::Transaction { assign }) => {
            // bez pisarza numeru nie ma: `txid_current()` samo wymaga pisarza, więc zostaje tu tylko transakcja tylko do odczytu
            return match cx.and_then(|cx| cx.transaction_number()) {
                Some(n) => Ok(Value::BigInt(n as i64)),
                None if assign => Err(sql_err("25006", "cannot assign a transaction number in a read-only transaction")),
                None => Ok(Value::Null),
            };
        }
        Scalar::Native { def, .. } if !def.strict => return def.value(&v),
        Scalar::Table(f) => return super::builtin::eval(f, &v),
        Scalar::Range(f) => return super::rangefn::eval(f, v),
        // `format(wzorzec, VARIADIC tablica)`: elementy tablicy to kolejne argumenty
        Scalar::FormatVariadic => {
            let args = if let Value::Array(a) = &v[1] { a.elements() } else { &[] };
            return Ok(v[0].as_str().map(|f| super::format::format(f, args)).transpose()?.map_or(Value::Null, Value::Text));
        }
        // format nie jest ścisły wobec argumentów: NULL w %s daje pusty tekst, w %L – `NULL`;
        // NULL jako sam wzorzec daje NULL
        Scalar::Format => {
            if v[0].is_null() {
                return Ok(Value::Null);
            }
            return Ok(Value::Text(super::format::format(v[0].as_str().unwrap_or_default(), &v[1..])?));
        }
        _ => {}
    }
    if v.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let s = |i: usize| v[i].as_str().unwrap_or_default();
    let int = |i: usize| v[i].as_i64().unwrap_or_default();
    let f = |i: usize| v[i].as_f64().unwrap_or_default();
    Ok(match c.f {
        Scalar::Native { def, .. } => def.value(&v)?,
        Scalar::Substring => Value::Text(substring(s(0), int(1), v.get(2).map(|_| int(2)))?),
        Scalar::Md5 => Value::Text(super::md5::hex(match &v[0] {
            Value::Bytea(b) => b,
            v => v.as_str().unwrap_or_default().as_bytes(),
        })),
        Scalar::Version => Value::Text(concat!("Jadeite ", env!("CARGO_PKG_VERSION")).into()),
        Scalar::Position => Value::Integer(c.collation.position(s(0), s(1))?),
        Scalar::Btrim | Scalar::Ltrim | Scalar::Rtrim => {
            let chars: Vec<char> = if v.len() == 2 { s(1).chars().collect() } else { vec![' '] };
            let set = |c: char| chars.contains(&c);
            Value::Text(match c.f {
                Scalar::Btrim => s(0).trim_matches(set),
                Scalar::Ltrim => s(0).trim_start_matches(set),
                _ => s(0).trim_end_matches(set),
            }
            .to_string())
        }
        Scalar::Replace => Value::Text(c.collation.replace(s(0), s(1), s(2))?),
        Scalar::Left | Scalar::Right => {
            let chars: Vec<char> = s(0).chars().collect();
            let len = chars.len() as i64;
            let k = int(1);
            let take = if k >= 0 { k.min(len) } else { (len + k).max(0) } as usize;
            Value::Text(match c.f {
                Scalar::Left => chars[..take].iter().collect(),
                _ => chars[chars.len() - take..].iter().collect(),
            })
        }
        Scalar::Lpad | Scalar::Rpad => {
            let fill = if v.len() == 3 { s(2) } else { " " };
            Value::Text(pad(s(0), int(1), fill, c.f == Scalar::Lpad)?)
        }
        Scalar::Repeat => {
            let k = int(1).max(0) as u64;
            check_length(s(0).len() as u64 * k)?;
            Value::Text(s(0).repeat(k as usize))
        }
        Scalar::Reverse => Value::Text(s(0).chars().rev().collect()),
        Scalar::Initcap => Value::Text(initcap(s(0))),
        Scalar::SplitPart => Value::Text(split_part_with(&c.collation, s(0), s(1), int(2))?),
        Scalar::StartsWith => Value::Boolean(s(0).starts_with(s(1))),
        Scalar::Encode => {
            let Value::Bytea(data) = &v[0] else { unreachable!("bytea argument") };
            Value::Text(super::encode::encode(data, s(1))?)
        }
        Scalar::Decode => Value::Bytea(super::encode::decode(s(0), s(1))?),
        Scalar::Chr => Value::Text(chr(int(0))?.to_string()),
        Scalar::Ascii => Value::Integer(s(0).chars().next().map_or(0, |c| c as i32)),
        Scalar::OctetLength | Scalar::BitLength => {
            let n = match &v[0] {
                Value::Bytea(b) => b.len(),
                // jak w PostgreSQL: octet_length(char(n)) liczy też spacje dopełnienia
                Value::Char(s) => s.len(),
                x => x.as_str().unwrap_or_default().len(),
            } as i64;
            let n = if c.f == Scalar::BitLength { n * 8 } else { n };
            Value::Integer(i32::try_from(n).map_err(|_| sql_err("22003", "integer out of range"))?)
        }
        Scalar::Overlay => {
            let len = v.get(3).map_or(s(1).chars().count() as i64, |_| int(3));
            let start = int(2);
            let mut out = substring(s(0), 1, Some(start - 1))?;
            out.push_str(s(1));
            out.push_str(&substring(s(0), start.saturating_add(len), None)?);
            Value::Text(out)
        }
        Scalar::Ceil | Scalar::Floor | Scalar::Trunc | Scalar::Sign => match &v[0] {
            Value::Numeric(x) => Value::Numeric(exact(c.f, x, v.get(1).map(|_| int(1)))?),
            _ => Value::Double(match c.f {
                Scalar::Ceil => f(0).ceil(),
                Scalar::Floor => f(0).floor(),
                Scalar::Trunc => f(0).trunc(),
                _ if f(0) == 0.0 || f(0).is_nan() => f(0) * 0.0,
                _ => f(0).signum(),
            }),
        },
        Scalar::Float(g) => match &v[0] {
            Value::Numeric(x) => Value::Numeric(match g {
                FloatFn::Sqrt => x.sqrt()?,
                FloatFn::Exp => x.exp()?,
                FloatFn::Ln => x.ln()?,
                _ => x.log(&Numeric::from(10i64))?,
            }),
            _ => Value::Double(float(g, f(0), v.get(1).map(|_| f(1)))?),
        },
        Scalar::Power => match (&v[0], &v[1]) {
            (Value::Numeric(x), Value::Numeric(y)) => Value::Numeric(x.power(y)?),
            _ => Value::Double(power(f(0), f(1))?),
        },
        Scalar::WidthBucket => Value::Integer(match (&v[0], &v[1], &v[2]) {
            (Value::Numeric(x), Value::Numeric(a), Value::Numeric(b)) => x.width_bucket(a, b, int(3) as i32)?,
            _ => width_bucket(f(0), f(1), f(2), int(3) as i32)?,
        }),
        Scalar::Log => match (&v[0], &v[1]) {
            (Value::Numeric(b), Value::Numeric(x)) => Value::Numeric(x.log(b)?),
            _ => return Err(sql_err("XX000", "log() expects numeric arguments")),
        },
        Scalar::Extract { double } => match &v[1] {
            Value::Interval(i) => extract_interval(s(0), i, double)?,
            x => extract(s(0), x, double)?,
        },
        Scalar::DateTrunc => match &v[1] {
            Value::Interval(i) => Value::Interval(trunc_interval(s(0), i)?),
            Value::Timestamptz(us) if v.len() == 3 => date_trunc_in_zone(s(0), *us, &Zone::find_rules(s(2))?)?,
            Value::Timestamptz(us) if !zone::is_utc() => date_trunc_in_zone(s(0), *us, &zone::session().unwrap_or(Zone::Fixed(0)))?,
            x => date_trunc(s(0), x)?,
        },
        Scalar::Timezone => timezone(&v[0], &v[1])?,
        Scalar::TimezoneOfClock => {
            let offset = match v.get(1) {
                Some(zone) => {
                    let now = super::now();
                    ((parse_zone(zone)?.to_local(now) - now) / 1_000_000) as i32
                }
                None => zone::session_offset(super::now()).0 as i32,
            };
            Value::TimeTz(super::types::as_timetz(&v[0]).moved_to(offset).check()?)
        }
        Scalar::DateAdd { subtract } => {
            let (Value::Timestamptz(us), Value::Interval(i)) = (&v[0], &v[1]) else { unreachable!("checked when binding") };
            let i = if subtract { i.neg()? } else { *i };
            let zone = if v.len() == 3 { Some(Zone::find_rules(s(2))?) } else { zone::session() };
            Value::Timestamptz(match zone {
                Some(zone) => interval::add_in_zone(*us, &i, &zone)?,
                None => interval::add_to_timestamp(*us, &i)?,
            })
        }
        Scalar::JustifyHours | Scalar::JustifyDays | Scalar::JustifyInterval => {
            let Value::Interval(i) = &v[0] else { return Ok(Value::Null) };
            Value::Interval(match c.f {
                Scalar::JustifyHours => i.justify_hours()?,
                Scalar::JustifyDays => i.justify_days()?,
                _ => i.justify_interval()?,
            })
        }
        Scalar::Age => {
            // pola kalendarza z zegara sesji; `timestamp` i data już nimi są
            let clock = |v: &Value| if let Value::Timestamptz(us) = v { zone::to_local(*us) } else { v.as_moment().unwrap_or_default() };
            let (a, b) = zone::aligned(&v[0], &v[1]);
            Value::Interval(interval::age(clock(&v[0]), clock(&v[1]), a < b)?)
        }
        Scalar::MakeInterval => {
            let n = |i: usize| v.get(i).map_or(0, |x| x.as_i64().unwrap_or_default());
            let secs = v.get(6).map_or(0.0, |x| x.as_f64().unwrap_or_default());
            let micros = (secs * 1e6).round_ties_even();
            if !micros.is_finite() || micros.abs() >= 9.2e18 {
                return Err(interval::out_of_range());
            }
            let months = n(0).checked_mul(12).and_then(|y| y.checked_add(n(1)));
            let days = n(2).checked_mul(7).and_then(|w| w.checked_add(n(3)));
            let time = (n(4) * 60 + n(5)).checked_mul(MINUTE).and_then(|t| t.checked_add(micros as i64));
            let (Some(months), Some(days), Some(time)) = (months, days, time) else { return Err(interval::out_of_range()) };
            let fit = |x: i64| i32::try_from(x).map_err(|_| interval::out_of_range());
            Value::Interval(Interval::new(fit(months)?, fit(days)?, time))
        }
        Scalar::ToCharMoment => super::format::to_char_moment(&v[0], s(1))?,
        Scalar::ToCharNumber => Value::Text(super::format::to_char_number(&v[0], s(1))?),
        Scalar::ToDate => Value::Date(super::format::to_date(s(0), s(1))?),
        Scalar::ToTimestamp => Value::Timestamptz(super::format::to_timestamp(s(0), s(1))?),
        Scalar::ToTimestampEpoch => Value::Timestamptz(super::format::to_timestamp_epoch(f(0))?),
        Scalar::Regex { ic, neg } => {
            let re = super::regex::compile(s(1), ic)?;
            Value::Boolean(re.is_match(s(0))? != neg)
        }
        Scalar::RegexpReplace => {
            Value::Text(super::regex::replace(s(0), s(1), s(2), v.get(3).map(|_| s(3)).unwrap_or(""))?)
        }
        Scalar::RegexpReplaceNth => {
            Value::Text(super::regex::replace_nth(s(0), s(1), s(2), int(3), v.get(4).map(|_| int(4)), v.get(5).map(|_| s(5)).unwrap_or(""))?)
        }
        Scalar::RegexpMatch => {
            let f = super::regex::parse_flags_no_g(v.get(2).map(|_| s(2)).unwrap_or(""))?;
            let re = super::regex::compile_with(s(1), f)?;
            match re.find_from(s(0), 0)? {
                Some(m) => Value::Array(Box::new(Array::new(
                    DataType::Text,
                    m.captures(s(0), re.ncap()).into_iter().map(|o| o.map(Value::Text).unwrap_or(Value::Null)).collect(),
                ))),
                None => Value::Null,
            }
        }
        Scalar::RegexpSplitArray => {
            let pieces = super::regex::split(s(0), s(1), v.get(2).map(|_| s(2)).unwrap_or(""))?;
            Value::Array(Box::new(Array::new(DataType::Text, pieces.into_iter().map(Value::Text).collect())))
        }
        Scalar::RegexpCount => Value::Integer(
            super::regex::count(s(0), s(1), v.get(2).map(|_| int(2)).unwrap_or(1), v.get(3).map(|_| s(3)).unwrap_or(""))? as i32,
        ),
        Scalar::RegexpInstr => Value::Integer(
            super::regex::instr(
                s(0), s(1),
                v.get(2).map(|_| int(2)).unwrap_or(1),
                v.get(3).map(|_| int(3)).unwrap_or(1),
                v.get(4).map(|_| int(4)).unwrap_or(0),
                v.get(5).map(|_| s(5)).unwrap_or(""),
                v.get(6).map(|_| int(6)).unwrap_or(0),
            )? as i32,
        ),
        Scalar::RegexpLike => Value::Boolean(super::regex::like(s(0), s(1), v.get(2).map(|_| s(2)).unwrap_or(""))?),
        Scalar::RegexpSubstr => super::regex::substr(
            s(0), s(1),
            v.get(2).map(|_| int(2)).unwrap_or(1),
            v.get(3).map(|_| int(3)).unwrap_or(1),
            v.get(4).map(|_| s(4)).unwrap_or(""),
            v.get(5).map(|_| int(5)).unwrap_or(0),
        )?
        .map(Value::Text)
        .unwrap_or(Value::Null),
        Scalar::SubstringRegex => super::regex::substring_regex(s(0), s(1))?.map(Value::Text).unwrap_or(Value::Null),
        Scalar::SimilarTo { neg, ic } => {
            let esc = match v.get(2) {
                None => Some('\\'),
                Some(_) => {
                    let mut chars = s(2).chars();
                    match (chars.next(), chars.next()) {
                        (None, None) => None,
                        (Some(c), None) => Some(c),
                        _ => return Err(sql_err("22025", "invalid escape string")),
                    }
                }
            };
            let are = super::regex::sql_regex(s(1), esc, false)?;
            let re = super::regex::compile(&are, ic)?;
            Value::Boolean(re.is_match(s(0))? != neg)
        }
        Scalar::SubstringEscape => {
            let mut esc = s(2).chars();
            let e = match (esc.next(), esc.next()) {
                (None, None) => None,
                (Some(c), None) => Some(c),
                _ => return Err(sql_err("22025", "invalid escape string")),
            };
            let are = super::regex::sql_regex(s(1), e, true)?;
            let re = super::regex::compile(&are, false)?;
            match re.find_from(s(0), 0)? {
                Some(m) if re.ncap() > 0 => m.cap(s(0), 1).map(|t| Value::Text(t.to_string())).unwrap_or(Value::Null),
                Some(m) => Value::Text(m.whole(s(0)).to_string()),
                None => Value::Null,
            }
        }
        Scalar::JsonpathExistsOp => {
            let (root, path, vars, _) = path_of(&v)?;
            super::jsonpath::path_exists(&path, root, vars.as_ref(), true, false)?.map(Value::Boolean).unwrap_or(Value::Null)
        }
        Scalar::JsonpathMatchOp => {
            let (root, path, vars, _) = path_of(&v)?;
            // operator `@@` działa z `silent = true` (jak `jsonb_path_match_opr` w PostgreSQL)
            super::jsonpath::path_match(&path, root, vars.as_ref(), true, false)?.map(Value::Boolean).unwrap_or(Value::Null)
        }
        Scalar::PathExists { tz } => {
            let (root, path, vars, silent) = path_of(&v)?;
            super::jsonpath::path_exists(&path, root, vars.as_ref(), silent, tz)?.map(Value::Boolean).unwrap_or(Value::Null)
        }
        Scalar::PathMatch { tz } => {
            let (root, path, vars, silent) = path_of(&v)?;
            super::jsonpath::path_match(&path, root, vars.as_ref(), silent, tz)?.map(Value::Boolean).unwrap_or(Value::Null)
        }
        Scalar::PathFirst { tz } => {
            let (root, path, vars, silent) = path_of(&v)?;
            super::jsonpath::path_first(&path, root, vars.as_ref(), silent, tz)?.map(Value::Jsonb).unwrap_or(Value::Null)
        }
        Scalar::PathArray { tz } => {
            let (root, path, vars, silent) = path_of(&v)?;
            Value::Jsonb(super::jsonpath::path_array(&path, root, vars.as_ref(), silent, tz)?)
        }
        Scalar::Concat
        | Scalar::ConcatWs
        | Scalar::ConcatVariadic
        | Scalar::ConcatWsVariadic
        | Scalar::Greatest
        | Scalar::Least
        | Scalar::Format
        | Scalar::Random
        | Scalar::Table(_)
        | Scalar::Range(_)
        | Scalar::FormatVariadic => unreachable!("handled above"),
    })
}

/// Wynik dłuższy niż 1 GB – jak w PostgreSQL.
fn check_length(bytes: u64) -> Result<()> {
    if bytes >= 1 << 30 {
        return Err(sql_err("54000", "requested length too large"));
    }
    Ok(())
}

/// Znaki od `start` (licząc od 1) przez `len`; części poza napisem są pomijane.
fn substring(s: &str, start: i64, len: Option<i64>) -> Result<String> {
    let end = match len {
        Some(l) if l < 0 => return Err(sql_err("22011", "negative substring length not allowed")),
        Some(l) => start.saturating_add(l),
        None => i64::MAX,
    };
    let from = start.max(1);
    if end <= from {
        return Ok(String::new());
    }
    let skip = usize::try_from(from - 1).unwrap_or(usize::MAX);
    Ok(s.chars().skip(skip).take(usize::try_from(end - from).unwrap_or(usize::MAX)).collect())
}

fn pad(s: &str, len: i64, fill: &str, left: bool) -> Result<String> {
    let len = len.max(0) as usize;
    let chars: Vec<char> = s.chars().collect();
    if chars.len() >= len || fill.is_empty() {
        return Ok(chars.iter().take(len).collect());
    }
    check_length(len as u64 * 4)?;
    let padding: String = fill.chars().cycle().take(len - chars.len()).collect();
    Ok(if left { padding + s } else { s.to_string() + &padding })
}

/// Pierwsza litera każdego słowa (ciągu liter i cyfr) wielka, reszta mała.
pub(super) fn initcap(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_word = false;
    for c in s.chars() {
        if in_word {
            out.extend(c.to_lowercase());
        } else {
            out.extend(c.to_uppercase());
        }
        in_word = c.is_alphanumeric();
    }
    out
}

pub(super) fn split_part_with(coll: &Collation, s: &str, delim: &str, n: i64) -> Result<String> {
    if n == 0 {
        return Err(sql_err("22023", "field position must not be zero"));
    }
    if delim.is_empty() {
        return Ok(if n == 1 || n == -1 { s.to_string() } else { String::new() });
    }
    let parts = coll.split(s, delim)?;
    let i = if n > 0 { n - 1 } else { parts.len() as i64 + n };
    Ok(usize::try_from(i).ok().and_then(|i| parts.get(i)).map_or(String::new(), |p| p.to_string()))
}

pub(super) fn split_part(s: &str, delim: &str, n: i64) -> Result<String> {
    split_part_with(&Collation::default(), s, delim, n)
}

fn chr(code: i64) -> Result<char> {
    if code == 0 {
        return Err(sql_err("54000", "null character not permitted"));
    }
    if code < 0 {
        return Err(sql_err("22023", "character number must be positive"));
    }
    u32::try_from(code)
        .ok()
        .and_then(char::from_u32)
        .ok_or_else(|| sql_err("54000", format!("requested character too large for encoding: {code}")))
}

/// `ceil`, `floor`, `trunc` i `sign` dla `numeric` – dokładnie, jak w PostgreSQL.
fn exact(f: Scalar, x: &Numeric, digits: Option<i64>) -> Result<Numeric> {
    if x.is_special() && (f != Scalar::Sign || x.is_nan()) {
        return Ok(x.clone());
    }
    if f == Scalar::Sign {
        let sign: i64 = if x.is_zero() { 0 } else if x.is_negative() { -1 } else { 1 };
        return Ok(Numeric::from(sign));
    }
    // tyle cyfr mieści `numeric`: 131 072 przed przecinkiem i 16 383 po nim
    let digits = digits.unwrap_or(0).min(16_383);
    if digits <= -131_072 {
        return Ok(Numeric::default());
    }
    // jednostka obcięcia: 10^-digits
    let unit: Numeric = format!("1e{}", -digits).parse()?;
    let rest = x.rem(&unit).unwrap_or_else(|| Ok(Numeric::default()))?;
    let mut r = x.sub(&rest)?; // obcięte w stronę zera
    if !rest.is_zero() {
        match f {
            Scalar::Floor if x.is_negative() => r = r.sub(&unit)?,
            Scalar::Ceil if !x.is_negative() => r = r.add(&unit)?,
            _ => {}
        }
    }
    r.round(digits.max(0) as usize)
}

fn float(f: FloatFn, x: f64, y: Option<f64>) -> Result<f64> {
    let domain = |msg: &str| Err(sql_err("2201F", msg.to_string()));
    let log_error = |x: f64| {
        let msg = if x == 0.0 { "cannot take logarithm of zero" } else { "cannot take logarithm of a negative number" };
        Err(sql_err("2201E", msg))
    };
    let r = match f {
        FloatFn::Sqrt if x < 0.0 => return domain("cannot take square root of a negative number"),
        FloatFn::Sqrt => x.sqrt(),
        FloatFn::Cbrt => x.cbrt(),
        FloatFn::Exp => {
            let r = x.exp();
            if r == 0.0 && x.is_finite() {
                return Err(sql_err("22003", "value out of range: underflow"));
            }
            r
        }
        FloatFn::Ln | FloatFn::Log10 if x <= 0.0 => return log_error(x),
        FloatFn::Ln => x.ln(),
        FloatFn::Log10 => x.log10(),
        FloatFn::Degrees => x.to_degrees(),
        FloatFn::Radians => x.to_radians(),
        FloatFn::Sin | FloatFn::Cos | FloatFn::Tan if x.is_infinite() => return Err(sql_err("22003", "input is out of range")),
        FloatFn::Sin => x.sin(),
        FloatFn::Cos => x.cos(),
        FloatFn::Tan => x.tan(),
        FloatFn::Asin | FloatFn::Acos if !(-1.0..=1.0).contains(&x) => return Err(sql_err("22003", "input is out of range")),
        FloatFn::Asin => x.asin(),
        FloatFn::Acos => x.acos(),
        FloatFn::Atan => x.atan(),
        FloatFn::Atan2 => x.atan2(y.unwrap_or_default()),
    };
    if r.is_infinite() && x.is_finite() {
        return Err(sql_err("22003", "value out of range: overflow"));
    }
    Ok(r)
}

fn power(x: f64, y: f64) -> Result<f64> {
    if x == 0.0 && y < 0.0 {
        return Err(sql_err("2201F", "zero raised to a negative power is undefined"));
    }
    if x < 0.0 && y.fract() != 0.0 && y.is_finite() {
        return Err(sql_err("2201F", "a negative number raised to a non-integer power yields a complex result"));
    }
    let r = x.powf(y);
    if r.is_infinite() && x.is_finite() && y.is_finite() {
        return Err(sql_err("22003", "value out of range: overflow"));
    }
    if r == 0.0 && x != 0.0 && x.is_finite() && y.is_finite() {
        return Err(sql_err("22003", "value out of range: underflow"));
    }
    Ok(r)
}

/// Numer przedziału (od 1) przy podziale `[a, b)` na `count` równych części; 0 przed zakresem, `count + 1` za nim.
/// Dla `a > b` przedziały idą w dół.
fn width_bucket(x: f64, a: f64, b: f64, count: i32) -> Result<i32> {
    let bad = |msg: &str| Err(sql_err("2201G", msg));
    if count <= 0 {
        return bad("count must be greater than zero");
    }
    if a.is_nan() || b.is_nan() {
        return bad("lower and upper bounds cannot be NaN");
    }
    if a.is_infinite() || b.is_infinite() {
        return bad("lower and upper bounds must be finite");
    }
    if a == b {
        return bad("lower bound cannot equal upper bound");
    }
    // NaN jest większe od każdej liczby, jak w sortowaniu
    if if a < b { x < a } else { x.is_nan() || x > a } {
        return Ok(0);
    }
    if if a < b { x.is_nan() || x >= b } else { x <= b } {
        return after_last(count);
    }
    // połówki tylko wtedy, gdy szerokość zakresu nie mieści się w `f64`
    let part = if (b - a).is_finite() { (x - a) / (b - a) } else { (x / 2.0 - a / 2.0) / (b / 2.0 - a / 2.0) };
    Ok(((f64::from(count) * part) as i32).min(count - 1) + 1) // zaokrąglenie ilorazu do 1 nie może wyjść za zakres
}

pub(super) fn after_last(count: i32) -> Result<i32> {
    count.checked_add(1).ok_or_else(|| sql_err("22003", "integer out of range"))
}

pub(super) fn random() -> Result<f64> {
    // 53 losowe bity → [0, 1)
    Ok((random_u64()? >> 11) as f64 / (1u64 << 53) as f64)
}

/// 64 losowe bity: z systemu, a po `setseed` z ciągu tej sesji.
pub(super) fn random_u64() -> Result<u64> {
    if let Some(n) = super::seqmem::seeded() {
        return Ok(n);
    }
    let mut b = [0; 8];
    getrandom::fill(&mut b).map_err(|e| crate::error::Error::Io(std::io::Error::other(e.to_string())))?;
    Ok(u64::from_le_bytes(b))
}

/// Powtarzalny ciąg po `setseed`: xoroshiro128**, ten sam algorytm i ziarno co w PostgreSQL, więc `random()` daje te same liczby.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Seeded(u64, u64);

impl Seeded {
    fn new(seed: f64) -> Seeded {
        let mut state = (((1u64 << 52) - 1) as f64 * seed) as i64 as u64;
        let mut next = || {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let z = (state ^ state >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            let z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ z >> 31
        };
        Seeded(next(), next())
    }

    pub(crate) fn next(&mut self) -> u64 {
        let (a, b) = (self.0, self.1 ^ self.0);
        let out = a.wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        self.0 = a.rotate_left(24) ^ b ^ b << 16;
        self.1 = b.rotate_left(37);
        out
    }
}

pub(super) fn seed(seed: f64) -> Result<()> {
    super::seqmem::set_seed(Seeded::new(seed))
}

// ---------------------------------------------------------------- daty

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Microseconds,
    Milliseconds,
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
    Decade,
    Century,
    Millennium,
    Dow,
    Isodow,
    Doy,
    Isoyear,
    Epoch,
    Timezone,
    TimezoneHour,
    TimezoneMinute,
    Julian,
}

fn unit(name: &str) -> Option<Unit> {
    Some(match name.to_lowercase().as_str() {
        "microsecond" | "microseconds" | "us" | "usec" | "usecs" | "useconds" => Unit::Microseconds,
        "millisecond" | "milliseconds" | "ms" | "msec" | "msecs" | "mseconds" => Unit::Milliseconds,
        "second" | "seconds" | "s" | "sec" | "secs" => Unit::Second,
        "minute" | "minutes" | "m" | "min" | "mins" => Unit::Minute,
        "hour" | "hours" | "h" | "hr" | "hrs" => Unit::Hour,
        "day" | "days" | "d" => Unit::Day,
        "week" | "weeks" | "w" => Unit::Week,
        "month" | "months" | "mon" | "mons" => Unit::Month,
        "quarter" | "qtr" => Unit::Quarter,
        "year" | "years" | "y" | "yr" | "yrs" => Unit::Year,
        "decade" | "decades" | "dec" | "decs" => Unit::Decade,
        "century" | "centuries" | "c" | "cent" => Unit::Century,
        "millennium" | "millennia" | "millenniums" | "mil" | "mils" => Unit::Millennium,
        "dow" => Unit::Dow,
        "isodow" => Unit::Isodow,
        "doy" => Unit::Doy,
        "isoyear" => Unit::Isoyear,
        "epoch" => Unit::Epoch,
        "julian" | "j" | "jd" => Unit::Julian,
        "timezone" => Unit::Timezone,
        "timezone_h" | "timezone_hour" => Unit::TimezoneHour,
        "timezone_m" | "timezone_minute" => Unit::TimezoneMinute,
        _ => return None,
    })
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Interval(_) => "interval",
        Value::Date(_) => "date",
        Value::Time(_) => "time without time zone",
        Value::TimeTz(_) => "time with time zone",
        Value::Timestamp(_) => "timestamp without time zone",
        _ => "timestamp with time zone",
    }
}

fn parse_unit(field: &str, v: &Value) -> Result<Unit> {
    unit(field).ok_or_else(|| {
        sql_err("22023", format!("unit \"{}\" not recognized for type {}", field.to_lowercase(), type_name(v)))
    })
}

fn not_supported(field: &str, v: &Value) -> crate::error::Error {
    sql_err("0A000", format!("unit \"{}\" not supported for type {}", field.to_lowercase(), type_name(v)))
}

/// Tydzień i rok wg ISO 8601 (tydzień z czwartkiem należy do roku tego czwartku).
fn iso_week(days: i64) -> (i64, i64) {
    let isodow = (days + 3).rem_euclid(7) + 1; // 1 = poniedziałek
    let thursday = days - (isodow - 1) + 3;
    let (year, _, _) = datetime::civil_from_days(thursday);
    ((thursday - datetime::days_from_civil(year, 1, 1)) / 7 + 1, year)
}

/// `extract` (numeric) i `date_part` (double precision), jak w PostgreSQL 14+.
fn extract(field: &str, v: &Value, double: bool) -> Result<Value> {
    // jak w PostgreSQL: `date_part` czyta datę jak północ, a `extract` nie zna godziny daty
    if let Value::Date(d) = v && double {
        return extract(field, &Value::Timestamp(datetime::midnight(*d)), true);
    }
    let u = parse_unit(field, v)?;
    if let Some(us) = v.as_moment().filter(|us| !datetime::is_finite(*us)) {
        return match u {
            // pole, które się powtarza, nie ma tu wartości, a to, które stale rośnie, jest nieskończone
            Unit::Microseconds | Unit::Milliseconds | Unit::Second | Unit::Minute | Unit::Hour | Unit::Timezone | Unit::TimezoneHour | Unit::TimezoneMinute
                if matches!(v, Value::Date(_)) => Err(not_supported(field, v)),
            Unit::Year | Unit::Decade | Unit::Century | Unit::Millennium | Unit::Julian | Unit::Isoyear | Unit::Epoch => Ok(infinite_part(us < 0, double)),
            _ => Ok(Value::Null),
        };
    }
    // (dzień, mikrosekundy od północy); data nie ma godziny, godzina nie ma dnia
    let (days, time) = match *v {
        Value::Date(d) => (Some(i64::from(d)), None),
        Value::Time(us) => (None, Some(us)),
        Value::TimeTz(t) => (None, Some(if u == Unit::Epoch { t.utc() } else { t.time })),
        Value::Timestamptz(us) if u != Unit::Epoch => {
            let local = zone::to_local(us);
            (Some(local.div_euclid(DAY)), Some(local.rem_euclid(DAY)))
        }
        Value::Timestamp(us) | Value::Timestamptz(us) => (Some(us.div_euclid(DAY)), Some(us.rem_euclid(DAY))),
        _ => unreachable!("checked when binding"),
    };
    if u == Unit::Julian && let Some(d) = days {
        // dni od 1 stycznia 4713 p.n.e.; godzina to ułamek dnia
        let (day, time) = (d + 2_440_588, time.unwrap_or(0));
        if double {
            return Ok(Value::Double(day as f64 + time as f64 / DAY as f64));
        }
        let day = Numeric::from(day);
        if matches!(v, Value::Date(_)) {
            return Ok(Value::Numeric(day));
        }
        let part = Numeric::from(time).div(&DAY.into()).unwrap_or_else(|| Ok(Numeric::default()))?;
        return Ok(Value::Numeric(day.add(&part)?));
    }
    let offset = match v {
        Value::Timestamptz(us) => Some(zone::session_offset(*us).0),
        Value::TimeTz(t) => Some(t.offset.into()),
        _ => None,
    };
    // wynik = jednostki / 10^skala
    let (units, scale): (i128, u32) = match u {
        Unit::Timezone | Unit::TimezoneHour | Unit::TimezoneMinute if let Some(o) = offset => {
            let n = match u {
                Unit::Timezone => o,
                Unit::TimezoneHour => o / 3600,
                _ => o % 3600 / 60,
            };
            (n.into(), 0)
        }
        Unit::Epoch => match (days, time) {
            (Some(d), Some(t)) => (i128::from(d) * i128::from(DAY) + i128::from(t), 6),
            (Some(d), None) => (i128::from(d) * 86_400, 0),
            (None, Some(t)) => (t.into(), 6),
            (None, None) => unreachable!(),
        },
        Unit::Microseconds | Unit::Milliseconds | Unit::Second | Unit::Minute | Unit::Hour => {
            let Some(t) = time else { return Err(not_supported(field, v)) };
            match u {
                Unit::Microseconds => ((t % 60_000_000).into(), 0),
                Unit::Milliseconds => ((t % 60_000_000).into(), 3),
                Unit::Second => ((t % 60_000_000).into(), 6),
                Unit::Minute => ((t / 60_000_000 % 60).into(), 0),
                _ => ((t / 3_600_000_000).into(), 0),
            }
        }
        _ => {
            let Some(d) = days.filter(|_| !matches!(u, Unit::Timezone | Unit::TimezoneHour | Unit::TimezoneMinute | Unit::Julian)) else {
                return Err(not_supported(field, v));
            };
            let (y, m, day) = datetime::civil_from_days(d);
            let dow = (d + 4).rem_euclid(7); // 0 = niedziela
            let n = match u {
                Unit::Day => day,
                Unit::Month => m,
                Unit::Quarter => (m - 1) / 3 + 1,
                Unit::Year => y,
                Unit::Decade => y.div_euclid(10),
                Unit::Century => (y + 99).div_euclid(100),
                Unit::Millennium => (y + 999).div_euclid(1000),
                Unit::Dow => dow,
                Unit::Isodow => if dow == 0 { 7 } else { dow },
                Unit::Doy => d - datetime::days_from_civil(y, 1, 1) + 1,
                Unit::Week => iso_week(d).0,
                _ => iso_week(d).1,
            };
            (n.into(), 0)
        }
    };
    scaled(units, scale, double)
}

fn infinite_part(negative: bool, double: bool) -> Value {
    if double { Value::Double(if negative { f64::NEG_INFINITY } else { f64::INFINITY }) } else { Value::Numeric(Numeric::infinity(negative)) }
}

/// `units / 10^scale` jako `numeric` ze skalą `scale` albo `double precision`.
fn scaled(units: i128, scale: u32, double: bool) -> Result<Value> {
    let pow = 10i128.pow(scale);
    if double {
        return Ok(Value::Double(units as f64 / pow as f64));
    }
    let sign = if units < 0 { "-" } else { "" };
    let (whole, frac) = (units.unsigned_abs() / pow as u128, units.unsigned_abs() % pow as u128);
    let text = match scale {
        0 => format!("{sign}{whole}"),
        _ => format!("{sign}{whole}.{frac:0width$}", width = scale as usize),
    };
    Ok(Value::Numeric(text.parse()?))
}

/// `extract` z interwału: pola po rozbiciu (`interval2itm`), `epoch` z rokiem 365,25 dnia i miesiącem 30 dni.
fn extract_interval(field: &str, i: &Interval, double: bool) -> Result<Value> {
    let v = Value::Interval(*i);
    if !i.is_finite() {
        return match parse_unit(field, &v)? {
            Unit::Microseconds | Unit::Milliseconds | Unit::Second | Unit::Minute | Unit::Week | Unit::Month | Unit::Quarter => Ok(Value::Null),
            Unit::Hour | Unit::Day | Unit::Year | Unit::Decade | Unit::Century | Unit::Millennium | Unit::Epoch => Ok(infinite_part(i.months() < 0, double)),
            _ => Err(not_supported(field, &v)),
        };
    }
    let p = i.parts();
    let seconds = i128::from(p.sec * SECOND + p.usec);
    let (units, scale): (i128, u32) = match parse_unit(field, &v)? {
        Unit::Microseconds => (seconds, 0),
        Unit::Milliseconds => (seconds, 3),
        Unit::Second => (seconds, 6),
        Unit::Minute => (p.min.into(), 0),
        Unit::Hour => (p.hour.into(), 0),
        Unit::Day => (p.day.into(), 0),
        Unit::Week => ((p.day / 7).into(), 0),
        Unit::Month => (p.mon.into(), 0),
        Unit::Quarter => ((if p.mon >= 0 { p.mon / 3 + 1 } else { -((-p.mon - 1) / 3 + 1) }).into(), 0),
        Unit::Year => (p.year.into(), 0),
        Unit::Decade => ((p.year / 10).into(), 0),
        Unit::Century => ((p.year / 100).into(), 0),
        Unit::Millennium => ((p.year / 1000).into(), 0),
        Unit::Epoch => {
            let months = i128::from(i.months());
            let secs = 31_557_600 * (months / 12) + 30 * 86_400 * (months % 12) + 86_400 * i128::from(i.days());
            (secs * i128::from(SECOND) + i128::from(i.micros()), 6)
        }
        _ => return Err(not_supported(field, &v)),
    };
    scaled(units, scale, double)
}

/// `date_trunc` z interwału: zeruje pola mniejsze od jednostki (tygodnia nie ma – miesiące nie dzielą się na tygodnie).
fn trunc_interval(field: &str, i: &Interval) -> Result<Interval> {
    let v = Value::Interval(*i);
    let level = match parse_unit(field, &v)? {
        Unit::Millennium => 0,
        Unit::Century => 1,
        Unit::Decade => 2,
        Unit::Year => 3,
        Unit::Quarter => 4,
        Unit::Month => 5,
        Unit::Day => 6,
        Unit::Hour => 7,
        Unit::Minute => 8,
        Unit::Second => 9,
        Unit::Milliseconds => 10,
        Unit::Microseconds => 11,
        _ => return Err(not_supported(field, &v)),
    };
    if !i.is_finite() {
        return Ok(*i);
    }
    // jak `switch` z przechodzeniem w PostgreSQL: jednostka zeruje siebie i wszystko poniżej
    let mut p = i.parts();
    if level == 0 {
        p.year = p.year / 1000 * 1000;
    }
    if level <= 1 {
        p.year = p.year / 100 * 100;
    }
    if level <= 2 {
        p.year = p.year / 10 * 10;
    }
    if level <= 3 {
        p.mon = 0;
    }
    if level <= 4 {
        p.mon = 3 * (p.mon / 3);
    }
    if level <= 5 {
        p.day = 0;
    }
    if level <= 6 {
        p.hour = 0;
    }
    if level <= 7 {
        p.min = 0;
    }
    if level <= 8 {
        p.sec = 0;
    }
    if level <= 9 {
        p.usec = 0;
    }
    if level == 10 {
        p.usec = p.usec / 1000 * 1000;
    }
    Interval::from_parts(p)
}

/// `date_trunc` na zegarze w strefie. Od doby w górę początek jednostki dostaje własne przesunięcie (mogło się zmienić po drodze),
/// krótsze jednostki zostają przy przesunięciu chwili – inaczej powtórzona jesienią godzina skoczyłaby do drugiej.
fn date_trunc_in_zone(field: &str, us: i64, zone: &Zone) -> Result<Value> {
    if !datetime::is_finite(us) {
        return date_trunc(field, &Value::Timestamptz(us));
    }
    let local = zone.to_local(us);
    let start = date_trunc(field, &Value::Timestamp(local))?.as_moment().unwrap_or_default();
    let short = matches!(
        parse_unit(field, &Value::Timestamptz(us))?,
        Unit::Microseconds | Unit::Milliseconds | Unit::Second | Unit::Minute | Unit::Hour
    );
    let utc = if short { start - (local - us) } else { zone.to_utc(start) };
    Ok(Value::Timestamptz(datetime::check_timestamp(utc)?))
}

/// `AT TIME ZONE`: chwila → czas na zegarze w strefie albo odwrotnie.
fn parse_zone(zone: &Value) -> Result<Zone> {
    Ok(match zone {
        Value::Interval(i) if !i.is_finite() => {
            return Err(sql_err("22023", format!("interval time zone \"{i}\" must be finite")));
        }
        Value::Interval(i) if i.months() != 0 || i.days() != 0 => {
            return Err(sql_err("22023", format!("interval time zone \"{i}\" must not include months or days")));
        }
        Value::Interval(i) => Zone::Fixed(i.micros() / 1_000_000 * 1_000_000),
        name => Zone::find(name.as_str().unwrap_or_default())?,
    })
}

/// `chwila AT TIME ZONE strefa`.
fn timezone(zone: &Value, moment: &Value) -> Result<Value> {
    let zone = parse_zone(zone)?;
    Ok(match *moment {
        Value::Timestamp(us) => Value::Timestamptz(datetime::check_any_timestamp(zone.to_utc(us))?),
        _ => Value::Timestamp(datetime::check_any_timestamp(zone.to_local(moment.as_moment().unwrap_or_default()))?),
    })
}

/// `date_trunc`: początek jednostki, w której wypada chwila (tydzień zaczyna się w poniedziałek).
fn date_trunc(field: &str, v: &Value) -> Result<Value> {
    let u = parse_unit(field, v)?;
    let (Value::Timestamp(us) | Value::Timestamptz(us)) = *v else { unreachable!("checked when binding") };
    if !datetime::is_finite(us) {
        return match u {
            Unit::Epoch | Unit::Julian | Unit::Isoyear | Unit::Dow | Unit::Isodow | Unit::Doy | Unit::Timezone | Unit::TimezoneHour | Unit::TimezoneMinute => {
                Err(not_supported(field, v))
            }
            _ => Ok(v.clone()),
        };
    }
    let (days, time) = (us.div_euclid(DAY), us.rem_euclid(DAY));
    let (y, m, _) = datetime::civil_from_days(days);
    let start = |y: i64, m: i64| datetime::days_from_civil(y, m, 1) * DAY;
    let r = match u {
        Unit::Microseconds => us,
        Unit::Milliseconds => us - us.rem_euclid(1_000),
        Unit::Second => us - us.rem_euclid(1_000_000),
        Unit::Minute => us - us.rem_euclid(60_000_000),
        Unit::Hour => us - us.rem_euclid(3_600_000_000),
        Unit::Day => us - time,
        Unit::Week => (days - (days + 3).rem_euclid(7)) * DAY,
        Unit::Month => start(y, m),
        Unit::Quarter => start(y, (m - 1) / 3 * 3 + 1),
        Unit::Year => start(y, 1),
        Unit::Decade => start(y - y.rem_euclid(10), 1),
        Unit::Century => start(((y + 99).div_euclid(100) - 1) * 100 + 1, 1),
        Unit::Millennium => start(((y + 999).div_euclid(1000) - 1) * 1000 + 1, 1),
        _ => return Err(not_supported(field, v)),
    };
    let r = datetime::check_timestamp(r)?;
    Ok(if matches!(v, Value::Timestamp(_)) { Value::Timestamp(r) } else { Value::Timestamptz(r) })
}
