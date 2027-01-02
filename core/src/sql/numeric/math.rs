//! Funkcje matematyczne na `NUMERIC`: `sqrt`, `exp`, `ln`, `log`, `power` (0.6.0).
//!
//! Wynik zwykle nie ma skończonego zapisu, więc trzeba wybrać liczbę cyfr po przecinku. Robimy to tak jak
//! PostgreSQL: co najmniej 16 cyfr znaczących, nie mniej niż skala argumentów i najwyżej 1000. Samo liczenie jest
//! nasze: liczby stałoprzecinkowe z zapasem cyfr, a zaokrąglenie dopiero na końcu.
//!
//! „Stałoprzecinkowa z `f`” = duża liczba całkowita, której `f` najmłodszych „cyfr” (po 9 dziesiętnych) jest po przecinku.

use super::*;

/// Najmniejsza liczba cyfr znaczących wyniku i największa skala (jak w PostgreSQL).
const MIN_SIG_DIGITS: i64 = 16;
const MAX_RESULT_SCALE: i64 = 1000;
/// `exp` dalej niż ±6000 to przepełnienie albo zero.
const MAX_EXP: f64 = 6000.0;
/// Zaokrąglone jak w PostgreSQL (nie `consts::LOG10_E`): przy wynikach blisko potęgi 10 ostatnia cyfra decyduje o skali.
//noinspection RsApproxConstant
#[allow(clippy::approx_constant)]
const LOG10_E: f64 = 0.434_294_481_903_252;
const LN_10: f64 = std::f64::consts::LN_10;
/// Zapasowe „cyfry” po przecinku (po 9 dziesiętnych): błędy zaokrągleń w pętlach nie dochodzą do wyniku.
const GUARD: usize = 4;

fn clamp_scale(scale: i64, at_least: usize) -> usize {
    scale.max(at_least as i64).clamp(0, MAX_RESULT_SCALE) as usize
}

fn log_domain(x: &Numeric) -> Result<()> {
    if x.is_zero() {
        return Err(sql_err("2201E", "cannot take logarithm of zero"));
    }
    if x.neg {
        return Err(sql_err("2201E", "cannot take logarithm of a negative number"));
    }
    Ok(())
}

// ---------------------------------------------------------------- liczby stałoprzecinkowe

fn one(f: usize) -> Vec<u32> {
    let mut v = vec![0; f];
    v.push(1);
    v
}

/// `a * 10^n`; dla ujemnego `n` obcina resztę.
fn shift10(a: &[u32], n: i64) -> Vec<u32> {
    if n >= 0 {
        return mul_pow10(a, n as usize);
    }
    let n = n.unsigned_abs() as usize;
    let whole = a.get(n / BASE_DIGITS..).unwrap_or(&[]);
    div_small(whole, 10u64.pow((n % BASE_DIGITS) as u32)).0
}

/// Iloczyn dwóch liczb stałoprzecinkowych z `f`.
fn mul_fixed(a: &[u32], b: &[u32], f: usize) -> Vec<u32> {
    let p = mul_abs(a, b);
    p.get(f..).unwrap_or(&[]).to_vec()
}

/// Zaokrągla `v / 10^(9f) * 10^digits` do liczby całkowitej (połówki w górę).
fn round_fixed(v: &[u32], f: usize, digits: i64) -> Vec<u32> {
    let half = mul_pow10(&[5], f * BASE_DIGITS - 1);
    let mut r = add_abs(&shift10(v, digits), &half);
    r.drain(..f.min(r.len()));
    r
}

/// `ln 10` = 2 * (23 atanh(1/31) + 17 atanh(1/49) + 10 atanh(1/161)).
fn ln10(f: usize) -> Vec<u32> {
    let mut sum = Vec::new();
    for (times, q) in [(46, 31), (34, 49), (20, 161)] {
        let mut power = div_small(&mul_small(&one(f), times), q).0;
        let mut k = 1;
        while !power.is_empty() {
            sum = add_abs(&sum, &div_small(&power, k).0);
            power = div_small(&power, q * q).0;
            k += 2;
        }
    }
    sum
}

