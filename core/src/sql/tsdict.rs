//! Słowniki pełnego tekstu (0.14.0, 26g): co słownik robi z jednym słowem i jak słowa tekstu idą przez listę słowników konfiguracji.
//!
//! Słownik odpowiada na trzy sposoby: „nie znam” (pyta się następny z listy), „stop-słowo” (pusta lista: słowo zajmuje pozycję, ale go nie ma
//! w wektorze) albo leksemy. Tezaurus (`thesaurus`) może też poprosić o następne słowo, bo zamienia całe wyrażenia; wtedy [`Lexer`] trzyma słowa,
//! które już dostał, i wraca do nich, gdy z wyrażenia nic nie wyszło. Zasady są takie jak w PostgreSQL.
//!
//! Lista słów z pliku albo z opcji jest czytana raz, przy `CREATE` i `ALTER`, i leży w pliku bazy ([`super::tsobject`]). Gotowy słownik
//! ([`Engine`]) jest wspólny dla wszystkich wersji schematu, dopóki jego opis się nie zmieni.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use snowball_stemmers_rs::Stemmer;

use super::extension::unaccent::{self, Unaccent};
use super::ispell::Ispell;
use super::tsconfig::{self, lower};
use super::tsparse::Token;
use crate::error::{Error, Result, SqlError, sql_err};
use crate::sync::Arc;

/// Rodzaj słownika (`TEMPLATE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Template {
    Simple,
    Synonym,
    Thesaurus,
    Ispell,
    Snowball,
    /// Z rozszerzenia o tej nazwie ([`Template::extension`]).
    Unaccent,
}

impl Template {
    pub const ALL: [Template; 6] = [Template::Simple, Template::Synonym, Template::Thesaurus, Template::Ispell, Template::Snowball, Template::Unaccent];

