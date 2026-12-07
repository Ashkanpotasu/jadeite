//! Zapis wierszy w B+drzewie tabeli.
//!
//! **Klucz** = kolumny klucza głównego zakodowane tak, żeby porównanie bajtów dawało tę samą
//! kolejność co porównanie wartości (`memcomparable`):
//! * liczby całkowite (każda szerokość): 8 bajtów big-endian z odwróconym bitem znaku,
//! * `DOUBLE PRECISION`: bity IEEE 754, dla ujemnych odwrócone; `-0` = `0`, NaN na końcu,
//! * `BOOLEAN`: 1 bajt,
//! * tekst: bajty UTF-8 + `00` (tekst nie może zawierać znaku zero),
//! * `BYTEA`: bajty, gdzie `00` → `00 FF`, na końcu `00 00`.
//!
//! Tabela bez klucza głównego ma ukryty numer wiersza: u64 big-endian.
//!
//! **Wartość** = pozostałe kolumny:
//! ```text
//! [liczba kolumn varint][bitmapa NULL, 1 bit na kolumnę][wartości różne od NULL po kolei]
//! liczba całkowita: zigzag varint | double: 8 B LE | boolean: 1 B | tekst, bytea: [długość varint][bajty]
//! ```
//! Wszystkie liczby całkowite mają ten sam zapis, więc zmiana INTEGER → BIGINT nie wymaga
//! przepisania tabeli. Liczba kolumn w wierszu pozwoli dodać kolumnę bez przepisania.
//!
//! Kolumny klucza nie są powtarzane w wartości – poza `DOUBLE`, którego klucz gubi znak zera.

use super::catalog::Table;
use super::types::{DataType, Value, int_value};
use crate::error::{Error, Result};

const SIGN: u64 = 1 << 63;

/// Czy z klucza da się odtworzyć dokładną wartość kolumny tego typu.
pub fn key_is_lossless(t: DataType) -> bool {
    t != DataType::Double
}

/// Dopisuje do klucza jedną wartość (nie NULL).
pub fn push_key(out: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Null => unreachable!("NULL in primary key"),
        Value::Boolean(b) => out.push(*b as u8),
        Value::Double(d) => {
            let d = if *d == 0.0 { 0.0 } else if d.is_nan() { f64::NAN.abs() } else { *d };
            let bits = d.to_bits();
            out.extend((if bits & SIGN != 0 { !bits } else { bits | SIGN }).to_be_bytes());
        }
        Value::Text(s) => {
            out.extend(s.as_bytes());
            out.push(0);
        }
        Value::Bytea(b) => {
            for &x in b {
                out.push(x);
                if x == 0 {
                    out.push(0xFF);
                }
            }
            out.extend([0, 0]);
        }
        Value::SmallInt(_) | Value::Integer(_) | Value::BigInt(_) => {
            out.extend((v.as_i64().unwrap_or_default() as u64 ^ SIGN).to_be_bytes());
        }
    }
}

/// Klucz wiersza (tabela z kluczem głównym).
pub fn row_key(table: &Table, row: &[Value]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    for &c in &table.primary_key {
        push_key(&mut out, &row[c]);
    }
    out
}

pub fn put_varint(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// Wartość wiersza: kolumny `table.stored`.
pub fn encode_row(table: &Table, row: &[Value]) -> Vec<u8> {
    let cols = &table.stored;
    let mut out = Vec::with_capacity(16 + cols.len() * 8);
    put_varint(&mut out, cols.len() as u64);
    let nulls = out.len();
    out.resize(nulls + cols.len().div_ceil(8), 0);
    for (i, &c) in cols.iter().enumerate() {
        match &row[c] {
            Value::Null => out[nulls + i / 8] |= 1 << (i % 8),
            Value::Boolean(b) => out.push(*b as u8),
            Value::Double(d) => out.extend(d.to_le_bytes()),
            Value::Text(s) => {
                put_varint(&mut out, s.len() as u64);
                out.extend(s.as_bytes());
            }
            Value::Bytea(b) => {
                put_varint(&mut out, b.len() as u64);
                out.extend(b);
            }
            v => {
                let n = v.as_i64().unwrap_or_default();
                put_varint(&mut out, ((n << 1) ^ (n >> 63)) as u64);
            }
        }
    }
    out
}

/// Czytnik bajtów z kontrolą granic: za krótkie dane to `Error::Corruption`, nie panika.
pub struct Reader<'a>(pub &'a [u8]);

