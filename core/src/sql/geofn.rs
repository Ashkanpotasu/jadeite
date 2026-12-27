//! Operatory i funkcje typów geometrycznych w SQL: wybór wariantu i wykonanie. Obliczenia są w `geo.rs`.
//!
//! Które operatory istnieją i dla jakich typów, mówi wyłącznie tabela `pg/operators.rs` (ta sama, z której powstaje `pg_operator`); funkcje są
//! w tabeli w `builtin.rs`. Nowy operator wymaga więc wiersza tam i znaczenia znaku w [`meaning`].

use std::sync::OnceLock;

use super::arrayfn::Part;
use super::ast::BinOp;
use super::builtin;
use super::expr::{Bound, Ty, Typed, no_operator, coerce};
use super::geo::{self, Circle, GeoKind, Geometry, Move, Point, Rect, Side};
use super::pg::operators::{self, Builtin};
use super::routine;
use super::types::{DataType, Value};
use super::sql_err;
use crate::error::{Error, Result, no_match};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GeoFn {
    /// `=`, `<>`, `<`...: z tolerancją, a dla większości typów według pola, długości albo liczby punktów.
    Compare(BinOp),
    /// `~=`
    Same,
    /// `<->`
    Distance,
    /// `##`: punkt drugiej figury najbliższy pierwszej.
    Closest,
    /// `?#`, `&&`
    Meets,
    /// `#`: punkt albo prostokąt przecięcia.
    Meeting,
    /// `@>`
    Contains,
    /// `<@`
    Inside,
    Beside { side: Side, vertical: bool },
    Moved(Move),
    /// `path + path`
    Join,
    Parallel,
    Perpendicular,
    Level { vertical: bool },
    Center,
    Length,
    Points,
    Area,
    Extent { vertical: bool },
    Diameter,
    Radius,
    IsClosed(bool),
    Close(bool),
    Slope,
    BoundBox,
    MakePoint,
    /// Figura z dwóch punktów.
    Make(GeoKind),
    MakeCircle,
    RegularPolygon,
    Convert(GeoKind),
    /// `x[i]`
    Part,
    /// `SET x[i] = v`: stara wartość, indeksy, nowa część.
    SetPart,
}

pub fn is_geo(t: DataType) -> bool {
    matches!(t.storage_type(), DataType::Geo(_))
}

fn is_geometric(t: Ty) -> bool {
    matches!(t, Ty::Is(t) if is_geo(t))
}

/// Operatory, w których bierze udział figura.
fn list() -> &'static [&'static Builtin] {
    static LIST: OnceLock<Vec<&'static Builtin>> = OnceLock::new();
    LIST.get_or_init(|| operators::list().iter().filter(|b| b.types.as_ref().is_some_and(|t| t.iter().any(|t| is_geo(*t)))).collect())
}

fn variants(symbol: &str, args: usize) -> impl Iterator<Item = &'static Builtin> + '_ {
    list().iter().copied().filter(move |b| b.symbol == symbol && b.args() == args)
}

/// Czy taki znak z tyloma argumentami działa na figurach?
pub fn is_symbol(symbol: &str, args: usize) -> bool {
    variants(symbol, args).next().is_some()
}

/// Czy istnieje operator `typ symbol typ`?
pub fn compares_itself(symbol: &str, ty: DataType) -> bool {
    let ty = ty.storage_type();
    variants(symbol, 2).any(|b| types_of(b) == [ty, ty])
}

/// Czy ten operator trzeba wiązać tutaj? Porównań figur nie liczy wspólna droga, bo ich `=` nie jest zwykłą równością.
pub fn handles_op(op: BinOp, l: Ty, r: Ty) -> bool {
    (is_geometric(l) || is_geometric(r)) && (op.compares() || is_symbol(op.symbol(), 2))
}

/// Co robi znak `symbol`; przy jednym argumencie `types` ma jeden typ.
fn meaning(symbol: &str, types: &[DataType]) -> Option<GeoFn> {
    use Side::*;
    let beside = |side, vertical| GeoFn::Beside { side, vertical };
    if let [_] = types {
        return Some(match symbol {
            "@@" => GeoFn::Center,
            "@-@" => GeoFn::Length,
            "#" => GeoFn::Points,
            "?-" => GeoFn::Level { vertical: false },
            "?|" => GeoFn::Level { vertical: true },
            _ => return None,
        });
    }
    Some(match symbol {
        "=" | "<>" | "<" | "<=" | ">" | ">=" => GeoFn::Compare(BinOp::of(symbol)?),
        "~=" => GeoFn::Same,
        "<->" => GeoFn::Distance,
        "##" => GeoFn::Closest,
        "?#" | "&&" => GeoFn::Meets,
        "#" => GeoFn::Meeting,
        "@>" => GeoFn::Contains,
        "<@" => GeoFn::Inside,
        "<<" => beside(Before, false),
        ">>" => beside(After, false),
        "&<" => beside(NotPast, false),
        "&>" => beside(NotAhead, false),
        "<<|" => beside(Before, true),
        "|>>" => beside(After, true),
        "&<|" => beside(NotPast, true),
        "|&>" => beside(NotAhead, true),
        "<^" => beside(Under, true),
        ">^" => beside(Over, true),
        "?||" => GeoFn::Parallel,
        "?-|" => GeoFn::Perpendicular,
        "?-" => GeoFn::Level { vertical: false },
        "?|" => GeoFn::Level { vertical: true },
        "+" if types == [DataType::Geo(GeoKind::Path); 2] => GeoFn::Join,
        "+" => GeoFn::Moved(Move::Add),
        "-" => GeoFn::Moved(Move::Sub),
        "*" => GeoFn::Moved(Move::Mul),
        "/" => GeoFn::Moved(Move::Div),
        _ => return None,
    })
}