/// `e^x` dla `0 <= x < 3`: szereg Taylora dla `x / 2^m`, potem `m` podniesień do kwadratu.
fn exp_small(x: &[u32], f: usize) -> Vec<u32> {
    let m = 8 + f.min(20);
    let x = div_small(x, 1 << m).0;
    let mut sum = one(f);
    let mut term = one(f);
    for k in 1.. {
        term = div_small(&mul_fixed(&term, &x, f), k).0;
        if term.is_empty() {
            break;
        }
        sum = add_abs(&sum, &term);
    }
    for _ in 0..m {
        sum = mul_fixed(&sum, &sum, f);
    }
    sum
}

/// `e^x` zaokrąglone do `scale` cyfr po przecinku.
fn exp_to(x: &Numeric, scale: usize) -> Result<Numeric> {
    let approx = x.to_f64();
    if approx.abs() >= MAX_EXP {
        return if approx > 0.0 { Err(overflow()) } else { Numeric::build(false, Vec::new(), scale) };
    }
    if x.is_zero() {
        return Numeric::build(false, mul_pow10(&[1], scale), scale);
    }
    // e^x = 10^w * e^r, gdzie r = x - w * ln 10 jest małe i nieujemne
    let mut w = (approx / LN_10).floor() as i64;
    let f = (scale as i64 + w).max(0) as usize / BASE_DIGITS + GUARD;
    let x_fixed = shift10(&x.coef, (f * BASE_DIGITS) as i64 - x.scale() as i64);
    let ln10 = if w == 0 && !x.neg { Vec::new() } else { ln10(f) };
    let r = loop {
        let part = mul_small(&ln10, w.unsigned_abs());
        // x ujemne ma też ujemne w
        let (big, small) = if x.neg { (&part, &x_fixed) } else { (&x_fixed, &part) };
        if cmp_abs(big, small).is_ge() {
            break sub_abs(big, small);
        }
        w -= 1; // przybliżenie `f64` wypadło tuż za wielokrotnością ln 10
    };
    Numeric::build(false, round_fixed(&exp_small(&r, f), f, scale as i64 + w), scale)
}

/// `ln x` dla `x > 0` zaokrąglone do `scale` cyfr po przecinku. Bez limitu skali (używane też w połowie obliczeń).
fn ln_to(x: &Numeric, scale: usize) -> Numeric {
    let f = scale / BASE_DIGITS + GUARD;
    // x = y * 10^e, 1 <= y < 10
    let e = x.top_exponent();
    let y = shift10(&x.coef, (f * BASE_DIGITS) as i64 - (e + x.scale() as i64));
    let lift = |v: &[u32], from: usize, to: usize| {
        let mut out = vec![0; to - from];
        out.extend_from_slice(v);
        out
    };
    // Pierwsze 15 cyfr daje `f64`, a każdy krok Halleya je potraja: L += 2 (y - e^L) / (y + e^L).
    let top = y[f] as f64 + y[f - 1] as f64 / 1e9 + y[f - 2] as f64 / 1e18;
    let units = (top.ln().max(0.0) * 1e18) as u64;
    let mut l = vec![(units % BASE) as u32, (units / BASE % BASE) as u32, (units / BASE / BASE) as u32];
    trim(&mut l);
    let (mut lf, mut good) = (2, 15);
    let goal = f * BASE_DIGITS - 12;
    while good < goal {
        good = (good * 3 - 2).min(goal);
        let nf = (good / BASE_DIGITS + 3).min(f);
        l = lift(&l, lf, nf);
        trim(&mut l);
        lf = nf;
        let yn = &y[f - nf..];
        let p = exp_small(&l, nf);
        let up = cmp_abs(yn, &p).is_ge();
        let diff = if up { sub_abs(yn, &p) } else { sub_abs(&p, yn) };
        let step = div_rem(&lift(&mul_small(&diff, 2), 0, nf), &add_abs(yn, &p)).0;
        l = match up {
            true => add_abs(&l, &step),
            false if cmp_abs(&l, &step).is_ge() => sub_abs(&l, &step),
            false => Vec::new(),
        };
    }
    l = lift(&l, lf, f);
    trim(&mut l);
    let shift = if e == 0 { Vec::new() } else { mul_small(&ln10(f), e.unsigned_abs()) };
    let (neg, sum) = match (e < 0, cmp_abs(&shift, &l).is_gt()) {
        (false, _) => (false, add_abs(&l, &shift)),
        (true, true) => (true, sub_abs(&shift, &l)),
        (true, false) => (false, sub_abs(&l, &shift)),
    };
    let coef = round_fixed(&sum, f, scale as i64);
    Numeric { neg: neg && !coef.is_empty(), coef: coef.into(), scale: scale as u32 }
}