fn corrupt() -> Error {
    Error::Corruption("malformed table row or catalog entry".into())
}

impl<'a> Reader<'a> {
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n).ok_or_else(corrupt)?;
        self.0 = tail;
        Ok(head)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.bytes(N)?.try_into().map_err(|_| corrupt())
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    pub fn varint(&mut self) -> Result<u64> {
        let mut n = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.u8()?;
            if shift == 63 && b > 1 {
                break;
            }
            n |= u64::from(b & 0x7F) << shift;
            if b < 0x80 {
                return Ok(n);
            }
        }
        Err(corrupt())
    }

    pub fn len(&mut self) -> Result<usize> {
        usize::try_from(self.varint()?).map_err(|_| corrupt())
    }

    /// `[długość][bajty UTF-8]`
    pub fn string(&mut self) -> Result<String> {
        let n = self.len()?;
        String::from_utf8(self.bytes(n)?.to_vec()).map_err(|_| corrupt())
    }

    pub fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(corrupt()),
        }
    }

    pub fn finish(&self) -> Result<()> {
        if self.0.is_empty() { Ok(()) } else { Err(corrupt()) }
    }

    /// Bajty do pierwszego zera (zero jest pomijane).
    fn until_zero(&mut self) -> Result<&'a [u8]> {
        let n = self.0.iter().position(|&b| b == 0).ok_or_else(corrupt)?;
        let out = self.bytes(n)?;
        self.u8()?;
        Ok(out)
    }

    fn key_value(&mut self, t: DataType) -> Result<Value> {
        match t {
            DataType::Boolean => self.bool().map(Value::Boolean),
            DataType::SmallInt | DataType::Integer | DataType::BigInt => {
                int_value((u64::from_be_bytes(self.array()?) ^ SIGN) as i64, t).map_err(|_| corrupt())
            }
            DataType::Double => {
                let bits = u64::from_be_bytes(self.array()?);
                Ok(Value::Double(f64::from_bits(if bits & SIGN != 0 { bits & !SIGN } else { !bits })))
            }
            DataType::Text | DataType::Varchar(_) => {
                String::from_utf8(self.until_zero()?.to_vec()).map(Value::Text).map_err(|_| corrupt())
            }
            DataType::Bytea => {
                let mut out = Vec::new();
                loop {
                    out.extend(self.until_zero()?);
                    match self.u8()? {
                        0 => return Ok(Value::Bytea(out)),
                        0xFF => out.push(0),
                        _ => return Err(corrupt()),
                    }
                }
            }
        }
    }

    fn row_value(&mut self, t: DataType) -> Result<Value> {
        match t {
            DataType::Boolean => self.bool().map(Value::Boolean),
            DataType::SmallInt | DataType::Integer | DataType::BigInt => {
                let z = self.varint()?;
                int_value((z >> 1) as i64 ^ -((z & 1) as i64), t).map_err(|_| corrupt())
            }
            DataType::Double => Ok(Value::Double(f64::from_le_bytes(self.array()?))),
            DataType::Text | DataType::Varchar(_) => self.string().map(Value::Text),
            DataType::Bytea => {
                let n = self.len()?;
                Ok(Value::Bytea(self.bytes(n)?.to_vec()))
            }
        }
    }
}