    /// Rozszerzenie, które trzeba włączyć, żeby wzorzec istniał.
    pub fn extension(self) -> Option<&'static str> {
        (self == Template::Unaccent).then_some(unaccent::NAME)
    }

    pub fn name(self) -> &'static str {
        match self {
            Template::Simple => "simple",
            Template::Synonym => "synonym",
            Template::Thesaurus => "thesaurus",
            Template::Ispell => "ispell",
            Template::Snowball => "snowball",
            Template::Unaccent => unaccent::NAME,
        }
    }

    /// Numer w pliku bazy.
    pub fn code(self) -> u8 {
        match self {
            Template::Simple => 1,
            Template::Synonym => 2,
            Template::Thesaurus => 3,
            Template::Ispell => 4,
            Template::Snowball => 5,
            Template::Unaccent => 6,
        }
    }

    /// Numer z `pg_ts_template`.
    pub fn oid(self) -> u32 {
        match self {
            Template::Simple => 3727,
            Template::Synonym => 3730,
            Template::Thesaurus => 3742,
            Template::Ispell => 3733,
            Template::Snowball => 13_100,
            Template::Unaccent => 13_101, // w PostgreSQL zależy od bazy
        }
    }

    /// Listy słów: opcja z nazwą pliku i ta, w której treść podaje się wprost (nasze rozszerzenie).
    pub fn sources(self) -> &'static [Source] {
        const STOP: Source = Source { slot: 1, file: "StopWords", inline: "StopWordList", extension: "stop", what: "stop-word file", required: false };
        const fn needed(slot: u8, file: &'static str, inline: &'static str, extension: &'static str, what: &'static str) -> Source {
            Source { slot, file, inline, extension, what, required: true }
        }
        match self {
            Template::Simple | Template::Snowball => &[STOP],
            Template::Synonym => &[const { needed(2, "Synonyms", "SynonymList", "syn", "synonym file") }],
            Template::Thesaurus => &[const { needed(3, "DictFile", "ThesaurusList", "ths", "thesaurus file") }],
            Template::Ispell => &[
                const { needed(5, "AffFile", "AffList", "affix", "affix file") },
                const { needed(4, "DictFile", "DictList", "dict", "dictionary file") },
                STOP,
            ],
            Template::Unaccent => &[const { needed(6, "Rules", "RuleList", "rules", "unaccent file") }],
        }
    }

    /// Pozostałe opcje, w zapisie z komunikatów.
    fn others(self) -> &'static [&'static str] {
        match self {
            Template::Simple => &["Accept"],
            Template::Synonym => &["CaseSensitive"],
            Template::Thesaurus => &["Dictionary"],
            Template::Ispell | Template::Unaccent => &[],
            Template::Snowball => &["Language"],
        }
    }

    /// Nazwa opcji jak w komunikatach PostgreSQL. `option` musi być małymi literami.
    pub fn label(self, option: &str) -> Option<&'static str> {
        let names = self.sources().iter().flat_map(|s| [s.file, s.inline]).chain(self.others().iter().copied());
        names.into_iter().find(|n| is_option(option, n))
    }

    /// Sprawdza nazwy opcji, jak przy `CREATE TEXT SEARCH DICTIONARY` w PostgreSQL.
    pub fn check(self, options: &[(String, String)]) -> Result<()> {
        let bad = |m: String| Err(sql_err("22023", m));
        for (i, (name, _)) in options.iter().enumerate() {
            let Some(label) = self.label(name) else {
                return bad(match self {
                    Template::Simple => format!("unrecognized simple dictionary parameter: \"{name}\""),
                    Template::Synonym => format!("unrecognized synonym parameter: \"{name}\""),
                    Template::Thesaurus => format!("unrecognized Thesaurus parameter: \"{name}\""),
                    Template::Ispell => format!("unrecognized Ispell parameter: \"{name}\""),
                    Template::Snowball => format!("unrecognized Snowball parameter: \"{name}\""),
                    Template::Unaccent => format!("unrecognized Unaccent parameter: \"{name}\""),
                });
            };
            if options[..i].iter().any(|o| o.0 == *name) {
                return bad(format!("multiple {label} parameters"));
            }
        }
        let has = |n: &str| options.iter().any(|o| is_option(&o.0, n));
        for s in self.sources() {
            if has(s.file) && has(s.inline) {
                return bad(format!("{} and {} cannot be used together", s.file, s.inline));
            }
            if s.required && !has(s.file) && !has(s.inline) {
                return bad(format!("missing {} parameter", s.file));
            }
        }
        match self {
            Template::Thesaurus if !has("Dictionary") => bad("missing Dictionary parameter".into()),
            Template::Snowball if !has("Language") => bad("missing Language parameter".into()),
            _ => Ok(()),
        }
    }
}

/// Czy zapisana opcja (małymi literami) to ta o nazwie z komunikatów.
pub fn is_option(option: &str, label: &str) -> bool {
    option.len() == label.len() && option.bytes().zip(label.bytes()).all(|(a, b)| a == b.to_ascii_lowercase())
}

/// Lista słów słownika: w jakiej opcji jest nazwa pliku, a w jakiej sama lista.
pub struct Source {
    /// Numer w pliku bazy.
    pub slot: u8,
    pub file: &'static str,
    pub inline: &'static str,
    pub extension: &'static str,
    pub what: &'static str,
    pub required: bool,
}

/// Opcja logiczna, jak `defGetBoolean` w PostgreSQL.
fn switch(options: &[(String, String)], name: &str, default: bool) -> Result<bool> {
    let Some((_, v)) = options.iter().find(|o| o.0 == name) else { return Ok(default) };
    match v.to_ascii_lowercase().as_str() {
        "true" | "on" | "1" => Ok(true),
        "false" | "off" | "0" => Ok(false),
        _ => Err(sql_err("42601", format!("{name} requires a Boolean value"))),
    }
}

/// Jeden leksem z odpowiedzi słownika.
#[derive(Debug, Clone, PartialEq)]
pub struct Lex {
    pub word: String,
    /// Leksemy z tym samym numerem to jedna odpowiedź (części słowa złożonego); różne numery to warianty do wyboru.
    pub variant: u16,
    /// Leksem stoi o jedną pozycję dalej niż poprzedni.
    pub next_position: bool,
    /// Początek słowa (`sup*`).
    pub prefix: bool,
}

