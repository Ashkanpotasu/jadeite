//! Indeks `gist` na figurach: `point`, `box`, `polygon` i `circle` (0.15.0, 27b).
//!
//! Tak jak przy zakresach ([`super::gist`]) to zwykłe B+drzewo z dobrze dobranym kluczem. Każda figura jest zastąpiona prostokątem, w którym
//! się mieści ([`Area`]). Prostokąty są podzielone na **poziomy według rozmiaru** (dłuższy bok krótszy niż pewna potęga dwójki, punkty osobno),
//! a w poziomie leżą według lewego dolnego rogu, ułożone wzdłuż **krzywej Z**: bity obu współrzędnych są przeplecione, więc rogi bliskie na
//! płaszczyźnie są zwykle bliskie także w drzewie, a wspólny początek klucza to zawsze jakiś prostokąt płaszczyzny.
//!
//! Dwa sposoby szukania:
//! - **okno** ([`Rows`]): figury, których rogi mieszczą się w podanych granicach. Czytamy wpisy po kolei, a gdy krzywa wychodzi z okna, przeskakujemy
//!   do miejsca, w którym do niego wraca ([`next_inside`]);
//! - **najbliżsi** ([`Nearest`]): kolejka części płaszczyzny i figur, zawsze od najbliższej możliwej. Część, w której jest dużo wpisów, dzielimy na pół.
//!
//! Prostokąty są odrobinę powiększone (operatory mają tolerancję 1e-6, a działania zaokrąglają), więc indeks tylko zawęża odczyt, a warunek i dokładną
//! odległość liczy zawsze wiersz.
//!
//! Wpis (część formatu pliku, wersja 31): klucz `[części równe][poziom u8][krzywa Z u128 BE][klucz wiersza]`. Poziomy: `0` punkt, `n` = bok krótszy
//! niż 2ⁿ⁻¹²⁶, `254` dowolny większy, `255` figura z `NaN`, nieskończonością albo ujemnym promieniem (krzywa = 0; czytana zawsze). Wartość: pusta
//! dla punktów i poziomu `255`, dla innych figur prostokąt (lewy dolny i prawy górny róg, f64 LE), a przy `EXCLUDE` wszystkie części jak w kolumnie.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::ops::Bound as Limit;

use super::catalog::Table;
use super::codec::decode_row;
use super::expr::{Bound, eval};
use super::geo::{GeoKind, Geometry, Point, Side};
use super::geofn::GeoFn;
use super::gist::Op;
use super::types::{DataType, Value, compare_f64};
use crate::btree::{BTree, Root, Scan, prefix_end};
use crate::error::{Error, Result};
use crate::pager::PageRead;

/// Poziom i miejsce na krzywej.
pub const HEAD: usize = 17;

/// Bok dłuższy niż wszystkie inne poziomy.
const HUGE: u8 = 254;
/// Figura, której nie da się położyć na płaszczyźnie.
const ODD: u8 = 255;

/// Prostokąt wokół figury, bez `NaN`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    low: [f64; 2],
    high: [f64; 2],
}

/// Tolerancja operatorów (1e-6 na współrzędną, a promień i środek razem dwa razy tyle) z zapasem na zaokrąglenia przy liczbach wielkości `scale`.
fn margin(scale: f64) -> f64 {
    4e-6 + scale * 1e-14
}

fn moved(x: f64, by: f64) -> f64 {
    if x.is_finite() { x + by } else { x }
}

impl Area {
    /// `None`, gdy figura nie ma takiego prostokąta (proste, odcinki i łamane nie mają indeksu).
    pub fn of(g: &Geometry) -> Option<Area> {
        let at = |p: Point| [p.x, p.y];
        let area = match g {
            Geometry::Point(p) => Area { low: at(*p), high: at(*p) },
            Geometry::Box(r) => Area { low: at(r.low), high: at(r.high) },
            Geometry::Polygon(points) => {
                let first = at(*points.first()?);
                points.iter().fold(Area { low: first, high: first }, |a, p| {
                    let p = at(*p);
                    // `NaN` musi zostać, żeby figura trafiła na osobny poziom
                    let pick = |a: f64, b: f64, less: bool| if a.is_nan() || !b.is_nan() && (a < b) == less { a } else { b };
                    Area { low: [0, 1].map(|i| pick(a.low[i], p[i], true)), high: [0, 1].map(|i| pick(a.high[i], p[i], false)) }
                })
            }
            Geometry::Circle(c) if c.radius >= 0.0 => {
                let wide = |x: f64| c.radius + (x.abs() + c.radius) * 2e-15;
                let c = at(c.center);
                Area { low: c.map(|x| x - wide(x)), high: c.map(|x| x + wide(x)) }
            }
            _ => return None,
        };
        area.low.iter().chain(&area.high).all(|x| !x.is_nan()).then_some(area)
    }