/// Składa wiersz z klucza i wartości.
pub fn decode_row(table: &Table, key: &[u8], value: &[u8]) -> Result<Vec<Value>> {
    let mut row = vec![Value::Null; table.columns.len()];
    let mut k = Reader(key);
    if table.primary_key.is_empty() {
        k.array::<8>()?;
    }
    for &c in &table.primary_key {
        row[c] = k.key_value(table.columns[c].ty)?;
    }
    k.finish()?;
    let mut v = Reader(value);
    if v.len()? != table.stored.len() {
        return Err(corrupt());
    }
    let nulls = v.bytes(table.stored.len().div_ceil(8))?;
    for (i, &c) in table.stored.iter().enumerate() {
        row[c] = match nulls[i / 8] >> (i % 8) & 1 {
            0 => v.row_value(table.columns[c].ty)?,
            _ => Value::Null,
        };
    }
    v.finish()?;
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::super::catalog::{Column, Table};
    use super::super::types::compare;
    use super::*;

    fn table(types: &[DataType], primary_key: Vec<usize>) -> Table {
        let columns = types
            .iter()
            .enumerate()
            .map(|(i, &ty)| Column { name: format!("c{i}"), ty, not_null: false, default: None })
            .collect();
        Table::new(1, 1, "t".into(), columns, primary_key, "t_pkey".into())
    }

    /// Dla każdej pary wartości kolejność kluczy = kolejność wartości; odczyt daje to samo.
    #[test]
    fn keys_sort_like_values() {
        let ints = [i64::MIN, -300, -1, 0, 1, 255, 256, i64::MAX].map(Value::BigInt).to_vec();
        let doubles = [f64::NEG_INFINITY, -1.5, -1e-300, -0.0, 0.0, 1e-300, 2.0, f64::INFINITY, f64::NAN, -f64::NAN]
            .map(Value::Double)
            .to_vec();
        let texts = ["", "a", "a\u{1}", "aa", "ab", "b", "z", "ą"].map(Value::from).to_vec();
        let bytes = [&[][..], &[0], &[0, 0], &[0, 1], &[0, 255], &[1], &[255], &[255, 0]].map(Value::from).to_vec();
        let bools = vec![Value::Boolean(false), Value::Boolean(true)];
        for (ty, vals) in [
            (DataType::BigInt, ints),
            (DataType::Double, doubles),
            (DataType::Text, texts),
            (DataType::Bytea, bytes),
            (DataType::Boolean, bools),
        ] {
            // druga kolumna sprawdza, że koniec pierwszej wartości nie miesza się z następną
            let t = table(&[ty, DataType::Integer], vec![0, 1]);
            for a in &vals {
                for b in &vals {
                    for (x, y) in [(1, 2), (2, 1), (1, 1)] {
                        let (ra, rb) = ([a.clone(), Value::Integer(x)], [b.clone(), Value::Integer(y)]);
                        let expected = compare(a, b).then(x.cmp(&y));
                        assert_eq!(row_key(&t, &ra).cmp(&row_key(&t, &rb)), expected, "{ra:?} vs {rb:?}");
                    }
                }
                let row = vec![a.clone(), Value::Integer(7)];
                let back = decode_row(&t, &row_key(&t, &row), &encode_row(&t, &row)).unwrap();
                assert_eq!(format!("{back:?}"), format!("{row:?}"));
            }
        }
    }

    #[test]
    fn rows_roundtrip_and_corruption_never_panics() {
        use DataType::*;
        let t = table(&[Integer, Text, BigInt, Double, Boolean, Bytea, SmallInt, Text, Text], vec![7, 0]);
        let row = vec![
            Value::Integer(-5), "zażółć".into(), i64::MIN.into(), Value::Double(-0.0), true.into(),
            vec![0u8, 1, 255].into(), Value::SmallInt(-1), "key".into(), Value::Null,
        ];
        let (key, val) = (row_key(&t, &row), encode_row(&t, &row));
        assert_eq!(decode_row(&t, &key, &val).unwrap(), row);
        let mut x = 0x1234_5678_9ABC_DEF1u64;
        let mut rnd = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        for _ in 0..50_000 {
            let (mut k, mut v) = (key.clone(), val.clone());
            for _ in 0..1 + rnd(3) {
                let i = rnd(k.len());
                k[i] = rnd(256) as u8;
                let i = rnd(v.len());
                v[i] = rnd(256) as u8;
            }
            k.truncate(rnd(k.len() * 4));
            v.truncate(rnd(v.len() * 4));
            let _ = decode_row(&t, &k, &v);
            let _ = super::super::catalog::decode_table("t", &v);
        }
    }
}