impl Lex {
    pub fn new(word: String) -> Lex {
        Lex { word, variant: 0, next_position: false, prefix: false }
    }
}

/// Odpowiedź słownika; `None` = nie zna słowa, pusta lista = stop-słowo.
type Answer = Option<Vec<Lex>>;

type Words = HashSet<Box<str>>;

/// Słownik gotowy do pracy.
#[derive(Debug)]
pub enum Engine {
    Simple { stop: Option<Words>, accept: bool },
    Synonym { map: HashMap<Box<str>, (Box<str>, bool)>, exact: bool },
    Thesaurus(Thesaurus),
    Ispell { stop: Option<Words>, rules: Box<Ispell> },
    Snowball { language: usize, stop: Option<Words> },
    Unaccent(Unaccent),
    /// Wbudowany słownik języka: listy i stemmery są wspólne z wbudowanymi konfiguracjami.
    Language(usize),
}

/// Stan rozmowy ze słownikiem, który czeka na następne słowo.
#[derive(Debug, Default)]
pub struct Pending {
    /// Reguły tezaurusa, które wciąż pasują, od ostatniej.
    rules: Vec<u32>,
    /// Ile słów reguły już pasuje.
    matched: usize,
    /// Słownik chce następnego słowa.
    pub more: bool,
}

/// Treść listy: linie pliku, a przy liście podanej wprost także przecinki.
pub fn entries(text: &str, inline: bool) -> impl Iterator<Item = &str> {
    text.trim_start_matches('\u{feff}').split(move |c| c == '\n' || inline && c == ',')
}

fn stop_list(text: &str, inline: bool) -> Words {
    entries(text, inline).filter_map(|l| l.split_whitespace().next()).map(|w| lower(w).into()).collect()
}

impl Engine {
    /// Buduje słownik. `file(slot)` = treść wczytanego pliku, `sub` = słownik, przez który tezaurus przepuszcza swoje słowa.
    pub fn build(template: Template, options: &[(String, String)], file: &dyn Fn(u8) -> Option<String>, sub: Option<Arc<Engine>>) -> Result<Engine> {
        let option = |n: &str| options.iter().find(|o| o.0 == n).map(|o| o.1.as_str());
        let list = |s: &Source| match options.iter().find(|o| is_option(&o.0, s.inline)).map(|o| o.1.as_str()) {
            Some(text) => Some((text.to_string(), true)),
            None => file(s.slot).map(|t| (t, false)),
        };
        let words = list(&template.sources()[0]);
        let stop = || words.as_ref().map(|(t, inline)| stop_list(t, *inline));
        Ok(match template {
            Template::Ispell => {
                let text = |i: usize| list(&template.sources()[i]);
                let affix = words.unwrap_or_default().0;
                let rules = Box::new(Ispell::build(&text(1).unwrap_or_default().0, &affix)?);
                Engine::Ispell { stop: text(2).map(|(t, inline)| stop_list(&t, inline)), rules }
            }
            Template::Simple => Engine::Simple { stop: stop(), accept: switch(options, "accept", true)? },
            Template::Snowball => {
                let name = option("language").unwrap_or_default();
                let language = tsconfig::language(name).ok_or_else(|| {
                    sql_err("42704", format!("no Snowball stemmer available for language \"{name}\" and encoding \"UTF8\""))
                })?;
                Engine::Snowball { language, stop: stop() }
            }
            Template::Unaccent => {
                let (text, inline) = words.unwrap_or_default();
                Engine::Unaccent(Unaccent::parse(entries(&text, inline)))
            }
            Template::Synonym => {
                let exact = switch(options, "casesensitive", false)?;
                let fold = |s: &str| if exact { s.to_string() } else { lower(s) };
                let mut map = HashMap::new();
                let (text, inline) = words.unwrap_or_default();
                for line in entries(&text, inline) {
                    let mut parts = line.split_whitespace();
                    // linia z jednym słowem nic nie znaczy, jak w PostgreSQL
                    let (Some(from), Some(to)) = (parts.next(), parts.next()) else { continue };
                    let (to, prefix) = match to.strip_suffix('*') {
                        Some(t) if !t.is_empty() => (t, true),
                        _ => (to, false),
                    };
                    map.entry(fold(from).into()).or_insert_with(|| (fold(to).into(), prefix));
                }
                Engine::Synonym { map, exact }
            }
            Template::Thesaurus => {
                let (text, inline) = words.unwrap_or_default();
                let sub = sub.ok_or_else(|| Error::Corruption("thesaurus dictionary without its subdictionary".into()))?;
                Engine::Thesaurus(Thesaurus::parse(entries(&text, inline), sub)?)
            }
        })
    }

