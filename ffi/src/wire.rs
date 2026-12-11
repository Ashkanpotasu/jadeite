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
//! ```
//! Typ kolumny: bajt rodzaju + parametry.
//! ```text
//! 0 boolean | 1 smallint | 2 integer | 3 bigint | 4 double | 5 text | 6 varchar [n u32, 0 = bez limitu]
//! 7 bytea | 8 numeric [precyzja u16][skala u16] (0xFFFF = bez) | 9 date | 10 time [u8 cyfry ułamka]
//! 11 timestamp [u8] | 12 timestamptz [u8] | 13 uuid | 14 json | 15 jsonb | 16 real | 17 char [n u32, 0 = bez limitu]
//! 18 interval [u8 cyfry ułamka, 0xFF = bez][pola napis, np. "day to second", pusty = wszystkie]
//! 19 tsvector | 20 tsquery | 21 vector [wymiar u32, 0 = bez] | 22 halfvec [u32] | 23 sparsevec [u32]
//! 24 bit [długość u32, 0 = bez] | 25 bit varying [u32]
//! ```

use jadeite::{
    BitString, ColumnInfo, DataType, Error, HalfVec, Interval, Json, Jsonb, Numeric, SparseVec, SqlError, TsQuery, TsVector, Value,
    Vector,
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

    pub fn value(&mut self, v: &Value) {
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
                self.u8(12);
                self.i64(*t);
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
            // typ dodany w rdzeniu później, a jeszcze nie tutaj – jako tekst
            other => {
                self.u8(6);
                self.str(&other.to_string());
            }
        }
    }

    pub fn column(&mut self, c: &ColumnInfo) {
        self.str(&c.name);
        match c.data_type {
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
            DataType::Json => self.u8(14),
            DataType::Jsonb => self.u8(15),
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
                self.u8(match c.data_type {
                    DataType::Vector(_) => 21,
                    DataType::HalfVec(_) => 22,
                    DataType::SparseVec(_) => 23,
                    DataType::Bit(_) => 24,
                    _ => 25,
                });
                self.u32(n.unwrap_or(0));
            }
            _ => self.u8(5),
        }
    }

    /// Błąd: `[SQLState 5 B][treść][szczegóły albo brak][podpowiedź albo brak][pozycja i32, 0 = brak]`.
    pub fn error(&mut self, e: &Error) {
        let code = e.sqlstate().as_bytes();
        self.0.extend_from_slice(&code[..5]);
        match e {
            Error::Sql(s) => {
                self.str(&s.message);
                self.opt_str(s.detail.as_deref());
                self.opt_str(s.hint.as_deref());
                self.i32(s.position.map_or(0, |p| i32::try_from(p).unwrap_or(i32::MAX)));
            }
            other => {
                self.str(&other.to_string());
                self.opt_str(None);
                self.opt_str(None);
                self.i32(0);
            }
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
            12 => Value::Timestamptz(self.i64()?),
            13 => Value::Uuid(self.array()?),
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
            t => return Err(protocol(&format!("unknown value type {t}"))),
        })
    }

    /// Lista parametrów: `[n u32][wartości]`.
    pub fn values(&mut self) -> Result<Vec<Value>, Error> {
        let n = self.u32()? as usize;
        // każda wartość to co najmniej 1 bajt – ochrona przed ogromną alokacją ze złej długości
        if n > self.buf.len() {
            return Err(protocol("too many values"));
        }
        let values = (0..n).map(|_| self.value()).collect::<Result<Vec<_>, _>>()?;
        if !self.is_empty() {
            return Err(protocol("trailing bytes"));
        }
        Ok(values)
    }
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
    fn garbage_is_an_error() {
        for buf in [&[1, 0, 0, 0, 99][..], &[0xff, 0xff, 0xff, 0xff], &[1, 0, 0, 0, 6, 2, 0, 0, 0, 0xc3, 0x28], &[1, 0, 0, 0, 0, 7]] {
            let e = In::new(buf).values().unwrap_err();
            assert_eq!(e.sqlstate(), "08P01", "{buf:?}");
        }
        let e = In::new(&[1, 0, 0, 0, 8, 1, 0, 0, 0, b'x']).values().unwrap_err();
        assert_eq!(e.sqlstate(), "22P02");
    }
}