    fn of_value(v: &Value) -> Option<Area> {
        if let Value::Geo(g) = v { Area::of(g) } else { None }
    }

    fn is_finite(&self) -> bool {
        self.low.iter().chain(&self.high).all(|x| x.is_finite())
    }

    fn margin(&self) -> f64 {
        margin(self.low.iter().chain(&self.high).filter(|x| x.is_finite()).fold(0.0, |m, x| x.abs().max(m)))
    }

    /// Najmniejsza możliwa odległość punktu od czegoś, co leży w tym prostokącie, z zapasem na tolerancję (`exact` = same punkty, więc bez niej).
    fn distance(&self, p: [f64; 2], exact: bool) -> f64 {
        let gap = |i: usize| (self.low[i] - p[i]).max(p[i] - self.high[i]).max(0.0);
        let d = gap(0).hypot(gap(1)) * (1.0 - 1e-12);
        if exact || d.is_infinite() {
            return d;
        }
        // punkt „leży na odcinku”, gdy suma odległości od końców różni się o najwyżej 1e-6, a przy długim odcinku to spory kawałek w bok
        let sides = (self.high[0] - self.low[0]) + (self.high[1] - self.low[1]);
        let slack = self.margin() + (sides * 1e-6).sqrt();
        if slack.is_finite() { (d - slack).max(0.0) } else { 0.0 }
    }

    fn encode(&self) -> Vec<u8> {
        self.low.iter().chain(&self.high).flat_map(|x| x.to_le_bytes()).collect()
    }

    fn decode(b: &[u8]) -> Result<Area> {
        let b: &[u8; 32] = b.try_into().map_err(|_| corrupt())?;
        let at = |i: usize| f64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().expect("eight bytes"));
        let area = Area { low: [at(0), at(1)], high: [at(2), at(3)] };
        if area.is_finite() && area.low[0] <= area.high[0] && area.low[1] <= area.high[1] { Ok(area) } else { Err(corrupt()) }
    }

    fn level(&self) -> u8 {
        let side = (self.high[0] - self.low[0]).max(self.high[1] - self.low[1]);
        if side == 0.0 {
            return 0;
        }
        // najmniejsze `e`, dla którego bok jest krótszy niż 2^e
        let e = ((side.to_bits() >> 52) & 0x7ff) as i32 - 1022;
        (e + 126).clamp(1, i32::from(HUGE)) as u8
    }
}

/// O ile najdalej za lewym dolnym rogiem kończą się figury tego poziomu.
fn reach(level: u8) -> f64 {
    match level {
        0 => 0.0,
        HUGE.. => f64::INFINITY,
        n => 2f64.powi(i32::from(n) - 126),
    }
}

fn corrupt() -> Error {
    Error::Corruption("malformed geometry index entry".into())
}

// ---------------------------------------------------------------- krzywa Z

/// Liczba jako u64 w tej samej kolejności.
fn place(x: f64) -> u64 {
    let bits = (x + 0.0).to_bits();
    if bits >> 63 == 1 { !bits } else { bits | 1 << 63 }
}

/// Odwrotność [`place`]; miejsca za nieskończonością (bity `NaN`) to nieskończoność.
fn unplace(n: u64) -> f64 {
    let x = f64::from_bits(if n >> 63 == 1 { n & !(1 << 63) } else { !n });
    match x.is_nan() {
        true if n >> 63 == 1 => f64::INFINITY,
        true => f64::NEG_INFINITY,
        false => x,
    }
}