/// Część całkowita pierwiastka (Newton; dobry początek daje pierwiastek z górnej połowy liczby).
fn isqrt(n: &[u32]) -> Vec<u32> {
    if n.len() <= 2 {
        let v = n.iter().rev().fold(0u64, |v, d| v * BASE + u64::from(*d)).isqrt();
        let mut out = vec![(v % BASE) as u32, (v / BASE) as u32];
        trim(&mut out);
        return out;
    }
    let low = n.len().div_ceil(4).min((n.len() - 1) / 2);
    let mut x = vec![0; low];
    x.extend(add_abs(&isqrt(&n[2 * low..]), &[1])); // na pewno nie mniej niż wynik
    loop {
        let next = div_small(&add_abs(&x, &div_rem(n, &x).0), 2).0;
        if cmp_abs(&next, &x).is_ge() {
            return x;
        }
        x = next;
    }
}

/// `a * b` zaokrąglone do `scale` cyfr, bez sprawdzania zakresu (wynik pośredni).
fn mul_to(a: &Numeric, b: &Numeric, scale: usize) -> Numeric {
    let product = mul_abs(&a.coef, &b.coef);
    let have = a.scale() + b.scale();
    let coef = if scale >= have {
        mul_pow10(&product, scale - have)
    } else {
        div_half_up(&product, &mul_pow10(&[1], have - scale))
    };
    Numeric { neg: a.neg != b.neg && !coef.is_empty(), coef: coef.into(), scale: scale as u32 }
}

/// `1 / x` zaokrąglone do `scale` cyfr; `x` różne od zera.
fn reciprocal(coef: &[u32], exponent: i64, scale: usize) -> Vec<u32> {
    let shift = scale as i64 - exponent;
    let num = mul_pow10(&[1], shift.max(0) as usize);
    div_half_up(&num, &mul_pow10(coef, (-shift).max(0) as usize))
}

// ---------------------------------------------------------------- funkcje SQL

impl Numeric {
    /// Początek liczby jako `cyfry * 10^wykładnik`: najwyżej `groups` grup po 4 cyfry, liczonych od przecinka.
    /// PostgreSQL szacuje z nich rozmiar wyniku, a od tego zależy skala, więc grupy muszą być te same.
    fn leading(&self, groups: i64) -> (f64, i64) {
        let text = digits_text(&self.coef);
        let text = text.trim_end_matches('0');
        let e = self.top_exponent();
        let first = e.rem_euclid(4) + 1;
        let used = ((text.len() as i64 - first).max(0) as u64).div_ceil(4) as i64 + 1;
        let used = used.min(groups);
        let width = (first + 4 * (used - 1)) as usize;
        let digits = format!("{text:0<width$}")[..width].parse().unwrap_or(0.0);
        (digits, (e.div_euclid(4) - (used - 1)) * 4)
    }

    /// Szacowany wykładnik dziesiętny `ln(self)` (jak `estimate_ln_dweight` w PostgreSQL).
    fn ln_exponent(&self) -> i64 {
        if self.is_zero() || self.neg {
            return 0;
        }
        let one = Numeric::from(1i64);
        let near = |coef: u32| Numeric { neg: false, coef: Box::new([coef]), scale: 1 };
        if *self >= near(9) && *self <= near(11) {
            let diff = Numeric { neg: false, ..self.sub(&one).unwrap_or_default() };
            return if diff.is_zero() { 0 } else { diff.top_exponent() };
        }
        let (digits, exp) = self.leading(2);
        (digits.ln() + exp as f64 * LN_10).abs().log10() as i64
    }

    fn is_integral(&self) -> bool {
        self.scale == 0 || div_rem(&self.coef, &mul_pow10(&[1], self.scale())).1.is_empty()
    }

    pub(crate) fn sqrt(&self) -> Result<Numeric> {
        if self.is_special() && !self.neg {
            return Ok(self.clone());
        }
        if self.neg {
            return Err(sql_err("2201F", "cannot take square root of a negative number"));
        }
        let weight = if self.is_zero() { 0 } else { self.top_exponent().div_euclid(4) };
        self.sqrt_to(clamp_scale(MIN_SIG_DIGITS - (weight * 2 + 1), self.scale()))
    }

