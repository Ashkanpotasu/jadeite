//! Konfiguracje wyszukiwania pełnotekstowego (`regconfig`): `simple` i języki Snowball. Konfiguracja mówi, co zrobić
//! z każdym rodzajem tokenu z parsera ([`super::tsparse`]): słowa idą przez słownik języka (stop-słowa + stemmer
//! Snowball z biblioteki `snowball_stemmers_rs` – najnowszy Snowball, te same języki co PostgreSQL 19), liczby, adresy i ścieżki – przez słownik `simple` (same małe litery),
//! a znaczniki, encje, odstępy i protokoły są pomijane. Tak samo jak w konfiguracjach wbudowanych w PostgreSQL.
//!
//! Listy stop-słów (`stop/*.stop`) pochodzą z projektu Snowball (licencja BSD) i są tymi samymi plikami, których
//! używa PostgreSQL 19 – poza `polish.stop`, napisaną przez nas (PostgreSQL 19 ma konfigurację `polish` bez stop-słów).

use std::collections::HashSet;
use std::ops::Range;

use snowball_stemmers_rs::{Algorithm, Stemmer};

use super::tsdict::{Engine, Lex, Lexer, Ready};
use super::tsearch::{self, MAX_LEXEME, MAX_POS, Node, Op, Operand, Part, Position, TsQuery, TsVector};
use super::tsobject::TextConfig;
use super::tsparse::{self, Kind, Token};
use crate::error::Result;
use crate::sync::{Arc, OnceLock};

/// Słowo dłuższe niż tyle bajtów nie trafia do stemmera (jak w PostgreSQL: to na pewno nie słowo języka).
const MAX_STEM: usize = 1000;

/// Wbudowana konfiguracja.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Builtin {
    /// Słowa spoza ASCII: numer w [`LANGS`]; `None` = `simple`.
    words: Option<usize>,
    /// Słowa z samych liter ASCII (w `russian` – angielski, jak w PostgreSQL).
    ascii: Option<usize>,
}

/// Konfiguracja gotowa do użycia.
#[derive(Clone, Debug)]
pub(crate) enum Config {
    Builtin(Builtin),
    User(Arc<TextConfig>),
}

/// Leksem tekstu.
pub(crate) struct Word {
    pub pos: u32,
    pub variant: u16,
    pub prefix: bool,
    pub word: String,
}

/// Numery z `pg_ts_config` i `pg_ts_dict`. Są stałe, bo może na nie wskazywać kolumna `regconfig`: kolejność [`LANGS`] jest częścią formatu pliku,
/// więc nowy język wolno tylko dopisać na końcu.
pub(crate) const SIMPLE_CONFIG: u32 = 3748;
pub(crate) const SIMPLE_DICTIONARY: u32 = 3765;
const FIRST_LANGUAGE: u32 = 13_000;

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

/// Nazwy i numery wbudowanych konfiguracji.
pub(crate) fn configurations() -> impl Iterator<Item = (&'static str, u32)> {
    let languages = LANGS.iter().zip((FIRST_LANGUAGE..).step_by(2)).map(|(l, oid)| (l.0, oid));
    std::iter::once(("simple", SIMPLE_CONFIG)).chain(languages)
}

/// Nazwy i numery wbudowanych słowników; `Some` = numer języka.
pub(crate) fn dictionaries() -> impl Iterator<Item = (String, u32, Option<usize>)> {
    let languages = (0..LANGS.len()).map(|i| (format!("{}_stem", LANGS[i].0), FIRST_LANGUAGE + 2 * i as u32 + 1, Some(i)));
    std::iter::once(("simple".to_string(), SIMPLE_DICTIONARY, None)).chain(languages)
}