const MASKS: [(u32, u128); 6] = [
    (32, 0x0000_0000_ffff_ffff_0000_0000_ffff_ffff),
    (16, 0x0000_ffff_0000_ffff_0000_ffff_0000_ffff),
    (8, 0x00ff_00ff_00ff_00ff_00ff_00ff_00ff_00ff),
    (4, 0x0f0f_0f0f_0f0f_0f0f_0f0f_0f0f_0f0f_0f0f),
    (2, 0x3333_3333_3333_3333_3333_3333_3333_3333),
    (1, 0x5555_5555_5555_5555_5555_5555_5555_5555),
];

/// Bity liczby na co drugim miejscu.
fn spread(n: u64) -> u128 {
    MASKS.iter().fold(u128::from(n), |n, (by, mask)| (n | n << by) & mask)
}

fn gather(z: u128) -> u64 {
    let mut n = z & MASKS[5].1;
    for i in (0..6).rev() {
        let mask = if i == 0 { u128::from(u64::MAX) } else { MASKS[i - 1].1 };
        n = (n | n >> MASKS[i].0) & mask;
    }
    n as u64
}

fn weave(p: [u64; 2]) -> u128 {
    spread(p[0]) << 1 | spread(p[1])
}

fn unweave(z: u128) -> [u64; 2] {
    [gather(z >> 1), gather(z)]
}

fn curve(p: [f64; 2]) -> u128 {
    weave(p.map(place))
}

/// Pierwsze miejsce krzywej od `z` włącznie, które leży w prostokącie od `low` do `high`.
fn next_inside(z: u128, mut low: [u64; 2], mut high: [u64; 2]) -> Option<u128> {
    let mut later = None;
    for i in (0..128).rev() {
        // bity o numerach nieparzystych należą do pierwszej współrzędnej
        let (axis, bit) = (usize::from(i % 2 == 0), i / 2);
        let one = 1u64 << bit;
        // ta sama liczba, ale od bitu `bit` w dół: jedynka i zera albo zero i jedynki
        let raised = |n: u64| (n | one) & !(one - 1);
        let lowered = |n: u64| (n & !one) | (one - 1);
        match (z >> i & 1 == 1, low[axis] & one != 0, high[axis] & one != 0) {
            (false, false, false) | (true, true, true) => {}
            (false, false, true) => {
                let mut from = low;
                from[axis] = raised(low[axis]);
                later = Some(weave(from));
                high[axis] = lowered(high[axis]);
            }
            (false, true, _) => return Some(weave(low)),
            (true, false, false) => return later,
            (true, false, true) => low[axis] = raised(low[axis]),
            // dolna granica nad górną: pusty prostokąt
            (true, true, false) => return later,
        }
    }
    Some(z)
}

// ---------------------------------------------------------------- okno

/// Dozwolone rogi figury: od–do dla obu współrzędnych lewego dolnego i prawego górnego.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    low: [(f64, f64); 2],
    high: [(f64, f64); 2],
}

const ANY: (f64, f64) = (f64::NEG_INFINITY, f64::INFINITY);

impl Window {
    /// Cała płaszczyzna.
    pub const ALL: Window = Window { low: [ANY; 2], high: [ANY; 2] };

    pub fn and(&self, other: &Window) -> Window {
        let both = |a: [(f64, f64); 2], b: [(f64, f64); 2]| [0, 1].map(|i| (a[i].0.max(b[i].0), a[i].1.min(b[i].1)));
        Window { low: both(self.low, other.low), high: both(self.high, other.high) }
    }

    fn holds(&self, a: &Area) -> bool {
        let inside = |x: f64, (from, to): (f64, f64)| from <= x && x <= to;
        (0..2).all(|i| inside(a.low[i], self.low[i]) && inside(a.high[i], self.high[i]))
    }

    /// Lewe dolne rogi figur tego poziomu, które mogą pasować; `None` = żadne.
    fn corners(&self, level: u8) -> Option<[(f64, f64); 2]> {
        let reach = reach(level);
        let axis = |i: usize| {
            let from = if reach.is_infinite() { f64::NEG_INFINITY } else { self.high[i].0 - reach };
            (self.low[i].0.max(from), self.low[i].1.min(self.high[i].1))
        };
        let found = [axis(0), axis(1)];
        found.iter().all(|(a, b)| a <= b).then_some(found)
    }

