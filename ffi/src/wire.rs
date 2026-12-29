//! Binarny format wymiany danych z Javą. Liczby w little-endian; napis = `[długość u32][UTF-8]`.
//!
//! Ten sam układ czyta i pisze `Wire.java` w sterowniku – zmiana tutaj wymaga zmiany tam
//! i podbicia [`PROTOCOL`](crate::PROTOCOL).
//!
//! Wartość: bajt typu + treść.
//! ```text
//! 0 NULL | 1 boolean u8 | 2 smallint i16 | 3 integer i32 | 4 bigint i64 | 5 double f64
//! 6 text napis | 7 bytea [długość u32][bajty] | 8 numeric napis | 9 date i32 (dni od 1970-01-01)
//! 10 time i64 | 11 timestamp i64 | 12 timestamptz i64 (mikrosekundy) | 13 uuid 16 B
//! 14 json napis | 15 jsonb napis | 16 real f32 | 17 char napis (dopełniony spacjami)
//! 18 interval [miesiące i32][dni i32][mikrosekundy i64] – od Rusta do Javy jeszcze tekst jak w PostgreSQL (napis)
//! 19 tsvector napis | 20 tsquery napis (tekst jak w PostgreSQL)
//! 21 vector napis | 22 halfvec napis | 23 sparsevec napis (tekst jak w pgvector) | 24 bit napis (`0` i `1`)
//! 25 array [typ elementu u8][ndims u8][ndims × (len u32, lower i32)][elementy jako wartości]
//!          – od Rusta do Javy jeszcze tekst jak w PostgreSQL (napis)
//! 26 jsonpath napis (kanoniczny tekst ścieżki) | 27 enum napis (etykieta)
//! ```
//! Tylko parametr instrukcji (typ wyznacza miejsce, w którym stoi – [`Open`]):
//! ```text
//! 28 tekst bez typu, napis | 29 chwila z Javy [wartość w czasie lokalnym JVM][ta sama chwila: mikrosekundy UTC i64]
//! 30 tablica enumów [nazwa typu napis][ndims u8][ndims × (len u32, lower i32)][elementy: 0 NULL albo 6/27 napis]
//! 33 uchwyt strumieniowego BLOB-a [handle u64] (w odpowiedziach [handle u64][długość u64])
//! ```
//! Typ kolumny: bajt rodzaju + parametry.
//! ```text
//! 0 boolean | 1 smallint | 2 integer | 3 bigint | 4 double | 5 text | 6 varchar [n u32, 0 = bez limitu]
//! 7 bytea | 8 numeric [precyzja u16][skala u16] (0xFFFF = bez) | 9 date | 10 time [u8 cyfry ułamka]
//! 11 timestamp [u8] | 12 timestamptz [u8] | 13 uuid | 14 json | 15 jsonb | 16 real | 17 char [n u32, 0 = bez limitu]
//! 18 interval [u8 cyfry ułamka, 0xFF = bez][pola napis, np. "day to second", pusty = wszystkie]
//! 19 tsvector | 20 tsquery | 21 vector [wymiar u32, 0 = bez] | 22 halfvec [u32] | 23 sparsevec [u32]
//! 24 bit [długość u32, 0 = bez] | 25 bit varying [u32] | 26 array [typ elementu] | 27 jsonpath | 28 enum [nazwa typu napis]
//! ```

use jadeite::__ffi::{Open, RowsEnums, parse_jsonpath, value_offset};
use jadeite::{
    Array, BitString, ColumnInfo, DataType, Dimension, Error, HalfVec, Interval, IntervalFields, Json, Jsonb, Numeric, SparseVec,
    SqlError, TimeTz, TsQuery, TsVector, Value, Vector,
};

/// Błąd SQL zbudowany poza rdzeniem.
pub fn sql_error(code: &'static str, message: impl Into<String>) -> Error {
    Error::Sql(Box::new(SqlError::new(code, message)))
}

/// Uszkodzony bufor od Javy – błąd sterownika, nie danych (kod jak „protocol_violation” w PostgreSQL).
fn protocol(what: &str) -> Error {
    sql_error("08P01", format!("invalid message from the JDBC driver: {what}"))
}

/// Bufor odpowiedzi budowany dla Javy.
#[derive(Default)]
pub struct Out(pub Vec<u8>);