    /// Odpowiedź na jedno słowo. `state` należy do wołającego; `end` = nie będzie już następnych słów.
    pub fn lexize(&self, word: &str, state: &mut Pending, end: bool) -> Answer {
        if let Engine::Thesaurus(t) = self {
            return t.lexize(word, state, end);
        }
        state.more = false;
        self.single(word)
    }

    fn single(&self, word: &str) -> Answer {
        let one = |w: String| Some(vec![Lex::new(w)]);
        match self {
            Engine::Simple { stop, accept } => {
                let low = lower(word);
                if low.is_empty() || stop.as_ref().is_some_and(|s| s.contains(low.as_str())) {
                    return Some(Vec::new());
                }
                if *accept { one(low) } else { None }
            }
            Engine::Synonym { map, exact } => {
                let found = if *exact { map.get(word) } else { map.get(lower(word).as_str()) };
                found.map(|(to, prefix)| vec![Lex { prefix: *prefix, ..Lex::new(to.to_string()) }])
            }
            Engine::Snowball { language, stop } => {
                let low = lower(word);
                if low.is_empty() || stop.as_ref().is_some_and(|s| s.contains(low.as_str())) {
                    return Some(Vec::new());
                }
                one(tsconfig::stem(*language, low))
            }
            Engine::Language(i) => match tsconfig::language_word(*i, lower(word)) {
                Some(w) => one(w),
                None => Some(Vec::new()),
            },
            Engine::Ispell { stop, rules } => {
                let mut found = rules.lexize(&lower(word))?;
                if let Some(stop) = stop {
                    found.retain(|l| !stop.contains(l.word.as_str()));
                }
                Some(found)
            }
            Engine::Unaccent(u) => one(u.replace(word)?),
            Engine::Thesaurus(_) => None,
        }
    }

    /// `ts_lexize`: jedno słowo bez następnych.
    pub fn answer(&self, word: &str) -> Answer {
        let mut state = Pending::default();
        let first = self.lexize(word, &mut state, false);
        if !state.more {
            return first;
        }
        self.lexize(word, &mut state, true).or(first)
    }
}

/// Miejsce słowa w regułach tezaurusa.
#[derive(Debug)]
struct Entry {
    rule: u32,
    position: usize,
    /// Z ilu leksemów składa się ten wariant słowa.
    parts: usize,
}

/// Reguły `wyrażenie : zamiennik`.
#[derive(Debug)]
pub struct Thesaurus {
    sub: Arc<Engine>,
    /// Leksem → gdzie występuje; `None` = `?`, czyli dowolne stop-słowo.
    index: HashMap<Option<String>, Vec<Entry>>,
    /// Liczba słów wyrażenia i zamiennik każdej reguły.
    rules: Vec<(usize, Vec<Lex>)>,
}

fn broken(message: String) -> Error {
    sql_err("F0000", message)
}

