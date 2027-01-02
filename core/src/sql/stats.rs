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
        if top.is_nan() {
            return Ok(Value::Numeric(top));
        }
        if top.is_zero() || top.is_negative() {
            return Ok(Value::Numeric(Numeric::from(0i64)));
        }
        let bottom = n.mul(&Numeric::from(count - i64::from(sample)))?;
        let v = top.div(&bottom).unwrap_or_else(|| Ok(Numeric::default()))?;
        Ok(Value::Numeric(if root { v.sqrt_to(v.scale())? } else { v }))
    }
}

/// Statystyki dwóch zmiennych (0.11.0, 23b): `corr`, `covar_*` i `regr_*`; pierwszy argument to `y`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Regression {
    Corr, CovarPop, CovarSamp, AvgX, AvgY, Count, Intercept, R2, Slope, Sxx, Sxy, Syy,
}

impl Regression {
    pub fn of(name: &str) -> Option<Regression> {
        use Regression::*;
        Some(match name {
            "corr" => Corr,
            "covar_pop" => CovarPop,
            "covar_samp" => CovarSamp,
            "regr_avgx" => AvgX,
            "regr_avgy" => AvgY,
            "regr_count" => Count,
            "regr_intercept" => Intercept,
            "regr_r2" => R2,
            "regr_slope" => Slope,
            "regr_sxx" => Sxx,
            "regr_sxy" => Sxy,
            "regr_syy" => Syy,
            _ => return None,
        })
    }
}

/// Sumy i sumy kwadratów odchyleń metodą Youngsa i Cramera, jak w PostgreSQL.
#[derive(Debug, Default)]
pub struct Pairs {
    n: f64,
    sx: f64,
    sy: f64,
    sxx: f64,
    syy: f64,
    sxy: f64,
    /// Wspólna wartość wszystkich `x` (`y`), dopóki są jednakowe: wtedy odchylenie to dokładnie 0, a nie błąd zaokrągleń.
    same_x: Option<f64>,
    same_y: Option<f64>,
}

impl Pairs {
    pub fn add(&mut self, y: f64, x: f64) -> Result<()> {
        let before = self.n;
        let (sx, sy) = (self.sx, self.sy);
        self.n += 1.0;
        self.sx += x;
        self.sy += y;
        if before == 0.0 {
            (self.same_x, self.same_y) = (Some(x), Some(y));
            if !x.is_finite() {
                (self.sxx, self.sxy) = (f64::NAN, f64::NAN);
            }
            if !y.is_finite() {
                (self.syy, self.sxy) = (f64::NAN, f64::NAN);
            }
            return Ok(());
        }
        self.same_x = self.same_x.filter(|s| *s == x);
        self.same_y = self.same_y.filter(|s| *s == y);
        let (dx, dy) = (x * self.n - self.sx, y * self.n - self.sy);
        let scale = 1.0 / (self.n * before);
        if self.same_x.is_none() {
            self.sxx += dx * dx * scale;
        }
        if self.same_y.is_none() {
            self.syy += dy * dy * scale;
        }
        if self.same_x.is_none() && self.same_y.is_none() {
            self.sxy += dx * dy * scale;
        }
        let known = |s: f64, v: f64| s.is_finite() && v.is_finite();
        let (big_x, big_y) = (self.sx.is_infinite() || self.sxx.is_infinite(), self.sy.is_infinite() || self.syy.is_infinite());
        if big_x && known(sx, x) || big_y && known(sy, y) || self.sxy.is_infinite() && known(sx, x) && known(sy, y) {
            return Err(sql_err("22003", "value out of range: overflow"));
        }
        for v in [&mut self.sxx, &mut self.syy, &mut self.sxy] {
            if v.is_infinite() {
                *v = f64::NAN;
            }
        }
        if !x.is_finite() || !y.is_finite() {
            self.sxy = f64::NAN; // także przy stałej drugiej wartości
        }
        Ok(())
    }

    pub fn finish(&self, what: Regression) -> Value {
        use Regression::*;
        let Pairs { n, sx, sy, sxx, syy, sxy, .. } = *self;
        let least = if what == CovarSamp { 2.0 } else { 1.0 };
        if what == Count {
            return Value::BigInt(n as i64);
        }
        let flat = match what {
            Corr => sxx == 0.0 || syy == 0.0,
            Intercept | R2 | Slope => sxx == 0.0,
            _ => false,
        };
        if n < least || flat {
            return Value::Null;
        }
        Value::Double(match what {
            Corr => {
                // iloczyn może wyjść poza zakres, choć każdy pierwiastek z osobna się mieści
                let product = sxx * syy;
                let root = if product == 0.0 || product.is_infinite() { sxx.sqrt() * syy.sqrt() } else { product.sqrt() };
                (sxy / root).clamp(-1.0, 1.0)
            }
            CovarPop => sxy / n,
            CovarSamp => sxy / (n - 1.0),
            AvgX => sx / n,
            AvgY => sy / n,
            Intercept => (sy - sx * sxy / sxx) / n,
            R2 if syy == 0.0 => 1.0,
            R2 => sxy * sxy / (sxx * syy),
            Slope => sxy / sxx,
            Sxx => sxx,
            Sxy => sxy,
            Count | Syy => syy,
        })
    }
}