impl Out {
    pub fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    pub fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn bytes(&mut self, b: &[u8]) {
        // wartości są ograniczone do 1 GiB, więc długość mieści się w u32
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    pub fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    /// Napis albo jego brak (długość `u32::MAX`).
    pub fn opt_str(&mut self, s: Option<&str>) {
        match s {
            Some(s) => self.str(s),
            None => self.u32(u32::MAX),
        }
    }

    #[cfg(test)]
    pub fn value(&mut self, v: &Value) {
        self.value_with(v, &RowsEnums::default());
    }

    pub fn value_with(&mut self, v: &Value, enums: &RowsEnums) {
        match v {
            Value::Null => self.u8(0),
            Value::Boolean(b) => {
                self.u8(1);
                self.u8(u8::from(*b));
            }
            Value::SmallInt(n) => {
                self.u8(2);
                self.0.extend_from_slice(&n.to_le_bytes());
            }
            Value::Integer(n) => {
                self.u8(3);
                self.i32(*n);
            }
            Value::BigInt(n) => {
                self.u8(4);
                self.i64(*n);
            }
            Value::Double(d) => {
                self.u8(5);
                self.0.extend_from_slice(&d.to_le_bytes());
            }
            Value::Text(s) => {
                self.u8(6);
                self.str(s);
            }
            Value::Bytea(b) => {
                self.u8(7);
                self.bytes(b);
            }
            Value::Numeric(n) => {
                self.u8(8);
                self.str(&n.to_string());
            }
            Value::Date(d) => {
                self.u8(9);
                self.i32(*d);
            }
            Value::Time(t) => {
                self.u8(10);
                self.i64(*t);
            }
            Value::Timestamp(t) => {
                self.u8(11);
                self.i64(*t);
            }
            Value::Timestamptz(t) => {
                // chwila i przesunięcie strefy sesji, w której Java ma ją pokazać (przy parametrach bez znaczenia)
                self.u8(12);
                self.i64(*t);
                self.i32(value_offset(*t));
            }
            // czas na zegarze i przesunięcie w sekundach
            Value::TimeTz(t) => {
                self.u8(31);
                self.i64(t.time);
                self.i32(t.offset);
            }
            Value::Uuid(u) => {
                self.u8(13);
                self.0.extend_from_slice(u);
            }
            Value::Json(j) => {
                self.u8(14);
                self.str(j.as_str());
            }
            Value::Jsonb(j) => {
                self.u8(15);
                self.str(&j.to_string());
            }
            Value::Jsonpath(p) => {
                self.u8(26);
                self.str(p);
            }
            Value::Real(r) => {
                self.u8(16);
                self.0.extend_from_slice(&r.to_le_bytes());
            }
            Value::Char(s) => {
                self.u8(17);
                self.str(s);
            }
            Value::Interval(iv) => {
                self.u8(18);
                self.i32(iv.months());
                self.i32(iv.days());
                self.i64(iv.micros());
                // tekst liczy rdzeń, żeby Java nie powtarzała formatowania PostgreSQL
                self.str(&iv.to_string());
            }
            Value::TsVector(v) => {
                self.u8(19);
                self.str(&v.to_string());
            }
            Value::TsQuery(q) => {
                self.u8(20);
                self.str(&q.to_string());
            }
            Value::Vector(v) => {
                self.u8(21);
                self.str(&v.to_string());
            }
            Value::HalfVec(v) => {
                self.u8(22);
                self.str(&v.to_string());
            }
            Value::SparseVec(v) => {
                self.u8(23);
                self.str(&v.to_string());
            }
            Value::Bit(b) => {
                self.u8(24);
                self.str(&b.to_string());
            }
            Value::Array(a) => {
                self.u8(25);
                let kind = elem_kind(enums.storage_type(a.element_type()));
                self.u8(kind);
                if kind == 28 {
                    let name = enums.wire_type_name(a.element_type()).unwrap_or_else(|| "enum".into());
                    self.str(&name);
                }
                self.u8(a.dims().len() as u8);
                for d in a.dims() {
                    self.u32(d.len);
                    self.i32(d.lower);
                }
                for v in a.elements() {
                    match v {
                        Value::Record(_) => {
                            self.u8(6);
                            self.str(&v.to_string());
                        }
                        v => self.value_with(v, enums),
                    }
                }
                // tekst liczy rdzeń, żeby Java nie powtarzała reguł cytowania i indeksów array_out
                self.str(&a.to_string());
            }
            // numer obiektu katalogu: w Javie zwykły `Long`
            Value::Oid(n) => {
                self.u8(4);
                self.i64(i64::from(*n));
            }
            Value::Enum(e) => {
                self.u8(27);
                self.str(e.label());
            }
            // zakresy i adresy: tekst z nazwą typu w opisie kolumny, jak `ENUM`
            Value::Range(_) | Value::Multirange(_) | Value::Inet(_) | Value::Mac(_) | Value::Xml(_) | Value::Geo(_) | Value::Reg(_) | Value::Hstore(_) | Value::Ltree(_) | Value::Lquery(_) | Value::Ltxtquery(_) => {
                self.u8(27);
                self.str(&v.to_string());
            }
            // kwota: grosze i tekst, bo zapis tekstu zależy od `lc_monetary`, a Java ma z niego robić liczby
            Value::Money(m) => {
                self.u8(32);
                self.i64(m.0);
                self.str(&m.to_string());
            }
            // typ złożony: tekst i wartości atrybutów (dla `java.sql.Struct`)
            Value::Record(r) if let ty @ DataType::Composite(_) = r.data_type() => {
                self.u8(28);
                self.str(&enums.wire_type_name(ty).unwrap_or_default());
                self.str(&v.to_string());
                self.u32(r.values().len() as u32);
                for v in r.values() {
                    self.value_with(v, enums);
                }
            }
            // typ dodany w rdzeniu później, a jeszcze nie tutaj – jako tekst
            other => {
                self.u8(6);
                self.str(&other.to_string());
            }
        }
    }

    pub fn column_with(&mut self, c: &ColumnInfo, enums: &RowsEnums) {
        self.str(&c.name);
        self.data_type_with(c.data_type, enums);
    }

    pub fn data_type_with(&mut self, ty: DataType, enums: &RowsEnums) {
        let ty = enums.storage_type(ty);
        match ty {
            DataType::Boolean => self.u8(0),
            DataType::SmallInt => self.u8(1),
            DataType::Integer => self.u8(2),
            DataType::BigInt => self.u8(3),
            DataType::Double => self.u8(4),
            DataType::Text => self.u8(5),
            DataType::Varchar(n) => {
                self.u8(6);
                self.u32(n.unwrap_or(0));
            }
            DataType::Bytea => self.u8(7),
            DataType::Numeric(ps) => {
                self.u8(8);
                let (p, s) = ps.unwrap_or((u16::MAX, u16::MAX));
                self.u16(p);
                self.u16(s);
            }
            DataType::Date => self.u8(9),
            DataType::Time(f) => {
                self.u8(10);
                self.u8(f);
            }
            DataType::Timestamp(f) => {
                self.u8(11);
                self.u8(f);
            }
            DataType::Timestamptz(f) => {
                self.u8(12);
                self.u8(f);
            }
            DataType::Uuid => self.u8(13),
            DataType::TimeTz(f) => {
                self.u8(31);
                self.u8(f);
            }
            DataType::Json => self.u8(14),
            DataType::Jsonb => self.u8(15),
            DataType::Jsonpath => self.u8(27),
            DataType::Real => self.u8(16),
            DataType::Char(n) => {
                self.u8(17);
                self.u32(n.unwrap_or(0));
            }
            DataType::Interval(fields, precision) => {
                self.u8(18);
                self.u8(precision.unwrap_or(u8::MAX));
                self.str(&fields.to_string());
            }
            DataType::TsVector => self.u8(19),
            DataType::TsQuery => self.u8(20),
            DataType::Vector(n) | DataType::HalfVec(n) | DataType::SparseVec(n) | DataType::Bit(n) | DataType::VarBit(n) => {
                self.u8(match ty {
                    DataType::Vector(_) => 21,
                    DataType::HalfVec(_) => 22,
                    DataType::SparseVec(_) => 23,
                    DataType::Bit(_) => 24,
                    _ => 25,
                });
                self.u32(n.unwrap_or(0));
            }
            DataType::Array(a) => {
                self.u8(26);
                self.data_type_with(a.element(), enums);
            }
            DataType::Enum(_) | DataType::Range(_) | DataType::Multirange(_) | DataType::Inet | DataType::Cidr | DataType::MacAddr | DataType::MacAddr8 | DataType::Money | DataType::Xml | DataType::Geo(_) | DataType::RefCursor | DataType::Reg(_) | DataType::Base(_) => {
                self.u8(28);
                let name = enums.wire_type_name(ty).unwrap_or_else(|| "enum".into());
                self.str(&name);
            }
            DataType::Record => self.u8(29),
            DataType::Oid => self.u8(32),
            DataType::Composite(_) => {
                self.u8(30);
                self.str(&enums.wire_type_name(ty).unwrap_or_default());
            }
            _ => self.u8(5),
        }
    }

    /// Błąd: `[SQLState 5 B][treść][szczegóły albo brak][podpowiedź albo brak][kontekst albo brak][pozycja i32, 0 = brak]`.
    pub fn error(&mut self, e: &Error) {
        let code = e.sqlstate().as_bytes();
        self.0.extend_from_slice(&code[..5]);
        match e {
            Error::Sql(s) => {
                self.str(&s.message);
                self.opt_str(s.detail.as_deref());
                self.opt_str(s.hint.as_deref());
                self.opt_str(s.context.as_deref());
                self.i32(s.position.map_or(0, |p| i32::try_from(p).unwrap_or(i32::MAX)));
            }
            other => {
                self.str(&other.to_string());
                self.opt_str(None);
                self.opt_str(None);
                self.opt_str(None);
                self.i32(0);
            }
        }
    }

    /// Ostrzeżenia/komunikaty: `[n u32]` i dla każdego `[SQLState 5 B][treść][szczegóły albo brak][podpowiedź albo brak]`.
    pub fn notices(&mut self, notices: &[jadeite::Notice]) {
        self.u32(notices.len() as u32);
        for n in notices {
            self.0.extend_from_slice(&n.code.as_bytes()[..5]);
            self.str(&n.message);
            self.opt_str(n.detail.as_deref());
            self.opt_str(n.hint.as_deref());
        }
    }
}

/// Czytanie bufora od Javy; każdy odczyt sprawdza granice.
pub struct In<'a> {
    buf: &'a [u8],
}

