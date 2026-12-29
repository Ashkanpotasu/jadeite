//! Tablice jak w PostgreSQL (0.3.0): wiele wymiarów (do 6), własne dolne indeksy, NULL-e w środku.
//!
//! Wartość to typ elementów, wymiary (długość i dolny indeks każdego) i elementy w kolejności wierszowej
//! (ostatni wymiar zmienia się najszybciej). Pusta tablica ma zero wymiarów – jak w PostgreSQL, gdzie `'{}'`
//! nie ma ani długości, ani dolnego indeksu.
//!
//! Tekst (`array_in`/`array_out`): `{1,2,NULL}`, `{{1,2},{3,4}}`, `[0:1]={a,b}` (dolne indeksy inne niż 1),
//! elementy w cudzysłowie, gdy są puste, to `NULL` albo zawierają `{}",\` lub biały znak.
//!
//! Klucz (kolejność jak `array_cmp`): elementy po kolei (`01` + klucz elementu, `02` = NULL – NULL jest większy
//! od każdej wartości), `00`, liczba wymiarów u8, potem długości wszystkich wymiarów (u32 BE) i ich dolne indeksy (i32 BE
//! z odwróconym bitem znaku). Krótsza tablica o tych samych początkowych elementach jest mniejsza.
//!
//! Wiersz: `[liczba wymiarów u8][na wymiar: długość varint, dolny indeks zigzag varint][bitmapa NULL]
//! [elementy różne od NULL zapisane jak kolumna typu elementu]`.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;

use super::collation::Collation;
use super::types::{DataType, Value, parse_text};
use crate::error::{Error, Result, sql_err};

/// Najwięcej wymiarów (jak `MAXDIM` w PostgreSQL).
pub const MAX_DIMS: usize = 6;
/// Najwięcej elementów jednej tablicy (256 MiB na same sloty `Value`, bez ryzyka OOM w jednym zapytaniu).
pub const MAX_ITEMS: usize = 1 << 23;
/// Limit pamięci pojedynczej alokacji tablicy (np. `array_fill` z długim napisem).
const MAX_ARRAY_BYTES: usize = 256 * 1024 * 1024;

fn alloc_vec(n: usize) -> Result<Vec<Value>> {
    if n > MAX_ITEMS {
        return Err(too_many(n));
    }
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| sql_err("53200", "out of memory"))?;
    Ok(v)
}

fn value_bytes(v: &Value) -> usize {
    let extra = match v {
        Value::Text(s) | Value::Char(s) => s.len(),
        Value::Bytea(b) => b.len(),
        Value::Json(j) => j.as_str().len(),
        Value::Xml(x) => x.as_str().len(),
        Value::Jsonb(j) => j.bytes().len(),
        Value::Jsonpath(p) => p.len(),
        Value::Vector(v) => v.values().len() * 4,
        Value::HalfVec(v) => v.halves().len() * 2,
        Value::SparseVec(v) => v.values().len() * 8,
        Value::Bit(b) => b.len().div_ceil(8),
        Value::Enum(e) => e.label.len(),
        Value::Multirange(m) => m.ranges().len() * 128,
        Value::Range(_) => 128,
        Value::Geo(g) => g.heap_size(),
        Value::Hstore(h) => h.memory_bytes(),
        Value::Ltree(l) => l.memory_bytes(),
        Value::Lquery(q) => q.memory_bytes(),
        Value::Ltxtquery(q) => q.memory_bytes(),
        _ => 0,
    };
    std::mem::size_of::<Value>().saturating_add(extra)
}

/// Array dimension: element count and lower index bound (default `1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Dimension {
    pub len: u32,
    pub lower: i32,
}

impl Dimension {
    /// Upper index bound (`lower - 1` for an empty dimension).
    pub fn upper(&self) -> i64 {
        i64::from(self.lower) + i64::from(self.len) - 1
    }
}

/// SQL array (`integer[]`, `text[][]`, etc.) holding element type, dimensions, and elements (`NULL` = `Value::Null`).
#[derive(Debug, Clone, PartialEq)]
pub struct Array {
    elem: DataType,
    dims: Vec<Dimension>,
    items: Vec<Value>,
    /// `int2vector` i `oidvector` z `pg_catalog`: liczby w tekście są rozdzielone spacjami (`1 2`).
    spaced: bool,
}

impl Array {
    /// Wartość typu `int2vector` albo `oidvector`: liczona od zera.
    pub(crate) fn spaced(elem: DataType, items: Vec<Value>) -> Array {
        let dims = if items.is_empty() { Vec::new() } else { vec![Dimension { len: items.len() as u32, lower: 0 }] };
        Array { elem, dims, items, spaced: true }
    }

    /// Creates a 1-D array with lower bound `1`. Element types are checked when the query executes.
    pub fn new(elem: DataType, items: Vec<Value>) -> Array {
        let dims = match items.len() {
            0 => Vec::new(),
            n => vec![Dimension { len: u32::try_from(n).unwrap_or(u32::MAX), lower: 1 }],
        };
        Array { elem: elem.element().unwrap_or(elem).general(), dims, items, spaced: false }
    }

    /// Pusta tablica.
    pub fn empty(elem: DataType) -> Array {
        Array::new(elem, Vec::new())
    }

    /// Creates an array with explicit dimensions after validating dimension count, lengths, and index bounds.
    pub fn with_dims(elem: DataType, dims: Vec<Dimension>, items: Vec<Value>) -> Result<Array> {
        check_dims(&dims, items.len())?;
        let dims = if items.is_empty() { Vec::new() } else { dims };
        Ok(Array { elem: elem.element().unwrap_or(elem).general(), dims, items, spaced: false })
    }

    /// Returns the element type (without column modifiers).
    pub fn element_type(&self) -> DataType {
        self.elem
    }

    pub fn dims(&self) -> &[Dimension] {
        &self.dims
    }

    /// Returns elements in row-major order.
    pub fn elements(&self) -> &[Value] {
        &self.items
    }

    pub fn into_elements(self) -> Vec<Value> {
        self.items
    }

    /// Kolejne elementy (`depth` = 0) albo podtablice z ostatnich `depth` wymiarów (`FOREACH ... SLICE`).
    pub(crate) fn slices(self, depth: usize) -> Result<Vec<Value>> {
        if depth == 0 {
            return Ok(self.items);
        }
        let dims = &self.dims[self.dims.len().saturating_sub(depth)..];
        let size = dims.iter().map(|d| d.len as usize).product::<usize>().max(1);
        self.items.chunks(size).map(|c| Ok(Array::with_dims(self.elem, dims.to_vec(), c.to_vec())?.into())).collect()
    }

