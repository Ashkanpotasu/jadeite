//! Typy geometryczne (0.15.0, 27a): `point`, `lseg`, `path`, `box`, `polygon`, `line`, `circle`. Tekst, zapis i obliczenia na płaszczyźnie.
//!
//! Wyniki są takie jak w PostgreSQL, łącznie z tolerancją: dwie współrzędne różniące się najwyżej o [`EPSILON`] są „równe”, dlatego `=` bywa
//! prawdą dla różnych wartości, a dla `box`, `path` i `circle` porównuje tylko pole albo liczbę punktów. Z tego powodu geometrii nie da się
//! ułożyć w kolejności i nie może być kluczem.
//!
//! Zapis w wierszu, wszystkie liczby `f64` LE: `point` x y; `lseg` dwa punkty; `box` prawy górny i lewy dolny róg; `line` A B C; `circle` środek
//! i promień; `path` `[1 = zamknięta, 0 = otwarta][liczba punktów varint][punkty]`; `polygon` `[liczba punktów varint][punkty]`.

use std::cmp::Ordering;
use std::fmt;

use super::codec::{Reader, put_varint};
use super::types::{DataType, Value, compare_f64, double_text, float_overflow};
use crate::error::{Error, Result, sql_err};
use crate::interrupt;

/// Dokładność porównań.
const EPSILON: f64 = 1.0e-6;

/// Rodzaj figury, czyli typ kolumny.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GeoKind {
    Point,
    /// `lseg`
    Segment,
    Path,
    Box,
    Polygon,
    Line,
    Circle,
}

impl GeoKind {
    pub(crate) const ALL: [GeoKind; 7] = [GeoKind::Point, GeoKind::Segment, GeoKind::Path, GeoKind::Box, GeoKind::Polygon, GeoKind::Line, GeoKind::Circle];

    pub(crate) fn name(self) -> &'static str {
        self.names().0
    }

    /// Nazwa typu, typu tablicy i `udt_name` tablicy.
    pub(crate) fn names(self) -> (&'static str, &'static str, &'static str) {
        match self {
            GeoKind::Point => ("point", "point[]", "_point"),
            GeoKind::Segment => ("lseg", "lseg[]", "_lseg"),
            GeoKind::Path => ("path", "path[]", "_path"),
            GeoKind::Box => ("box", "box[]", "_box"),
            GeoKind::Polygon => ("polygon", "polygon[]", "_polygon"),
            GeoKind::Line => ("line", "line[]", "_line"),
            GeoKind::Circle => ("circle", "circle[]", "_circle"),
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<GeoKind> {
        GeoKind::ALL.into_iter().find(|k| k.name() == name)
    }

    /// Numer w katalogu (część formatu pliku).
    pub(crate) fn code(self) -> u32 {
        self as u32 + 1
    }

    pub(crate) fn from_code(code: u32) -> Option<GeoKind> {
        GeoKind::ALL.into_iter().find(|k| k.code() == code)
    }

    /// Typ tego, co daje `x[0]`; `None` = typu nie da się indeksować.
    pub(crate) fn part(self) -> Option<DataType> {
        match self {
            GeoKind::Point | GeoKind::Line => Some(DataType::Double),
            GeoKind::Segment | GeoKind::Box => Some(DataType::Geo(GeoKind::Point)),
            _ => None,
        }
    }

    /// Rzutowanie na `to`: `Some(true)` = także przy zapisie do kolumny, `Some(false)` = tylko jawne.
    pub(crate) fn cast_to(self, to: GeoKind) -> Option<bool> {
        use GeoKind::*;
        match (self, to) {
            (Point, Box) | (Path, Polygon) | (Box, Polygon) | (Polygon, Path) => Some(true),
            (Segment | Box | Polygon | Circle, Point) | (Box, Segment | Circle) | (Polygon, Box | Circle) | (Circle, Box | Polygon) => Some(false),
            _ => None,
        }
    }
}

/// A 2D point `(x, y)`.
#[derive(Debug, Clone, Copy)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl PartialEq for Point {
    fn eq(&self, other: &Point) -> bool {
        self.x.to_bits() == other.x.to_bits() && self.y.to_bits() == other.y.to_bits()
    }
}

/// An axis-aligned rectangle (`box`). `high` is the upper-right corner and `low` is the lower-left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub high: Point,
    pub low: Point,
}

/// An infinite line `Ax + By + C = 0`.
#[derive(Debug, Clone, Copy)]
pub struct Line {
    pub a: f64,
    pub b: f64,
    pub c: f64,
}

impl PartialEq for Line {
    fn eq(&self, other: &Line) -> bool {
        self.a.to_bits() == other.a.to_bits() && self.b.to_bits() == other.b.to_bits() && self.c.to_bits() == other.c.to_bits()
    }
}

/// A circle defined by its center and radius.
#[derive(Debug, Clone, Copy)]
pub struct Circle {
    pub center: Point,
    pub radius: f64,
}

impl PartialEq for Circle {
    fn eq(&self, other: &Circle) -> bool {
        self.center == other.center && self.radius.to_bits() == other.radius.to_bits()
    }
}

/// Odcinek.
pub type Segment = [Point; 2];

/// Value of one of the PostgreSQL geometric types.
#[derive(Debug, Clone)]
pub enum Geometry {
    Point(Point),
    Segment(Segment),
    Path { closed: bool, points: Vec<Point> },
    Box(Rect),
    Polygon(Vec<Point>),
    Line(Line),
    Circle(Circle),
}

/// Bit-exact equality (`NaN` equals itself).
impl PartialEq for Geometry {
    fn eq(&self, other: &Geometry) -> bool {
        let bytes = |g: &Geometry| {
            let mut out = vec![g.kind().code() as u8];
            g.encode(&mut out);
            out
        };
        bytes(self) == bytes(other)
    }
}

// ---------------------------------------------------------------- liczby

fn is_zero(a: f64) -> bool {
    a.abs() <= EPSILON
}

fn eq(a: f64, b: f64) -> bool {
    a == b || (a - b).abs() <= EPSILON
}

fn lt(a: f64, b: f64) -> bool {
    a + EPSILON < b
}

fn le(a: f64, b: f64) -> bool {
    a <= b + EPSILON
}

fn gt(a: f64, b: f64) -> bool {
    a > b + EPSILON
}

fn ge(a: f64, b: f64) -> bool {
    a + EPSILON >= b
}

/// Dokładne „mniejsze” z porządkiem `double precision`, w którym `NaN` jest największe.
fn less(a: f64, b: f64) -> bool {
    compare_f64(a, b).is_lt()
}

fn min(a: f64, b: f64) -> f64 {
    if less(a, b) { a } else { b }
}

fn max(a: f64, b: f64) -> f64 {
    if less(b, a) { a } else { b }
}

/// Wynik działania na `inputs`: nieskończoność ze skończonych liczb to przepełnienie.
fn fits(r: f64, inputs: [f64; 2]) -> Result<f64> {
    if r.is_infinite() && inputs.iter().all(|x| !x.is_infinite()) { Err(float_overflow(r)) } else { Ok(r) }
}

fn add(a: f64, b: f64) -> Result<f64> {
    fits(a + b, [a, b])
}

fn sub(a: f64, b: f64) -> Result<f64> {
    fits(a - b, [a, b])
}

fn mul(a: f64, b: f64) -> Result<f64> {
    let r = fits(a * b, [a, b])?;
    if r == 0.0 && a != 0.0 && b != 0.0 { Err(float_overflow(0.0)) } else { Ok(r) }
}

fn div(a: f64, b: f64) -> Result<f64> {
    if b == 0.0 && !a.is_nan() {
        return Err(sql_err("22012", "division by zero"));
    }
    let r = fits(a / b, [a, 0.0])?;
    if r == 0.0 && a != 0.0 && !b.is_infinite() { Err(float_overflow(0.0)) } else { Ok(r) }
}

/// `-0` jako `0`.
fn plain_zero(a: f64) -> f64 {
    if a == 0.0 { 0.0 } else { a }
}

// ---------------------------------------------------------------- punkt i prosta