impl<'a> In<'a> {
    pub fn new(buf: &'a [u8]) -> In<'a> {
        In { buf }
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if self.buf.len() < n {
            return Err(protocol("truncated"));
        }
        let (head, rest) = self.buf.split_at(n);
        self.buf = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        Ok(self.take(N)?.try_into().expect("length checked"))
    }

    pub fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
    pub fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    pub fn i64(&mut self) -> Result<i64, Error> {
        Ok(i64::from_le_bytes(self.array()?))
    }
    pub fn bytes(&mut self) -> Result<&'a [u8], Error> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    pub fn str(&mut self) -> Result<&'a str, Error> {
        std::str::from_utf8(self.bytes()?).map_err(|_| protocol("text is not UTF-8"))
    }
    /// Napis albo jego brak (długość `u32::MAX`, jak [`Out::opt_str`]).
    pub fn opt_str(&mut self) -> Result<Option<&'a str>, Error> {
        if self.buf.get(..4) == Some(&u32::MAX.to_le_bytes()[..]) {
            self.take(4)?;
            return Ok(None);
        }
        self.str().map(Some)
    }

    pub fn value(&mut self) -> Result<Value, Error> {
        Ok(match self.u8()? {
            0 => Value::Null,
            1 => Value::Boolean(self.u8()? != 0),
            2 => Value::SmallInt(i16::from_le_bytes(self.array()?)),
            3 => Value::Integer(i32::from_le_bytes(self.array()?)),
            4 => Value::BigInt(self.i64()?),
            5 => Value::Double(f64::from_le_bytes(self.array()?)),
            6 => Value::Text(self.str()?.to_string()),
            7 => Value::Bytea(self.bytes()?.to_vec()),
            8 => {
                let s = self.str()?;
                Value::Numeric(s.parse::<Numeric>().map_err(|_| {
                    sql_error("22P02", format!("invalid input syntax for type numeric: \"{s}\""))
                })?)
            }
            9 => Value::Date(i32::from_le_bytes(self.array()?)),
            10 => Value::Time(self.i64()?),
            11 => Value::Timestamp(self.i64()?),
            12 => {
                let t = self.i64()?;
                let _offset: [u8; 4] = self.array()?;
                Value::Timestamptz(t)
            }
            13 => Value::Uuid(self.array()?),
            31 => Value::TimeTz(TimeTz { time: self.i64()?, offset: i32::from_le_bytes(self.array()?) }),
            14 => Value::Json(Json::parse(self.str()?)?),
            15 => Value::Jsonb(Jsonb::parse(self.str()?)?),
            16 => Value::Real(f32::from_le_bytes(self.array()?)),
            17 => Value::Char(self.str()?.to_string()),
            18 => {
                let months = i32::from_le_bytes(self.array()?);
                let days = i32::from_le_bytes(self.array()?);
                Value::Interval(Interval::new(months, days, self.i64()?))
            }
            19 => Value::TsVector(TsVector::parse(self.str()?)?),
            20 => Value::TsQuery(TsQuery::parse(self.str()?)?),
            21 => Value::Vector(Vector::parse(self.str()?, None)?),
            22 => Value::HalfVec(HalfVec::parse(self.str()?, None)?),
            23 => Value::SparseVec(SparseVec::parse(self.str()?, None)?),
            24 => Value::Bit(BitString::parse(self.str()?)?),
            25 => self.read_array()?,
            26 => Value::Jsonpath(parse_jsonpath(self.str()?)?),
            t => return Err(protocol(&format!("unknown value type {t}"))),
        })
    }