fn types_of(b: &Builtin) -> &[DataType] {
    b.types.as_deref().unwrap_or_default()
}

/// Operator na figurach: wariant jest wybierany jak przy funkcjach, a literał bez typu przejmuje najpierw typ drugiej strony.
#[inline(never)]
pub fn bind(symbol: &str, mut args: Vec<Typed>) -> Result<Typed> {
    let mut left: Vec<&Builtin> = variants(symbol, args.len()).collect();
    let known = match args[..] {
        [(_, Ty::Is(t), _), (_, Ty::Unknown, _)] | [(_, Ty::Unknown, _), (_, Ty::Is(t), _)] => Some(t.unwrap_domain().storage_type()),
        _ => None,
    };
    match left.iter().find(|b| known.is_some_and(|t| types_of(b) == [t, t])) {
        Some(same) => left = vec![same],
        None => {
            left.retain(|b| routine::fits(types_of(b), &args));
            routine::narrow(&mut left, |b| types_of(b), &args);
        }
    }
    let shown = || match &args[..] {
        [r] => format!("{symbol} {}", r.1.name()),
        [l, r] => format!("{} {symbol} {}", l.1.name(), r.1.name()),
        _ => symbol.into(),
    };
    let chosen = match left[..] {
        [one] => one,
        [] => return Err(no_match(format!("operator does not exist: {}", shown()))),
        _ => {
            return Err(sql_err("42725", format!("operator is not unique: {}", shown()))
                .with_hint("Could not choose a best candidate operator. You might need to add explicit type casts."));
        }
    };
    let types = types_of(chosen);
    let (Some(f), Some(result)) = (meaning(symbol, types), chosen.result()) else {
        return Err(sql_err("0A000", format!("operator {symbol} is not supported")));
    };
    let mut out = Vec::with_capacity(args.len());
    for (a, &to) in args.drain(..).zip(types) {
        let (e, from, _) = coerce(a, to)?;
        out.push(if from == Ty::Is(to) || is_geometric(from) { e } else { Bound::Cast { expr: Box::new(e), to, explicit: false } });
    }
    Ok(builtin::geometric(f, out, result))
}

/// Porównanie wynikające ze składni (`IN`, `BETWEEN`, `CASE x WHEN`...), które liczy wspólna droga.
pub fn check_comparable(op: &str, a: DataType, b: DataType) -> Result<()> {
    let (x, y) = (a.storage_type(), b.storage_type());
    if x != y || !variants(op, 2).any(|o| o.types.as_deref() == Some(&[x, y][..])) {
        return Err(no_operator(op, Ty::Is(a), Ty::Is(b)));
    }
    // odcinki są równe, gdy mają te same końce, a uporządkowane według długości, więc jedna kolejność tego nie odda
    if x == DataType::Geo(GeoKind::Segment) && !matches!(op, "=" | "<>") {
        return Err(sql_err("0A000", format!("operator {op} on type lseg is not supported here"))
            .with_hint("Write the comparison with the operator, for example a >= b AND a <= c."));
    }
    Ok(())
}

/// Czy `name(x)` to rzutowanie? Tylko literał bez typu i wartość tego samego typu.
pub fn is_cast(name: &str, args: &[Typed]) -> bool {
    let Some(kind) = GeoKind::from_name(name) else { return false };
    matches!(args, [(_, Ty::Unknown, _)]) || matches!(args, [(_, Ty::Is(t), _)] if t.storage_type() == DataType::Geo(kind))
}

/// `x[i]`
pub fn subscript(value: Bound, kind: GeoKind, parts: Vec<Part>, bounds: Vec<Bound>) -> Result<Typed> {
    let Some(part) = kind.part() else {
        return Err(sql_err("42804", format!("cannot subscript type {} because it does not support subscripting", kind.name())));
    };
    if parts.iter().any(|p| matches!(p, Part::Slice { .. })) {
        return Err(sql_err("0A000", "slices of fixed-length arrays not implemented"));
    }
    let args = std::iter::once(value).chain(bounds).collect();
    Ok(builtin::geometric(GeoFn::Part, args, part))
}