impl Point {
    pub fn new(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    fn same(self, p: Point) -> bool {
        if [self.x, self.y, p.x, p.y].iter().any(|v| v.is_nan()) {
            return compare_f64(self.x, p.x).is_eq() && compare_f64(self.y, p.y).is_eq();
        }
        eq(self.x, p.x) && eq(self.y, p.y)
    }

    fn distance(self, p: Point) -> Result<f64> {
        Ok(hypot(sub(self.x, p.x)?, sub(self.y, p.y)?))
    }

    fn plus(self, p: Point) -> Result<Point> {
        Ok(Point::new(add(self.x, p.x)?, add(self.y, p.y)?))
    }

    fn minus(self, p: Point) -> Result<Point> {
        Ok(Point::new(sub(self.x, p.x)?, sub(self.y, p.y)?))
    }

    /// Mnożenie jak liczb zespolonych: skaluje i obraca wokół zera.
    fn times(self, p: Point) -> Result<Point> {
        Ok(Point::new(sub(mul(self.x, p.x)?, mul(self.y, p.y)?)?, add(mul(self.x, p.y)?, mul(self.y, p.x)?)?))
    }

    fn over(self, p: Point) -> Result<Point> {
        let d = add(mul(p.x, p.x)?, mul(p.y, p.y)?)?;
        let x = div(add(mul(self.x, p.x)?, mul(self.y, p.y)?)?, d)?;
        Ok(Point::new(x, div(sub(mul(self.y, p.x)?, mul(self.x, p.y)?)?, d)?))
    }

    /// Środek między punktami.
    fn middle(self, p: Point) -> Result<Point> {
        Ok(Point::new(div(add(self.x, p.x)?, 2.0)?, div(add(self.y, p.y)?, 2.0)?))
    }
}

/// Nachylenie prostej przez dwa punkty; pionowa = nieskończoność.
fn slope(a: Point, b: Point) -> Result<f64> {
    if eq(a.x, b.x) {
        return Ok(f64::INFINITY);
    }
    if eq(a.y, b.y) {
        return Ok(0.0);
    }
    div(sub(a.y, b.y)?, sub(a.x, b.x)?)
}

/// Długość wektora, w zwykłym zakresie liczb zaokrąglona najlepiej, jak się da. `libm::hypot` bywa obok o ostatnią cyfrę, a wersja systemowa
/// daje co innego na każdym systemie. Pierwiastek poprawiamy o błąd `x² + y² - h²`, liczony dokładnie dzięki `mul_add`.
fn hypot(x: f64, y: f64) -> f64 {
    let (x, y) = if x.abs() < y.abs() { (y.abs(), x.abs()) } else { (x.abs(), y.abs()) };
    if !(1e-140..1e140).contains(&x) || y < 1e-140 {
        return libm::hypot(x, y); // kwadrat mógłby się nie zmieścić (także 0, NaN i nieskończoność)
    }
    let square = |v: f64| {
        let s = v * v;
        (s, v.mul_add(v, -s))
    };
    let h = (x * x + y * y).sqrt();
    let ((x2, x3), (y2, y3), (h2, h3)) = (square(x), square(y), square(h));
    h + ((x2 - h2) + y2 + (x3 + y3 - h3)) / (2.0 * h)
}

/// Nachylenie prostej prostopadłej do tej przez dwa punkty.
fn normal_slope(a: Point, b: Point) -> Result<f64> {
    if eq(a.x, b.x) {
        return Ok(0.0);
    }
    if eq(a.y, b.y) {
        return Ok(f64::INFINITY);
    }
    div(sub(a.x, b.x)?, sub(b.y, a.y)?)
}

impl Line {
    /// Prosta przez punkt o danym nachyleniu.
    fn through(p: Point, slope: f64) -> Result<Line> {
        Ok(if slope.is_infinite() {
            Line { a: -1.0, b: 0.0, c: p.x }
        } else if slope == 0.0 {
            Line { a: 0.0, b: -1.0, c: p.y }
        } else {
            Line { a: slope, b: -1.0, c: plain_zero(sub(p.y, mul(slope, p.x)?)?) }
        })
    }

    fn of(s: Segment) -> Result<Line> {
        Line::through(s[0], slope(s[0], s[1])?)
    }

    fn slope(self) -> Result<f64> {
        if is_zero(self.a) {
            Ok(0.0)
        } else if is_zero(self.b) {
            Ok(f64::INFINITY)
        } else {
            div(self.a, -self.b)
        }
    }

    fn normal_slope(self) -> Result<f64> {
        if is_zero(self.a) {
            Ok(f64::INFINITY)
        } else if is_zero(self.b) {
            Ok(0.0)
        } else {
            div(self.b, self.a)
        }
    }

    /// Punkt przecięcia; `None` = równoległe.
    fn meeting(self, l: Line) -> Result<Option<Point>> {
        // liczymy z tej prostej, która nie jest pionowa
        let (p, q) = if !is_zero(self.b) {
            (self, l)
        } else if !is_zero(l.b) {
            (l, self)
        } else {
            return Ok(None);
        };
        if eq(q.a, mul(p.a, div(q.b, p.b)?)?) {
            return Ok(None);
        }
        let x = div(sub(mul(p.b, q.c)?, mul(q.b, p.c)?)?, sub(mul(p.a, q.b)?, mul(q.a, p.b)?)?)?;
        let y = div(-add(mul(p.a, x)?, p.c)?, p.b)?;
        Ok(Some(Point::new(plain_zero(x), plain_zero(y))))
    }

    fn holds(self, p: Point) -> Result<bool> {
        Ok(is_zero(add(add(mul(self.a, p.x)?, mul(self.b, p.y)?)?, self.c)?))
    }

    /// Odległość punktu i najbliższy mu punkt prostej.
    fn closest(self, p: Point) -> Result<(f64, Point)> {
        match Line::through(p, self.normal_slope()?)?.meeting(self)? {
            Some(q) => Ok((q.distance(p)?, q)),
            None => Ok((f64::NAN, p)),
        }
    }