    /// Returns the total number of elements across all dimensions.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Returns whether the array has zero elements.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(crate) fn is_spaced(&self) -> bool {
        self.spaced
    }

    /// Ta sama tablica z elementami zamienionymi przez `f` (rzutowanie) i nowym typem elementów.
    pub(crate) fn map(self, elem: DataType, mut f: impl FnMut(Value) -> Result<Value>) -> Result<Array> {
        let items = self.items.into_iter().map(|v| if v.is_null() { Ok(v) } else { f(v) }).collect::<Result<_>>()?;
        Ok(Array { elem: elem.general(), dims: self.dims, items, spaced: false })
    }

    /// Element pod indeksami (po jednym na wymiar); `None` = poza tablicą albo zła liczba indeksów (wynik NULL).
    pub(crate) fn get(&self, subscripts: &[i64]) -> Option<&Value> {
        self.offset(subscripts).map(|i| &self.items[i])
    }

    fn offset(&self, subscripts: &[i64]) -> Option<usize> {
        if subscripts.len() != self.dims.len() {
            return None;
        }
        let mut offset = 0usize;
        for (s, d) in subscripts.iter().zip(&self.dims) {
            let i = s.checked_sub(d.lower.into())?;
            if i < 0 || i >= d.len.into() {
                return None;
            }
            offset = offset * d.len as usize + i as usize;
        }
        Some(offset)
    }

    /// Wycinek `a[l:u]` (po parze na wymiar; brak granicy = granica tablicy). Wynik ma dolne indeksy 1;
    /// wycinek poza tablicą albo z inną liczbą wymiarów to pusta tablica (jak w PostgreSQL).
    pub(crate) fn slice(&self, bounds: &[(Option<i64>, Option<i64>)]) -> Array {
        let empty = || Array::empty(self.elem);
        if bounds.len() > self.dims.len() || self.dims.is_empty() {
            return empty();
        }
        // wymiary bez podanej granicy biorą cały zakres (PostgreSQL dopełnia brakujące wymiary)
        let mut ranges = Vec::with_capacity(self.dims.len());
        for (i, d) in self.dims.iter().enumerate() {
            let (l, u) = bounds.get(i).copied().unwrap_or((None, None));
            let lo = l.unwrap_or(d.lower.into()).max(d.lower.into());
            let hi = u.unwrap_or(d.upper()).min(d.upper());
            if lo > hi {
                return empty();
            }
            ranges.push((lo, hi));
        }
        let dims: Vec<Dimension> = ranges.iter().map(|&(lo, hi)| Dimension { len: (hi - lo + 1) as u32, lower: 1 }).collect();
        let mut items = Vec::with_capacity(dims.iter().map(|d| d.len as usize).product());
        let mut index: Vec<i64> = ranges.iter().map(|r| r.0).collect();
        loop {
            items.push(self.get(&index).cloned().unwrap_or(Value::Null));
            // następny indeks: ostatni wymiar najszybciej
            let mut k = index.len();
            loop {
                if k == 0 {
                    return Array { elem: self.elem, dims, items, spaced: false };
                }
                k -= 1;
                if index[k] < ranges[k].1 {
                    index[k] += 1;
                    break;
                }
                index[k] = ranges[k].0;
            }
        }
    }

    /// Przypisanie `a[i] = v` (jak w PostgreSQL): tablicę jednowymiarową (albo pustą) rozszerza, dopełniając NULL-ami;
    /// w wielowymiarowej indeks musi trafić w istniejący element.
    pub(crate) fn set(&mut self, subscripts: &[i64], v: Value) -> Result<()> {
        if self.dims.is_empty() {
            if subscripts.len() != 1 {
                return Err(sql_err("2202E", "wrong number of array subscripts"));
            }
            let lower = i32::try_from(subscripts[0]).map_err(|_| subscript_range())?;
            self.dims = vec![Dimension { len: 1, lower }];
            self.items = vec![v];
            return Ok(());
        }
        if subscripts.len() != self.dims.len() {
            return Err(sql_err("2202E", "wrong number of array subscripts"));
        }
        if let Some(i) = self.offset(subscripts) {
            self.items[i] = v;
            return Ok(());
        }
        if self.dims.len() > 1 {
            return Err(sql_err("2202E", "array subscript out of range"));
        }
        let s = subscripts[0];
        let d = self.dims[0];
        let (lower, upper) = (s.min(d.lower.into()), s.max(d.upper()));
        let lower = i32::try_from(lower).map_err(|_| subscript_range())?;
        if i32::try_from(upper).is_err() {
            return Err(subscript_range());
        }
        let len = upper - i64::from(lower) + 1;
        if len > MAX_ITEMS as i64 {
            return Err(too_many(len as usize));
        }
        let len_usize = len as usize;
        let mut items = alloc_vec(len_usize)?;
        items.resize(len_usize, Value::Null);
        let start = (i64::from(d.lower) - i64::from(lower)) as usize;
        for (i, x) in std::mem::take(&mut self.items).into_iter().enumerate() {
            items[start + i] = x;
        }
        items[(s - i64::from(lower)) as usize] = v;
        self.dims = vec![Dimension { len: len as u32, lower }];
        self.items = items;
        Ok(())
    }

    /// Przypisanie wycinka `a[l:u] = b` (elementy `b` po kolei). Tablicę jednowymiarową rozszerza jak [`Array::set`].
    pub(crate) fn set_slice(&mut self, bounds: &[(Option<i64>, Option<i64>)], source: &Array) -> Result<()> {
        if self.dims.is_empty() && bounds.len() > 1 {
            if bounds.len() > MAX_DIMS {
                let n = bounds.len();
                return Err(sql_err("54000", format!("number of array dimensions ({n}) exceeds the maximum allowed ({MAX_DIMS})")));
            }
            let mut dims = Vec::with_capacity(bounds.len());
            let mut total = 1usize;
            for &(l, u) in bounds {
                let (Some(l), Some(u)) = (l, u) else {
                    return Err(sql_err("2202E", "array slice subscript must provide both boundaries"));
                };
                if u < l {
                    return Err(sql_err("2202E", "upper bound cannot be less than lower bound"));
                }
                let lower = i32::try_from(l).map_err(|_| subscript_range())?;
                if i32::try_from(u).is_err() {
                    return Err(subscript_range());
                }
                let len = u - l + 1;
                if len > MAX_ITEMS as i64 {
                    return Err(too_many(len as usize));
                }
                total = total.checked_mul(len as usize).filter(|&n| n <= MAX_ITEMS).ok_or_else(|| too_many(MAX_ITEMS + 1))?;
                dims.push(Dimension { len: len as u32, lower });
            }
            if source.items.len() < total {
                return Err(sql_err("2202E", "source array too small"));
            }
            let mut items = alloc_vec(total)?;
            items.extend(source.items.iter().take(total).cloned());
            self.dims = dims;
            self.items = items;
            return Ok(());
        }
        if self.dims.len() > 1 || bounds.len() != 1 {
            if bounds.len() > self.dims.len() || bounds.is_empty() {
                return Err(sql_err("2202E", "wrong number of array subscripts"));
            }
            // wielowymiarowa: wycinek musi leżeć w tablicy; brakujące końcowe wymiary biorą cały zakres (jak w PostgreSQL)
            let mut targets = Vec::new();
            let ranges: Vec<(i64, i64)> = self
                .dims
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    let (l, u) = bounds.get(i).copied().unwrap_or((None, None));
                    (l.unwrap_or(d.lower.into()), u.unwrap_or(d.upper()))
                })
                .collect();
            if ranges.iter().zip(&self.dims).any(|(&(l, u), d)| l < d.lower.into() || u > d.upper() || l > u) {
                return Err(sql_err("2202E", "array subscript out of range"));
            }
            let mut index: Vec<i64> = ranges.iter().map(|r| r.0).collect();
            'outer: loop {
                targets.push(self.offset(&index).ok_or_else(|| sql_err("2202E", "array subscript out of range"))?);
                let mut k = index.len();
                loop {
                    if k == 0 {
                        break 'outer;
                    }
                    k -= 1;
                    if index[k] < ranges[k].1 {
                        index[k] += 1;
                        break;
                    }
                    index[k] = ranges[k].0;
                }
            }
            if source.items.len() < targets.len() {
                return Err(sql_err("2202E", "source array too small"));
            }
            for (t, v) in targets.into_iter().zip(&source.items) {
                self.items[t] = v.clone();
            }
            return Ok(());
        }
        let (l, u) = bounds[0];
        let (l, u) = match self.dims.first() {
            Some(d) => (l.unwrap_or(d.lower.into()), u.unwrap_or(d.upper())),
            None => match (l, u) {
                (Some(l), Some(u)) => (l, u),
                _ => return Err(sql_err("2202E", "array slice subscript must provide both boundaries")),
            },
        };
        if u < l {
            return Err(sql_err("2202E", "upper bound cannot be less than lower bound"));
        }
        let lower_bound = i32::try_from(l).map_err(|_| subscript_range())?;
        if i32::try_from(u).is_err() {
            return Err(subscript_range());
        }
        let count_i64 = u - l + 1;
        if count_i64 > MAX_ITEMS as i64 {
            return Err(too_many(count_i64 as usize));
        }
        let count = count_i64 as usize;
        if source.items.len() < count {
            return Err(sql_err("2202E", "source array too small"));
        }
        match self.dims.first().copied() {
            None => {
                let mut items = alloc_vec(count)?;
                items.extend(source.items.iter().take(count).cloned());
                self.dims = vec![Dimension { len: count as u32, lower: lower_bound }];
                self.items = items;
            }
            Some(d) if l >= i64::from(d.lower) && u <= d.upper() => {
                let start = (l - i64::from(d.lower)) as usize;
                for (k, v) in source.items.iter().take(count).enumerate() {
                    self.items[start + k] = v.clone();
                }
            }
            Some(d) => {
                let new_lower = l.min(d.lower.into());
                let new_upper = u.max(d.upper());
                let new_lower_i32 = i32::try_from(new_lower).map_err(|_| subscript_range())?;
                if i32::try_from(new_upper).is_err() {
                    return Err(subscript_range());
                }
                let new_len_i64 = new_upper - new_lower + 1;
                if new_len_i64 > MAX_ITEMS as i64 {
                    return Err(too_many(new_len_i64 as usize));
                }
                let new_len = new_len_i64 as usize;
                let mut items = alloc_vec(new_len)?;
                items.resize(new_len, Value::Null);
                let old_start = (i64::from(d.lower) - new_lower) as usize;
                for (i, x) in std::mem::take(&mut self.items).into_iter().enumerate() {
                    items[old_start + i] = x;
                }
                let dst_start = (l - new_lower) as usize;
                for (k, v) in source.items.iter().take(count).enumerate() {
                    items[dst_start + k] = v.clone();
                }
                self.dims = vec![Dimension { len: new_len as u32, lower: new_lower_i32 }];
                self.items = items;
            }
        }
        Ok(())
    }

    /// Dopisuje klucz (kolejność jak `array_cmp` w PostgreSQL – opis na początku modułu).
    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        self.push_key_with(out, &Collation::default());
    }

    pub(crate) fn push_key_with(&self, out: &mut Vec<u8>, coll: &Collation) {
        for v in &self.items {
            super::codec::push_nullable_collated(out, v, coll);
        }
        out.push(0);
        out.push(self.dims.len() as u8);
        for d in &self.dims {
            out.extend(d.len.to_be_bytes());
        }
        for d in &self.dims {
            out.extend((d.lower as u32 ^ 1 << 31).to_be_bytes());
        }
    }

    // ------------------------------------------------------------ funkcje i operatory (krok 2a)

    /// `array_append(a, v)` / `a || v`: dopisuje element na końcu tablicy jednowymiarowej (lub pustej).
    pub(crate) fn append(&self, v: Value) -> Result<Array> {
        if self.dims.len() > 1 {
            return Err(sql_err("22000", "argument must be empty or one-dimensional array"));
        }
        let lower = self.dims.first().map_or(1, |d| d.lower);
        let mut items = self.items.clone();
        items.push(v);
        let dims = vec![Dimension { len: u32::try_from(items.len()).map_err(|_| too_many(items.len()))?, lower }];
        Array::with_dims(self.elem, dims, items)
    }

    /// `array_prepend(v, a)` / `v || a`: dopisuje element na początku tablicy jednowymiarowej (zachowuje dolny indeks).
    pub(crate) fn prepend(&self, v: Value) -> Result<Array> {
        if self.dims.len() > 1 {
            return Err(sql_err("22000", "argument must be empty or one-dimensional array"));
        }
        let lower = self.dims.first().map_or(1, |d| d.lower);
        let mut items = Vec::with_capacity(self.items.len() + 1);
        items.push(v);
        items.extend(self.items.iter().cloned());
        let dims = vec![Dimension { len: u32::try_from(items.len()).map_err(|_| too_many(items.len()))?, lower }];
        Array::with_dims(self.elem, dims, items)
    }

    /// `array_cat(a, b)` / `a || b`: łączy dwie tablice o zgodnych wymiarach (lub różniących się o 1).
    pub(crate) fn cat(&self, other: &Array) -> Result<Array> {
        if self.dims.is_empty() {
            return Ok(other.clone());
        }
        if other.dims.is_empty() {
            return Ok(self.clone());
        }
        let mismatch = || sql_err("2202E", "cannot concatenate incompatible arrays");
        let same_lens = |a: &[Dimension], b: &[Dimension]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.len == y.len);
        let dims = if self.dims.len() == other.dims.len() {
            if !same_lens(&self.dims[1..], &other.dims[1..]) {
                return Err(mismatch());
            }
            let mut d = self.dims.clone();
            d[0].len = d[0].len.checked_add(other.dims[0].len).ok_or_else(|| too_many(MAX_ITEMS + 1))?;
            d
        } else if self.dims.len() == other.dims.len() + 1 {
            if !same_lens(&self.dims[1..], &other.dims) {
                return Err(mismatch());
            }
            let mut d = self.dims.clone();
            d[0].len = d[0].len.checked_add(1).ok_or_else(|| too_many(MAX_ITEMS + 1))?;
            d
        } else if self.dims.len() + 1 == other.dims.len() {
            if !same_lens(&self.dims, &other.dims[1..]) {
                return Err(mismatch());
            }
            let mut d = other.dims.clone();
            d[0].len = d[0].len.checked_add(1).ok_or_else(|| too_many(MAX_ITEMS + 1))?;
            d
        } else {
            return Err(mismatch());
        };
        let total = self.items.len().checked_add(other.items.len()).ok_or_else(|| too_many(MAX_ITEMS + 1))?;
        let mut items = alloc_vec(total)?;
        items.extend(self.items.iter().cloned());
        items.extend(other.items.iter().cloned());
        Array::with_dims(self.elem, dims, items)
    }

    /// `a @> b`: każdy element `b` występuje w `a` (NULL nigdy nie jest równy niczemu, jak w PostgreSQL).
    pub(crate) fn contains_with(&self, other: &Array, coll: &Collation) -> bool {
        other.items.iter().all(|y| {
            !y.is_null() && self.items.iter().any(|x| !x.is_null() && coll.compare_value(x, y) == Ordering::Equal)
        })
    }

    /// `a && b`: istnieje element różny od NULL wspólny dla obu tablic.
    pub(crate) fn overlaps_with(&self, other: &Array, coll: &Collation) -> bool {
        self.items.iter().any(|x| {
            !x.is_null() && other.items.iter().any(|y| !x.is_null() && !y.is_null() && coll.compare_value(x, y) == Ordering::Equal)
        })
    }

    /// `array_ndims(a)`: liczba wymiarów albo `None` dla pustej tablicy.
    pub(crate) fn ndims(&self) -> Option<i32> {
        (!self.dims.is_empty()).then_some(self.dims.len() as i32)
    }

    /// `array_dims(a)`: tekst jak `[1:3]` lub `[1:2][1:3]`, albo `None` dla pustej tablicy.
    pub(crate) fn dims_text(&self) -> Option<String> {
        if self.dims.is_empty() {
            return None;
        }
        let mut s = String::new();
        for d in &self.dims {
            use fmt::Write;
            let _ = write!(s, "[{}:{}]", d.lower, d.upper());
        }
        Some(s)
    }

    fn dim(&self, n: i32) -> Option<Dimension> {
        usize::try_from(n.checked_sub(1)?).ok().and_then(|i| self.dims.get(i).copied())
    }

    pub(crate) fn lower(&self, dim: i32) -> Option<i32> {
        self.dim(dim).map(|d| d.lower)
    }

    pub(crate) fn upper(&self, dim: i32) -> Option<i32> {
        self.dim(dim).map(|d| d.upper() as i32)
    }

    pub(crate) fn length(&self, dim: i32) -> Option<i32> {
        self.dim(dim).map(|d| d.len as i32)
    }

    pub(crate) fn cardinality(&self) -> i32 {
        self.items.len() as i32
    }

    /// `array_position(a, elem [, start])`: pierwszy indeks elementu w tablicy 1D (NULL pasuje do NULL).
    pub(crate) fn position_with(&self, needle: &Value, start: Option<i32>, coll: &Collation) -> Result<Option<i32>> {
        if self.dims.len() > 1 {
            return Err(sql_err("0A000", "searching for elements in multidimensional arrays is not supported"));
        }
        let Some(d) = self.dims.first() else { return Ok(None) };
        let skip = match start {
            Some(s) if i64::from(s) > i64::from(d.lower) => (i64::from(s) - i64::from(d.lower)) as usize,
            _ => 0,
        };
        for (i, v) in self.items.iter().enumerate().skip(skip) {
            if same_element(v, needle, coll) {
                return Ok(Some((i64::from(d.lower) + i as i64) as i32));
            }
        }
        Ok(None)
    }

    /// `width_bucket(x, progi)`: ile progów (posortowanych rosnąco) jest nie większych niż `x`.
    pub(crate) fn width_bucket_with(&self, x: &Value, coll: &Collation) -> Result<i32> {
        if self.dims.len() > 1 {
            return Err(sql_err("2202E", "thresholds must be one-dimensional array"));
        }
        if self.items.iter().any(Value::is_null) {
            return Err(sql_err("22004", "thresholds array must not contain NULLs"));
        }
        Ok(self.items.partition_point(|t| coll.compare_value(t, x).is_le()) as i32)
    }

    /// `array_positions(a, elem)`: wszystkie indeksy pasujących elementów w tablicy 1D (jako `int[]`).
    pub(crate) fn positions_with(&self, needle: &Value, coll: &Collation) -> Result<Array> {
        if self.dims.len() > 1 {
            return Err(sql_err("0A000", "searching for elements in multidimensional arrays is not supported"));
        }
        let Some(d) = self.dims.first() else { return Ok(Array::empty(DataType::Integer)) };
        let mut out = Vec::new();
        for (i, v) in self.items.iter().enumerate() {
            if same_element(v, needle, coll) {
                out.push(Value::Integer((i64::from(d.lower) + i as i64) as i32));
            }
        }
        Ok(Array::new(DataType::Integer, out))
    }

    /// `array_remove(a, elem)`: usuwa wszystkie wystąpienia `elem` z tablicy 1D (zachowuje dolny indeks).
    pub(crate) fn remove_with(&self, needle: &Value, coll: &Collation) -> Result<Array> {
        if self.dims.len() > 1 {
            return Err(sql_err("0A000", "removing elements from multidimensional arrays is not supported"));
        }
        let Some(d) = self.dims.first() else { return Ok(Array::empty(self.elem)) };
        let items: Vec<Value> = self.items.iter().filter(|v| !same_element(v, needle, coll)).cloned().collect();
        if items.is_empty() {
            return Ok(Array::empty(self.elem));
        }
        Array::with_dims(self.elem, vec![Dimension { len: items.len() as u32, lower: d.lower }], items)
    }

    /// `array_replace(a, old, new)`: zamienia wszystkie wystąpienia `old` na `new` (dowolne wymiary).
    pub(crate) fn replace_with(&self, old: &Value, new: &Value, coll: &Collation) -> Array {
        let items = self.items.iter().map(|v| if same_element(v, old, coll) { new.clone() } else { v.clone() }).collect();
        Array { elem: self.elem, dims: self.dims.clone(), items, spaced: false }
    }

    /// `array_to_string(a, delim [, null_str])`.
    pub(crate) fn to_string_with(&self, delim: &str, null_str: Option<&str>) -> String {
        let mut out = String::new();
        let mut first = true;
        for v in &self.items {
            let piece: Cow<'_, str> = if v.is_null() {
                let Some(n) = null_str else { continue };
                Cow::Borrowed(n)
            } else {
                element_text(v)
            };
            if !first {
                out.push_str(delim);
            }
            first = false;
            out.push_str(&piece);
        }
        out
    }

    /// `string_to_array(s, delim [, null_str])`.
    pub(crate) fn from_string_with(s: &str, delim: Option<&str>, null_str: Option<&str>, coll: &Collation) -> Result<Array> {
        if s.is_empty() {
            return Ok(Array::empty(DataType::Text));
        }
        let to_val = |part: &str| match null_str {
            Some(n) if coll.compare_str(part, n).is_eq() => Value::Null,
            _ => Value::Text(part.to_string()),
        };
        let mut items = Vec::new();
        match delim {
            None => {
                for c in s.chars() {
                    if items.len() >= MAX_ITEMS {
                        return Err(too_many(items.len() + 1));
                    }
                    let mut buf = [0u8; 4];
                    items.push(to_val(c.encode_utf8(&mut buf)));
                }
            }
            Some("") => items.push(to_val(s)),
            Some(d) => {
                for part in coll.split(s, d)? {
                    if items.len() >= MAX_ITEMS {
                        return Err(too_many(items.len() + 1));
                    }
                    items.push(to_val(part));
                }
            }
        }
        Ok(Array::new(DataType::Text, items))
    }

    /// `array_fill(val, dims [, lowers])`.
    pub(crate) fn fill(elem: DataType, val: Value, dims_arr: &Array, lowers_arr: Option<&Array>) -> Result<Array> {
        if dims_arr.dims.len() > 1 {
            return Err(sql_err("2202E", "wrong number of array subscripts"));
        }
        if let Some(l) = lowers_arr
            && (l.dims.len() > 1 || l.items.len() != dims_arr.items.len())
        {
            return Err(sql_err("2202E", "wrong number of array subscripts"));
        }
        if dims_arr.items.len() > MAX_DIMS {
            let n = dims_arr.items.len();
            return Err(sql_err("54000", format!("number of array dimensions ({n}) exceeds the maximum allowed ({MAX_DIMS})")));
        }
        let mut raw = Vec::with_capacity(dims_arr.items.len());
        let mut zero = false;
        for (i, d) in dims_arr.items.iter().enumerate() {
            let Some(len) = d.as_i64() else {
                return Err(sql_err("22004", "dimension values cannot be null"));
            };
            if len < 0 {
                return Err(sql_err("54000", "dimension value cannot be negative"));
            }
            let lower = match lowers_arr {
                None => 1,
                Some(l) => match l.items[i].as_i64() {
                    Some(v) => i32::try_from(v).map_err(|_| subscript_range())?,
                    None => return Err(sql_err("22004", "dimension values cannot be null")),
                },
            };
            if len == 0 {
                zero = true;
            }
            raw.push((len, lower));
        }
        if raw.is_empty() || zero {
            return Ok(Array::empty(elem));
        }
        let mut dims = Vec::with_capacity(raw.len());
        let mut total = 1usize;
        for (len, lower) in raw {
            let len_u32 = u32::try_from(len).map_err(|_| too_many(MAX_ITEMS + 1))?;
            total = total.checked_mul(len as usize).filter(|&n| n <= MAX_ITEMS).ok_or_else(|| too_many(MAX_ITEMS + 1))?;
            dims.push(Dimension { len: len_u32, lower });
        }
        check_dims(&dims, total)?;
        if total.saturating_mul(value_bytes(&val)) > MAX_ARRAY_BYTES {
            return Err(too_many(total));
        }
        let mut items = alloc_vec(total)?;
        items.resize(total, val);
        Ok(Array { elem: elem.element().unwrap_or(elem).general(), dims, items, spaced: false })
    }

    /// `trim_array(a, n)`: usuwa `n` ostatnich elementów wzdłuż pierwszego wymiaru.
    pub(crate) fn trim(&self, n: i32) -> Result<Array> {
        let len = self.dims.first().map_or(0, |d| d.len as i64);
        if i64::from(n) < 0 || i64::from(n) > len {
            return Err(sql_err("2202E", format!("number of elements to trim must be between 0 and {len}")));
        }
        if n == 0 || self.dims.is_empty() {
            return Ok(self.clone());
        }
        let new_len = (len - i64::from(n)) as u32;
        if new_len == 0 {
            return Ok(Array::empty(self.elem));
        }
        let stride = self.items.len() / self.dims[0].len as usize;
        let mut dims = self.dims.clone();
        dims[0].len = new_len;
        // jak w PostgreSQL (`trim_array` używa wycinka): wynik ma dolne indeksy 1
        for d in &mut dims {
            d.lower = 1;
        }
        let items = self.items[..new_len as usize * stride].to_vec();
        Ok(Array { elem: self.elem, dims, items, spaced: false })
    }

    /// `array_reverse(a)`: odwraca plastry wzdłuż pierwszego wymiaru.
    pub(crate) fn reverse(&self) -> Array {
        if self.dims.is_empty() || self.dims[0].len <= 1 {
            return self.clone();
        }
        let stride = self.items.len() / self.dims[0].len as usize;
        let mut items = Vec::with_capacity(self.items.len());
        for chunk in self.items.chunks_exact(stride).rev() {
            items.extend_from_slice(chunk);
        }
        Array { elem: self.elem, dims: self.dims.clone(), items, spaced: false }
    }

    /// `array_sort(a, desc, nulls_first)`: sortuje plastry wzdłuż pierwszego wymiaru.
    pub(crate) fn sort_with(&self, desc: bool, nulls_first: bool, coll: &Collation) -> Array {
        if self.dims.is_empty() || self.dims[0].len <= 1 {
            return self.clone();
        }
        if self.dims.len() == 1 {
            let mut items = self.items.clone();
            items.sort_by(|a, b| match (a.is_null(), b.is_null()) {
                (true, true) => Ordering::Equal,
                (true, false) => if nulls_first { Ordering::Less } else { Ordering::Greater },
                (false, true) => if nulls_first { Ordering::Greater } else { Ordering::Less },
                (false, false) => if desc { coll.compare_value(b, a) } else { coll.compare_value(a, b) },
            });
            return Array { elem: self.elem, dims: self.dims.clone(), items, spaced: false };
        }
        let stride = self.items.len() / self.dims[0].len as usize;
        let mut slices: Vec<&[Value]> = self.items.chunks_exact(stride).collect();
        slices.sort_by(|a, b| {
            let o = compare_slice(a, b, coll);
            if desc { o.reverse() } else { o }
        });
        let mut items = Vec::with_capacity(self.items.len());
        for s in slices {
            items.extend_from_slice(s);
        }
        Array { elem: self.elem, dims: self.dims.clone(), items, spaced: false }
    }

    /// `array_shuffle(a)`: losowo tasuje plastry wzdłuż pierwszego wymiaru.
    pub(crate) fn shuffle(&self) -> Result<Array> {
        if self.dims.is_empty() || self.dims[0].len <= 1 {
            return Ok(self.clone());
        }
        let count = self.dims[0].len as usize;
        let stride = self.items.len() / count;
        let mut order: Vec<usize> = (0..count).collect();
        for i in (1..count).rev() {
            let j = random_below(i + 1)?;
            order.swap(i, j);
        }
        let mut items = Vec::with_capacity(self.items.len());
        for idx in order {
            items.extend_from_slice(&self.items[idx * stride..(idx + 1) * stride]);
        }
        Ok(Array { elem: self.elem, dims: self.dims.clone(), items, spaced: false })
    }

    /// `array_sample(a, n)`: losuje `n` plastrów bez powtórzeń wzdłuż pierwszego wymiaru.
    pub(crate) fn sample(&self, n: i32) -> Result<Array> {
        if n < 0 {
            return Err(sql_err("22023", "sample size must not be negative"));
        }
        if n == 0 || self.dims.is_empty() {
            return Ok(Array::empty(self.elem));
        }
        let count = self.dims[0].len as usize;
        let take = (n as usize).min(count);
        let stride = self.items.len() / count;
        let mut order: Vec<usize> = (0..count).collect();
        for i in 0..take {
            let j = i + random_below(count - i)?;
            order.swap(i, j);
        }
        let mut items = Vec::with_capacity(take * stride);
        for &idx in &order[..take] {
            items.extend_from_slice(&self.items[idx * stride..(idx + 1) * stride]);
        }
        let mut dims = self.dims.clone();
        dims[0] = Dimension { len: take as u32, lower: 1 };
        Ok(Array { elem: self.elem, dims, items, spaced: false })
    }

    /// Dokłada skalarny element (używane przez `array_agg(skalar)`).
    pub(crate) fn push_scalar(&mut self, v: Value) -> Result<()> {
        if self.items.len() >= MAX_ITEMS {
            return Err(too_many(self.items.len() + 1));
        }
        self.items.push(v);
        if self.dims.is_empty() {
            self.dims.push(Dimension { len: 1, lower: 1 });
        } else {
            self.dims[0].len += 1;
        }
        Ok(())
    }

    /// Dokłada tablicę o wymiar mniejszą (używane przez `array_agg(tablica)`).
    pub(crate) fn push_array(&mut self, other: &Array, first: bool) -> Result<()> {
        if other.dims.is_empty() {
            return if self.dims.is_empty() {
                Ok(())
            } else {
                Err(sql_err("2202E", "cannot accumulate arrays of different dimensionality"))
            };
        }
        if self.dims.is_empty() {
            if !first {
                return Err(sql_err("2202E", "cannot accumulate arrays of different dimensionality"));
            }
            if other.dims.len() + 1 > MAX_DIMS {
                let n = other.dims.len() + 1;
                return Err(sql_err("54000", format!("number of array dimensions ({n}) exceeds the maximum allowed ({MAX_DIMS})")));
            }
            let mut dims = Vec::with_capacity(other.dims.len() + 1);
            dims.push(Dimension { len: 1, lower: 1 });
            dims.extend_from_slice(&other.dims);
            self.dims = dims;
            self.items.extend(other.items.iter().cloned());
            return Ok(());
        }
        if self.dims[1..] != other.dims[..] {
            return Err(sql_err("2202E", "cannot accumulate arrays of different dimensionality"));
        }
        let total = self.items.len().checked_add(other.items.len()).ok_or_else(|| too_many(MAX_ITEMS + 1))?;
        if total > MAX_ITEMS {
            return Err(too_many(total));
        }
        self.dims[0].len += 1;
        self.items.extend(other.items.iter().cloned());
        Ok(())
    }
}

