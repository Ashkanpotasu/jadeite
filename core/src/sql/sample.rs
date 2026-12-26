//! `TABLESAMPLE` (0.14.0, 26b): losowa część wierszy tabeli.
//!
//! O tym, czy wiersz jest w próbie, decyduje skrót jego klucza i ziarna, a nie kolejność czytania. Dzięki temu próba jest ta sama przy pełnym
//! odczycie, przez indeks i w JOIN-ie, a z `REPEATABLE` także przy następnym zapytaniu. PostgreSQL w metodzie `SYSTEM` wybiera całe strony; u nas
//! strona jest szczegółem drzewa, więc obie metody wybierają pojedyncze wiersze.

use super::ast::{Expr, TableSample};
use super::exec::describing;
use super::expr::{Binder, eval};
use super::func;
use super::types::{DataType, Value};
use crate::error::{Result, sql_err, sql_err_at};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    /// Wiersz jest w próbie, gdy jego skrót jest mniejszy; `2^64` = wszystkie.
    limit: u128,
    seed: u64,
}

impl Sample {
    /// Argumenty liczy się raz, przed czytaniem tabeli, więc plan z próbą nie nadaje się do pamięci planów.
    pub fn bind(b: &Binder, s: &TableSample) -> Result<Sample> {
        let name = &s.method.name;
        if !matches!(name.text.as_str(), "bernoulli" | "system") || !matches!(s.method.schema_str(), None | Some("pg_catalog")) {
            return Err(sql_err_at("42704", format!("tablesample method {} does not exist", name.text), s.method.pos()));
        }
        if s.args.len() != 1 {
            let msg = format!("tablesample method {} requires 1 argument, not {}", name.text, s.args.len());
            return Err(sql_err_at("2202H", msg, s.method.pos()));
        }
        let percent = number(b, &s.args[0], DataType::Real)?;
        let seed = s.seed.as_ref().map(|e| number(b, e, DataType::Double)).transpose()?;
        if describing() {
            return Ok(Sample { limit: 0, seed: 0 }); // parametry nie mają jeszcze wartości
        }
        let percent = percent.ok_or_else(|| sql_err("2202H", "TABLESAMPLE parameter cannot be null"))?;
        let seed = match seed {
            Some(v) => (v.ok_or_else(|| sql_err("2202G", "TABLESAMPLE REPEATABLE parameter cannot be null"))? + 0.0).to_bits(),
            None => func::random_u64()?,
        };
        if !(0.0..=100.0).contains(&percent) {
            return Err(sql_err("2202H", "sample percentage must be between 0 and 100"));
        }
        Ok(Sample { limit: (percent / 100.0 * 2f64.powi(64)) as u128, seed })
    }

    pub fn fraction(&self) -> f64 {
        self.limit as f64 / 2f64.powi(64)
    }

    /// Czy wiersz o tym kluczu jest w próbie? `table` odróżnia partycje.
    pub fn takes(&self, table: u32, key: &[u8]) -> bool {
        let mut h = mix(self.seed ^ u64::from(table));
        for part in key.chunks(8) {
            let mut b = [0; 8];
            b[..part.len()].copy_from_slice(part);
            h = mix(h ^ u64::from_le_bytes(b));
        }
        u128::from(mix(h ^ key.len() as u64)) < self.limit
    }
}

/// Krok splitmix64: każdy bit wejścia zmienia średnio połowę bitów wyniku.
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Wartość argumentu; `None` = NULL.
fn number(b: &Binder, e: &Expr, ty: DataType) -> Result<Option<f64>> {
    let e = b.assign(e, "TABLESAMPLE", ty)?;
    if e.has_subquery() {
        return Err(sql_err("0A000", "subqueries and user-defined functions in TABLESAMPLE are not supported yet"));
    }
    if describing() {
        return Ok(None);
    }
    Ok(match eval(&e, &[], None)?.into_owned() {
        Value::Real(x) => Some(f64::from(x)),
        Value::Double(x) => Some(x),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_right_share() {
        for percent in [0.0, 1.0, 25.0, 50.0, 99.0, 100.0] {
            for seed in [0u64, 1, 42] {
                let s = Sample { limit: (percent / 100.0 * 2f64.powi(64)) as u128, seed };
                let taken = (0..20_000u64).filter(|i| s.takes(7, &i.to_be_bytes())).count() as f64 / 200.0;
                assert!((taken - percent).abs() < 1.5, "{percent}% with seed {seed} gave {taken}%");
            }
        }
    }
}