    fn equal(self, l: Line) -> Result<bool> {
        let (p, q) = ([self.a, self.b, self.c], [l.a, l.b, l.c]);
        if p.iter().chain(&q).any(|v| v.is_nan()) {
            return Ok(p.iter().zip(q).all(|(x, y)| compare_f64(*x, y).is_eq()));
        }
        let ratio = match (0..3).find(|&i| !is_zero(q[i])) {
            Some(i) => div(p[i], q[i])?,
            None => 1.0,
        };
        for (x, y) in p.into_iter().zip(q) {
            if !eq(x, mul(ratio, y)?) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn distance(self, l: Line) -> Result<f64> {
        if self.meeting(l)?.is_some() {
            return Ok(0.0);
        }
        let usable = |v: f64| !is_zero(v) && !v.is_nan();
        let ratio = if usable(self.a) && usable(l.a) {
            div(self.a, l.a)?
        } else if usable(self.b) && usable(l.b) {
            div(self.b, l.b)?
        } else {
            1.0
        };
        div(sub(self.c, mul(ratio, l.c)?)?.abs(), hypot(self.a, self.b))
    }

    fn is_perpendicular(self, l: Line) -> Result<bool> {
        for (zero, other) in [(self.a, l.b), (l.a, self.b), (self.b, l.a), (l.b, self.a)] {
            if is_zero(zero) {
                return Ok(is_zero(other));
            }
        }
        Ok(eq(div(mul(self.a, l.a)?, mul(self.b, l.b)?)?, -1.0))
    }
}

// ---------------------------------------------------------------- odcinek

fn segment_length(s: Segment) -> Result<f64> {
    s[0].distance(s[1])
}

fn segment_holds(s: Segment, p: Point) -> Result<bool> {
    Ok(eq(p.distance(s[0])? + p.distance(s[1])?, segment_length(s)?))
}

/// Punkt wspólny odcinka i prostej.
fn segment_meets_line(s: Segment, l: Line) -> Result<Option<Point>> {
    let Some(p) = Line::of(s)?.meeting(l)? else { return Ok(None) };
    if !segment_holds(s, p)? {
        return Ok(None);
    }
    // koniec odcinka oddajemy dokładnie, bez błędu zaokrąglenia
    Ok(Some(s.into_iter().find(|end| end.same(p)).unwrap_or(p)))
}

fn segments_meet(s: Segment, t: Segment) -> Result<Option<Point>> {
    match segment_meets_line(s, Line::of(t)?)? {
        Some(p) if segment_holds(t, p)? => Ok(Some(p)),
        _ => Ok(None),
    }
}

/// Odległość odcinka od prostej i najbliższy jej punkt odcinka.
fn segment_to_line(s: Segment, l: Line) -> Result<(f64, Point)> {
    if let Some(p) = segment_meets_line(s, l)? {
        return Ok((0.0, p));
    }
    let (a, b) = (l.closest(s[0])?.0, l.closest(s[1])?.0);
    Ok(if a < b { (a, s[0]) } else { (b, s[1]) })
}

fn segment_to_point(s: Segment, p: Point) -> Result<(f64, Point)> {
    let q = segment_to_line(s, Line::through(p, normal_slope(s[0], s[1])?)?)?.1;
    Ok((q.distance(p)?, q))
}

/// Odległość odcinków i punkt pierwszego z nich najbliższy drugiemu.
fn segment_to_segment(s: Segment, to: Segment) -> Result<(f64, Point)> {
    if let Some(p) = segments_meet(s, to)? {
        return Ok((0.0, p));
    }
    let found = [
        segment_to_point(s, to[0])?,
        segment_to_point(s, to[1])?,
        (segment_to_point(to, s[0])?.0, s[0]),
        (segment_to_point(to, s[1])?.0, s[1]),
    ];
    Ok(nearest(found))
}

/// Pierwszy z najbliższych.
fn nearest(found: [(f64, Point); 4]) -> (f64, Point) {
    let [first, rest @ ..] = found;
    rest.into_iter().fold(first, |best, next| if less(next.0, best.0) { next } else { best })
}

// ---------------------------------------------------------------- prostokąt

impl Rect {
    /// Builds a rectangle from any two opposite corners.
    pub fn new(a: Point, b: Point) -> Rect {
        let order = |a: f64, b: f64| if less(b, a) { (a, b) } else { (b, a) };
        let ((right, left), (top, bottom)) = (order(a.x, b.x), order(a.y, b.y));
        Rect { high: Point::new(right, top), low: Point::new(left, bottom) }
    }

    /// Najmniejszy prostokąt, w którym są wszystkie punkty.
    fn around(points: &[Point]) -> Rect {
        let first = points.first().copied().unwrap_or(Point::new(0.0, 0.0));
        points.iter().fold(Rect { high: first, low: first }, |r, p| Rect {
            high: Point::new(max(p.x, r.high.x), max(p.y, r.high.y)),
            low: Point::new(min(p.x, r.low.x), min(p.y, r.low.y)),
        })
    }

    fn width(self) -> Result<f64> {
        sub(self.high.x, self.low.x)
    }

    fn height(self) -> Result<f64> {
        sub(self.high.y, self.low.y)
    }

    fn area(self) -> Result<f64> {
        mul(self.width()?, self.height()?)
    }

    fn center(self) -> Result<Point> {
        self.high.middle(self.low)
    }

    fn overlaps(self, r: Rect) -> bool {
        le(self.low.x, r.high.x) && le(r.low.x, self.high.x) && le(self.low.y, r.high.y) && le(r.low.y, self.high.y)
    }

    fn holds_rect(self, r: Rect) -> bool {
        ge(self.high.x, r.high.x) && le(self.low.x, r.low.x) && ge(self.high.y, r.high.y) && le(self.low.y, r.low.y)
    }

    fn holds(self, p: Point) -> bool {
        self.high.x >= p.x && self.low.x <= p.x && self.high.y >= p.y && self.low.y <= p.y
    }

    /// Boki: lewy, górny, dolny i prawy.
    fn sides(self) -> [Segment; 4] {
        let (left_top, right_bottom) = (Point::new(self.low.x, self.high.y), Point::new(self.high.x, self.low.y));
        [[self.low, left_top], [self.high, left_top], [self.low, right_bottom], [self.high, right_bottom]]
    }

    fn closest(self, p: Point) -> Result<(f64, Point)> {
        if self.holds(p) {
            return Ok((0.0, p));
        }
        let [a, b, c, d] = self.sides();
        Ok(nearest([segment_to_point(a, p)?, segment_to_point(b, p)?, segment_to_point(c, p)?, segment_to_point(d, p)?]))
    }

    fn meets_segment(self, s: Segment) -> Result<bool> {
        if !Rect::around(&s).overlaps(self) {
            return Ok(false);
        }
        if self.holds(s[0]) || self.holds(s[1]) {
            return Ok(true);
        }
        for side in self.sides() {
            if segments_meet(side, s)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Odległość od odcinka i najbliższy mu punkt prostokąta.
    fn closest_to_segment(self, s: Segment) -> Result<(f64, Point)> {
        if self.meets_segment(s)? {
            return Ok((0.0, segment_to_point(s, self.center()?)?.1));
        }
        let [a, b, c, d] = self.sides();
        Ok(nearest([segment_to_segment(a, s)?, segment_to_segment(b, s)?, segment_to_segment(c, s)?, segment_to_segment(d, s)?]))
    }

    fn segment_distance(self, s: Segment) -> Result<f64> {
        if self.meets_segment(s)? { Ok(0.0) } else { Ok(self.closest_to_segment(s)?.0) }
    }

    fn corners(self) -> Vec<Point> {
        vec![self.low, Point::new(self.low.x, self.high.y), self.high, Point::new(self.high.x, self.low.y)]
    }
}

// ---------------------------------------------------------------- łamana i wielokąt

/// Odcinki łamanej; w zamkniętej pierwszy łączy ostatni punkt z pierwszym.
fn edges(points: &[Point], closed: bool) -> impl Iterator<Item = Segment> + '_ {
    let last = points.last().filter(|_| closed).copied();
    let first = last.zip(points.first().copied()).map(|(a, b)| [a, b]);
    first.into_iter().chain(points.windows(2).map(|w| [w[0], w[1]]))
}

fn path_length(points: &[Point], closed: bool) -> Result<f64> {
    edges(points, closed).try_fold(0.0, |sum, e| add(sum, segment_length(e)?))
}

fn paths_meet((p, p_closed): (&[Point], bool), (q, q_closed): (&[Point], bool)) -> Result<bool> {
    if !Rect::around(p).overlaps(Rect::around(q)) {
        return Ok(false);
    }
    for a in edges(p, p_closed) {
        interrupt::check()?;
        for b in edges(q, q_closed) {
            if segments_meet(a, b)?.is_some() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Najmniejsza odległość odcinków; `None` = któraś łamana ich nie ma.
fn paths_distance((p, p_closed): (&[Point], bool), (q, q_closed): (&[Point], bool)) -> Result<Option<f64>> {
    let mut best: Option<f64> = None;
    for a in edges(p, p_closed) {
        interrupt::check()?;
        for b in edges(q, q_closed) {
            let d = segment_to_segment(a, b)?.0;
            if best.is_none_or(|b| less(d, b)) {
                best = Some(d);
            }
        }
    }
    Ok(best)
}

/// Odległość punktu od najbliższego odcinka; 0, gdy łamana ich nie ma.
fn path_to_point(points: &[Point], closed: bool, p: Point) -> Result<f64> {
    let mut best: Option<f64> = None;
    for e in edges(points, closed) {
        let d = segment_to_point(e, p)?.0;
        if best.is_none_or(|b| less(d, b)) {
            best = Some(d);
        }
    }
    Ok(best.unwrap_or(0.0))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Crossing {
    /// Punkt leży na boku.
    On,
    /// Ile razy bok przecina półprostą od punktu w prawo, ze znakiem kierunku; dotknięcie końcem to połowa.
    Halves(i32),
}

/// Bok od `a` do `b` wobec punktu (0,0).
fn crossing(a: Point, b: Point) -> Result<Crossing> {
    use Crossing::{Halves, On};
    let sign = |up: bool| if up { 1 } else { -1 };
    if is_zero(b.y) {
        // koniec boku na osi x
        return Ok(if is_zero(b.x) {
            On
        } else if gt(b.x, 0.0) {
            match is_zero(a.y) {
                true if gt(a.x, 0.0) => Halves(0),
                true => On,
                false => Halves(sign(lt(a.y, 0.0))),
            }
        } else if is_zero(a.y) && !lt(a.x, 0.0) {
            On
        } else {
            Halves(0)
        });
    }
    let up = gt(b.y, 0.0);
    if is_zero(a.y) {
        return Ok(Halves(if lt(a.x, 0.0) { 0 } else { sign(up) }));
    }
    if (!up && lt(a.y, 0.0)) || (up && gt(a.y, 0.0)) {
        return Ok(Halves(0));
    }
    // bok przecina oś x: czy na prawo od punktu?
    if ge(b.x, 0.0) && gt(a.x, 0.0) {
        return Ok(Halves(2 * sign(up)));
    }
    if lt(b.x, 0.0) && le(a.x, 0.0) {
        return Ok(Halves(0));
    }
    let side = sub(mul(sub(b.x, a.x)?, b.y)?, mul(sub(b.y, a.y)?, b.x)?)?;
    Ok(if is_zero(side) {
        On
    } else if (!up && lt(side, 0.0)) || (up && gt(side, 0.0)) {
        Halves(0)
    } else {
        Halves(2 * sign(up))
    })
}

/// Czy punkt leży w wielokącie albo na jego boku?
fn polygon_holds(points: &[Point], p: Point) -> Result<bool> {
    let Some(first) = points.first() else { return Ok(false) };
    let first = first.minus(p)?;
    let (mut before, mut total) = (first, 0i64);
    for next in points[1..].iter().map(|q| q.minus(p)).chain([Ok(first)]) {
        let next = next?;
        match crossing(before, next)? {
            Crossing::On => return Ok(true),
            Crossing::Halves(n) => total += i64::from(n),
        }
        before = next;
    }
    Ok(total != 0)
}

fn polygons_overlap(p: &[Point], q: &[Point]) -> Result<bool> {
    if !Rect::around(p).overlaps(Rect::around(q)) {
        return Ok(false);
    }
    Ok(paths_meet((p, true), (q, true))? || polygon_holds(q, p[0])? || polygon_holds(p, q[0])?)
}

fn polygon_to_point(points: &[Point], p: Point) -> Result<f64> {
    if polygon_holds(points, p)? { Ok(0.0) } else { path_to_point(points, true, p) }
}

/// Część boku sprawdzana przez [`segment_inside`] wobec boków wielokąta od numeru `next`.
struct Piece {
    s: Segment,
    next: usize,
    /// Druga połowa rozciętego odcinka, do sprawdzenia po pierwszej.
    rest: Option<Segment>,
    crossed: bool,
}

/// Czy cały odcinek leży w wielokącie? Odcinek przecięty bokiem jest dzielony, a jego części sprawdzamy wobec następnych boków. Zamiast rekurencji
/// jest własny stos, bo jej głębokość zależałaby od danych.
fn segment_inside(polygon: &[Point], s: Segment) -> Result<bool> {
    let piece = |s, next| Piece { s, next, rest: None, crossed: false };
    let mut stack = vec![piece(s, 0)];
    while let Some(top) = stack.last_mut() {
        if let Some(s) = top.rest.take() {
            let next = top.next;
            stack.push(piece(s, next));
            continue;
        }
        interrupt::check()?;
        let i = top.next;
        if i == polygon.len() {
            // żaden bok go nie przeciął, więc cały leży tam, gdzie jego środek
            if !top.crossed && !polygon_holds(polygon, top.s[0].middle(top.s[1])?)? {
                return Ok(false);
            }
            stack.pop();
            continue;
        }
        top.next += 1;
        let [a, b] = top.s;
        let side = [polygon[if i == 0 { polygon.len() - 1 } else { i - 1 }], polygon[i]];
        let part = match (segment_holds(side, a)?, segment_holds(side, b)?) {
            (true, true) => {
                stack.pop();
                continue;
            }
            (true, false) => beyond(a, b, side)?,
            (false, true) => beyond(b, a, side)?,
            (false, false) => match segments_meet([a, b], side)? {
                Some(p) => {
                    top.crossed = true;
                    top.rest = Some([b, p]);
                    Some([a, p])
                }
                None => None,
            },
        };
        if let Some(s) = part {
            stack.push(piece(s, i + 1));
        }
    }
    Ok(true)
}

/// Odcinek `a`–`b` zaczyna się na boku `side`. Gdy leży na nim także jakiś koniec boku, reszta odcinka za tym końcem.
fn beyond(a: Point, b: Point, side: Segment) -> Result<Option<Segment>> {
    let ends: &[Point] = if a.same(side[0]) {
        &side[1..]
    } else if a.same(side[1]) {
        &side[..1]
    } else {
        &side
    };
    for &end in ends {
        if segment_holds([a, b], end)? {
            return Ok(Some([b, end]));
        }
    }
    Ok(None)
}

fn polygon_holds_polygon(p: &[Point], q: &[Point]) -> Result<bool> {
    if !Rect::around(p).holds_rect(Rect::around(q)) {
        return Ok(false);
    }
    for side in edges(q, true) {
        if !segment_inside(p, side)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Czy to te same wierzchołki w tej samej kolejności, od dowolnego miejsca i w dowolną stronę?
fn same_corners(p: &[Point], q: &[Point]) -> Result<bool> {
    let n = p.len();
    if n != q.len() {
        return Ok(false);
    }
    for start in (0..n).filter(|&i| q[i].same(p[0])) {
        interrupt::check()?;
        let forward = (1..n).all(|k| q[(start + k) % n].same(p[k]));
        if forward || (1..n).all(|k| q[(start + n - k) % n].same(p[k])) {
            return Ok(true);
        }
    }
    Ok(false)
}

// ---------------------------------------------------------------- koło

impl Circle {
    pub(crate) fn diameter(self) -> Result<f64> {
        mul(self.radius, 2.0)
    }

    fn area(self) -> Result<f64> {
        mul(mul(self.radius, self.radius)?, std::f64::consts::PI)
    }

    fn holds(self, p: Point) -> Result<bool> {
        Ok(self.center.distance(p)? <= self.radius)
    }

    /// Odległość od czegoś, co od środka dzieli `d`.
    fn beyond(self, d: f64) -> Result<f64> {
        let d = sub(d, self.radius)?;
        Ok(if d < 0.0 { 0.0 } else { d })
    }

    /// Środek i średnia odległość wierzchołków od niego.
    fn around(points: &[Point]) -> Result<Circle> {
        let n = points.len() as f64;
        let sum = points.iter().try_fold(Point::new(0.0, 0.0), |sum, p| sum.plus(*p))?;
        let center = Point::new(div(sum.x, n)?, div(sum.y, n)?);
        let total = points.iter().try_fold(0.0, |sum, p| add(sum, p.distance(center)?))?;
        Ok(Circle { center, radius: div(total, n)? })
    }

    /// Prostokąt wpisany.
    fn inner_rect(self) -> Result<Rect> {
        let d = div(self.radius, std::f64::consts::SQRT_2)?;
        let (c, by) = (self.center, Point::new(d, d));
        Ok(Rect { high: c.plus(by)?, low: c.minus(by)? })
    }

    /// Wielokąt foremny o `n` wierzchołkach.
    pub(crate) fn polygon(self, n: i64) -> Result<Geometry> {
        if is_zero(self.radius) {
            return Err(sql_err("0A000", "cannot convert circle with radius zero to polygon"));
        }
        if n < 2 {
            return Err(sql_err("22023", "must request at least 2 points"));
        }
        if n >= MAX_POINTS {
            return Err(sql_err("54000", "too many points requested"));
        }
        let step = 2.0 * std::f64::consts::PI / n as f64;
        let mut points = Vec::with_capacity(n as usize);
        for i in 0..n {
            if i % 1024 == 0 {
                interrupt::check()?;
            }
            let angle = step * i as f64;
            let x = sub(self.center.x, mul(self.radius, libm::cos(angle))?)?;
            points.push(Point::new(x, add(self.center.y, mul(self.radius, libm::sin(angle))?)?));
        }
        Ok(Geometry::Polygon(points))
    }
}

/// Tylu punktów wartość już nie pomieści (1 GiB).
const MAX_POINTS: i64 = 1 << 26;

// ---------------------------------------------------------------- działania na wartościach

/// Położenie wobec siebie w poziomie albo w pionie; w pionie „lewo” to dół.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Side {
    /// `<<`, `<<|`
    Before,
    /// `>>`, `|>>`
    After,
    /// `&<`, `&<|`: nie wystaje za koniec drugiej figury.
    NotPast,
    /// `&>`, `|&>`: nie wystaje przed jej początek.
    NotAhead,
    /// `<^`: `box` może dotykać, `point` musi leżeć niżej.
    Under,
    /// `>^`
    Over,
}

/// Figur o takich typach ta funkcja nie zna; wiązanie do tego nie dopuszcza.
fn unknown() -> Error {
    Error::Corruption("geometric operator on other values".into())
}

impl Geometry {
    pub fn kind(&self) -> GeoKind {
        match self {
            Geometry::Point(_) => GeoKind::Point,
            Geometry::Segment(_) => GeoKind::Segment,
            Geometry::Path { .. } => GeoKind::Path,
            Geometry::Box(_) => GeoKind::Box,
            Geometry::Polygon(_) => GeoKind::Polygon,
            Geometry::Line(_) => GeoKind::Line,
            Geometry::Circle(_) => GeoKind::Circle,
        }
    }

    pub(crate) fn convert(&self, to: GeoKind) -> Result<Geometry> {
        use Geometry as G;
        Ok(match (self, to) {
            _ if self.kind() == to => self.clone(),
            (_, GeoKind::Point) => G::Point(self.center()?),
            (G::Point(p), GeoKind::Box) => G::Box(Rect { high: *p, low: *p }),
            (G::Path { closed: true, points }, GeoKind::Polygon) => G::Polygon(points.clone()),
            (G::Path { .. }, GeoKind::Polygon) => return Err(sql_err("22023", "open path cannot be converted to polygon")),
            (G::Box(r), GeoKind::Segment) => G::Segment([r.high, r.low]),
            (G::Box(r), GeoKind::Polygon) => G::Polygon(r.corners()),
            (G::Box(r), GeoKind::Circle) => {
                let center = r.center()?;
                G::Circle(Circle { center, radius: center.distance(r.high)? })
            }
            (G::Polygon(points), GeoKind::Path) => G::Path { closed: true, points: points.clone() },
            (G::Polygon(points), GeoKind::Box) => G::Box(Rect::around(points)),
            (G::Polygon(points), GeoKind::Circle) => G::Circle(Circle::around(points)?),
            (G::Circle(c), GeoKind::Box) => G::Box(c.inner_rect()?),
            (G::Circle(c), GeoKind::Polygon) => c.polygon(12)?,
            _ => return Err(unknown()),
        })
    }

    /// `@@ x`, `point(x)`, `center(x)`
    pub(crate) fn center(&self) -> Result<Point> {
        match self {
            Geometry::Point(p) => Ok(*p),
            Geometry::Segment([a, b]) => a.middle(*b),
            Geometry::Box(r) => r.center(),
            Geometry::Polygon(points) => Ok(Circle::around(points)?.center),
            Geometry::Circle(c) => Ok(c.center),
            _ => Err(unknown()),
        }
    }

    /// `=` tam, gdzie PostgreSQL go ma.
    pub(crate) fn equal(&self, other: &Geometry) -> Result<bool> {
        use Geometry as G;
        match (self, other) {
            (G::Segment(a), G::Segment(b)) => Ok(a[0].same(b[0]) && a[1].same(b[1])),
            (G::Line(a), G::Line(b)) => a.equal(*b),
            // `point` ma tylko `<>`
            (G::Point(a), G::Point(b)) => Ok(a.same(*b)),
            _ => self.measures(other).map(|(a, b)| eq(a, b)),
        }
    }

    /// To, co porównują `<` i `>`: pole, długość albo liczba punktów.
    fn measures(&self, other: &Geometry) -> Result<(f64, f64)> {
        use Geometry as G;
        Ok(match (self, other) {
            (G::Box(a), G::Box(b)) => (a.area()?, b.area()?),
            (G::Circle(a), G::Circle(b)) => (a.area()?, b.area()?),
            (G::Segment(a), G::Segment(b)) => (segment_length(*a)?, segment_length(*b)?),
            (G::Path { points: a, .. }, G::Path { points: b, .. }) => (a.len() as f64, b.len() as f64),
            _ => return Err(unknown()),
        })
    }

    /// `<` (`before`) albo `>`, z `or_equal` także `<=` i `>=`.
    pub(crate) fn ordered(&self, other: &Geometry, before: bool, or_equal: bool) -> Result<bool> {
        let (a, b) = self.measures(other)?;
        Ok(match (before, or_equal) {
            (true, false) => lt(a, b),
            (true, true) => le(a, b),
            (false, false) => gt(a, b),
            (false, true) => ge(a, b),
        })
    }

    /// Porównanie w miejscach, w których operator wynika ze składni (`IN`, `BETWEEN`, `CASE`). Równe wtedy, gdy prawdą jest `=`.
    pub(crate) fn compare(&self, other: &Geometry) -> Ordering {
        if self.equal(other).unwrap_or(false) {
            return Ordering::Equal;
        }
        match self.measures(other) {
            Ok((a, b)) if less(b, a) => Ordering::Greater,
            _ => Ordering::Less,
        }
    }

    /// `~=`
    pub(crate) fn same(&self, other: &Geometry) -> Result<bool> {
        use Geometry as G;
        match (self, other) {
            (G::Point(a), G::Point(b)) => Ok(a.same(*b)),
            (G::Box(a), G::Box(b)) => Ok(a.high.same(b.high) && a.low.same(b.low)),
            (G::Polygon(a), G::Polygon(b)) => same_corners(a, b),
            (G::Circle(a), G::Circle(b)) => {
                Ok((a.radius.is_nan() && b.radius.is_nan() || eq(a.radius, b.radius)) && a.center.same(b.center))
            }
            _ => Err(unknown()),
        }
    }

    /// `<->`; `None` = NULL.
    pub(crate) fn distance(&self, other: &Geometry) -> Result<Option<f64>> {
        use Geometry as G;
        Ok(Some(match (self, other) {
            (G::Point(a), G::Point(b)) => a.distance(*b)?,
            (G::Point(p), G::Line(l)) | (G::Line(l), G::Point(p)) => l.closest(*p)?.0,
            (G::Point(p), G::Segment(s)) | (G::Segment(s), G::Point(p)) => segment_to_point(*s, *p)?.0,
            (G::Point(p), G::Box(r)) | (G::Box(r), G::Point(p)) => r.closest(*p)?.0,
            (G::Point(p), G::Path { closed, points }) | (G::Path { closed, points }, G::Point(p)) => path_to_point(points, *closed, *p)?,
            (G::Point(p), G::Polygon(points)) | (G::Polygon(points), G::Point(p)) => polygon_to_point(points, *p)?,
            (G::Point(p), G::Circle(c)) | (G::Circle(c), G::Point(p)) => c.beyond(p.distance(c.center)?)?,
            (G::Segment(s), G::Line(l)) | (G::Line(l), G::Segment(s)) => segment_to_line(*s, *l)?.0,
            (G::Segment(s), G::Box(r)) | (G::Box(r), G::Segment(s)) => r.segment_distance(*s)?,
            (G::Segment(a), G::Segment(b)) => segment_to_segment(*a, *b)?.0,
            (G::Line(a), G::Line(b)) => a.distance(*b)?,
            (G::Box(a), G::Box(b)) => a.center()?.distance(b.center()?)?,
            (G::Path { closed: a, points: p }, G::Path { closed: b, points: q }) => return paths_distance((p, *a), (q, *b)),
            (G::Polygon(p), G::Polygon(q)) => {
                if polygons_overlap(p, q)? {
                    0.0
                } else {
                    return paths_distance((p, true), (q, true));
                }
            }
            (G::Circle(a), G::Circle(b)) => {
                let d = sub(a.center.distance(b.center)?, add(a.radius, b.radius)?)?;
                if d < 0.0 { 0.0 } else { d }
            }
            (G::Circle(c), G::Polygon(points)) | (G::Polygon(points), G::Circle(c)) => c.beyond(polygon_to_point(points, c.center)?)?,
            _ => return Err(unknown()),
        }))
    }

    /// `a ## b`: punkt `b` najbliższy `a`; `None` = NULL.
    pub(crate) fn closest(&self, other: &Geometry) -> Result<Option<Point>> {
        use Geometry as G;
        let (d, p) = match (self, other) {
            (G::Point(p), G::Line(l)) => l.closest(*p)?,
            (G::Point(p), G::Segment(s)) => segment_to_point(*s, *p)?,
            (G::Point(p), G::Box(r)) => r.closest(*p)?,
            (G::Segment(s), G::Box(r)) => r.closest_to_segment(*s)?,
            // przy równoległych nie ma jednego najbliższego punktu
            (G::Line(l), G::Segment(s)) if slope(s[0], s[1])? == l.slope()? => return Ok(None),
            (G::Line(l), G::Segment(s)) => segment_to_line(*s, *l)?,
            (G::Segment(a), G::Segment(b)) if slope(a[0], a[1])? == slope(b[0], b[1])? => return Ok(None),
            (G::Segment(a), G::Segment(b)) => segment_to_segment(*b, *a)?,
            _ => return Err(unknown()),
        };
        Ok((!d.is_nan()).then_some(p))
    }

    /// `?#`, a dla `box` także `&&`: czy mają punkt wspólny.
    pub(crate) fn meets(&self, other: &Geometry) -> Result<bool> {
        use Geometry as G;
        match (self, other) {
            (G::Path { closed: a, points: p }, G::Path { closed: b, points: q }) => paths_meet((p, *a), (q, *b)),
            (G::Box(a), G::Box(b)) => Ok(a.overlaps(*b)),
            (G::Polygon(p), G::Polygon(q)) => polygons_overlap(p, q),
            (G::Circle(a), G::Circle(b)) => Ok(le(a.center.distance(b.center)?, add(a.radius, b.radius)?)),
            (G::Segment(a), G::Segment(b)) => Ok(segments_meet(*a, *b)?.is_some()),
            (G::Segment(s), G::Line(l)) => Ok(segment_meets_line(*s, *l)?.is_some()),
            (G::Segment(s), G::Box(r)) => r.meets_segment(*s),
            (G::Line(l), G::Box(r)) => {
                for side in r.sides() {
                    if segment_meets_line(side, *l)?.is_some() {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            (G::Line(a), G::Line(b)) => Ok(a.meeting(*b)?.is_some()),
            _ => Err(unknown()),
        }
    }

    /// `a # b`: część wspólna; `None` = NULL.
    pub(crate) fn meeting(&self, other: &Geometry) -> Result<Option<Geometry>> {
        use Geometry as G;
        Ok(match (self, other) {
            (G::Box(a), G::Box(b)) => a.overlaps(*b).then(|| {
                let high = Point::new(min(a.high.x, b.high.x), min(a.high.y, b.high.y));
                G::Box(Rect { high, low: Point::new(max(a.low.x, b.low.x), max(a.low.y, b.low.y)) })
            }),
            (G::Segment(a), G::Segment(b)) => segments_meet(*a, *b)?.map(G::Point),
            (G::Line(a), G::Line(b)) => a.meeting(*b)?.map(G::Point),
            _ => return Err(unknown()),
        })
    }

    /// `a @> b`
    pub(crate) fn contains(&self, other: &Geometry) -> Result<bool> {
        use Geometry as G;
        match (self, other) {
            (G::Box(a), G::Box(b)) => Ok(a.holds_rect(*b)),
            (G::Box(r), G::Point(p)) => Ok(r.holds(*p)),
            (G::Box(r), G::Segment(s)) => Ok(r.holds(s[0]) && r.holds(s[1])),
            (G::Polygon(a), G::Polygon(b)) => polygon_holds_polygon(a, b),
            (G::Polygon(points) | G::Path { closed: true, points }, G::Point(p)) => polygon_holds(points, *p),
            (G::Path { closed: false, points }, G::Point(p)) => {
                for e in edges(points, false) {
                    if segment_holds(e, *p)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            (G::Circle(a), G::Circle(b)) => Ok(le(a.center.distance(b.center)?, sub(a.radius, b.radius)?)),
            (G::Circle(c), G::Point(p)) => c.holds(*p),
            (G::Line(l), G::Point(p)) => l.holds(*p),
            (G::Line(l), G::Segment(s)) => Ok(l.holds(s[0])? && l.holds(s[1])?),
            (G::Segment(s), G::Point(p)) => segment_holds(*s, *p),
            _ => Err(unknown()),
        }
    }

    /// Położenie obok siebie albo (`vertical`) nad sobą.
    pub(crate) fn beside(&self, other: &Geometry, side: Side, vertical: bool) -> Result<bool> {
        use Geometry as G;
        // początek i koniec figury na wybranej osi
        let span = |r: Rect| if vertical { (r.low.y, r.high.y) } else { (r.low.x, r.high.x) };
        let round = |c: Circle| {
            let at = if vertical { c.center.y } else { c.center.x };
            Ok::<_, Error>((sub(at, c.radius)?, add(at, c.radius)?))
        };
        let (a, b) = match (self, other) {
            (G::Polygon(p), G::Polygon(q)) => {
                // tu PostgreSQL porównuje bez tolerancji
                let (a, b) = (span(Rect::around(p)), span(Rect::around(q)));
                return Ok(match side {
                    Side::Before | Side::Under => a.1 < b.0,
                    Side::After | Side::Over => a.0 > b.1,
                    Side::NotPast => a.1 <= b.1,
                    Side::NotAhead => a.0 >= b.0,
                });
            }
            (G::Box(a), G::Box(b)) => (span(*a), span(*b)),
            (G::Circle(a), G::Circle(b)) => (round(*a)?, round(*b)?),
            (G::Point(a), G::Point(b)) => (span(Rect { high: *a, low: *a }), span(Rect { high: *b, low: *b })),
            _ => return Err(unknown()),
        };
        let may_touch = matches!(self, G::Box(_));
        Ok(match side {
            Side::Under if may_touch => le(a.1, b.0),
            Side::Over if may_touch => ge(a.0, b.1),
            Side::Before | Side::Under => lt(a.1, b.0),
            Side::After | Side::Over => gt(a.0, b.1),
            Side::NotPast => le(a.1, b.1),
            Side::NotAhead => ge(a.0, b.0),
        })
    }

    /// `?||`
    pub(crate) fn is_parallel(&self, other: &Geometry) -> Result<bool> {
        match (self, other) {
            (Geometry::Segment(a), Geometry::Segment(b)) => Ok(eq(slope(a[0], a[1])?, slope(b[0], b[1])?)),
            (Geometry::Line(a), Geometry::Line(b)) => Ok(a.meeting(*b)?.is_none()),
            _ => Err(unknown()),
        }
    }

    /// `?-|`
    pub(crate) fn is_perpendicular(&self, other: &Geometry) -> Result<bool> {
        match (self, other) {
            (Geometry::Segment(a), Geometry::Segment(b)) => Ok(eq(slope(a[0], a[1])?, normal_slope(b[0], b[1])?)),
            (Geometry::Line(a), Geometry::Line(b)) => a.is_perpendicular(*b),
            _ => Err(unknown()),
        }
    }

    /// `?- x` i `x ?- y`; `vertical` = `?|`.
    pub(crate) fn is_level(&self, other: Option<&Geometry>, vertical: bool) -> Result<bool> {
        let level = |a: Point, b: Point| if vertical { eq(a.x, b.x) } else { eq(a.y, b.y) };
        match (self, other) {
            (Geometry::Point(a), Some(Geometry::Point(b))) => Ok(level(*a, *b)),
            (Geometry::Segment([a, b]), None) => Ok(level(*a, *b)),
            (Geometry::Line(l), None) => Ok(is_zero(if vertical { l.b } else { l.a })),
            _ => Err(unknown()),
        }
    }

    /// `+`, `-`, `*` i `/` z punktem: przesunięcie albo skalowanie z obrotem.
    pub(crate) fn moved(&self, p: Point, how: Move) -> Result<Geometry> {
        use Geometry as G;
        let go = |q: Point| match how {
            Move::Add => q.plus(p),
            Move::Sub => q.minus(p),
            Move::Mul => q.times(p),
            Move::Div => q.over(p),
        };
        Ok(match self {
            G::Point(q) => G::Point(go(*q)?),
            G::Path { closed, points } => G::Path { closed: *closed, points: points.iter().map(|q| go(*q)).collect::<Result<_>>()? },
            G::Box(r) => {
                let (high, low) = (go(r.high)?, go(r.low)?);
                // po obrocie rogi mogły zamienić się miejscami
                G::Box(if matches!(how, Move::Mul | Move::Div) { Rect::new(high, low) } else { Rect { high, low } })
            }
            G::Circle(c) => {
                let center = go(c.center)?;
                let scale = hypot(p.x, p.y);
                let radius = match how {
                    Move::Mul => mul(c.radius, scale)?,
                    Move::Div => div(c.radius, scale)?,
                    _ => c.radius,
                };
                G::Circle(Circle { center, radius })
            }
            _ => return Err(unknown()),
        })
    }

    /// `@-@ x`, `length(x)`
    pub(crate) fn length(&self) -> Result<f64> {
        match self {
            Geometry::Segment(s) => segment_length(*s),
            Geometry::Path { closed, points } => path_length(points, *closed),
            _ => Err(unknown()),
        }
    }

    /// `area(x)`; `None` = NULL (otwarta łamana).
    pub(crate) fn area(&self) -> Result<Option<f64>> {
        match self {
            Geometry::Box(r) => r.area().map(Some),
            Geometry::Circle(c) => c.area().map(Some),
            Geometry::Path { closed: false, .. } => Ok(None),
            Geometry::Path { closed: true, points } => {
                let mut area = 0.0;
                for (i, a) in points.iter().enumerate() {
                    let b = points[(i + 1) % points.len()];
                    area = sub(add(area, mul(a.x, b.y)?)?, mul(a.y, b.x)?)?;
                }
                div(area.abs(), 2.0).map(Some)
            }
            _ => Err(unknown()),
        }
    }

    /// Returns the vertices of a path or polygon.
    pub fn points(&self) -> &[Point] {
        match self {
            Geometry::Path { points, .. } | Geometry::Polygon(points) => points,
            _ => &[],
        }
    }

    /// Rozmiar w pamięci poza samą wartością.
    pub(crate) fn heap_size(&self) -> usize {
        size_of::<Geometry>() + size_of_val(self.points())
    }

    // ---------------------------------------------------------------- `x[0]`

    /// `x[i]`; poza zakresem i przy kilku indeksach NULL.
    pub(crate) fn part(&self, index: &[i64]) -> Value {
        let &[i] = index else { return Value::Null };
        let number = |list: &[f64]| usize::try_from(i).ok().and_then(|i| list.get(i)).map_or(Value::Null, |v| Value::Double(*v));
        let point = |list: [Point; 2]| usize::try_from(i).ok().and_then(|i| list.get(i)).map_or(Value::Null, |p| Value::from(Geometry::Point(*p)));
        match self {
            Geometry::Point(p) => number(&[p.x, p.y]),
            Geometry::Line(l) => number(&[l.a, l.b, l.c]),
            Geometry::Segment(s) => point(*s),
            Geometry::Box(r) => point([r.high, r.low]),
            _ => Value::Null,
        }
    }

    /// `SET x[i] = wartość`
    pub(crate) fn set_part(&mut self, index: &[i64], value: &Value) -> Result<()> {
        let &[i] = index else { return Err(sql_err("2202E", "wrong number of array subscripts")) };
        let place = match (self, value) {
            (Geometry::Point(p), Value::Double(v)) if matches!(i, 0 | 1) => {
                *(if i == 0 { &mut p.x } else { &mut p.y }) = *v;
                return Ok(());
            }
            (Geometry::Line(l), Value::Double(v)) if matches!(i, 0..=2) => {
                *(match i {
                    0 => &mut l.a,
                    1 => &mut l.b,
                    _ => &mut l.c,
                }) = *v;
                return Ok(());
            }
            (Geometry::Segment(s), Value::Geo(_)) => usize::try_from(i).ok().and_then(|i| s.get_mut(i)),
            (Geometry::Box(r), Value::Geo(_)) => match i {
                0 => Some(&mut r.high),
                1 => Some(&mut r.low),
                _ => None,
            },
            _ => None,
        };
        match (place, value) {
            (Some(place), Value::Geo(g)) if g.kind() == GeoKind::Point => {
                *place = g.center()?;
                Ok(())
            }
            _ => Err(sql_err("2202E", "array subscript out of range")),
        }
    }

    // ---------------------------------------------------------------- zapis

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        let put = |out: &mut Vec<u8>, list: &[f64]| list.iter().for_each(|v| out.extend(v.to_le_bytes()));
        match self {
            Geometry::Point(p) => put(out, &[p.x, p.y]),
            Geometry::Segment([a, b]) | Geometry::Box(Rect { high: a, low: b }) => put(out, &[a.x, a.y, b.x, b.y]),
            Geometry::Line(l) => put(out, &[l.a, l.b, l.c]),
            Geometry::Circle(c) => put(out, &[c.center.x, c.center.y, c.radius]),
            Geometry::Path { points, .. } | Geometry::Polygon(points) => {
                if let Geometry::Path { closed, .. } = self {
                    out.push(u8::from(*closed));
                }
                put_varint(out, points.len() as u64);
                points.iter().for_each(|p| put(out, &[p.x, p.y]));
            }
        }
    }

    pub(crate) fn decode(r: &mut Reader, kind: GeoKind) -> Result<Geometry> {
        let number = |r: &mut Reader| r.array().map(f64::from_le_bytes);
        let point = |r: &mut Reader| Ok::<_, Error>(Point::new(number(r)?, number(r)?));
        // punkty zajmują dokładnie po 16 B, więc zła liczba nie wymusi dużej alokacji
        let points = |r: &mut Reader| {
            let n = r.len()?;
            let bytes = n.checked_mul(16).filter(|_| n > 0).ok_or_else(|| Error::Corruption("bad number of points".into()))?;
            let (all, _) = r.bytes(bytes)?.as_chunks::<8>();
            let numbers: Vec<f64> = all.iter().map(|b| f64::from_le_bytes(*b)).collect();
            Ok::<_, Error>(numbers.as_chunks().0.iter().map(|&[x, y]| Point::new(x, y)).collect::<Vec<_>>())
        };
        Ok(match kind {
            GeoKind::Point => Geometry::Point(point(r)?),
            GeoKind::Segment => Geometry::Segment([point(r)?, point(r)?]),
            GeoKind::Box => Geometry::Box(Rect { high: point(r)?, low: point(r)? }),
            GeoKind::Line => Geometry::Line(Line { a: number(r)?, b: number(r)?, c: number(r)? }),
            GeoKind::Circle => Geometry::Circle(Circle { center: point(r)?, radius: number(r)? }),
            GeoKind::Path => Geometry::Path { closed: r.bool()?, points: points(r)? },
            GeoKind::Polygon => Geometry::Polygon(points(r)?),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Move {
    Add,
    Sub,
    Mul,
    Div,
}

/// `path + path`: połączenie dwóch otwartych; `None` = NULL.
pub(crate) fn join_paths(a: &Geometry, b: &Geometry) -> Result<Option<Geometry>> {
    match (a, b) {
        (Geometry::Path { closed: false, points: p }, Geometry::Path { closed: false, points: q }) => {
            Ok(Some(Geometry::Path { closed: false, points: p.iter().chain(q).copied().collect() }))
        }
        (Geometry::Path { .. }, Geometry::Path { .. }) => Ok(None),
        _ => Err(unknown()),
    }
}

/// `slope(point, point)`
pub(crate) fn point_slope(a: Point, b: Point) -> Result<f64> {
    slope(a, b)
}

/// `line(point, point)`
pub(crate) fn line_through(a: Point, b: Point) -> Result<Geometry> {
    if a.same(b) {
        return Err(sql_err("22023", "invalid line specification: must be two distinct points"));
    }
    Ok(Geometry::Line(Line::of([a, b])?))
}

/// `bound_box(box, box)`
pub(crate) fn around_both(a: Rect, b: Rect) -> Rect {
    Rect::around(&[a.high, a.low, b.high, b.low])
}

impl Rect {
    /// `width(box)`, a z `vertical` `height(box)`.
    pub(crate) fn extent(self, vertical: bool) -> Result<f64> {
        if vertical { self.height() } else { self.width() }
    }
}

// ---------------------------------------------------------------- tekst

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({},{})", double_text(self.x), double_text(self.y))
    }
}

impl fmt::Display for Rect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{},{}", self.high, self.low)
    }
}

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{{{},{},{}}}", double_text(self.a), double_text(self.b), double_text(self.c))
    }
}

impl fmt::Display for Circle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{},{}>", self.center, double_text(self.radius))
    }
}

impl fmt::Display for Geometry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |f: &mut fmt::Formatter<'_>, points: &[Point], [open, close]: [&str; 2]| {
            f.write_str(open)?;
            for (i, p) in points.iter().enumerate() {
                write!(f, "{}{p}", if i == 0 { "" } else { "," })?;
            }
            f.write_str(close)
        };
        match self {
            Geometry::Point(p) => write!(f, "{p}"),
            Geometry::Segment(s) => list(f, s, ["[", "]"]),
            Geometry::Box(r) => write!(f, "{r}"),
            Geometry::Path { closed: false, points } => list(f, points, ["[", "]"]),
            Geometry::Path { points, .. } | Geometry::Polygon(points) => list(f, points, ["(", ")"]),
            Geometry::Line(l) => write!(f, "{l}"),
            Geometry::Circle(c) => write!(f, "{c}"),
        }
    }
}

/// Czytanie tekstu; nawiasy wokół punktów są w większości nieobowiązkowe, jak w PostgreSQL.
struct Text<'a> {
    all: &'a str,
    at: usize,
    name: &'static str,
}

impl Text<'_> {
    fn invalid(&self) -> Error {
        sql_err("22P02", format!("invalid input syntax for type {}: \"{}\"", self.name, self.all))
    }

    fn peek(&self) -> u8 {
        self.all.as_bytes().get(self.at).copied().unwrap_or(0)
    }

    fn eat(&mut self, c: u8) -> bool {
        let found = self.peek() == c;
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, c: u8) -> Result<()> {
        if self.eat(c) { Ok(()) } else { Err(self.invalid()) }
    }

    fn skip_blank(&mut self) {
        while matches!(self.peek(), b' ' | b'\t'..=b'\r') {
            self.at += 1;
        }
    }

    fn end(&self) -> Result<()> {
        if self.at == self.all.len() { Ok(()) } else { Err(self.invalid()) }
    }

    /// Czy `(` w tym miejscu jest ostatni w całym tekście?
    fn is_last_paren(&self) -> bool {
        !self.all.as_bytes()[self.at + 1..].contains(&b'(')
    }

    fn number(&mut self) -> Result<f64> {
        self.skip_blank();
        let b = &self.all.as_bytes()[self.at..];
        let sign = usize::from(matches!(b.first(), Some(b'+' | b'-')));
        let digits = |from: usize| b[from..].iter().take_while(|c| c.is_ascii_digit()).count();
        let word = ["infinity", "inf", "nan"].into_iter().find(|w| b.len() >= sign + w.len() && b[sign..sign + w.len()].eq_ignore_ascii_case(w.as_bytes()));
        let len = if let Some(w) = word {
            sign + w.len()
        } else {
            let whole = digits(sign);
            let mut len = sign + whole;
            let mut found = whole > 0;
            if b.get(len) == Some(&b'.') {
                let part = digits(len + 1);
                found |= part > 0;
                len += 1 + part;
            }
            if !found {
                return Err(self.invalid());
            }
            if matches!(b.get(len), Some(b'e' | b'E')) {
                let from = len + 1 + usize::from(matches!(b.get(len + 1), Some(b'+' | b'-')));
                if from <= b.len() && digits(from) > 0 {
                    len = from + digits(from);
                }
            }
            len
        };
        let text = &self.all[self.at..self.at + len];
        self.at += len;
        self.skip_blank();
        super::types::parse_double(text, DataType::Double)
    }

    /// `(x,y)` albo `x,y`
    fn point(&mut self) -> Result<Point> {
        self.skip_blank();
        let paren = self.eat(b'(');
        let x = self.number()?;
        self.expect(b',')?;
        let y = self.number()?;
        if paren {
            self.expect(b')')?;
            self.skip_blank();
        }
        Ok(Point::new(x, y))
    }

    /// `n` punktów w nawiasach, bez nich albo (gdy `brackets`) w `[...]`; `true` = był nawias kwadratowy.
    fn points(&mut self, n: usize, brackets: bool) -> Result<(Vec<Point>, bool)> {
        self.skip_blank();
        let open = self.peek() == b'[';
        let mut depth = 0;
        if open {
            if !brackets {
                return Err(self.invalid());
            }
            depth = 1;
            self.at += 1;
        } else if self.peek() == b'(' {
            // nawias wokół całości, a nie wokół pierwszego punktu
            let last = self.is_last_paren();
            let start = self.at;
            self.at += 1;
            self.skip_blank();
            if self.peek() == b'(' || last {
                depth = 1;
            } else {
                self.at = start;
            }
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.point()?);
            self.eat(b',');
        }
        if depth > 0 {
            if !self.eat(b')') && !(open && self.eat(b']')) {
                return Err(self.invalid());
            }
            self.skip_blank();
        }
        Ok((out, open))
    }

    /// Liczba punktów wynikająca z liczby przecinków.
    fn count(&self) -> Result<usize> {
        let commas = self.all.bytes().filter(|b| *b == b',').count();
        if commas % 2 == 1 { Ok(commas.div_ceil(2)) } else { Err(self.invalid()) }
    }

    fn pair(&mut self, brackets: bool) -> Result<[Point; 2]> {
        let (p, _) = self.points(2, brackets)?;
        self.end()?;
        Ok([p[0], p[1]])
    }

    fn line(&mut self) -> Result<Line> {
        self.skip_blank();
        if self.eat(b'{') {
            let a = self.number()?;
            self.expect(b',')?;
            let b = self.number()?;
            self.expect(b',')?;
            let c = self.number()?;
            self.expect(b'}')?;
            self.skip_blank();
            self.end()?;
            if is_zero(a) && is_zero(b) {
                return Err(sql_err("22P02", "invalid line specification: A and B cannot both be zero"));
            }
            return Ok(Line { a, b, c });
        }
        let s = self.pair(true)?;
        if s[0].same(s[1]) {
            return Err(sql_err("22P02", "invalid line specification: must be two distinct points"));
        }
        Line::of(s)
    }

    fn circle(&mut self) -> Result<Circle> {
        self.skip_blank();
        let angle = self.eat(b'<');
        let mut depth = angle;
        if !angle && self.peek() == b'(' {
            let start = self.at;
            self.at += 1;
            self.skip_blank();
            depth = self.peek() == b'(';
            if !depth {
                self.at = start;
            }
        }
        let center = self.point()?;
        self.eat(b',');
        let radius = self.number()?;
        if radius < 0.0 {
            return Err(self.invalid());
        }
        if depth {
            if !self.eat(b')') && !self.eat(b'>') {
                return Err(self.invalid());
            }
            self.skip_blank();
        }
        self.end()?;
        Ok(Circle { center, radius })
    }
}

impl Geometry {
    pub(crate) fn parse(s: &str, kind: GeoKind) -> Result<Geometry> {
        let mut t = Text { all: s, at: 0, name: kind.name() };
        Ok(match kind {
            GeoKind::Point => {
                let p = t.point()?;
                t.end()?;
                Geometry::Point(p)
            }
            GeoKind::Segment => Geometry::Segment(t.pair(true)?),
            GeoKind::Box => {
                let [a, b] = t.pair(false)?;
                Geometry::Box(Rect::new(a, b))
            }
            GeoKind::Line => Geometry::Line(t.line()?),
            GeoKind::Circle => Geometry::Circle(t.circle()?),
            GeoKind::Polygon => {
                let n = t.count()?;
                let (points, _) = t.points(n, false)?;
                t.end()?;
                Geometry::Polygon(points)
            }
            GeoKind::Path => {
                let n = t.count()?;
                t.skip_blank();
                // jedyny nawias otwierający otacza wszystkie liczby
                let paren = t.peek() == b'(' && t.is_last_paren();
                t.at += usize::from(paren);
                let (points, open) = t.points(n, true)?;
                if paren {
                    t.expect(b')')?;
                    t.skip_blank();
                }
                t.end()?;
                Geometry::Path { closed: !open, points }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(s: &str, kind: GeoKind) -> Geometry {
        Geometry::parse(s, kind).unwrap()
    }

    #[test]
    fn text_round_trip() {
        for (kind, list) in [
            (GeoKind::Point, &["(1,2)", "(-0,1e+300)", "(NaN,Infinity)"][..]),
            (GeoKind::Segment, &["[(1,2),(3,4)]"]),
            (GeoKind::Box, &["(3,4),(1,2)"]),
            (GeoKind::Path, &["[(1,2),(3,4)]", "((1,2),(3,4),(5,6))", "((1,2))"]),
            (GeoKind::Polygon, &["((1,2),(3,4),(5,6))", "((1,2))"]),
            (GeoKind::Line, &["{1,-1,0}", "{0,-1,2.5}"]),
            (GeoKind::Circle, &["<(1,2),3>", "<(1,2),NaN>"]),
        ] {
            for s in list {
                let g = read(s, kind);
                assert_eq!(g.to_string(), *s);
                assert_eq!(read(&g.to_string(), kind), g);
                let mut bytes = Vec::new();
                g.encode(&mut bytes);
                assert_eq!(Geometry::decode(&mut Reader(&bytes), kind).unwrap(), g);
                // ucięty zapis to błąd, nigdy panika
                for n in 0..bytes.len() {
                    assert!(Geometry::decode(&mut Reader(&bytes[..n]), kind).is_err());
                }
            }
        }
    }

    #[test]
    fn segments_inside_polygons() {
        // litera U: odcinek między ramionami wychodzi na zewnątrz
        let u = read("((0,0),(10,0),(10,10),(7,10),(7,3),(3,3),(3,10),(0,10))", GeoKind::Polygon);
        for (s, inside) in [
            ("((1,1),(9,1),(9,2),(1,2))", true),
            ("((1,1),(9,1),(9,9),(1,9))", false),
            ("((1,5),(9,5))", false),
            ("((3,3),(7,3))", true),
            ("((0,0),(10,0))", true),
            ("((3,10),(7,10))", false),
        ] {
            assert_eq!(u.contains(&read(s, GeoKind::Polygon)).unwrap(), inside, "{s}");
        }
    }
}