/// Równość elementów jak `IS NOT DISTINCT FROM` (NULL równy NULL).
fn same_element(a: &Value, b: &Value, coll: &Collation) -> bool {
    match (a.is_null(), b.is_null()) {
        (true, true) => true,
        (false, false) => coll.compare_value(a, b) == Ordering::Equal,
        _ => false,
    }
}

/// Porównanie dwóch równych długością plastrów (NULL większy od wartości, jak w `array_cmp`).
fn compare_slice(a: &[Value], b: &[Value], coll: &Collation) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let o = match (x.is_null(), y.is_null()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => coll.compare_value(x, y),
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    Ordering::Equal
}

/// Losowa liczba z `0..bound` z `getrandom` (bez biasu modulo).
fn random_below(bound: usize) -> Result<usize> {
    let b = bound as u64;
    let limit = u64::MAX - (u64::MAX % b);
    let mut buf = [0u8; 8];
    loop {
        getrandom::fill(&mut buf).map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
        let v = u64::from_le_bytes(buf);
        if v < limit {
            return Ok((v % b) as usize);
        }
    }
}

/// Tablica o wymiar większa z tablic `parts` (`ARRAY[ARRAY[1, 2], ARRAY[3, 4]]` i `ARRAY(SELECT tablica ...)`).
/// Wszystkie części muszą mieć te same wymiary i dolne indeksy. `ARRAY[...]` pomija NULL-e i puste tablice, ale tylko
/// gdy wszystkie są takie (wynik pusty); `ARRAY(SELECT ...)` ich nie przyjmuje – komunikaty jak w PostgreSQL.
pub(crate) fn stack(elem: DataType, parts: Vec<Option<Array>>, select: bool) -> Result<Array> {
    let mismatch = || {
        let msg = if select { "cannot accumulate arrays of different dimensionality" } else { "multidimensional arrays must have array expressions with matching dimensions" };
        sql_err("2202E", msg)
    };
    let count = parts.len();
    let mut shape: Option<Vec<Dimension>> = None;
    let mut empty = false;
    let mut items = Vec::new();
    for p in parts {
        let a = match p {
            None if select => return Err(sql_err("22004", "cannot accumulate null arrays")),
            Some(a) if a.dims.is_empty() && select => return Err(sql_err("2202E", "cannot accumulate empty arrays")),
            Some(a) if !a.dims.is_empty() => a,
            _ => {
                empty = true;
                continue;
            }
        };
        match &shape {
            None => {
                if a.dims.len() + 1 > MAX_DIMS {
                    let n = a.dims.len() + 1;
                    return Err(sql_err("54000", format!("number of array dimensions ({n}) exceeds the maximum allowed ({MAX_DIMS})")));
                }
                shape = Some(a.dims.clone());
            }
            Some(d) if *d != a.dims => return Err(mismatch()),
            Some(_) => {}
        }
        let next = items.len().checked_add(a.items.len()).ok_or_else(|| too_many(MAX_ITEMS + 1))?;
        if next > MAX_ITEMS {
            return Err(too_many(next));
        }
        items.extend(a.items);
    }
    let Some(inner) = shape else { return Ok(Array::empty(elem)) };
    if empty {
        return Err(mismatch());
    }
    let mut dims = vec![Dimension { len: u32::try_from(count).map_err(|_| too_many(count))?, lower: 1 }];
    dims.extend(inner);
    Array::with_dims(elem, dims, items)
}