    /// Okno dla figur `x`, dla których `x f q` może być prawdą; `None` = indeks nic nie zawęzi. `round` = `x` to koło: jego zapisany
    /// prostokąt jest powiększony w stronę, której nie da się nadrobić samym zapasem, więc warunek „kończy się przed” sprawdzamy z drugiej strony.
    fn of(f: GeoFn, q: &Area, round: bool) -> Option<Window> {
        let m = q.margin();
        let up = |x: f64| (f64::NEG_INFINITY, moved(x, m));
        let down = |x: f64| (moved(x, -m), f64::INFINITY);
        let near = |x: f64| (moved(x, -m), moved(x, m));
        let mut w = Window::ALL;
        match f {
            GeoFn::Meets => (w.low, w.high) = (q.high.map(up), q.low.map(down)),
            GeoFn::Same => (w.low, w.high) = (q.low.map(near), q.high.map(near)),
            GeoFn::Inside => (w.low, w.high) = (q.low.map(down), q.high.map(up)),
            GeoFn::Contains => (w.low, w.high) = (q.low.map(up), q.high.map(down)),
            GeoFn::Beside { side, vertical } => {
                let i = usize::from(vertical);
                let (before, after) = match side {
                    Side::Before | Side::Under => (Some(q.low[i]), None),
                    Side::NotPast => (Some(q.high[i]), None),
                    Side::After | Side::Over => (None, Some(q.high[i])),
                    Side::NotAhead => (None, Some(q.low[i])),
                };
                match (before, after) {
                    (Some(x), _) if round => w.low[i] = up(x),
                    (Some(x), _) => w.high[i] = up(x),
                    (_, Some(x)) if round => w.high[i] = down(x),
                    (_, Some(x)) => w.low[i] = down(x),
                    _ => {}
                }
            }
            _ => return None,
        }
        Some(w)
    }
}

/// Czy typ ma klasę operatorów `gist`?
pub fn is_spatial(ty: DataType) -> bool {
    matches!(ty.storage_type(), DataType::Geo(GeoKind::Point | GeoKind::Box | GeoKind::Polygon | GeoKind::Circle))
}

/// Okno dla części indeksu typu `part` związanej z `v` operatorem `f`; `flip` = stała stoi po lewej.
pub fn window(f: GeoFn, flip: bool, v: &Value, part: DataType) -> Option<Window> {
    let q = Area::of_value(v)?;
    let f = match (f, flip) {
        (GeoFn::Contains, true) => GeoFn::Inside,
        (GeoFn::Inside, true) => GeoFn::Contains,
        // `stała << x` znaczy `x >> stała`; „nie wystaje” nie ma takiego odwrócenia, ale coś jednak mówi: `stała &< x` to koniec x nie bliżej niż koniec stałej
        (GeoFn::Beside { side, vertical }, true) => {
            let i = usize::from(vertical);
            let mut w = Window::ALL;
            let m = q.margin();
            match side {
                Side::NotPast => w.high[i].0 = moved(q.high[i], -m),
                Side::NotAhead => w.low[i].1 = moved(q.low[i], m),
                Side::Before => return Window::of(GeoFn::Beside { side: Side::After, vertical }, &q, true),
                Side::After => return Window::of(GeoFn::Beside { side: Side::Before, vertical }, &q, true),
                Side::Under => return Window::of(GeoFn::Beside { side: Side::Over, vertical }, &q, true),
                Side::Over => return Window::of(GeoFn::Beside { side: Side::Under, vertical }, &q, true),
            }
            return Some(w);
        }
        (f, _) => f,
    };
    Window::of(f, &q, part.storage_type() == DataType::Geo(GeoKind::Circle))
}

/// Okno z figurami, które mogą stać w konflikcie z `v` według `EXCLUDE`.
pub fn conflicts(op: Op, v: &Value) -> Window {
    let f = if op == Op::Same { GeoFn::Same } else { GeoFn::Meets };
    Area::of_value(v).and_then(|q| Window::of(f, &q, false)).unwrap_or(Window::ALL)
}

