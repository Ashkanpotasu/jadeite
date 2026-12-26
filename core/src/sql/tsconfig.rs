//! Konfiguracje wyszukiwania pełnotekstowego (`regconfig`): `simple` i języki Snowball. Konfiguracja mówi, co zrobić
//! z każdym rodzajem tokenu z parsera ([`super::tsparse`]): słowa idą przez słownik języka (stop-słowa + stemmer
//! Snowball z biblioteki `snowball_stemmers_rs` – najnowszy Snowball, te same języki co PostgreSQL 19), liczby, adresy i ścieżki – przez słownik `simple` (same małe litery),
//! a znaczniki, encje, odstępy i protokoły są pomijane. Tak samo jak w konfiguracjach wbudowanych w PostgreSQL.
//!
//! Listy stop-słów (`stop/*.stop`) pochodzą z projektu Snowball (licencja BSD) i są tymi samymi plikami, których
//! używa PostgreSQL 19 – poza `polish.stop`, napisaną przez nas (PostgreSQL 19 ma konfigurację `polish` bez stop-słów).

use std::collections::HashSet;
use std::sync::OnceLock;

use snowball_stemmers_rs::{Algorithm, Stemmer};

use super::tsearch::{self, MAX_LEXEME, MAX_POS, Node, Op, Operand, Part, Position, TsQuery, TsVector};
use super::tsparse::{self, Token};
use crate::error::{Result, sql_err};

/// Konfiguracja używana, gdy funkcja jej nie dostaje (`default_text_search_config` w PostgreSQL; tu stała).
pub(crate) const DEFAULT: &str = "english";

/// Słowo dłuższe niż tyle bajtów nie trafia do stemmera (jak w PostgreSQL: to na pewno nie słowo języka).
const MAX_STEM: usize = 1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Config {
    name: &'static str,
    /// Słowa spoza ASCII; `None` = `simple`.
    words: Option<Lang>,
    /// Słowa z samych liter ASCII (w `russian` – angielski, jak w PostgreSQL).
    ascii: Option<Lang>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Lang {
    algorithm: Algorithm,
    stop: Option<usize>,
}

/// Listy stop-słów; indeksy w `LANGS`. Wszystkie poza polską to pliki PostgreSQL 19 (z projektu Snowball).
const STOP: [&str; 16] = [
    include_str!("stop/danish.stop"),
    include_str!("stop/dutch.stop"),
    include_str!("stop/english.stop"),
    include_str!("stop/finnish.stop"),
    include_str!("stop/french.stop"),
    include_str!("stop/german.stop"),
    include_str!("stop/hungarian.stop"),
    include_str!("stop/italian.stop"),
    include_str!("stop/nepali.stop"),
    include_str!("stop/norwegian.stop"),
    include_str!("stop/polish.stop"),
    include_str!("stop/portuguese.stop"),
    include_str!("stop/russian.stop"),
    include_str!("stop/spanish.stop"),
    include_str!("stop/swedish.stop"),
    include_str!("stop/turkish.stop"),
];

/// Konfiguracje językowe PostgreSQL 19 (stemmery z najnowszego Snowball) i numer listy stop-słów. PostgreSQL nie ma listy dla `polish` –
/// nasza jest własna (świadoma różnica, decyzja właściciela).
/// Nazwy wszystkich konfiguracji.
pub fn names() -> impl Iterator<Item = &'static str> {
    std::iter::once("simple").chain(LANGS.iter().map(|l| l.0))
}

const LANGS: [(&str, Algorithm, Option<usize>); 31] = [
    ("arabic", Algorithm::Arabic, None),
    ("armenian", Algorithm::Armenian, None),
    ("basque", Algorithm::Basque, None),
    ("catalan", Algorithm::Catalan, None),
    ("danish", Algorithm::Danish, Some(0)),
    ("dutch", Algorithm::Dutch, Some(1)),
    ("english", Algorithm::English, Some(2)),
    ("esperanto", Algorithm::Esperanto, None),
    ("estonian", Algorithm::Estonian, None),
    ("finnish", Algorithm::Finnish, Some(3)),
    ("french", Algorithm::French, Some(4)),
    ("german", Algorithm::German, Some(5)),
    ("greek", Algorithm::Greek, None),
    ("hindi", Algorithm::Hindi, None),
    ("hungarian", Algorithm::Hungarian, Some(6)),
    ("indonesian", Algorithm::Indonesian, None),
    ("irish", Algorithm::Irish, None),
    ("italian", Algorithm::Italian, Some(7)),
    ("lithuanian", Algorithm::Lithuanian, None),
    ("nepali", Algorithm::Nepali, Some(8)),
    ("norwegian", Algorithm::Norwegian, Some(9)),
    ("polish", Algorithm::Polish, Some(10)),
    ("portuguese", Algorithm::Portuguese, Some(11)),
    ("romanian", Algorithm::Romanian, None),
    ("russian", Algorithm::Russian, Some(12)),
    ("serbian", Algorithm::Serbian, None),
    ("spanish", Algorithm::Spanish, Some(13)),
    ("swedish", Algorithm::Swedish, Some(14)),
    ("tamil", Algorithm::Tamil, None),
    ("turkish", Algorithm::Turkish, Some(15)),
    ("yiddish", Algorithm::Yiddish, None),
];