pub(crate) fn subscript_range() -> Error {
    sql_err("2202E", "array subscript out of range")
}

fn too_many(n: usize) -> Error {
    sql_err("54000", format!("array size exceeds the maximum allowed ({MAX_ITEMS})")).with_detail(format!("{n} elements"))
}

/// Sprawdza wymiary względem liczby elementów.
pub(crate) fn check_dims(dims: &[Dimension], items: usize) -> Result<()> {
    if dims.len() > MAX_DIMS {
        return Err(sql_err("54000", format!("number of array dimensions ({}) exceeds the maximum allowed ({MAX_DIMS})", dims.len())));
    }
    if items > MAX_ITEMS {
        return Err(too_many(items));
    }
    let mut product = 1usize;
    for d in dims {
        product = product.saturating_mul(d.len as usize);
        if d.upper() > i64::from(i32::MAX) {
            return Err(sql_err("54000", "array upper bound is too large"));
        }
    }
    let expected = if dims.is_empty() { 0 } else { product };
    if expected != items {
        return Err(sql_err("2202E", "array dimensions do not match the number of elements"));
    }
    Ok(())
}

/// Porównanie jak `array_cmp`: elementy po kolei (NULL większy od wartości, dwa NULL-e równe), potem liczba
/// elementów, liczba wymiarów, wymiary i dolne indeksy.
pub(crate) fn compare_arrays(a: &Array, b: &Array) -> Ordering {
    a.compare_with(b, &Collation::default())
}