/// `SET x[i] = v`; `v` ma już typ części.
pub fn assign(old: Bound, kind: GeoKind, parts: &[Part], bounds: Vec<Bound>, value: Bound) -> Result<Typed> {
    if parts.iter().any(|p| matches!(p, Part::Slice { .. })) {
        return Err(sql_err("0A000", "updates on slices of fixed-length arrays not implemented"));
    }
    let args = std::iter::once(old).chain(bounds).chain([value]).collect();
    Ok(builtin::geometric(GeoFn::SetPart, args, DataType::Geo(kind)))
}

fn bad() -> Error {
    Error::Corruption("geometric value expected".into())
}

fn figure(v: &[Value], i: usize) -> Result<&Geometry> {
    if let Some(Value::Geo(g)) = v.get(i) { Ok(g) } else { Err(bad()) }
}

fn point(v: &[Value], i: usize) -> Result<Point> {
    if let Geometry::Point(p) = figure(v, i)? { Ok(*p) } else { Err(bad()) }
}

fn number(v: &[Value], i: usize) -> Result<f64> {
    if let Some(Value::Double(d)) = v.get(i) { Ok(*d) } else { Err(bad()) }
}

/// `SET x[i] = v`: NULL po którejkolwiek stronie zostawia starą wartość, jak w PostgreSQL.
pub fn set_part(v: &[Value]) -> Result<Value> {
    let [old, index @ .., value] = v else { return Err(bad()) };
    let index: Vec<i64> = index
        .iter()
        .map(|i| i.as_i64().ok_or_else(|| sql_err("22004", "array subscript in assignment must not be null")))
        .collect::<Result<_>>()?;
    let Value::Geo(g) = old else { return Ok(Value::Null) };
    let mut g = (**g).clone();
    if !value.is_null() {
        g.set_part(&index, value)?;
    }
    Ok(g.into())
}

/// Wartości są różne od NULL (poza [`GeoFn::SetPart`], które ma własną drogę).
pub fn eval(f: GeoFn, v: &[Value]) -> Result<Value> {
    let optional = |x: Option<Geometry>| Ok(x.map_or(Value::Null, Value::from));
    let double = |x: Option<f64>| Ok(x.map_or(Value::Null, Value::Double));
    let truth = |x: bool| Ok(Value::Boolean(x));
    let a = || figure(v, 0);
    let b = || figure(v, 1);
    match f {
        GeoFn::Compare(BinOp::Eq) => truth(a()?.equal(b()?)?),
        // pole równe NaN nie jest ani równe, ani różne
        GeoFn::Compare(BinOp::Ne) if a()?.kind() == GeoKind::Circle => truth(a()?.ordered(b()?, true, false)? || a()?.ordered(b()?, false, false)?),
        GeoFn::Compare(BinOp::Ne) => truth(!a()?.equal(b()?)?),
        GeoFn::Compare(op) => truth(a()?.ordered(b()?, matches!(op, BinOp::Lt | BinOp::Le), matches!(op, BinOp::Le | BinOp::Ge))?),
        GeoFn::Same => truth(a()?.same(b()?)?),
        GeoFn::Distance => double(a()?.distance(b()?)?),
        GeoFn::Closest => optional(a()?.closest(b()?)?.map(Geometry::Point)),
        GeoFn::Meets => truth(a()?.meets(b()?)?),
        GeoFn::Meeting => optional(a()?.meeting(b()?)?),
        GeoFn::Contains => truth(a()?.contains(b()?)?),
        GeoFn::Inside => truth(b()?.contains(a()?)?),
        GeoFn::Beside { side, vertical } => truth(a()?.beside(b()?, side, vertical)?),
        GeoFn::Moved(how) => a()?.moved(point(v, 1)?, how).map(Value::from),
        GeoFn::Join => optional(geo::join_paths(a()?, b()?)?),
        GeoFn::Parallel => truth(a()?.is_parallel(b()?)?),
        GeoFn::Perpendicular => truth(a()?.is_perpendicular(b()?)?),
        GeoFn::Level { vertical } => truth(a()?.is_level(if v.len() > 1 { Some(b()?) } else { None }, vertical)?),
        GeoFn::Center => a()?.center().map(|p| Geometry::Point(p).into()),
        GeoFn::Length => a()?.length().map(Value::Double),
        GeoFn::Points => Ok(Value::Integer(a()?.points().len() as i32)),
        GeoFn::Area => double(a()?.area()?),
        GeoFn::Extent { vertical } => if let Geometry::Box(r) = a()? { r.extent(vertical).map(Value::Double) } else { Err(bad()) },
        GeoFn::Diameter | GeoFn::Radius => {
            let Geometry::Circle(c) = a()? else { return Err(bad()) };
            if f == GeoFn::Radius { Ok(Value::Double(c.radius)) } else { c.diameter().map(Value::Double) }
        }
        GeoFn::IsClosed(wanted) => if let Geometry::Path { closed, .. } = a()? { truth(*closed == wanted) } else { Err(bad()) },
        GeoFn::Close(closed) => {
            let Geometry::Path { points, .. } = a()? else { return Err(bad()) };
            Ok(Geometry::Path { closed, points: points.clone() }.into())
        }
        GeoFn::Slope => geo::point_slope(point(v, 0)?, point(v, 1)?).map(Value::Double),
        GeoFn::BoundBox => match (a()?, b()?) {
            (Geometry::Box(a), Geometry::Box(b)) => Ok(Geometry::Box(geo::around_both(*a, *b)).into()),
            _ => Err(bad()),
        },
        GeoFn::MakePoint => Ok(Geometry::Point(Point::new(number(v, 0)?, number(v, 1)?)).into()),
        GeoFn::Make(kind) => {
            let (a, b) = (point(v, 0)?, point(v, 1)?);
            match kind {
                GeoKind::Segment => Ok(Geometry::Segment([a, b]).into()),
                GeoKind::Box => Ok(Geometry::Box(Rect::new(a, b)).into()),
                GeoKind::Line => geo::line_through(a, b).map(Value::from),
                _ => Err(bad()),
            }
        }
        GeoFn::MakeCircle => Ok(Geometry::Circle(Circle { center: point(v, 0)?, radius: number(v, 1)? }).into()),
        GeoFn::RegularPolygon => match figure(v, 1)? {
            Geometry::Circle(c) => c.polygon(v[0].as_i64().unwrap_or_default()).map(Value::from),
            _ => Err(bad()),
        },
        GeoFn::Convert(to) => a()?.convert(to).map(Value::from),
        GeoFn::Part => {
            let index: Vec<i64> = v[1..].iter().filter_map(Value::as_i64).collect();
            Ok(a()?.part(&index))
        }
        GeoFn::SetPart => set_part(v),
    }
}