    fn read_array(&mut self) -> Result<Value, Error> {
        // limit zgodny z `core/src/sql/array.rs::MAX_ITEMS`
        const MAX_ITEMS: usize = 1 << 23;
        let elem = elem_type(self.u8()?)?;
        let ndims = self.u8()? as usize;
        if ndims > 6 {
            return Err(protocol("too many array dimensions"));
        }
        let mut dims = Vec::with_capacity(ndims);
        let mut total = 1usize;
        for _ in 0..ndims {
            let len = self.u32()?;
            let lower = i32::from_le_bytes(self.array()?);
            if len == 0 {
                return Err(protocol("zero-length array dimension"));
            }
            let d = Dimension { len, lower };
            if d.upper() > i64::from(i32::MAX) {
                return Err(protocol("array subscript out of range"));
            }
            total = total.checked_mul(len as usize).ok_or_else(|| protocol("array size overflow"))?;
            if total > MAX_ITEMS {
                return Err(protocol("too many array elements"));
            }
            dims.push(d);
        }
        let total = if ndims == 0 { 0 } else { total };
        if total > self.buf.len() {
            return Err(protocol("too many array elements"));
        }
        let mut items = Vec::new();
        items.try_reserve_exact(total).map_err(|_| protocol("too many array elements"))?;
        for _ in 0..total {
            // sprawdź przed zejściem w `self.value()`, żeby łańcuch tagów `25` nie przepełnił stosu
            if self.buf.first() == Some(&25) {
                return Err(protocol("nested array value"));
            }
            let v = match (elem, self.value()?) {
                (_, Value::Null) => Value::Null,
                (_, Value::Array(_)) => return Err(protocol("nested array value")),
                (DataType::Char(_), Value::Text(s)) => Value::Char(s),
                (DataType::Text | DataType::Varchar(_), Value::Char(s)) => Value::Text(s),
                (DataType::Oid, Value::BigInt(n)) => Value::Oid(u32::try_from(n).map_err(|_| protocol("object number out of range"))?),
                (e, v) if value_matches(e, &v) => v,
                _ => return Err(protocol("array element type mismatch")),
            };
            items.push(v);
        }
        Ok(Value::from(Array::with_dims(elem, if total == 0 { Vec::new() } else { dims }, items)?))
    }