/// Wbudowany słownik o tym numerze.
pub(crate) fn dictionary(oid: u32) -> Option<Arc<Engine>> {
    static ALL: [OnceLock<Arc<Engine>>; LANGS.len() + 1] = [const { OnceLock::new() }; LANGS.len() + 1];
    if oid == SIMPLE_DICTIONARY {
        return Some(ALL[LANGS.len()].get_or_init(|| Arc::new(Engine::Simple { stop: None, accept: true })).clone());
    }
    let i = oid.checked_sub(FIRST_LANGUAGE + 1).filter(|n| n % 2 == 0)? as usize / 2;
    LANGS.get(i).map(|_| ALL[i].get_or_init(|| Arc::new(Engine::Language(i))).clone())
}

/// Numer języka Snowball o tej nazwie (wielkość liter bez znaczenia).
pub(crate) fn language(name: &str) -> Option<usize> {
    LANGS.iter().position(|l| l.0.eq_ignore_ascii_case(name))
}

/// Nazwa języka i czy ma listę stop-słów.
pub(crate) fn language_name(i: usize) -> (&'static str, bool) {
    (LANGS[i].0, LANGS[i].2.is_some())
}

/// Wbudowana lista stop-słów o tej nazwie.
pub(crate) fn stop_file(name: &str) -> Option<&'static str> {
    LANGS.iter().find(|l| l.0 == name).and_then(|l| l.2).map(|n| STOP[n])
}

/// Konfiguracje językowe PostgreSQL 19 (stemmery z najnowszego Snowball) i numer listy stop-słów. PostgreSQL nie ma listy dla `polish` –
/// nasza jest własna (świadoma różnica, decyzja właściciela).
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

/// Rdzeń słowa zapisanego już małymi literami.
pub(crate) fn stem(language: usize, low: String) -> String {
    static STEMMERS: [OnceLock<Stemmer>; LANGS.len()] = [const { OnceLock::new() }; LANGS.len()];
    if low.len() > MAX_STEM {
        return low;
    }
    let stemmer = STEMMERS[language].get_or_init(|| Stemmer::create(LANGS[language].1));
    let stem = stemmer.stem(&low);
    if stem.is_empty() { low } else { stem.into_owned() }
}

/// Słowo (małymi literami) po wbudowanym słowniku języka; `None` = stop-słowo.
pub(crate) fn language_word(language: usize, low: String) -> Option<String> {
    if low.is_empty() || LANGS[language].2.is_some_and(|n| stop_words(n).contains(low.as_str())) {
        return None;
    }
    Some(stem(language, low))
}

impl Builtin {
    /// Wbudowana konfiguracja o tym numerze.
    pub(crate) fn by_oid(oid: u32) -> Option<Builtin> {
        if oid == SIMPLE_CONFIG {
            return Some(Builtin { words: None, ascii: None });
        }
        let i = oid.checked_sub(FIRST_LANGUAGE).filter(|n| n % 2 == 0)? as usize / 2;
        let words = LANGS.get(i).map(|_| i)?;
        let ascii = if ASCII_ENGLISH.contains(&LANGS[i].0) { language("english") } else { Some(words) };
        Some(Builtin { words: Some(words), ascii })
    }

    fn language(self, kind: Kind) -> Option<usize> {
        match kind {
            k if !k.is_word() => None,
            k if k.is_ascii_word() => self.ascii,
            _ => self.words,
        }
    }

    /// Numer słownika, przez który idzie ten rodzaj tokenu; `None` = token jest pomijany.
    pub(crate) fn dictionary_for(self, kind: Kind) -> Option<u32> {
        (!kind.is_skipped()).then(|| self.language(kind).map_or(SIMPLE_DICTIONARY, |i| FIRST_LANGUAGE + 2 * i as u32 + 1))
    }

    /// Leksem tokenu: `None` – token pomijany (bez pozycji), `Some(None)` – stop-słowo (zajmuje pozycję).
    fn lexize(self, t: Token<'_>) -> Option<Option<String>> {
        if t.kind.is_skipped() {
            return None;
        }
        let low = lower(t.text);
        Some(match self.language(t.kind) {
            None => Some(low),
            Some(i) => language_word(i, low),
        })
    }
}