    /// Pierwiastek liczby nieujemnej zaokrąglony do `scale` cyfr.
    pub(crate) fn sqrt_to(&self, scale: usize) -> Result<Numeric> {
        // jedna cyfra więcej, obcięta: wystarcza do poprawnego zaokrąglenia
        let root = isqrt(&shift10(&self.coef, 2 * (scale as i64 + 1) - self.scale() as i64));
        Numeric::build(false, div_small(&add_abs(&root, &[5]), 10).0, scale)
    }

    pub(crate) fn exp(&self) -> Result<Numeric> {
        if self.is_special() {
            return Ok(if self.neg { Numeric::default() } else { self.clone() });
        }
        let weight = (self.to_f64() * LOG10_E).clamp(-2000.0, 2000.0) as i64;
        exp_to(self, clamp_scale(MIN_SIG_DIGITS - weight, self.scale()))
    }

    pub(crate) fn ln(&self) -> Result<Numeric> {
        if self.is_nan() {
            return Ok(Numeric::nan());
        }
        log_domain(self)?;
        if self.is_infinite() {
            return Ok(self.clone());
        }
        Ok(ln_to(self, clamp_scale(MIN_SIG_DIGITS - self.ln_exponent(), self.scale())))
    }

    /// Logarytm `self` przy podstawie `base`.
    pub(crate) fn log(&self, base: &Numeric) -> Result<Numeric> {
        if self.is_nan() || base.is_nan() {
            return Ok(Numeric::nan());
        }
        if self.is_infinite() || base.is_infinite() {
            if self.neg || base.neg {
                return Err(sql_err("2201E", "cannot take logarithm of a negative number"));
            }
            log_domain(base)?;
            log_domain(self)?;
            return Ok(match (base.is_infinite(), self.is_infinite()) {
                (true, true) => Numeric::nan(),
                (true, false) => Numeric::default(),
                _ => match base.cmp(&Numeric::from(1i64)) {
                    Ordering::Less => Numeric::infinity(true),
                    Ordering::Equal => return Err(sql_err("22012", "division by zero")),
                    Ordering::Greater => Numeric::infinity(false),
                },
            });
        }
        let (wb, wx) = (base.ln_exponent(), self.ln_exponent());
        let weight = wx - wb;
        let scale = clamp_scale(MIN_SIG_DIGITS - weight, base.scale().max(self.scale()));
        let digits = |w: i64| (scale as i64 + weight - w + 8).max(0) as usize;
        log_domain(base)?;
        log_domain(self)?;
        let (b, x) = (ln_to(base, digits(wb)), ln_to(self, digits(wx)));
        if b.is_zero() {
            return Err(sql_err("22012", "division by zero"));
        }
        let num = mul_pow10(&x.coef, scale + b.scale());
        let den = mul_pow10(&b.coef, x.scale());
        Numeric::build(x.neg != b.neg, div_half_up(&num, &den), scale)
    }

    /// Potęga, w której choć jedna liczba jest `NaN` albo nieskończona.
    #[cold]
    fn power_special(&self, exp: &Numeric) -> Result<Numeric> {
        let one = Numeric::from(1i64);
        if self.is_nan() || exp.is_nan() {
            return Ok(if *self == one || exp.is_zero() { one } else { Numeric::nan() });
        }
        if self.is_zero() && exp.neg {
            return Err(sql_err("2201F", "zero raised to a negative power is undefined"));
        }
        let integral = exp.is_infinite() || exp.is_integral();
        if self.neg && !integral {
            return Err(sql_err("2201F", "a negative number raised to a non-integer power yields a complex result"));
        }
        if *self == one || exp.is_zero() {
            return Ok(one);
        }
        if self.is_zero() {
            return Ok(Numeric::default());
        }
        if exp.is_infinite() {
            return Ok(match self.clone().abs().cmp(&one) {
                Ordering::Equal => one,
                o if o.is_gt() != exp.neg => Numeric::infinity(false),
                _ => Numeric::default(),
            });
        }
        if exp.neg {
            return Ok(Numeric::default());
        }
        let odd = self.neg && shift10(&exp.coef, -(exp.scale() as i64)).first().is_some_and(|d| d % 2 == 1);
        Ok(Numeric::infinity(odd))
    }