    /// Lista parametrów: `[n u32][wartości]`.
    #[cfg(test)]
    pub fn params(&mut self) -> Result<Params, Error> {
        self.params_with(|_| Err(protocol("blob handle requires a connection")))
    }

    /// Jak [`In::params`], ale pozwala rozstrzygać uchwyty strumieniowych BLOB-ów (tag `33`).
    pub fn params_with(&mut self, resolve_blob: impl FnMut(u64) -> Result<Value, Error>) -> Result<Params, Error> {
        let mut out = Params { values: Vec::new(), open: Vec::new() };
        self.params_into_with(&mut out, resolve_blob)?;
        Ok(out)
    }

    /// Jak [`In::params`], ale wypełnia podany bufor (wsad bez alokacji listy na wiersz).
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn params_into(&mut self, params: &mut Params) -> Result<(), Error> {
        self.params_into_with(params, |_| Err(protocol("blob handle requires a connection")))
    }

    /// Jak [`In::params_into`], z obsługą uchwytów strumieniowych BLOB-ów (tag `33`).
    pub fn params_into_with(&mut self, params: &mut Params, mut resolve_blob: impl FnMut(u64) -> Result<Value, Error>) -> Result<(), Error> {
        let n = self.u32()? as usize;
        // każda wartość to co najmniej 1 bajt – ochrona przed ogromną alokacją ze złej długości
        if n > self.buf.len() {
            return Err(protocol("too many values"));
        }
        params.values.clear();
        params.open.clear();
        params.values.reserve(n);
        for i in 0..n {
            let open = match self.buf[..] {
                [28, ..] => {
                    self.u8()?;
                    Open::Text(self.str()?.to_string())
                }
                [29, ..] => {
                    self.u8()?;
                    Open::Moment { local: self.value()?, instant: self.i64()? }
                }
                [30, ..] => {
                    const MAX_ITEMS: usize = 1 << 23;
                    self.u8()?;
                    let type_name = self.str()?.to_string();
                    let ndims = self.u8()? as usize;
                    if ndims > 6 {
                        return Err(protocol("too many array dimensions"));
                    }
                    let mut dims = Vec::with_capacity(ndims);
                    let mut total = 1usize;
                    for _ in 0..ndims {
                        let len = self.u32()?;
                        let lower = i32::from_le_bytes(self.array()?);
                        if len == 0 {
                            return Err(protocol("zero-length array dimension"));
                        }
                        let d = Dimension { len, lower };
                        if d.upper() > i64::from(i32::MAX) {
                            return Err(protocol("array subscript out of range"));
                        }
                        total = total.checked_mul(len as usize).ok_or_else(|| protocol("array size overflow"))?;
                        if total > MAX_ITEMS {
                            return Err(protocol("too many array elements"));
                        }
                        dims.push(d);
                    }
                    let total = if ndims == 0 { 0 } else { total };
                    if total > self.buf.len() {
                        return Err(protocol("too many array elements"));
                    }
                    let mut items = Vec::with_capacity(total);
                    for _ in 0..total {
                        let item = match self.u8()? {
                            0 => None,
                            6 | 27 => Some(self.str()?.to_string()),
                            t => return Err(protocol(&format!("invalid enum array element tag {t}"))),
                        };
                        items.push(item);
                    }
                    Open::Array { type_name, dims, items }
                }
                [33, ..] => {
                    self.u8()?;
                    let id = u64::from_le_bytes(self.array()?);
                    params.values.push(resolve_blob(id)?);
                    continue;
                }
                _ => {
                    params.values.push(self.value()?);
                    continue;
                }
            };
            params.values.push(Value::Null);
            params.open.push((i, open));
        }
        if !self.is_empty() {
            return Err(protocol("trailing bytes"));
        }
        Ok(())
    }
}