/// Konfiguracje, w których słowa z samych liter ASCII idą przez słownik angielski (jak w PostgreSQL).
const ASCII_ENGLISH: [&str; 2] = ["hindi", "russian"];

fn stop_words(n: usize) -> &'static HashSet<Box<str>> {
    static SETS: [OnceLock<HashSet<Box<str>>>; STOP.len()] = [const { OnceLock::new() }; STOP.len()];
    SETS[n].get_or_init(|| STOP[n].lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| lower(l).into()).collect())
}

fn stemmer(a: Algorithm) -> &'static Stemmer {
    static STEMMERS: [OnceLock<Stemmer>; LANGS.len()] = [const { OnceLock::new() }; LANGS.len()];
    let i = LANGS.iter().position(|l| l.1 == a).unwrap_or(0);
    STEMMERS[i].get_or_init(|| Stemmer::create(a))
}

impl Config {
    /// Konfiguracja po nazwie (`english`, `pg_catalog.english`, wielkość liter bez znaczenia, jak nazwa w SQL).
    pub(crate) fn lookup(name: &str) -> Result<Config> {
        let key = name.trim().to_ascii_lowercase();
        let key = key.strip_prefix("pg_catalog.").unwrap_or(&key);
        if key == "simple" {
            return Ok(Config { name: "simple", words: None, ascii: None });
        }
        if let Some(&(name, algorithm, stop)) = LANGS.iter().find(|l| l.0 == key) {
            let words = Lang { algorithm, stop };
            let ascii = if ASCII_ENGLISH.contains(&name) { Lang { algorithm: Algorithm::English, stop: Some(2) } } else { words };
            return Ok(Config { name, words: Some(words), ascii: Some(ascii) });
        }
        Err(sql_err("42704", format!("text search configuration \"{}\" does not exist", name.trim())))
    }