impl Array {
    pub(crate) fn compare_with(&self, b: &Array, coll: &Collation) -> Ordering {
        for (x, y) in self.items.iter().zip(&b.items) {
            let o = match (x.is_null(), y.is_null()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => coll.compare_value(x, y),
            };
            if o != Ordering::Equal {
                return o;
            }
        }
        self.items
            .len()
            .cmp(&b.items.len())
            .then(self.dims.len().cmp(&b.dims.len()))
            // jak `array_cmp`: najpierw długości wszystkich wymiarów, potem dolne indeksy
            .then_with(|| self.dims.iter().map(|d| d.len).cmp(b.dims.iter().map(|d| d.len)))
            .then_with(|| self.dims.iter().map(|d| d.lower).cmp(b.dims.iter().map(|d| d.lower)))
    }
}

// ---------------------------------------------------------------- tekst

pub(super) fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0B' | '\x0C')
}

/// Tekst elementu tak, jak go pisze PostgreSQL (`boolean` jako `t`/`f`).
pub(super) fn element_text(v: &Value) -> Cow<'_, str> {
    match v {
        Value::Boolean(b) => Cow::Borrowed(if *b { "t" } else { "f" }),
        Value::Text(s) | Value::Char(s) => Cow::Borrowed(s),
        v => Cow::Owned(v.to_string()),
    }
}