impl Thesaurus {
    fn parse<'t>(lines: impl Iterator<Item = &'t str>, sub: Arc<Engine>) -> Result<Thesaurus> {
        let mut t = Thesaurus { sub, index: HashMap::new(), rules: Vec::new() };
        for line in lines {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((sample, substitute)) = line.split_once(':') else { return Err(broken("unexpected end of line".into())) };
            let sample: Vec<&str> = sample.split_whitespace().collect();
            let substitute: Vec<&str> = substitute.split_whitespace().collect();
            if sample.is_empty() {
                return Err(broken("unexpected delimiter".into()));
            }
            if substitute.is_empty() {
                return Err(broken("unexpected end of line".into()));
            }
            t.add(&sample, &substitute)?;
        }
        Ok(t)
    }

    fn add(&mut self, sample: &[&str], substitute: &[&str]) -> Result<()> {
        let rule = self.rules.len() as u32;
        // PostgreSQL numeruje reguły w komunikatach od 1
        let shown = rule + 1;
        for (position, word) in sample.iter().enumerate() {
            if *word == "?" {
                self.index.entry(None).or_default().push(Entry { rule, position, parts: 1 });
                continue;
            }
            let lexemes = match self.sub.single(word) {
                None => return Err(broken(format!("thesaurus sample word \"{word}\" isn't recognized by subdictionary (rule {shown})"))),
                Some(l) if l.is_empty() => {
                    let e = broken(format!("thesaurus sample word \"{word}\" is a stop word (rule {shown})"));
                    return Err(e.with_hint("Use \"?\" to represent a stop word within a sample phrase."));
                }
                Some(l) => l,
            };
            for l in &lexemes {
                let parts = lexemes.iter().filter(|x| x.variant == l.variant).count();
                self.index.entry(Some(l.word.clone())).or_default().push(Entry { rule, position, parts });
            }
        }
        let mut out: Vec<Lex> = Vec::new();
        for word in substitute {
            let mut lexemes = match (word.strip_prefix('*'), word.strip_prefix('\\')) {
                (Some(as_is), _) => vec![Lex::new(as_is.into())],
                (None, escaped) => {
                    let word = escaped.unwrap_or(word);
                    match self.sub.single(word) {
                        None => return Err(broken(format!("thesaurus substitute word \"{word}\" isn't recognized by subdictionary (rule {shown})"))),
                        Some(l) if l.is_empty() => return Err(broken(format!("thesaurus substitute word \"{word}\" is a stop word (rule {shown})"))),
                        Some(l) => l,
                    }
                }
            };
            if !out.is_empty() {
                lexemes[0].next_position = true;
            }
            out.extend(lexemes);
        }
        self.rules.push((sample.len(), out));
        Ok(())
    }

    fn lexize(&self, word: &str, state: &mut Pending, end: bool) -> Answer {
        state.more = false;
        if end {
            return None;
        }
        let position = state.matched;
        let mut found: Vec<u32> = Vec::new();
        let mut keep = |keys: &[Option<String>]| {
            let lists: Option<Vec<&Vec<Entry>>> = keys.iter().map(|k| self.index.get(k)).collect();
            let Some((first, rest)) = lists.as_ref().and_then(|l| l.split_first()) else { return };
            let fits = |e: &Entry| e.position == position && e.parts == keys.len();
            for e in first.iter().filter(|e| fits(e)) {
                let known = position == 0 || state.rules.contains(&e.rule);
                if known && !found.contains(&e.rule) && rest.iter().all(|l| l.iter().any(|x| x.rule == e.rule && fits(x))) {
                    found.push(e.rule);
                }
            }
        };
        match self.sub.single(word) {
            None => {}
            Some(l) if l.is_empty() => keep(&[None]),
            Some(l) => {
                for variant in l.chunk_by(|a, b| a.variant == b.variant) {
                    keep(&variant.iter().map(|x| Some(x.word.clone())).collect::<Vec<_>>());
                }
            }
        }
        // przy kilku pasujących regułach wygrywa ostatnia
        found.sort_unstable_by(|a, b| b.cmp(a));
        let full = found.iter().position(|r| self.rules[*r as usize].0 == position + 1);
        state.more = match full {
            Some(i) => i > 0 || found.len() > 1,
            None => !found.is_empty(),
        };
        let answer = full.map(|i| self.rules[found[i] as usize].1.clone());
        (state.rules, state.matched) = (found, position + 1);
        answer
    }
}

/// Słownik z listy konfiguracji. Błąd = nie da się go zbudować (np. po zmianie słownika, z którego korzysta tezaurus).
pub type Ready = std::result::Result<Arc<Engine>, SqlError>;