impl Config {
    /// Słowniki tego rodzaju tokenu, po kolei.
    pub(crate) fn dictionaries(&self, kind: Kind) -> Vec<(u32, Ready)> {
        match self {
            Config::Builtin(b) => b.dictionary_for(kind).and_then(|oid| Some((oid, Ok(dictionary(oid)?)))).into_iter().collect(),
            Config::User(c) => c.engines[kind.index()].clone(),
        }
    }

    /// Dzieli tokeny na grupy z ich leksemami. Zwykle grupa to jeden token, a kilka daje dopiero wyrażenie z tezaurusa.
    pub(crate) fn groups(&self, tokens: &[Token<'_>], mut each: impl FnMut(Range<usize>, Option<Vec<Lex>>)) -> Result<()> {
        match self {
            Config::Builtin(b) => {
                for (i, t) in tokens.iter().enumerate() {
                    each(i..i + 1, b.lexize(*t).map(|w| w.map(Lex::new).into_iter().collect()));
                }
            }
            Config::User(c) => {
                let mut lexer = Lexer::new(tokens, |t| c.engines[t.kind.index()].as_slice());
                while let Some(g) = lexer.next()? {
                    each(g.tokens, g.lexemes);
                }
            }
        }
        Ok(())
    }

    /// Leksemy tekstu z numerami pozycji. Numery idą dalej od `pos` i to on jest na końcu numerem ostatniej pozycji. Stop-słowo zajmuje pozycję, a słowo
    /// dłuższe niż 2047 bajtów jest pomijane (PostgreSQL zgłasza wtedy tylko ostrzeżenie).
    pub(crate) fn words(&self, text: &str, pos: &mut u32) -> Result<Vec<Word>> {
        let mut out = Vec::new();
        let mut tokens = tsparse::tokenize(text);
        if let Config::Builtin(b) = self {
            for t in tokens {
                if t.text.len() < MAX_LEXEME
                    && let Some(lexeme) = b.lexize(t)
                {
                    *pos += 1;
                    out.extend(lexeme.map(|word| Word { pos: *pos, variant: 0, prefix: false, word }));
                }
            }
            return Ok(out);
        }
        tokens.retain(|t| t.text.len() < MAX_LEXEME);
        self.groups(&tokens, |_, lexemes| {
            let Some(list) = lexemes else { return };
            *pos += 1;
            for l in list {
                *pos += u32::from(l.next_position);
                out.push(Word { pos: *pos, variant: l.variant, prefix: l.prefix, word: l.word });
            }
        })?;
        Ok(out)
    }

    pub(crate) fn to_tsvector(&self, text: &str) -> Result<TsVector> {
        self.join([text].into_iter())
    }

    /// Wektor z kilku tekstów (`tsvector_update_trigger`): każdy jest dzielony osobno, a pozycje biegną przez wszystkie.
    pub(crate) fn join<'t>(&self, texts: impl Iterator<Item = &'t str>) -> Result<TsVector> {
        let mut last = 0;
        let mut words = Vec::new();
        for text in texts {
            words.extend(self.words(text, &mut last)?);
        }
        build(words)
    }