/// Przykłady dla testu skrajnych argumentów.
#[cfg(test)]
pub fn samples(kind: GeoKind) -> Vec<Value> {
    let texts: &[&str] = match kind {
        GeoKind::Point => &["(1,2)", "(0,0)", "(1e308,-1e308)", "(NaN,Infinity)"],
        GeoKind::Segment => &["[(1,2),(3,4)]", "[(0,0),(0,0)]", "[(-1e308,1),(1e308,1)]", "[(NaN,0),(Infinity,1)]"],
        GeoKind::Path => &["[(1,2),(3,4),(5,0)]", "((0,0))", "((-1e308,1),(1e308,1),(0,NaN))"],
        GeoKind::Box => &["(3,4),(1,2)", "(0,0),(0,0)", "(1e308,1e308),(-1e308,-1e308)", "(NaN,1),(0,Infinity)"],
        GeoKind::Polygon => &["((0,0),(4,0),(0,4))", "((1,1))", "((-1e308,1),(1e308,1),(0,NaN))"],
        GeoKind::Line => &["{1,-1,0}", "{0,1,5}", "{1e308,1e-308,Infinity}", "{NaN,1,0}"],
        GeoKind::Circle => &["<(1,2),3>", "<(0,0),0>", "<(1e308,0),1e308>", "<(0,0),NaN>"],
    };
    texts.iter().filter_map(|t| Geometry::parse(t, kind).ok()).map(Value::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Każdy operator z tabeli ma znaczenie i liczy się bez błędu wewnętrznego dla każdej pary figur.
    #[test]
    fn every_operator_is_known() {
        let values = |t: DataType| match t {
            DataType::Geo(k) => samples(k),
            DataType::Double => vec![Value::Double(2.0)],
            t => panic!("no sample for {t:?}"),
        };
        for b in list() {
            let types = b.types.as_deref().unwrap();
            let f = meaning(b.symbol, types).unwrap_or_else(|| panic!("operator {} {types:?}", b.symbol));
            for x in values(types[0]) {
                let rest = types.get(1).map_or(vec![Value::Null], |t| values(*t));
                for y in rest {
                    let v = if types.len() == 2 { vec![x.clone(), y] } else { vec![x.clone()] };
                    match eval(f, &v) {
                        Err(e) => assert_ne!(e.sqlstate(), "XX001", "{} {v:?}", b.symbol),
                        Ok(r) => assert!(r.is_null() || r.data_type() == b.result(), "{} {v:?} -> {r:?}", b.symbol),
                    }
                }
            }
        }
        assert_eq!(list().len(), 157);
    }
}