/// Wynik dla kilku kolejnych tokenów: które to tokeny i jakie dały leksemy (`None` = żaden słownik ich nie zna).
pub struct Group {
    pub tokens: Range<usize>,
    pub lexemes: Answer,
}

/// Prowadzi tokeny tekstu przez słowniki. `dictionaries(token)` = lista słowników dla rodzaju tokenu (pusta = token pomijany).
pub struct Lexer<'a, F> {
    tokens: &'a [Token<'a>],
    dictionaries: F,
    /// Pierwszy token, z którym jeszcze nic nie zrobiono.
    head: usize,
    /// Od którego słownika zacząć przy tym tokenie.
    from: usize,
    /// Tokeny przed tym zostały już zwrócone.
    returned: usize,
}

impl<'a, F> Lexer<'a, F>
where
    F: Fn(&Token<'a>) -> &'a [(u32, Ready)],
{
    pub fn new(tokens: &'a [Token<'a>], dictionaries: F) -> Lexer<'a, F> {
        Lexer { tokens, dictionaries, head: 0, from: 0, returned: 0 }
    }

    fn give(&mut self, lexemes: Answer) -> Group {
        let tokens = self.returned..self.head;
        self.returned = self.head;
        self.from = 0;
        Group { tokens, lexemes }
    }

    pub fn next(&mut self) -> Result<Option<Group>> {
        while let Some(token) = self.tokens.get(self.head) {
            let list = (self.dictionaries)(token);
            let mut again = None;
            let mut text = Cow::Borrowed(token.text);
            for (i, (id, engine)) in list.iter().enumerate().skip(self.from) {
                let engine = engine.as_ref().map_err(|e| Error::Sql(Box::new(e.clone())))?;
                let mut state = Pending::default();
                let mut answer = engine.lexize(&text, &mut state, false);
                if state.more {
                    if let Some((upto, lexemes)) = self.phrase(*id, engine, state, answer) {
                        self.head = upto;
                        return Ok(Some(self.give(Some(lexemes))));
                    }
                    // z wyrażenia nic nie wyszło: to samo słowo dostaje następny słownik
                    again = Some(i + 1);
                    break;
                }
                // `unaccent` tylko zmienia słowo, a właściwą odpowiedź daje następny słownik; gdy żaden go nie zna, słowa nie ma w wektorze
                if let (Engine::Unaccent(_), Some(lexemes)) = (&**engine, &mut answer)
                    && let Some(l) = lexemes.pop()
                    && !l.word.is_empty()
                {
                    text = Cow::Owned(l.word);
                    continue;
                }
                if answer.is_some() {
                    self.head += 1;
                    return Ok(Some(self.give(answer)));
                }
            }
            if let Some(from) = again {
                self.from = from;
                continue;
            }
            self.head += 1;
            return Ok(Some(self.give(None)));
        }
        Ok(None)
    }

    /// Słownik `id` chce następnych słów. Zwraca token za ostatnim zamienionym słowem i leksemy najdłuższego dopasowania.
    fn phrase(&self, id: u32, engine: &Engine, mut state: Pending, first: Answer) -> Option<(usize, Vec<Lex>)> {
        let mut best = first.map(|l| (self.head + 1, l));
        for (i, token) in self.tokens.iter().enumerate().skip(self.head + 1) {
            let list = (self.dictionaries)(token);
            if list.is_empty() {
                continue;
            }
            // ten rodzaj tokenu nie idzie przez ten słownik, więc wyrażenie jest przerwane
            if !list.iter().any(|d| d.0 == id) {
                return None;
            }
            let answer = engine.lexize(token.text, &mut state, false);
            if let Some(l) = answer {
                best = Some((i + 1, l));
            }
            if !state.more {
                break;
            }
        }
        best
    }
}

/// Stemmer języka z opcji `Language` jest wspólny, więc tu tylko sprawdzamy, że da się go użyć w wielu wątkach.
const _: fn() = || {
    fn shared<T: Send + Sync>() {}
    shared::<Stemmer>();
    shared::<Engine>();
};