#[cfg(test)]
impl In<'_> {
    fn values(&mut self) -> Result<Vec<Value>, Error> {
        self.params().map(|p| p.values)
    }
}

/// Parametry instrukcji. Na miejscach z `open` w `values` stoi NULL, dopóki instrukcja nie wyznaczy ich typu.
#[derive(Debug, Default, PartialEq)]
pub struct Params {
    pub values: Vec<Value>,
    pub open: Vec<(usize, Open)>,
}

fn elem_kind(t: DataType) -> u8 {
    match t {
        DataType::Boolean => 0,
        DataType::SmallInt => 1,
        DataType::Integer => 2,
        DataType::BigInt => 3,
        DataType::Double => 4,
        DataType::Text => 5,
        DataType::Varchar(_) => 6,
        DataType::Bytea => 7,
        DataType::Numeric(_) => 8,
        DataType::Date => 9,
        DataType::Time(_) => 10,
        DataType::Timestamp(_) => 11,
        DataType::Timestamptz(_) => 12,
        DataType::Uuid => 13,
        DataType::TimeTz(_) => 31,
        DataType::Oid => 32,
        DataType::Json => 14,
        DataType::Jsonb => 15,
        DataType::Real => 16,
        DataType::Char(_) => 17,
        DataType::Interval(..) => 18,
        DataType::TsVector => 19,
        DataType::TsQuery => 20,
        DataType::Vector(_) => 21,
        DataType::HalfVec(_) => 22,
        DataType::SparseVec(_) => 23,
        DataType::Bit(_) => 24,
        DataType::VarBit(_) => 25,
        DataType::Jsonpath => 27,
        // elementy typu złożonego i zakresy też idą jako tekst razem z nazwą typu
        DataType::Enum(_) | DataType::Composite(_) | DataType::Range(_) | DataType::Multirange(_) | DataType::Inet | DataType::Cidr | DataType::MacAddr | DataType::MacAddr8 | DataType::Money | DataType::Xml | DataType::Geo(_) | DataType::RefCursor | DataType::Reg(_) | DataType::Base(_) => 28,
        DataType::Record => 29,
        _ => 5,
    }
}

