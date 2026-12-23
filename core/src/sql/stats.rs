//! Wariancja i odchylenie standardowe (0.10.0, 22g): `variance`, `var_samp`, `var_pop`, `stddev`, `stddev_samp`, `stddev_pop`.
//! Liczby całkowite i `numeric` liczone są dokładnie (suma i suma kwadratów), `real` i `double precision` – metodą Youngsa i Cramera,
//! tak jak w PostgreSQL, więc wyniki zgadzają się co do ostatniej cyfry.

use super::numeric::Numeric;
use super::types::Value;
use crate::error::{Result, sql_err};

#[derive(Debug, Default)]
pub struct Moments {
    /// Suma i suma kwadratów liczb całkowitych; przy przepełnieniu przechodzą do `sum` i `squares`.
    int: i128,
    int_squares: i128,
    sum: Numeric,
    squares: Numeric,
    /// Liczby zmiennoprzecinkowe: ile ich było, suma i suma kwadratów odchyleń od średniej.
    n: f64,
    float_sum: f64,
    deviations: f64,
}

impl Moments {
    pub fn add(&mut self, v: &Value) -> Result<()> {
        match (v, v.as_i64()) {
            (_, Some(n)) => self.shift(n.into(), 1),
            (Value::Numeric(x), _) => {
                self.sum = self.sum.add(x)?;
                self.squares = self.squares.add(&x.mul(x)?)?;
                Ok(())
            }
            _ => self.add_float(v.as_f64().unwrap_or_default()),
        }
    }

    /// Cofa `add` liczby całkowitej (przesunięcie okna).
    pub fn remove(&mut self, n: i64) -> Result<()> {
        self.shift(n.into(), -1)
    }

    fn shift(&mut self, n: i128, sign: i128) -> Result<()> {
        let square = n * n * sign; // |n| ≤ 2^63, więc kwadrat mieści się w i128
        self.int += n * sign;
        self.int_squares = match self.int_squares.checked_add(square) {
            Some(s) => s,
            None => {
                self.squares = self.squares.add(&self.int_squares.into())?;
                square
            }
        };
        Ok(())
    }

    fn add_float(&mut self, x: f64) -> Result<()> {
        let before = self.n;
        self.n += 1.0;
        let (sum, deviations) = (self.float_sum, self.deviations);
        self.float_sum += x;
        if before == 0.0 {
            if !x.is_finite() {
                self.deviations = f64::NAN;
            }
            return Ok(());
        }
        let d = x * self.n - self.float_sum;
        self.deviations = deviations + d * d / (self.n * before);
        if self.float_sum.is_infinite() || self.deviations.is_infinite() {
            if sum.is_finite() && x.is_finite() {
                return Err(sql_err("22003", "value out of range: overflow"));
            }
            self.deviations = f64::NAN;
        }
        Ok(())
    }

    /// Wynik z `count` wartości; `None` w PostgreSQL to NULL przy zbyt małej ich liczbie.
    pub fn finish(&self, count: i64, exact: bool, sample: bool, root: bool) -> Result<Value> {
        if count <= i64::from(sample) {
            return Ok(Value::Null);
        }
        if !exact {
            let v = self.deviations / (self.n - f64::from(u8::from(sample)));
            return Ok(Value::Double(if root { v.sqrt() } else { v }));
        }
        let n = Numeric::from(count);
        let sum = self.sum.add(&self.int.into())?;
        let squares = self.squares.add(&self.int_squares.into())?;
        // (n · Σx² − (Σx)²) / (n · (n − 1)) – dopiero na końcu jest dzielenie, więc nic się po drodze nie zaokrągla
        let top = n.mul(&squares)?.sub(&sum.mul(&sum)?)?;
        if top.is_zero() || top.is_negative() {
            return Ok(Value::Numeric(Numeric::from(0i64)));
        }
        let bottom = n.mul(&Numeric::from(count - i64::from(sample)))?;
        let v = top.div(&bottom).unwrap_or_else(|| Ok(Numeric::default()))?;
        Ok(Value::Numeric(if root { v.sqrt_to(v.scale())? } else { v }))
    }
}