/// Dopisuje do klucza poziom i miejsce na krzywej; zwraca prostokąt do zapisania w wartości, gdy klucz go nie wyznacza.
pub fn push(out: &mut Vec<u8>, v: &Value) -> Vec<u8> {
    match Area::of_value(v).filter(Area::is_finite) {
        None => {
            out.push(ODD);
            out.extend([0; 16]);
            Vec::new()
        }
        Some(a) => {
            out.push(a.level());
            out.extend(curve(a.low).to_be_bytes());
            if matches!(v, Value::Geo(g) if g.kind() == GeoKind::Point) { Vec::new() } else { a.encode() }
        }
    }
}

/// Indeks jednej części z figurą, w obrębie tych samych części równych.
#[derive(Clone, Copy)]
struct Place<'a> {
    root: u64,
    prefix: &'a [u8],
    /// Czy wartość wpisu to prostokąt? (przy `EXCLUDE` są tam części)
    rects: bool,
}

/// Wpis indeksu: miejsce na krzywej, klucz wiersza i prostokąt, gdy jest znany.
struct Entry {
    z: u128,
    key: Vec<u8>,
    area: Option<Area>,
}

impl Place<'_> {
    fn at(&self, level: u8, z: u128) -> Vec<u8> {
        [self.prefix, &[level], &z.to_be_bytes()].concat()
    }

    fn scan(&self, level: u8, from: u128, to: u128) -> Scan {
        Scan::new(Root::Fixed(self.root), Limit::Included(self.at(level, from)), prefix_end(&self.at(level, to)))
    }

    fn curve(&self, key: &[u8]) -> Result<u128> {
        let n = self.prefix.len() + 1;
        let z = key.get(n..n + 16).ok_or_else(corrupt)?;
        Ok(u128::from_be_bytes(z.try_into().expect("sixteen bytes")))
    }

    fn row<'k>(&self, key: &'k [u8]) -> Result<&'k [u8]> {
        key.get(self.prefix.len() + HEAD..).ok_or_else(corrupt)
    }

    fn area(&self, level: u8, z: u128, value: &[u8]) -> Result<Option<Area>> {
        Ok(match level {
            ODD => None,
            0 if !self.rects || value.is_empty() => {
                let p = unweave(z).map(unplace);
                Some(Area { low: p, high: p })
            }
            _ if self.rects => Some(Area::decode(value)?),
            _ => None,
        })
    }

    fn entry(&self, level: u8, key: &[u8], value: &[u8]) -> Result<Entry> {
        let z = self.curve(key)?;
        Ok(Entry { z, key: self.row(key)?.to_vec(), area: self.area(level, z, value)? })
    }

    /// Poziomy, które są w indeksie, rosnąco. `visit` zwraca `false`, żeby skończyć.
    fn levels<P: PageRead>(&self, source: &mut P, mut visit: impl FnMut(&mut P, u8) -> Result<bool>) -> Result<()> {
        let end = if self.prefix.is_empty() { Limit::Unbounded } else { prefix_end(self.prefix) };
        let mut from = self.prefix.to_vec();
        let mut least = 0;
        loop {
            let mut scan = Scan::new(Root::Fixed(self.root), Limit::Included(from), end.clone());
            let Some(level) = scan.next_entry(source, |k, _| k.get(self.prefix.len()).copied().ok_or_else(corrupt)) else { return Ok(()) };
            let level = level?;
            if level < least {
                return Err(corrupt());
            }
            if !visit(source, level)? {
                return Ok(());
            }
            let Some(next) = level.checked_add(1) else { return Ok(()) };
            from = [self.prefix, &[next]].concat();
            least = next;
        }
    }
}

/// Tyle wpisów spoza okna z rzędu czytamy, zanim przeskoczymy: nowe zejście od korzenia kosztuje tyle co kilkanaście sąsiednich wpisów.
const PATIENCE: usize = 16;

/// Szukanie w oknie.
pub struct Rows<'a> {
    place: Place<'a>,
    window: &'a Window,
}

/// Co zrobić po wpisie albo przeskoku.
#[derive(PartialEq)]
enum Next {
    More,
    /// Reszty tego poziomu nie trzeba.
    SkipLevel,
    Stop,
}