fn elem_type(kind: u8) -> Result<DataType, Error> {
    Ok(match kind {
        0 => DataType::Boolean,
        1 => DataType::SmallInt,
        2 => DataType::Integer,
        3 => DataType::BigInt,
        4 => DataType::Double,
        5 => DataType::Text,
        6 => DataType::Varchar(None),
        7 => DataType::Bytea,
        8 => DataType::Numeric(None),
        9 => DataType::Date,
        10 => DataType::Time(6),
        11 => DataType::Timestamp(6),
        12 => DataType::Timestamptz(6),
        13 => DataType::Uuid,
        31 => DataType::TimeTz(6),
        32 => DataType::Oid,
        14 => DataType::Json,
        15 => DataType::Jsonb,
        16 => DataType::Real,
        17 => DataType::Char(None),
        18 => DataType::Interval(IntervalFields::All, None),
        19 => DataType::TsVector,
        20 => DataType::TsQuery,
        21 => DataType::Vector(None),
        22 => DataType::HalfVec(None),
        23 => DataType::SparseVec(None),
        24 => DataType::Bit(None),
        25 => DataType::VarBit(None),
        27 => DataType::Jsonpath,
        k => return Err(protocol(&format!("unknown array element type {k}"))),
    })
}

fn value_matches(elem: DataType, v: &Value) -> bool {
    matches!(
        (elem, v),
        (DataType::Boolean, Value::Boolean(_))
            | (DataType::SmallInt, Value::SmallInt(_))
            | (DataType::Integer, Value::Integer(_))
            | (DataType::BigInt, Value::BigInt(_))
            | (DataType::Double, Value::Double(_))
            | (DataType::Real, Value::Real(_))
            | (DataType::Text | DataType::Varchar(_), Value::Text(_))
            | (DataType::Char(_), Value::Char(_))
            | (DataType::Bytea, Value::Bytea(_))
            | (DataType::Numeric(_), Value::Numeric(_))
            | (DataType::Date, Value::Date(_))
            | (DataType::Time(_), Value::Time(_))
            | (DataType::Timestamp(_), Value::Timestamp(_))
            | (DataType::Timestamptz(_), Value::Timestamptz(_))
            | (DataType::Uuid, Value::Uuid(_))
            | (DataType::TimeTz(_), Value::TimeTz(_))
            | (DataType::Json, Value::Json(_))
            | (DataType::Jsonb, Value::Jsonb(_))
            | (DataType::Jsonpath, Value::Jsonpath(_))
            | (DataType::Interval(..), Value::Interval(_))
            | (DataType::TsVector, Value::TsVector(_))
            | (DataType::TsQuery, Value::TsQuery(_))
            | (DataType::Vector(_), Value::Vector(_))
            | (DataType::HalfVec(_), Value::HalfVec(_))
            | (DataType::SparseVec(_), Value::SparseVec(_))
            | (DataType::Bit(_) | DataType::VarBit(_), Value::Bit(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip() {
        let values = vec![
            Value::Null,
            Value::Boolean(true),
            Value::SmallInt(-7),
            Value::Integer(i32::MIN),
            Value::BigInt(i64::MAX),
            Value::Double(-0.5),
            Value::Text("zażółć".into()),
            Value::Bytea(vec![0, 255]),
            Value::Numeric("-12.3400".parse().unwrap()),
            Value::Date(-1),
            Value::Time(1),
            Value::Timestamp(-2),
            Value::Timestamptz(3),
            Value::Uuid([9; 16]),
            Value::Json(Json::parse(r#"{"b": 1,  "a": 2}"#).unwrap()),
            Value::Jsonb(Jsonb::parse(r#"{"b": 1, "a": [true]}"#).unwrap()),
            Value::Real(-1.25),
            Value::Char("ab  ".into()),
            Value::TimeTz(TimeTz { time: 36_000_000_000, offset: -5 * 3600 }),
        ];
        let mut out = Out::default();
        out.u32(values.len() as u32);
        values.iter().for_each(|v| out.value(v));
        assert_eq!(In::new(&out.0).values().unwrap(), values);
        // każde ucięcie bufora to błąd, nigdy panika
        for n in 0..out.0.len() {
            assert!(In::new(&out.0[..n]).values().is_err(), "{n}");
        }
    }

    #[test]
    fn open_parameters_wait_for_their_type() {
        let mut out = Out::default();
        out.u32(3);
        out.u8(28);
        out.str("a");
        out.value(&Value::Integer(1));
        out.u8(29);
        out.value(&Value::Date(2));
        out.i64(3);
        let open = vec![(0, Open::Text("a".into())), (2, Open::Moment { local: Value::Date(2), instant: 3 })];
        assert_eq!(In::new(&out.0).params().unwrap(), Params { values: vec![Value::Null, Value::Integer(1), Value::Null], open });
        for n in 0..out.0.len() {
            assert_eq!(In::new(&out.0[..n]).params().unwrap_err().sqlstate(), "08P01", "{n}");
        }
        // tylko jako cały parametr: nie w środku innego ani w tablicy
        assert_eq!(In::new(&[1, 0, 0, 0, 29, 28, 0, 0, 0, 0]).params().unwrap_err().sqlstate(), "08P01");
    }

    #[test]
    fn garbage_is_an_error() {
        for buf in [&[1, 0, 0, 0, 99][..], &[0xff, 0xff, 0xff, 0xff], &[1, 0, 0, 0, 6, 2, 0, 0, 0, 0xc3, 0x28], &[1, 0, 0, 0, 0, 7]] {
            let e = In::new(buf).values().unwrap_err();
            assert_eq!(e.sqlstate(), "08P01", "{buf:?}");
        }
        let e = In::new(&[1, 0, 0, 0, 8, 1, 0, 0, 0, b'x']).values().unwrap_err();
        assert_eq!(e.sqlstate(), "22P02");
    }

    #[test]
    fn arrays_wire_decode_and_validation() {
        let mut out = Out::default();
        out.u32(2);
        // 2D int[] z dolnym indeksem 0 i NULL-em: [0:1][1:2]={{1,NULL},{3,4}}
        out.u8(25);
        out.u8(2); // integer
        out.u8(2); // 2 wymiary
        out.u32(2);
        out.i32(0);
        out.u32(2);
        out.i32(1);
        out.value(&Value::Integer(1));
        out.value(&Value::Null);
        out.value(&Value::Integer(3));
        out.value(&Value::Integer(4));
        // pusta tablica text[]
        out.u8(25);
        out.u8(5);
        out.u8(0);
        let decoded = In::new(&out.0).values().unwrap();
        assert_eq!(decoded[0].to_string(), "[0:1][1:2]={{1,NULL},{3,4}}");
        assert_eq!(decoded[1].to_string(), "{}");
        for n in 0..out.0.len() {
            assert!(In::new(&out.0[..n]).values().is_err(), "{n}");
        }
        // zły typ elementu (text w int[]) → 08P01
        let mut bad = Out::default();
        bad.u32(1);
        bad.u8(25);
        bad.u8(2); // integer
        bad.u8(1);
        bad.u32(1);
        bad.i32(1);
        bad.value(&Value::Text("oops".into()));
        assert_eq!(In::new(&bad.0).values().unwrap_err().sqlstate(), "08P01");

        // zagnieżdżone tagi `25` nie mogą przepełnić stosu – natychmiast 08P01
        let mut nested = vec![1, 0, 0, 0];
        for _ in 0..20_000 {
            nested.extend_from_slice(&[25, 2, 1, 1, 0, 0, 0, 1, 0, 0, 0]);
        }
        nested.push(0);
        assert_eq!(In::new(&nested).values().unwrap_err().sqlstate(), "08P01");

        // wymiar długości 0 przy ndims > 0 → 08P01
        let mut zero_dim = Out::default();
        zero_dim.u32(1);
        zero_dim.u8(25);
        zero_dim.u8(2);
        zero_dim.u8(1);
        zero_dim.u32(0);
        zero_dim.i32(1);
        assert_eq!(In::new(&zero_dim.0).values().unwrap_err().sqlstate(), "08P01");

        // przekroczenie zakresu górnego indeksu przed alokacją → 08P01
        let mut huge_upper = Out::default();
        huge_upper.u32(1);
        huge_upper.u8(25);
        huge_upper.u8(2);
        huge_upper.u8(1);
        huge_upper.u32(10);
        huge_upper.i32(i32::MAX);
        assert_eq!(In::new(&huge_upper.0).values().unwrap_err().sqlstate(), "08P01");
    }

    #[test]
    fn jsonpath_wire_decode_and_validation() {
        let mut ok = Out::default();
        ok.u32(1);
        ok.u8(26);
        ok.str("$.a");
        assert_eq!(In::new(&ok.0).values().unwrap(), vec![Value::Jsonpath("$.\"a\"".into())]);

        for (raw, want) in [("$.", "42601"), ("", "22P02"), (r#""\u0000""#, "22P05")] {
            let mut bad = Out::default();
            bad.u32(1);
            bad.u8(26);
            bad.str(raw);
            assert_eq!(In::new(&bad.0).values().unwrap_err().sqlstate(), want, "{raw}");
        }
    }
}