    /// `self ^ exp`. `0 ^ 0` = 1, jak w PostgreSQL.
    pub(crate) fn power(&self, exp: &Numeric) -> Result<Numeric> {
        if self.is_special() || exp.is_special() {
            return self.power_special(exp);
        }
        if self.is_zero() && exp.neg {
            return Err(sql_err("2201F", "zero raised to a negative power is undefined"));
        }
        let integral = exp.is_integral();
        if self.neg && !integral {
            return Err(sql_err("2201F", "a negative number raised to a non-integer power yields a complex result"));
        }
        if integral && let Some(n) = exp.to_i64().and_then(|n| i32::try_from(n).ok()) {
            return self.power_int(n, exp.scale());
        }
        if self.is_zero() {
            return Numeric::build(false, Vec::new(), MIN_SIG_DIGITS as usize);
        }
        let base = self.clone().abs();
        // self ^ exp = e ^ (exp * ln self); najpierw z grubsza, żeby poznać rozmiar wyniku
        let w = base.ln_exponent();
        let rough = mul_to(&ln_to(&base, (8 - w).max(0) as usize), exp, (8 - w).max(0) as usize).to_f64();
        if rough.abs() > MAX_EXP * 3.01 / 3.0 {
            return if rough > 0.0 { Err(overflow()) } else { Numeric::build(false, Vec::new(), MAX_RESULT_SCALE as usize) };
        }
        let weight = (rough * LOG10_E) as i64;
        let scale = clamp_scale(MIN_SIG_DIGITS - weight, self.scale().max(exp.scale()));
        let digits = ((scale as i64 + weight).max(0) - w + 8).max(0) as usize;
        let r = exp_to(&mul_to(&ln_to(&base, digits), exp, digits), scale)?;
        let odd = self.neg && shift10(&exp.coef, -(exp.scale() as i64)).first().is_some_and(|d| d % 2 == 1);
        Ok(if odd { r.neg() } else { r })
    }

    /// `width_bucket`: numer przedziału (od 1) przy podziale zakresu `a..b` na `count` równych części, liczony dokładnie.
    pub(crate) fn width_bucket(&self, a: &Numeric, b: &Numeric, count: i32) -> Result<i32> {
        if count <= 0 {
            return Err(sql_err("2201G", "count must be greater than zero"));
        }
        if a.is_nan() || b.is_nan() {
            return Err(sql_err("2201G", "lower and upper bounds cannot be NaN"));
        }
        if a.is_infinite() || b.is_infinite() {
            return Err(sql_err("2201G", "lower and upper bounds must be finite"));
        }
        let up = match a.cmp(b) {
            Ordering::Equal => return Err(sql_err("2201G", "lower bound cannot equal upper bound")),
            o => o.is_lt(),
        };
        if if up { self < a } else { self > a } {
            return Ok(0);
        }
        if if up { self >= b } else { self <= b } {
            return crate::sql::func::after_last(count);
        }
        let (part, width) = (self.sub(a)?, b.sub(a)?);
        let scale = part.scale().max(width.scale());
        let q = div_rem(&mul_small(&part.aligned(scale), count as u64), &width.aligned(scale)).0;
        // iloraz jest mniejszy niż `count`, więc mieści się w dwóch „cyfrach”
        let q = q.iter().rev().fold(0, |n, d| n * BASE as i64 + i64::from(*d));
        Ok(q as i32 + 1)
    }