    pub(crate) fn name(&self) -> &'static str {
        self.name
    }

    /// Leksem tokenu: `None` – token pomijany (bez pozycji), `Some(None)` – stop-słowo (zajmuje pozycję).
    pub(crate) fn lexize(self, t: Token<'_>) -> Option<Option<String>> {
        if t.kind.is_skipped() {
            return None;
        }
        let low = lower(t.text);
        let lang = match t.kind {
            k if !k.is_word() => None,
            k if k.is_ascii_word() => self.ascii,
            _ => self.words,
        };
        let Some(lang) = lang else {
            return Some(Some(low));
        };
        if lang.stop.is_some_and(|n| stop_words(n).contains(low.as_str())) {
            return Some(None);
        }
        if low.len() > MAX_STEM {
            return Some(Some(low));
        }
        let stem = stemmer(lang.algorithm).stem(&low);
        if stem.is_empty() {
            return Some(Some(low));
        }
        Some(Some(stem.into_owned()))
    }

    /// Leksemy tekstu z numerami pozycji (od 1; stop-słowo zajmuje pozycję, słowo dłuższe niż 2047 bajtów jest
    /// pomijane – PostgreSQL zgłasza wtedy tylko ostrzeżenie).
    pub(crate) fn lexemes(self, text: &str) -> Vec<(u32, Option<String>)> {
        self.lexemes_after(text, 0)
    }

    /// Jak [`Config::lexemes`], ale numery idą dalej od `pos`.
    fn lexemes_after(self, text: &str, mut pos: u32) -> Vec<(u32, Option<String>)> {
        let mut out = Vec::new();
        for t in tsparse::tokenize(text) {
            if t.text.len() >= MAX_LEXEME {
                continue;
            }
            if let Some(lexeme) = self.lexize(t) {
                pos += 1;
                out.push((pos, lexeme));
            }
        }
        out
    }

    pub(crate) fn to_tsvector(self, text: &str) -> Result<TsVector> {
        self.join([text].into_iter())
    }

    /// Wektor z kilku tekstów (`tsvector_update_trigger`): każdy jest dzielony osobno, a pozycje biegną przez wszystkie.
    pub(crate) fn join<'t>(self, texts: impl Iterator<Item = &'t str>) -> Result<TsVector> {
        let mut last = 0;
        let mut lexemes = Vec::new();
        for text in texts {
            lexemes.extend(self.lexemes_after(text, last));
            last = lexemes.last().map_or(0, |l| l.0);
        }
        let words = lexemes
            .into_iter()
            .filter_map(|(pos, w)| {
                let pos = pos.min(u32::from(MAX_POS)) as u16;
                w.map(|w| tsearch::Lexeme { word: w.into(), positions: vec![Position::new(pos, 0)].into() })
            })
            .collect();
        TsVector::build(words)
    }

    /// Słowo zapytania po słowniku: kolejne leksemy połączone operatorem `op` (fraza w `to_tsquery`, AND
    /// w `plainto_tsquery`), stop-słowa w środku zostają jako odstęp we frazie; bez leksemów – samo stop-słowo.
    pub(crate) fn operand(self, text: &str, weights: u8, prefix: bool, op: Op) -> Part {
        let mut part: Option<Part> = None;
        let mut last = 0u32;
        for (pos, word) in self.lexemes(text) {
            let Some(word) = word else { continue };
            if part.is_some() {
                while last + 1 < pos {
                    part = Some(tsearch::chain(op, part, Part::stop()));
                    last += 1;
                }
            }
            let node = Node::Word(Operand { word: word.into(), weights, prefix });
            part = Some(tsearch::chain(op, part, Part::node(node)));
            last = pos;
        }
        part.unwrap_or_else(Part::stop)
    }

    pub(crate) fn to_tsquery(self, text: &str) -> Result<TsQuery> {
        tsearch::parse_query(text, tsearch::Mode::Query, &mut |o| {
            Ok(self.operand(&o.word, o.weights, o.prefix, Op::Phrase(1)))
        })
    }

    pub(crate) fn plainto_tsquery(self, text: &str) -> Result<TsQuery> {
        TsQuery::new(self.operand(text, 0, false, Op::And).node)
    }

    pub(crate) fn phraseto_tsquery(self, text: &str) -> Result<TsQuery> {
        TsQuery::new(self.operand(text, 0, false, Op::Phrase(1)).node)
    }

    pub(crate) fn websearch_to_tsquery(self, text: &str) -> Result<TsQuery> {
        tsearch::parse_web(text, &mut |w| Ok(self.operand(w, 0, false, Op::And)))
    }
}

/// Małe litery jak `lower()` w PostgreSQL na bazie UTF-8: znak po znaku, bez reguł zależnych od kontekstu
/// (końcowa sigma zostaje `σ`).
pub(crate) fn lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'İ' => out.push('i'),
            c => out.extend(c.to_lowercase()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(cfg: &str, text: &str) -> String {
        Config::lookup(cfg).unwrap().to_tsvector(text).unwrap().to_string()
    }

    #[test]
    fn configurations() {
        assert_eq!(v("simple", "The Fat Rats ate the fat cheese"), "'ate':4 'cheese':7 'fat':2,6 'rats':3 'the':1,5");
        assert_eq!(v("english", "The Fat Rats ate the fat cheese"), "'ate':4 'chees':7 'fat':2,6 'rat':3");
        assert_eq!(Config::lookup("klingon").unwrap_err().sqlstate(), "42704");
        // przykład z PostgreSQL 19 ('i':6 tam zostaje – u nas to stop-słowo)
        assert_eq!(
            v("polish", "Niepokojące tajemnice, stopniowe odkrywanie sekretów i rozbudowane teorie przyciągnęły tłumy widzów."),
            "'niepokoj':1 'odkrywan':4 'przyciągnęł':9 'rozbudowan':7 'sekret':5 'stopniow':3 'tajemnic':2 'teor':8 'tłum':10 'widz':11"
        );
        // hindi, jak russian: słowa ASCII przez angielski
        assert_eq!(v("hindi", "running"), "'run':1");
        for (name, ..) in LANGS {
            assert!(!v(name, "abc").is_empty(), "{name}");
        }
        let q = |f: fn(Config, &str) -> Result<TsQuery>, t: &str| f(Config::lookup("english").unwrap(), t).unwrap().to_string();
        assert_eq!(q(Config::to_tsquery, "foo-bar"), "'foo-bar' <-> 'foo' <-> 'bar'");
        assert_eq!(q(Config::phraseto_tsquery, "cat in the hat"), "'cat' <3> 'hat'");
        assert_eq!(q(Config::websearch_to_tsquery, "signal -\"segmentation fault\""), "'signal' & !( 'segment' <-> 'fault' )");
    }
}