impl<'a> Rows<'a> {
    pub fn new(root: u64, prefix: &'a [u8], window: &'a Window, rects: bool) -> Rows<'a> {
        Rows { place: Place { root, prefix, rects }, window }
    }

    /// Miejsca lewych dolnych rogów do przeczytania na tym poziomie; `None` = żadne.
    fn bounds(&self, level: u8) -> Option<([u64; 2], [u64; 2])> {
        if level == ODD {
            return Some(([0; 2], [0; 2]));
        }
        self.window.corners(level).map(|[x, y]| ([place(x.0), place(y.0)], [place(x.1), place(y.1)]))
    }

    /// Wpisy jednego poziomu; `found` dostaje miejsce na krzywej, klucz i wartość, a przy przeskoku `None`.
    fn level(&self, level: u8, source: &mut impl PageRead, mut found: impl FnMut(u128, Option<(&[u8], &[u8])>) -> Result<Next>) -> Result<Next> {
        let Some((low, high)) = self.bounds(level) else { return Ok(Next::More) };
        let last = weave(high);
        let mut from = weave(low);
        loop {
            let mut scan = self.place.scan(level, from, last);
            let mut misses = 0;
            let jump = loop {
                let one = scan.next_entry(source, |k, v| {
                    let z = self.place.curve(k)?;
                    let p = unweave(z);
                    if (0..2).any(|i| p[i] < low[i] || p[i] > high[i]) {
                        return Ok(Err(z));
                    }
                    if self.place.area(level, z, v)?.is_some_and(|a| !self.window.holds(&a)) {
                        return Ok(Ok(Next::More));
                    }
                    found(z, Some((self.place.row(k)?, v))).map(Ok)
                });
                match one.transpose()? {
                    None => return Ok(Next::More),
                    Some(Ok(Next::More)) => misses = 0,
                    Some(Ok(stop)) => return Ok(stop),
                    Some(Err(z)) => {
                        misses += 1;
                        if misses == PATIENCE {
                            break z;
                        }
                    }
                }
            };
            match next_inside(jump, low, high) {
                Some(z) if z > from => from = z,
                Some(_) => return Err(corrupt()),
                None => return Ok(Next::More),
            }
            match found(jump, None)? {
                Next::More => {}
                stop => return Ok(stop),
            }
        }
    }

    /// Wpisy, które mogą pasować: (klucz wiersza, wartość). `found` zwraca `false`, żeby skończyć.
    pub fn each(&self, source: &mut impl PageRead, mut found: impl FnMut(&[u8], &[u8]) -> Result<bool>) -> Result<()> {
        self.place.levels(source, |source, level| {
            let next = self.level(level, source, |_, entry| {
                Ok(match entry {
                    Some((key, value)) if !found(key, value)? => Next::Stop,
                    _ => Next::More,
                })
            })?;
            Ok(next != Next::Stop)
        })
    }

    /// Szacowana liczba pasujących wpisów: małe okno liczymy, a z dużego bierzemy próbkę z początku krzywej.
    pub fn estimate(&self, source: &mut impl PageRead) -> Result<f64> {
        const SAMPLE: usize = 128;
        const JUMPS: usize = 16;
        let mut sum = 0.0;
        self.place.levels(source, |source, level| {
            let (mut rows, mut jumps, mut at) = (0usize, 0, 0);
            let next = self.level(level, source, |z, entry| {
                at = z;
                if entry.is_some() { rows += 1 } else { jumps += 1 }
                Ok(if rows == SAMPLE || jumps == JUMPS { Next::SkipLevel } else { Next::More })
            })?;
            let mut all = rows as f64;
            if next == Next::SkipLevel {
                let Some((low, high)) = self.bounds(level) else { return Ok(true) };
                let (from, to) = (weave(low), weave(high));
                let mut count = |to: u128| {
                    let end = prefix_end(&self.place.at(level, to));
                    let end = if let Limit::Included(k) | Limit::Excluded(k) = &end { Some(&k[..]) } else { None };
                    BTree::new(&mut *source, Root::Fixed(self.place.root)).estimate(&self.place.at(level, from), end)
                };
                let (read, whole) = (count(at)?.max(1.0), count(to)?);
                all = all.max(1.0) * (whole / read).max(1.0);
            }
            sum += all;
            Ok(true)
        })?;
        Ok(sum)
    }
}

// ---------------------------------------------------------------- najbliżsi

