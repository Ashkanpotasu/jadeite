//! `pg_trgm` (0.15.0, 27e2): podobieństwo tekstów liczone ze wspólnych trójek znaków ([`trigram`]).
//!
//! Operatory (`%`, `<%`, `<->`...) to zwykłe operatory w katalogu, które wołają funkcje stąd. Te, które dają tak albo nie, porównują podobieństwo z progiem
//! sesji (`pg_trgm.*`), dlatego są `STABLE`. Indeks `gin_trgm_ops` jest w `gin.rs`, a jego warunki rozpoznaje [`search`].

use super::super::ast::Volatility;
use super::super::array::Array;
use super::super::trigram::{self, Limits, similarity, word_similarity};
use super::super::types::{DataType, Value};
use super::super::{settings, zone};
use super::{Def, Sign, text};
use crate::error::Result;

const T: DataType = DataType::Text;
const R: DataType = DataType::Real;
const B: DataType = DataType::Boolean;
const TT: &[(&str, DataType)] = &[("", T), ("", T)];

pub const NAME: &str = "pg_trgm";

const THRESHOLD: &str = "pg_trgm.similarity_threshold";

const fn is(id: &'static str, eval: fn(&[Value]) -> Result<Value>) -> Def {
    Def { volatility: Volatility::Stable, ..Def::new(id, id, TT, B, eval) }
}

pub const FUNCTIONS: &[Def] = &[
    Def { volatility: Volatility::Volatile, ..Def::new("set_limit", "set_limit", &[("", R)], R, set_limit) },
    Def { volatility: Volatility::Stable, ..Def::new("show_limit", "show_limit", &[], R, |_| show_limit()) },
    Def::new("show_trgm", "show_trgm", &[("", T)], DataType::array_of(T), show_trgm),
    Def::new("similarity", "similarity", TT, R, |v| Ok(Value::Real(similarity(text(v, 0), text(v, 1))))),
    is("similarity_op", |v| Ok(Value::Boolean(f64::from(similarity(text(v, 0), text(v, 1))) >= limits().similarity))),
    Def::new("similarity_dist", "similarity_dist", TT, R, |v| Ok(Value::Real(1.0 - similarity(text(v, 0), text(v, 1))))),
    Def::new("word_similarity", "word_similarity", TT, R, |v| best(v, (0, 1), false).map(Value::Real)),
    is("word_similarity_op", |v| reaches(v, (0, 1), false)),
    is("word_similarity_commutator_op", |v| reaches(v, (1, 0), false)),
    Def::new("word_similarity_dist_op", "word_similarity_dist_op", TT, R, |v| distance(v, (0, 1), false)),
    Def::new("word_similarity_dist_commutator_op", "word_similarity_dist_commutator_op", TT, R, |v| distance(v, (1, 0), false)),
    Def::new("strict_word_similarity", "strict_word_similarity", TT, R, |v| best(v, (0, 1), true).map(Value::Real)),
    is("strict_word_similarity_op", |v| reaches(v, (0, 1), true)),
    is("strict_word_similarity_commutator_op", |v| reaches(v, (1, 0), true)),
    Def::new("strict_word_similarity_dist_op", "strict_word_similarity_dist_op", TT, R, |v| distance(v, (0, 1), true)),
    Def::new("strict_word_similarity_dist_commutator_op", "strict_word_similarity_dist_commutator_op", TT, R, |v| distance(v, (1, 0), true)),
];

const fn op(name: &'static str, function: &'static str, commutator: &'static str, estimated: bool) -> Sign {
    Sign {
        name,
        left: Some(T),
        right: T,
        function,
        commutator: Some(commutator),
        negator: None,
        restrict: if estimated { Some("matchingsel") } else { None },
        join: if estimated { Some("matchingjoinsel") } else { None },
    }
}

/// Operatory na dwóch tekstach. Tylko te, które dają tak albo nie, mają funkcje szacujące.
pub const OPERATORS: &[Sign] = &[
    op("%", "similarity_op", "%", true),
    op("<->", "similarity_dist", "<->", false),
    op("<%", "word_similarity_op", "%>", true),
    op("%>", "word_similarity_commutator_op", "<%", true),
    op("<<->", "word_similarity_dist_op", "<->>", false),
    op("<->>", "word_similarity_dist_commutator_op", "<<->", false),
    op("<<%", "strict_word_similarity_op", "%>>", true),
    op("%>>", "strict_word_similarity_commutator_op", "<<%", true),
    op("<<<->", "strict_word_similarity_dist_op", "<->>>", false),
    op("<->>>", "strict_word_similarity_dist_commutator_op", "<<<->", false),
];

/// Progi sesji.
fn limits() -> Limits {
    zone::limits()
}

fn set_limit(v: &[Value]) -> Result<Value> {
    settings::set_config(THRESHOLD, Some(&v[0].to_string()), false)?;
    show_limit()
}

/// Z ustawień, a nie z [`limits`], bo `set_limit` mogło je zmienić w tej samej instrukcji. Poza sesją obowiązuje wartość domyślna.
fn show_limit() -> Result<Value> {
    let now = settings::similarity_threshold().unwrap_or(limits().similarity);
    Ok(Value::Real(now as f32))
}

fn show_trgm(v: &[Value]) -> Result<Value> {
    let list = trigram::set(text(v, 0)).iter().map(|t| Value::Text(t.iter().collect())).collect();
    Ok(Array::new(T, list).into())
}

/// Podobieństwo słowa do fragmentu tekstu; `places` = które argumenty są słowem i tekstem.
fn best(v: &[Value], places: (usize, usize), strict: bool) -> Result<f32> {
    word_similarity(text(v, places.0), text(v, places.1), strict, None)
}

fn distance(v: &[Value], places: (usize, usize), strict: bool) -> Result<Value> {
    Ok(Value::Real(1.0 - best(v, places, strict)?))
}

fn reaches(v: &[Value], places: (usize, usize), strict: bool) -> Result<Value> {
    let limit = if strict { limits().strict_word } else { limits().word };
    let found = word_similarity(text(v, places.0), text(v, places.1), strict, Some(limit))?;
    Ok(Value::Boolean(f64::from(found) >= limit))
}

/// Warunek, w którym może pomóc indeks: które argumenty są kolumną i szukanym tekstem (gdy pasują obie strony, kolumną może być każda) oraz próg.
pub fn search(def: &Def) -> Option<(&'static [(usize, usize)], f64)> {
    Some(match def.id {
        "similarity_op" => (&[(0, 1), (1, 0)], limits().similarity),
        "word_similarity_op" => (&[(1, 0)], limits().word),
        "word_similarity_commutator_op" => (&[(0, 1)], limits().word),
        "strict_word_similarity_op" => (&[(1, 0)], limits().strict_word),
        "strict_word_similarity_commutator_op" => (&[(0, 1)], limits().strict_word),
        _ => return None,
    })
}