impl fmt::Display for Array {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.spaced {
            for (i, v) in self.items.iter().enumerate() {
                write!(f, "{}{v}", if i > 0 { " " } else { "" })?;
            }
            return Ok(());
        }
        if self.dims.is_empty() {
            return f.write_str("{}");
        }
        if self.dims.iter().any(|d| d.lower != 1) {
            for d in &self.dims {
                write!(f, "[{}:{}]", d.lower, d.upper())?;
            }
            f.write_str("=")?;
        }
        let mut next = 0;
        self.write_level(f, 0, &mut next)
    }
}

/// Znak między elementami: `,`, a dla `box` `;`, bo w tekście prostokąta jest przecinek.
fn delimiter(element: DataType) -> char {
    if element.storage_type() == DataType::Geo(super::geo::GeoKind::Box) { ';' } else { ',' }
}

impl Array {
    fn write_level(&self, f: &mut fmt::Formatter<'_>, depth: usize, next: &mut usize) -> fmt::Result {
        let delimiter = delimiter(self.elem);
        f.write_str("{")?;
        for i in 0..self.dims[depth].len {
            if i > 0 {
                fmt::Write::write_char(f, delimiter)?;
            }
            if depth + 1 < self.dims.len() {
                self.write_level(f, depth + 1, next)?;
                continue;
            }
            let v = &self.items[*next];
            *next += 1;
            if v.is_null() {
                f.write_str("NULL")?;
                continue;
            }
            let s = element_text(v);
            let quote = s.is_empty()
                || s.eq_ignore_ascii_case("null")
                || s.contains(|c: char| matches!(c, '"' | '\\' | '{' | '}') || c == delimiter || is_space(c));
            if !quote {
                f.write_str(&s)?;
                continue;
            }
            f.write_str("\"")?;
            for c in s.chars() {
                if matches!(c, '"' | '\\') {
                    f.write_str("\\")?;
                }
                write!(f, "{c}")?;
            }
            f.write_str("\"")?;
        }
        f.write_str("}")
    }
}