/// `ORDER BY część <-> punkt LIMIT n`.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    /// Zapisane części równe.
    pub prefix: Vec<u8>,
    pub window: Window,
    point: [f64; 2],
    /// Odległość jako wyrażenie na wierszu tabeli.
    distance: Bound,
    /// Czy mogą być wiersze bez wartości? Nie ma ich w indeksie, a należą na koniec wyniku.
    nullable: bool,
    /// Czy w indeksie są same punkty? Wtedy odległość daje już wpis.
    points: bool,
}

impl Target {
    /// `None`, gdy punkt nie leży na płaszczyźnie.
    pub fn new(prefix: Vec<u8>, window: Window, point: &Value, distance: Bound, nullable: bool, part: DataType) -> Option<Target> {
        let points = part.storage_type() == DataType::Geo(GeoKind::Point);
        let Value::Geo(g) = point else { return None };
        let Geometry::Point(p) = **g else { return None };
        (p.x.is_finite() && p.y.is_finite()).then_some(Target { prefix, window, point: [p.x, p.y], distance, nullable, points })
    }
}

impl Target {
    /// Czy szukamy w całym indeksie?
    pub fn is_everywhere(&self) -> bool {
        self.prefix.is_empty() && self.window == Window::ALL
    }
}

/// Coś, co czeka w kolejce, i jego najmniejsza możliwa odległość.
struct Waiting {
    distance: f64,
    what: What,
}

enum What {
    /// Wiersz z dokładną odległością.
    Row(Vec<u8>),
    /// Wiersz, którego odległość trzeba dopiero policzyć.
    Entry(Vec<u8>),
    /// Część płaszczyzny: poziom, początek i długość wspólnego początku miejsc na krzywej.
    Part(u8, u128, u32),
}

impl Waiting {
    fn rank(&self) -> u8 {
        match self.what {
            What::Row(_) => 2,
            What::Entry(_) => 1,
            What::Part(..) => 0,
        }
    }
}

impl Ord for Waiting {
    /// Największy = pierwszy do wzięcia, czyli najbliższy.
    fn cmp(&self, other: &Waiting) -> Ordering {
        compare_f64(other.distance, self.distance).then(self.rank().cmp(&other.rank()))
    }
}