    /// Potęga całkowita: kolejne kwadraty, z zachowaniem tylko potrzebnych cyfr znaczących.
    fn power_int(&self, exp: i32, exp_scale: usize) -> Result<Numeric> {
        // przybliżony wykładnik dziesiętny wyniku
        let size = if self.is_zero() {
            0.0
        } else {
            let (digits, p) = self.leading(4);
            f64::from(exp) * (digits.log10() + p as f64)
        };
        if size > MAX_INT_DIGITS as f64 {
            return Err(overflow());
        }
        if size + 1.0 < -(MAX_RESULT_SCALE as f64) {
            return Numeric::build(false, Vec::new(), MAX_RESULT_SCALE as usize);
        }
        let scale = clamp_scale(MIN_SIG_DIGITS - size as i64, self.scale().max(exp_scale));
        match exp {
            0 => return Numeric::build(false, mul_pow10(&[1], scale), scale),
            1 => return self.round(scale),
            2 => {
                let r = mul_to(self, self, scale);
                return Numeric::build(false, r.coef.into(), scale);
            }
            _ if self.is_zero() => return Numeric::build(false, Vec::new(), scale),
            _ => {}
        }
        let keep = (1 + scale as i64 + size as i64).max(0) as usize / BASE_DIGITS + GUARD;
        let cut = |mut coef: Vec<u32>, exponent: i64| {
            let extra = coef.len().saturating_sub(keep);
            coef.drain(..extra);
            (coef, exponent + (extra * BASE_DIGITS) as i64)
        };
        // liczba = coef * 10^wykładnik
        let mut square = (self.coef.to_vec(), -(self.scale() as i64));
        let mut result = (vec![1], 0);
        let mut left = exp.unsigned_abs();
        loop {
            if left & 1 == 1 {
                result = cut(mul_abs(&result.0, &square.0), result.1 + square.1);
            }
            left >>= 1;
            if left == 0 {
                break;
            }
            square = cut(mul_abs(&square.0, &square.0), square.1 * 2);
        }
        let (coef, exponent) = result;
        let coef = if exp < 0 {
            reciprocal(&coef, exponent, scale)
        } else {
            let shift = scale as i64 + exponent;
            if shift >= 0 { mul_pow10(&coef, shift as usize) } else { div_half_up(&coef, &mul_pow10(&[1], -shift as usize)) }
        };
        Numeric::build(self.neg && exp % 2 != 0, coef, scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> Numeric {
        s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    /// Wartości sprawdzone modułem `decimal` Pythona; skale potęg całkowitych jak od
    /// PostgreSQL 16 (wcześniej było zawsze 16 cyfr po przecinku). Pełny zestaw: `tests/data/postgres/numeric.sql`.
    #[test]
    fn values_and_scales_like_postgres() {
        let mut bad = Vec::new();
        let mut check = |what: String, got: Result<Numeric>, want: &str| {
            let got = got.map_or_else(|e| e.sqlstate().to_string(), |v| v.to_string());
            if got != want {
                bad.push(format!("{what}: {got}, oczekiwano {want}"));
            }
        };
        for (x, want) in [
            ("2", "1.414213562373095"), ("0", "0.000000000000000"), ("4", "2.000000000000000"), ("71.0", "8.426149773176359"),
            ("33000", "181.6590212458495"), ("1.000000000000003", "1.000000000000001"), ("-1", "2201F"), ("1e40", "100000000000000000000"),
        ] {
            check(format!("sqrt({x})"), n(x).sqrt(), want);
        }
        for (x, want) in [
            ("0", "1.0000000000000000"), ("1.0", "2.7182818284590452"), ("32.999", "214429043492155.053"),
            ("1.0000000000000000000000000000000000000000000000000000000000000000000000", "2.7182818284590452353602874713526624977572470936999595749669676277240766"),
            ("-32.999", "0.000000000000004663547361468248"), ("123.456", "413294435277809344957685441227343146614594393746575438.725"),
            ("-123.456", "0.000000000000000000000000000000000000000000000000000002419582541264601"), ("6000", "22003"),
        ] {
            check(format!("exp({x})"), n(x).exp(), want);
        }
        for (x, want) in [
            ("2", "0.6931471805599453"), ("1", "0.0000000000000000"), ("1.2345678e-28", "-64.26166165451762991204894255882820859"),
            ("0.0456789", "-3.0861187944847439"), ("0.99949452", "-0.00050560779808326467"), ("1.00049687395", "0.00049675054901370394"),
            ("1234.567890123456789", "7.1184763012977896"), ("580397.490724", "13.271468476626518"), ("9.342536355e34", "80.522470935524187"),
            ("0", "2201E"), ("-1", "2201E"),
        ] {
            check(format!("ln({x})"), n(x).ln(), want);
        }
        for (b, x, want) in [
            ("10", "100", "2.0000000000000000"), ("2.0", "64", "6.0000000000000000"), ("10", "3.4634998359873254962349856073435545", "0.5395151714070134409152404011959981"),
            ("0.99923", "4.58934e34", "-103611.55579544132"), ("1", "2", "22012"), ("0", "-1", "2201E"), ("10", "0", "2201E"),
        ] {
            check(format!("log({b}, {x})"), n(x).log(&n(b)), want);
        }
        for (b, e, want) in [
            ("32.1", "9.8", "580429286790711.10"), ("3.789", "21.0000000000000000", "1409343026052.8716016316022141"),
            ("3.789", "35", "177158169650516670809.382"), ("1.2", "345", "2077446682327378559843444695.6"),
            ("0.12", "-20", "2608405330458882702.55"), ("1.000000000123", "-2147483648", "0.7678656556403084"),
            ("0.5678", "-85", "782333637740774446257.7719"), ("2.5", "2", "6.2500000000000000"), ("0", "0", "1.0000000000000000"),
            ("0", "2.5", "0.0000000000000000"), ("0", "-1", "2201F"), ("-8", "0.5", "2201F"), ("-2", "3", "-8.0000000000000000"),
            ("-2", "-3", "-0.1250000000000000"), ("10", "200000", "22003"), ("1", "1e20", "1.0000000000000000"), ("-1", "1e20", "1.0000000000000000"),
            ("-1", "100000000000000000001", "-1.0000000000000000"), ("2", "1e20", "22003"), ("2.5", "1", "2.5000000000000000"),
        ] {
            check(format!("{b} ^ {e}"), n(b).power(&n(e)), want);
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// Tożsamości na losowych liczbach: wynik nie może różnić się od dokładnego o więcej niż pół ostatniej cyfry
    /// (porównanie z tym samym działaniem policzonym z dużo większą skalą) i musi zgadzać się z `f64`.
    #[test]
    fn random_values_are_correctly_rounded() {
        let mut x = 0xD1B5_4A32_D192_ED03u64;
        let mut rnd = move |m: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % m
        };
        let close = |a: &Numeric, b: f64, what: &str| {
            let a = a.to_f64();
            assert!((a - b).abs() <= b.abs().max(1e-300) * 1e-11 + 1e-14, "{what}: {a} i {b}");
        };
        for i in 0..1500 {
            let digits: String = (0..1 + rnd(30)).map(|_| char::from(b'0' + rnd(10) as u8)).collect();
            let v = n(&format!("1{digits}e-{}", rnd(40)));
            let f = v.to_f64();
            let root = v.sqrt().unwrap();
            close(&root, f.sqrt(), "sqrt");
            // pierwiastek: (r - pół)² <= v <= (r + pół)²
            let half = Numeric::build(false, vec![5], root.scale() + 1).unwrap();
            let (lo, hi) = (root.sub(&half).unwrap(), root.add(&half).unwrap());
            assert!((lo.neg || mul_to(&lo, &lo, 2 * lo.scale()) <= v) && v <= mul_to(&hi, &hi, 2 * hi.scale()), "sqrt({v})");
            let ln = v.ln().unwrap();
            close(&ln, f.ln(), "ln");
            assert_eq!(ln_to(&v, ln.scale() + 40).round(ln.scale()).unwrap().to_string(), ln.to_string(), "ln({v})");
            let e = if rnd(2) == 0 { ln } else { ln.neg() };
            let exp = e.exp().unwrap();
            let finer = exp_to(&e, exp.scale() + 40).unwrap();
            assert_eq!(finer.round(exp.scale()).unwrap().to_string(), exp.to_string(), "exp({e})");
            // ln(e^x) = x z dokładnością do skali e^x
            if i % 10 == 0 {
                let back = ln_to(&finer, 25).sub(&e).unwrap();
                assert!(back.is_zero() || back.top_exponent() < -20, "ln(exp({e})) - {e} = {back}");
            }
            // potęga całkowita wobec zwykłego mnożenia
            let (b, k) = (n(&format!("{}.{:03}", rnd(50), rnd(1000))), rnd(12) as i32);
            let exact = (0..k).fold(Numeric::from(1i64), |p, _| p.mul(&b).unwrap());
            let p = b.power(&Numeric::from(i64::from(k))).unwrap();
            assert_eq!(p.to_string(), exact.round(p.scale()).unwrap().to_string(), "{b} ^ {k}");
        }
        // dużo cyfr: 1000 po przecinku i długie argumenty
        let long = n(&format!("2.{}", "7".repeat(1200)));
        for r in [long.sqrt(), long.ln(), long.exp(), long.log(&n("3")), long.power(&n("0.3"))] {
            assert_eq!(r.unwrap().scale(), 1000);
        }
        let big = n(&format!("1{}", "3".repeat(60_000)));
        assert!(big.sqrt().unwrap().top_exponent() == 30_000);
        assert_eq!(ln_to(&ln_to(&n("7"), 900), 900).scale(), 900);
    }
}