/// Czyta tablicę z tekstu (`array_in`); elementy czyta wejście typu `elem` (z jego parametrami, np. `varchar(5)`).
pub(crate) fn parse(s: &str, elem: DataType) -> Result<Array> {
    let mut p = TextParser { s, i: 0, delimiter: delimiter(elem) };
    let (dims, raw) = p.structure()?;
    let mut items = Vec::with_capacity(raw.len());
    for r in raw {
        items.push(match r {
            None => Value::Null,
            Some(text) => parse_text(&text, elem)?,
        });
    }
    let dims = if items.is_empty() { Vec::new() } else { dims };
    check_dims(&dims, items.len())?;
    Ok(Array { elem: elem.general(), dims, items, spaced: false })
}

struct TextParser<'a> {
    s: &'a str,
    i: usize,
    delimiter: char,
}

impl TextParser<'_> {
    fn malformed(&self, detail: &str) -> Error {
        sql_err("22P02", format!("malformed array literal: \"{}\"", self.s)).with_detail(detail.to_string())
    }

    fn peek(&self) -> Option<char> {
        self.s[self.i..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(is_space) {
            self.i += 1;
        }
    }

    fn unexpected(&self, c: Option<char>) -> Error {
        match c {
            Some(c) => self.malformed(&format!("Unexpected \"{c}\" character.")),
            None => self.malformed("Unexpected end of input."),
        }
    }

    /// Liczba całkowita w deklaracji wymiarów.
    fn int(&mut self) -> Result<i32> {
        self.skip_space();
        let start = self.i;
        if matches!(self.peek(), Some('+' | '-')) {
            self.i += 1;
        }
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        let text = &self.s[start..self.i];
        if !text.bytes().any(|b| b.is_ascii_digit()) {
            return Err(self.malformed("\"[\" must introduce explicitly-specified array dimensions."));
        }
        text.parse::<i32>().map_err(|_| sql_err("22003", format!("value \"{text}\" is out of range for type integer")))
    }

    /// `[l:u]` albo `[u]` powtórzone, potem `=`.
    fn declared(&mut self) -> Result<Vec<Dimension>> {
        let mut dims = Vec::new();
        loop {
            self.skip_space();
            if !self.eat('[') {
                break;
            }
            if dims.len() == MAX_DIMS {
                return Err(sql_err("54000", format!("number of array dimensions exceeds the maximum allowed ({MAX_DIMS})")));
            }
            let first = self.int()?;
            self.skip_space();
            let (lower, upper) = if self.eat(':') {
                let u = self.int()?;
                self.skip_space();
                (first, u)
            } else {
                (1, first)
            };
            if !self.eat(']') {
                return Err(self.malformed("Missing \"]\" after array dimensions."));
            }
            if upper < lower {
                return Err(sql_err("2202E", "upper bound cannot be less than lower bound"));
            }
            let len = i64::from(upper) - i64::from(lower) + 1;
            if len > MAX_ITEMS as i64 {
                return Err(too_many(len as usize));
            }
            dims.push(Dimension { len: len as u32, lower });
        }
        if !self.eat('=') {
            return Err(self.malformed("Missing \"=\" after array dimensions."));
        }
        Ok(dims)
    }

    /// Cały tekst: wymiary i elementy (`None` = NULL) w kolejności wierszowej.
    fn structure(&mut self) -> Result<(Vec<Dimension>, Vec<Option<String>>)> {
        self.skip_space();
        let declared = match self.peek() {
            Some('[') => Some(self.declared()?),
            _ => None,
        };
        self.skip_space();
        if !self.eat('{') {
            return Err(self.malformed("Array value must start with \"{\" or dimension information."));
        }
        let mut shape: Vec<Option<u32>> = Vec::new();
        let mut leaf: Option<usize> = None;
        let mut items = Vec::new();
        self.level(0, &mut shape, &mut leaf, &mut items)?;
        self.skip_space();
        if self.i < self.s.len() {
            return Err(self.malformed("Junk after closing right brace."));
        }
        let ndims = leaf.map_or(0, |l| l + 1);
        let found: Vec<Dimension> = shape[..ndims].iter().map(|n| Dimension { len: n.unwrap_or(0), lower: 1 }).collect();
        match declared {
            None => Ok((found, items)),
            Some(d) => {
                let matches = d.len() == found.len() && d.iter().zip(&found).all(|(a, b)| a.len == b.len);
                if !matches {
                    return Err(self.malformed("Specified array dimensions do not match array contents."));
                }
                Ok((d, items))
            }
        }
    }

    /// Poziom zagnieżdżenia po `{`: same podtablice albo same elementy, długość równa na całym poziomie.
    fn level(&mut self, depth: usize, shape: &mut Vec<Option<u32>>, leaf: &mut Option<usize>, items: &mut Vec<Option<String>>) -> Result<()> {
        if depth >= MAX_DIMS {
            return Err(sql_err("54000", format!("number of array dimensions exceeds the maximum allowed ({MAX_DIMS})")));
        }
        if shape.len() <= depth {
            shape.push(None);
        }
        let mut count = 0u32;
        self.skip_space();
        if !self.eat('}') {
            loop {
                self.skip_space();
                if self.eat('{') {
                    if leaf.is_some_and(|l| l <= depth) {
                        return Err(self.malformed("Unexpected \"{\" character."));
                    }
                    self.level(depth + 1, shape, leaf, items)?;
                } else {
                    if leaf.is_some_and(|l| l != depth) {
                        return Err(self.malformed("Unexpected array element."));
                    }
                    *leaf = Some(depth);
                    items.push(self.element()?);
                    if items.len() > MAX_ITEMS {
                        return Err(too_many(items.len()));
                    }
                }
                count += 1;
                self.skip_space();
                match self.bump() {
                    Some(c) if c == self.delimiter => continue,
                    Some('}') => break,
                    c => return Err(self.unexpected(c)),
                }
            }
        }
        if count == 0 && depth > 0 {
            return Err(self.malformed("Unexpected \"}\" character."));
        }
        match shape[depth] {
            None => shape[depth] = Some(count),
            Some(n) if n == count => {}
            Some(_) => return Err(self.malformed("Multidimensional arrays must have sub-arrays with matching dimensions.")),
        }
        Ok(())
    }

    /// Jeden element: w cudzysłowie albo bez (wtedy białe znaki na brzegach są pomijane, a `NULL` to NULL).
    fn element(&mut self) -> Result<Option<String>> {
        let mut out = String::new();
        if self.eat('"') {
            loop {
                match self.bump() {
                    Some('"') => break,
                    Some('\\') => out.push(self.bump().ok_or_else(|| self.unexpected(None))?),
                    Some(c) => out.push(c),
                    None => return Err(self.unexpected(None)),
                }
            }
            self.skip_space();
            if !self.peek().is_some_and(|c| c == '}' || c == self.delimiter) {
                return Err(self.malformed("Incorrectly quoted array element."));
            }
            return Ok(Some(out));
        }
        let mut keep = 0; // długość bez białych znaków na końcu (znak po `\` zostaje)
        let mut escaped = false;
        loop {
            match self.peek() {
                Some(c) if c == '}' || c == self.delimiter => break,
                None => return Err(self.unexpected(None)),
                Some(c @ ('"' | '{')) => return Err(self.unexpected(Some(c))),
                Some('\\') => {
                    self.i += 1;
                    out.push(self.bump().ok_or_else(|| self.unexpected(None))?);
                    keep = out.len();
                    escaped = true;
                }
                Some(c) => {
                    self.i += c.len_utf8();
                    out.push(c);
                    if !is_space(c) {
                        keep = out.len();
                    }
                }
            }
        }
        out.truncate(keep);
        if out.is_empty() && !escaped {
            return Err(self.unexpected(self.peek()));
        }
        if !escaped && out.eq_ignore_ascii_case("null") {
            return Ok(None);
        }
        Ok(Some(out))
    }
}