impl PartialOrd for Waiting {
    fn partial_cmp(&self, other: &Waiting) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Waiting {
    fn eq(&self, other: &Waiting) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Waiting {}

/// Szukanie najbliższych wierszy: kolejne wywołania [`Nearest::next`] oddają je od najbliższego.
pub struct Nearest {
    target: Target,
    queue: BinaryHeap<Waiting>,
    started: bool,
    /// Wiersze bez wartości, po wszystkich z indeksu.
    rest: Option<Scan>,
}

/// Części z najwyżej tyloma wpisami już nie dzielimy.
const SMALL: usize = 24;

impl Nearest {
    pub fn new(target: Target) -> Nearest {
        Nearest { target, queue: BinaryHeap::new(), started: false, rest: None }
    }

    /// Klucz następnego wiersza. `rects` jak w [`Rows::new`].
    pub fn next(&mut self, table: &Table, root: u64, rects: bool, source: &mut impl PageRead) -> Result<Option<Vec<u8>>> {
        let prefix = std::mem::take(&mut self.target.prefix);
        let found = self.step(table, Place { root, prefix: &prefix, rects }, source);
        self.target.prefix = prefix;
        found
    }

    fn step(&mut self, table: &Table, place: Place, source: &mut impl PageRead) -> Result<Option<Vec<u8>>> {
        if !self.started {
            self.started = true;
            place.levels(source, |_, level| {
                self.queue.push(Waiting { distance: 0.0, what: What::Part(level, 0, 0) });
                Ok(true)
            })?;
        }
        while let Some(w) = self.queue.pop() {
            crate::interrupt::check()?;
            match w.what {
                What::Row(key) => return Ok(Some(key)),
                What::Entry(key) => {
                    let row = BTree::new(&mut *source, table.tree()).get_with(&key, |v| decode_row(table, &key, v))?;
                    let row = row.ok_or_else(|| Error::Corruption("index points to a missing row".into()))?;
                    let Value::Double(distance) = *eval(&self.target.distance, &row, None)? else { return Err(corrupt()) };
                    self.queue.push(Waiting { distance, what: What::Row(key) });
                }
                What::Part(ODD, ..) => {
                    let mut scan = place.scan(ODD, 0, u128::MAX);
                    while let Some(e) = scan.next_entry(source, |k, _| place.row(k).map(<[u8]>::to_vec)) {
                        self.queue.push(Waiting { distance: 0.0, what: What::Entry(e?) });
                    }
                }
                What::Part(level, from, len) => self.open(place, level, from, len, source)?,
            }
        }
        self.missing(table, source)
    }

    /// Rozkłada część płaszczyzny na wpisy albo na dwie mniejsze części.
    fn open(&mut self, place: Place, level: u8, from: u128, len: u32, source: &mut impl PageRead) -> Result<()> {
        let to = from | u128::MAX.checked_shr(len).unwrap_or(0);
        let mut scan = place.scan(level, from, to);
        let mut entries = Vec::with_capacity(SMALL);
        while let Some(e) = scan.next_entry(source, |k, v| place.entry(level, k, v)) {
            entries.push(e?);
            if entries.len() == SMALL {
                // wspólny początek pierwszego i ostatniego miejsca mają też wszystkie między nimi
                let Some(last) = place.scan(level, from, to).reversed().next_entry(source, |k, _| place.curve(k)) else { return Err(corrupt()) };
                let common = (entries[0].z ^ last?).leading_zeros();
                if common < len {
                    return Err(corrupt());
                }
                if common < 128 {
                    let bit = 1u128 << (127 - common);
                    let start = entries[0].z & !(bit | (bit - 1));
                    self.add_part(level, start, common + 1);
                    self.add_part(level, start | bit, common + 1);
                    return Ok(());
                }
                // wszystkie w tym samym miejscu: nie ma czego dzielić
            }
        }
        for e in entries {
            self.add_entry(level, e)?;
        }
        Ok(())
    }

    fn add_part(&mut self, level: u8, from: u128, len: u32) {
        let Some(corners) = self.target.window.corners(level) else { return };
        let to = from | u128::MAX.checked_shr(len).unwrap_or(0);
        let (a, b) = (unweave(from).map(unplace), unweave(to).map(unplace));
        let area = Area { low: [0, 1].map(|i| a[i].max(corners[i].0)), high: [0, 1].map(|i| b[i].min(corners[i].1) + reach(level)) };
        if (0..2).all(|i| area.low[i] <= area.high[i] && a[i] <= corners[i].1 && b[i] >= corners[i].0) {
            let distance = area.distance(self.target.point, self.target.points);
            self.queue.push(Waiting { distance, what: What::Part(level, from, len) });
        }
    }

    fn add_entry(&mut self, level: u8, e: Entry) -> Result<()> {
        let [x, y] = self.target.point;
        let waiting = match e.area {
            Some(a) if !self.target.window.holds(&a) => return Ok(()),
            Some(a) if self.target.points => {
                let own = Geometry::Point(Point::new(a.low[0], a.low[1]));
                let distance = own.distance(&Geometry::Point(Point::new(x, y)))?.ok_or_else(corrupt)?;
                Waiting { distance, what: What::Row(e.key) }
            }
            Some(a) => Waiting { distance: a.distance([x, y], false), what: What::Entry(e.key) },
            // przy EXCLUDE prostokąta nie ma w wartości: róg leży na krzywej, a rozmiar ogranicza poziom
            None => {
                let low = unweave(e.z).map(unplace);
                let area = Area { low, high: low.map(|x| x + reach(level)) };
                Waiting { distance: area.distance([x, y], false), what: What::Entry(e.key) }
            }
        };
        self.queue.push(waiting);
        Ok(())
    }

    fn missing(&mut self, table: &Table, source: &mut impl PageRead) -> Result<Option<Vec<u8>>> {
        if !self.target.nullable {
            return Ok(None);
        }
        let scan = self.rest.get_or_insert_with(|| Scan::new(table.tree(), Limit::Unbounded, Limit::Unbounded));
        let distance = &self.target.distance;
        while let Some(found) = scan.next_entry(source, |k, v| Ok(eval(distance, &decode_row(table, k, v)?, None)?.is_null().then(|| k.to_vec()))) {
            if let Some(key) = found? {
                return Ok(Some(key));
            }
        }
        Ok(None)
    }
}