    /// Wektor z napisów dokumentu JSON. Między napisami, które dały jakieś słowa, zostaje wolna pozycja, żeby fraza nie łączyła dwóch pól, jak w PostgreSQL.
    pub(crate) fn separate<'t>(&self, texts: impl Iterator<Item = &'t str>) -> Result<TsVector> {
        let mut last = 0;
        let mut words = Vec::new();
        for text in texts {
            let before = words.len();
            words.extend(self.words(text, &mut last)?);
            last += u32::from(words.len() > before);
        }
        build(words)
    }

    /// Słowo zapytania po słowniku: kolejne pozycje połączone operatorem `op` (fraza w `to_tsquery`, AND
    /// w `plainto_tsquery`), stop-słowa w środku zostają jako odstęp we frazie; bez leksemów – samo stop-słowo.
    /// Na jednej pozycji leksemy jednego wariantu łączy AND, a warianty OR.
    pub(crate) fn operand(&self, text: &str, weights: u8, prefix: bool, op: Op) -> Result<Part> {
        let mut part: Option<Part> = None;
        let mut last = 0u32;
        let words = self.words(text, &mut 0)?;
        for place in words.chunk_by(|a, b| a.pos == b.pos) {
            let pos = place[0].pos;
            if part.is_some() {
                while last + 1 < pos {
                    part = Some(tsearch::chain(op, part, Part::stop()));
                    last += 1;
                }
            }
            let mut any = None;
            for variant in place.chunk_by(|a, b| a.variant == b.variant) {
                let mut all = None;
                for w in variant {
                    let node = Node::Word(Operand { word: w.word.as_str().into(), weights, prefix: prefix || w.prefix });
                    all = Some(tsearch::chain(Op::And, all, Part::node(node)));
                }
                any = all.map(|a| tsearch::chain(Op::Or, any.take(), a)).or(any);
            }
            if let Some(any) = any {
                part = Some(tsearch::chain(op, part, any));
            }
            last = pos;
        }
        Ok(part.unwrap_or_else(Part::stop))
    }

    pub(crate) fn to_tsquery(&self, text: &str) -> Result<TsQuery> {
        tsearch::parse_query(text, tsearch::Mode::Query, &mut |o| self.operand(&o.word, o.weights, o.prefix, Op::Phrase(1)))
    }

    pub(crate) fn plainto_tsquery(&self, text: &str) -> Result<TsQuery> {
        TsQuery::new(self.operand(text, 0, false, Op::And)?.node)
    }

    pub(crate) fn phraseto_tsquery(&self, text: &str) -> Result<TsQuery> {
        TsQuery::new(self.operand(text, 0, false, Op::Phrase(1))?.node)
    }

    pub(crate) fn websearch_to_tsquery(&self, text: &str) -> Result<TsQuery> {
        tsearch::parse_web(text, &mut |w| self.operand(w, 0, false, Op::And))
    }
}

fn build(words: Vec<Word>) -> Result<TsVector> {
    let position = |pos: u32| Position::new(pos.min(u32::from(MAX_POS)) as u16, 0);
    TsVector::build(words.into_iter().map(|w| tsearch::Lexeme { word: w.word.into(), positions: vec![position(w.pos)].into() }).collect())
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
    use super::{configurations as builtin_configurations, *};

    fn config(name: &str) -> Config {
        let oid = builtin_configurations().find(|c| c.0 == name).unwrap().1;
        Config::Builtin(Builtin::by_oid(oid).unwrap())
    }

    fn v(cfg: &str, text: &str) -> String {
        config(cfg).to_tsvector(text).unwrap().to_string()
    }

    #[test]
    fn configurations() {
        assert_eq!(v("simple", "The Fat Rats ate the fat cheese"), "'ate':4 'cheese':7 'fat':2,6 'rats':3 'the':1,5");
        assert_eq!(v("english", "The Fat Rats ate the fat cheese"), "'ate':4 'chees':7 'fat':2,6 'rat':3");
        assert!(Builtin::by_oid(FIRST_LANGUAGE + 1).is_none() && Builtin::by_oid(FIRST_LANGUAGE + 62).is_none());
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
        let q = |f: fn(&Config, &str) -> Result<TsQuery>, t: &str| f(&config("english"), t).unwrap().to_string();
        assert_eq!(q(Config::to_tsquery, "foo-bar"), "'foo-bar' <-> 'foo' <-> 'bar'");
        assert_eq!(q(Config::phraseto_tsquery, "cat in the hat"), "'cat' <3> 'hat'");
        assert_eq!(q(Config::websearch_to_tsquery, "signal -\"segmentation fault\""), "'signal' & !( 'segment' <-> 'fault' )");
    }
}