// ---------------------------------------------------------------- zapis w wierszu

/// Postać w wierszu (bez długości – dopisuje ją wołający).
pub(crate) fn encode(a: &Array, out: &mut Vec<u8>) {
    use super::codec::{put_value, put_varint};
    out.push(a.dims.len() as u8);
    for d in &a.dims {
        put_varint(out, d.len.into());
        let z = i64::from(d.lower);
        put_varint(out, ((z << 1) ^ (z >> 63)) as u64);
    }
    let nulls = out.len();
    out.resize(nulls + a.items.len().div_ceil(8), 0);
    for (i, v) in a.items.iter().enumerate() {
        match v {
            Value::Null => out[nulls + i / 8] |= 1 << (i % 8),
            v => put_value(out, v),
        }
    }
}

/// Odwrotność [`encode`]; każde odstępstwo to `None` (uszkodzenie).
pub(crate) fn decode_with(
    r: &mut super::codec::Reader,
    elem: DataType,
    enum_def: Option<&std::sync::Arc<super::enum_type::EnumDef>>,
) -> Option<Array> {
    let ndims = r.u8().ok()? as usize;
    if ndims > MAX_DIMS {
        return None;
    }
    let mut dims = Vec::with_capacity(ndims);
    let mut total = 1usize;
    for _ in 0..ndims {
        let len = u32::try_from(r.varint().ok()?).ok().filter(|&n| n > 0)?;
        let z = r.varint().ok()?;
        let lower = i32::try_from((z >> 1) as i64 ^ -((z & 1) as i64)).ok()?;
        total = total.checked_mul(len as usize).filter(|&n| n <= MAX_ITEMS)?;
        dims.push(Dimension { len, lower });
    }
    let total = if ndims == 0 { 0 } else { total };
    check_dims(&dims, total).ok()?;
    // każdy element zajmuje co najmniej bit w bitmapie – dłuższa lista niż bajty to uszkodzenie, nie alokacja
    if total.div_ceil(8) > r.0.len() {
        return None;
    }
    let nulls = r.bytes(total.div_ceil(8)).ok()?.to_vec();
    // rezerwacja najwyżej na tyle, ile jest bajtów (uszkodzona liczba elementów nie wymusi dużej alokacji)
    let mut items = Vec::with_capacity(total.min(r.0.len() + 8));
    for i in 0..total {
        items.push(match nulls[i / 8] >> (i % 8) & 1 {
            0 => r.value_with(elem, enum_def).ok()?,
            _ => Value::Null,
        });
    }
    Some(Array { elem: elem.general(), dims, items, spaced: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str, t: DataType) -> String {
        match parse(s, t) {
            Ok(a) => a.to_string(),
            Err(e) => format!("ERROR {}", e.sqlstate()),
        }
    }

    #[test]
    fn text_roundtrip_like_postgres() {
        use DataType::*;
        for (input, t, out) in [
            ("{1,2,3}", Integer, "{1,2,3}"),
            (" { 1 , 2 } ", Integer, "{1,2}"),
            ("{}", Integer, "{}"),
            ("{NULL,null,\"NULL\"}", Text, "{NULL,NULL,\"NULL\"}"),
            ("{a b,\"c,d\",\"e\\\"f\",g\\\\h, x }", Text, "{\"a b\",\"c,d\",\"e\\\"f\",\"g\\\\h\",x}"),
            ("{\"\"}", Text, "{\"\"}"),
            ("{{1,2},{3,4}}", Integer, "{{1,2},{3,4}}"),
            ("[0:1]={7,8}", Integer, "[0:1]={7,8}"),
            ("[1:2][1:1]={{1},{2}}", Integer, "{{1},{2}}"),
            ("{t,f,true}", Boolean, "{t,f,t}"),
            ("{a\\ }", Text, "{\"a \"}"),
            ("{ą,ę}", Text, "{ą,ę}"),
            ("{{1,2},{3}}", Integer, "ERROR 22P02"),
            ("{1,{2}}", Integer, "ERROR 22P02"),
            ("{{1},2}", Integer, "ERROR 22P02"),
            ("{1,2", Integer, "ERROR 22P02"),
            ("{1,2}x", Integer, "ERROR 22P02"),
            ("1,2", Integer, "ERROR 22P02"),
            ("{1,,2}", Integer, "ERROR 22P02"),
            ("{a}", Integer, "ERROR 22P02"),
            ("[1:3]={1,2}", Integer, "ERROR 22P02"),
            ("{{{{{{{1}}}}}}}", Integer, "ERROR 54000"),
            ("{\"a\"b}", Text, "ERROR 22P02"),
        ] {
            assert_eq!(text(input, t), out, "{input}");
        }
    }

    #[test]
    fn subscripts_slices_and_assignment() {
        let a = parse("[0:2]={10,20,30}", DataType::Integer).unwrap();
        assert_eq!(a.get(&[0]), Some(&Value::Integer(10)));
        assert_eq!(a.get(&[3]), None);
        assert_eq!(a.get(&[1, 1]), None);
        assert_eq!(a.slice(&[(Some(1), None)]).to_string(), "{20,30}");
        assert_eq!(a.slice(&[(Some(5), Some(6))]).to_string(), "{}");
        let m = parse("{{1,2,3},{4,5,6}}", DataType::Integer).unwrap();
        assert_eq!(m.slice(&[(Some(2), Some(2)), (Some(2), Some(3))]).to_string(), "{{5,6}}");
        assert_eq!(m.slice(&[(None, Some(1))]).to_string(), "{{1,2,3}}");
        let mut b = Array::new(DataType::Integer, vec![Value::Integer(1)]);
        b.set(&[4], Value::Integer(4)).unwrap();
        assert_eq!(b.to_string(), "{1,NULL,NULL,4}");
        b.set(&[-1], Value::Integer(0)).unwrap();
        assert_eq!(b.to_string(), "[-1:4]={0,NULL,1,NULL,NULL,4}");
        let mut e = Array::empty(DataType::Integer);
        e.set(&[3], Value::Integer(3)).unwrap();
        assert_eq!(e.to_string(), "[3:3]={3}");
        let mut m2 = m.clone();
        assert_eq!(m2.set(&[3, 1], Value::Integer(0)).unwrap_err().sqlstate(), "2202E");
    }

    #[test]
    fn order_and_keys_match_array_cmp() {
        let vals: Vec<Array> = ["{}", "{1}", "{1,2}", "{1,NULL}", "{2}", "{NULL}", "{{1,2}}", "[0:1]={1,2}", "{{1},{2}}"]
            .iter()
            .map(|s| parse(s, DataType::Integer).unwrap())
            .collect();
        for a in &vals {
            for b in &vals {
                let (mut x, mut y) = (Vec::new(), Vec::new());
                a.push_key(&mut x);
                b.push_key(&mut y);
                assert_eq!(x.cmp(&y), compare_arrays(a, b), "{a} vs {b}");
            }
        }
        // {1,2} < {1,NULL} < {2}; {1,2} < {{1,2}} (mniej wymiarów); {{1,2}} < {{1},{2}} (krótszy pierwszy wymiar)
        let c = |a: &str, b: &str| compare_arrays(&parse(a, DataType::Integer).unwrap(), &parse(b, DataType::Integer).unwrap());
        assert_eq!(c("{1,2}", "{1,NULL}"), Ordering::Less);
        assert_eq!(c("{1,2}", "{{1,2}}"), Ordering::Less);
        assert_eq!(c("{{1,2}}", "{{1},{2}}"), Ordering::Less);
        assert_eq!(c("[0:1]={1,2}", "{1,2}"), Ordering::Less);
    }
}
