//! Słownik `ispell` (0.14.0, 26g2): lista słów podstawowych z oznaczeniami i reguły odmiany, z których wynika, od jakiego słowa pochodzi dana forma.
//!
//! Przykład: słowo `sky/A` i reguła `A`: „po spółgłosce końcówka `y` zmienia się w `ies`”. Dla `skies` szukamy reguł, których końcówka pasuje
//! (`ies`), cofamy zmianę (`sky`), sprawdzamy warunek i to, czy słowo jest na liście z tym oznaczeniem. Obsługiwane są trzy zapisy reguł, jak
//! w PostgreSQL: Ispell, MySpell i Hunspell (oznaczenia jednoznakowe, `FLAG long`, `FLAG num`, skróty `AF`, wyrazy złożone).
//!
//! Wyniki i ich kolejność są takie jak w PostgreSQL, budowa jest nasza: słowa leżą posortowane w jednym tekście (węzłem „drzewa” jest zakres słów
//! o wspólnym początku), reguły w tablicy skrótów według dodawanej końcówki, a dzielenie wyrazów złożonych nie jest rekurencyjne.

use std::cmp::Ordering;
use std::collections::HashMap;

use super::regex::{self, Regex};
use super::tsconfig::lower;
use super::tsdict::Lex;
use crate::error::{Error, Result, sql_err};

/// Dłuższych słów (w bajtach) słownik nie odmienia.
const MAX_WORD: usize = 256;
/// Najwięcej form jednego słowa.
const MAX_FORMS: usize = 1023;
/// Ile kroków wolno zrobić przy dzieleniu jednego wyrazu złożonego: liczba podziałów może rosnąć wykładniczo (`aaaa...` z `a` i `aa`).
const MAX_STEPS: usize = 20_000;

/// Miejsce w wyrazie złożonym i zgody dla niego; w słowie, regule i przy pytaniu to te same bity.
mod place {
    /// Tylko w wyrazie złożonym.
    pub const ONLY: u8 = 1;
    pub const BEGIN: u8 = 2;
    pub const MIDDLE: u8 = 4;
    pub const LAST: u8 = 8;
    /// Wszędzie w wyrazie złożonym.
    pub const ANY: u8 = BEGIN | MIDDLE | LAST;
    pub const MASK: u8 = ONLY | ANY;
    /// Końcówka może stać wewnątrz wyrazu złożonego.
    pub const PERMIT: u8 = 16;
    pub const FORBID: u8 = 32;
    /// Przedrostek i końcówkę wolno połączyć.
    pub const CROSS: u8 = 64;
}

/// Jak zapisane są oznaczenia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flags {
    Char,
    Long,
    Number,
}

/// Warunek na słowo podstawowe.
enum Test {
    Always,
    /// Litery i zbiory liter: `[^aeiou]y`.
    Letters(Vec<(bool, Vec<char>)>),
    Regex(Box<Regex>),
}

/// Oznaczenie reguły.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// Reguła bez oznaczenia pasuje do każdego słowa.
    Every,
    Number(u32),
    /// Żadne słowo z listy go nie ma.
    Unused,
}

struct Rule {
    mark: Mark,
    allows: u8,
    /// Końcówka (przedrostek) słowa podstawowego, którą reguła zabiera.
    strip: Box<str>,
    /// To, co dodaje w zamian.
    add: Box<str>,
    test: u32,
}

/// Reguły jednego rodzaju według tego, co dodają.
#[derive(Default)]
struct Rules {
    list: Vec<Rule>,
    by_added: HashMap<Box<str>, Vec<u32>>,
    longest: usize,
}

#[derive(Debug, Clone, Copy)]
struct Word {
    start: u32,
    /// Zbiór oznaczeń w [`Ispell::sets`].
    set: u32,
    place: u8,
}

/// Słowa `from..to` mają ten sam początek długości `depth`, a same są dłuższe.
#[derive(Clone, Copy)]
struct Node {
    from: usize,
    to: usize,
    depth: usize,
}

pub struct Ispell {
    /// Wszystkie słowa po kolei, posortowane; słowo kończy się tam, gdzie zaczyna następne.
    text: String,
    words: Vec<Word>,
    sets: Vec<Vec<u32>>,
    prefixes: Rules,
    suffixes: Rules,
    tests: Vec<Test>,
    /// Końcówki (`true`) i przedrostki, po których można podzielić wyraz złożony.
    joints: Vec<(Box<str>, bool)>,
    compound: bool,
}

impl std::fmt::Debug for Ispell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ispell({} words)", self.words.len())
    }
}

fn wrong(message: impl Into<String>) -> Error {
    sql_err("F0000", message)
}

fn space(c: char) -> bool {
    matches!(c, ' ' | '\t'..='\r')
}

fn skip_spaces(s: &str) -> &str {
    s.trim_start_matches(space)
}

fn until_space(s: &str) -> &str {
    s.split(space).next().unwrap_or_default()
}

/// Liczba na początku tekstu i reszta, jak `strtol`.
fn number(s: &str) -> Option<(i64, &str)> {
    let t = skip_spaces(s);
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    let n = digits.bytes().take_while(u8::is_ascii_digit).count();
    let end = t.len() - digits.len() + n;
    if n == 0 { None } else { Some((t[..end].parse().ok()?, &t[end..])) }
}

/// Numer oznaczenia przy `FLAG num`, w jednolitym zapisie, i reszta tekstu.
fn flag_number(s: &str) -> Result<(String, &str)> {
    let (n, rest) = number(s).ok_or_else(|| wrong(format!("invalid affix flag \"{s}\"")))?;
    if (0..=1 << 16).contains(&n) { Ok((n.to_string(), rest)) } else { Err(wrong(format!("affix flag \"{s}\" is out of range"))) }
}

impl Flags {
    /// Dzieli zapis oznaczeń (`GJS`, `sGsJ`, `301,302`) na pojedyncze.
    fn split(self, text: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        match self {
            Flags::Char => out.extend(text.chars().map(String::from)),
            Flags::Long => {
                let chars: Vec<char> = text.chars().collect();
                for pair in chars.chunks(2) {
                    if pair.len() < 2 {
                        return Err(wrong(format!("invalid affix flag \"{}\" with \"long\" flag value", pair[0])));
                    }
                    out.push(pair.iter().collect());
                }
            }
            Flags::Number => {
                let mut rest = text;
                while !rest.is_empty() {
                    let (n, after) = flag_number(rest)?;
                    out.push(n);
                    let mut comma = false;
                    let mut next = after.len();
                    for (i, c) in after.char_indices() {
                        let bad = || Err(wrong(format!("invalid affix flag \"{}\"", &after[i..])));
                        match c {
                            '0'..='9' if comma => {
                                next = i;
                                break;
                            }
                            '0'..='9' => return bad(),
                            ',' if comma => return bad(),
                            ',' => comma = true,
                            c if space(c) => {}
                            _ => return Err(wrong(format!("invalid character in affix flag \"{}\"", &after[i..]))),
                        }
                    }
                    rest = &after[next..];
                }
            }
        }
        Ok(out)
    }

    /// Kolejność oznaczeń wyrazów złożonych.
    fn compare(self, a: &str, b: &str) -> Ordering {
        match self {
            // zapis jest jednolity, więc dłuższa liczba jest większa
            Flags::Number => (a.len(), a).cmp(&(b.len(), b)),
            _ => a.cmp(b),
        }
    }
}

/// Plik reguł w trakcie czytania.
struct Affixes {
    flags: Flags,
    /// Oznaczenia z `COMPOUNDFLAG` i podobnych, posortowane po przeczytaniu.
    compound: Vec<(String, u8)>,
    /// Zbiory oznaczeń z linii `AF`; pod numerem 0 pusty.
    aliases: Option<Vec<String>>,
    /// Reguła i czy to końcówka.
    rules: Vec<(bool, Draft)>,
    tests: Vec<Test>,
    known_tests: HashMap<(bool, String), u32>,
}

struct Draft {
    mark: String,
    allows: u8,
    strip: String,
    add: String,
    test: u32,
}

/// Dyrektywy Hunspell dla wyrazów złożonych, w kolejności rozpoznawania.
const DIRECTIVES: [(&str, u8); 8] = [
    ("COMPOUNDFLAG", place::ANY),
    ("COMPOUNDBEGIN", place::BEGIN),
    ("COMPOUNDLAST", place::LAST),
    ("COMPOUNDEND", place::LAST),
    ("COMPOUNDMIDDLE", place::MIDDLE),
    ("ONLYINCOMPOUND", place::ONLY),
    ("COMPOUNDPERMITFLAG", place::PERMIT),
    ("COMPOUNDFORBIDFLAG", place::FORBID),
];

/// Linie pliku z numerami do komunikatów.
fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.trim_start_matches('\u{feff}').split('\n').enumerate().map(|(i, l)| (i + 1, l))
}

fn at_line<T>(r: Result<T>, line: usize, what: &str) -> Result<T> {
    r.map_err(|e| e.add_context(format!("line {line} of the {what} file")))
}

impl Affixes {
    fn read(text: &str) -> Result<Affixes> {
        let mut a = Affixes { flags: Flags::Char, compound: Vec::new(), aliases: None, rules: Vec::new(), tests: vec![Test::Always], known_tests: HashMap::new() };
        if !a.read_ispell(text)? {
            a.read_hunspell(text)?;
        }
        Ok(a)
    }

    fn compound_flag(&mut self, rest: &str, value: u8) -> Result<()> {
        match until_space(skip_spaces(rest)) {
            "" => Err(wrong("syntax error")),
            flag => {
                self.compound.push((flag.into(), value));
                Ok(())
            }
        }
    }

    /// Dawny zapis Ispell. `false` = to jednak nowy zapis.
    fn read_ispell(&mut self, text: &str) -> Result<bool> {
        /// Linia `flag *A:`: oznaczenie i zgody; `None` = nowy zapis.
        fn flag_line(rest: &str) -> Option<(String, u8)> {
            let rest = skip_spaces(rest);
            let (allows, rest) = match (rest.strip_prefix('*'), rest.strip_prefix('~')) {
                (Some(r), _) => (place::CROSS, r),
                (_, Some(r)) => (place::ONLY, r),
                _ => (0, rest),
            };
            let mut chars = rest.strip_prefix('\\').unwrap_or(rest).chars();
            let flag = chars.next().filter(char::is_ascii)?;
            chars.next().is_none_or(|c| space(c) || matches!(c, '#' | ':')).then(|| (flag.to_string(), allows))
        }

        let mut section = None;
        let mut old = false;
        let (mut mark, mut allows) = (String::new(), 0);
        for (n, line) in lines(text) {
            let low = lower(line);
            if low.is_empty() || low.starts_with('#') {
                continue;
            }
            let mut new = ["COMPOUNDFLAG", "COMPOUNDMIN", "PFX", "SFX"].iter().any(|p| line.starts_with(p));
            if low.starts_with("compoundwords")
                && let Some(i) = line.find(['l', 'L'])
            {
                let rest = skip_spaces(line[i..].trim_start_matches(|c| !space(c)));
                if rest.starts_with(|c: char| c.is_ascii()) {
                    at_line(self.compound_flag(rest, place::ANY), n, "affix")?;
                }
                old = true;
                continue;
            }
            if low.starts_with("suffixes") || low.starts_with("prefixes") {
                section = Some(low.starts_with('s'));
                old = true;
                continue;
            }
            if low.starts_with("flag") {
                match flag_line(line.get(4..).unwrap_or_default()) {
                    Some(f) => {
                        (mark, allows) = f;
                        old = true;
                        continue;
                    }
                    None => new = true,
                }
            }
            if new {
                return if old { at_line(Err(wrong("affix file contains both old-style and new-style commands")), n, "affix") } else { Ok(false) };
            }
            let Some(suffix) = section else { continue };
            if let Some((mask, strip, add)) = at_line(ispell_rule(&low), n, "affix")? {
                at_line(self.rule(suffix, mark.clone(), allows, &mask, strip, add), n, "affix")?;
            }
        }
        Ok(true)
    }

    fn read_hunspell(&mut self, text: &str) -> Result<()> {
        let useful = || lines(text).filter(|(_, l)| !l.is_empty() && !l.starts_with(|c| space(c) || c == '#'));
        for (n, line) in useful() {
            if let Some((name, value)) = DIRECTIVES.iter().find(|d| line.starts_with(d.0)) {
                at_line(self.compound_flag(&line[name.len()..], *value), n, "affix")?;
            } else if let Some(rest) = line.strip_prefix("FLAG") {
                match skip_spaces(rest) {
                    r if r.starts_with("long") => self.flags = Flags::Long,
                    r if r.starts_with("num") => self.flags = Flags::Number,
                    r if r.is_empty() || r.starts_with("default") => {}
                    _ => return at_line(Err(wrong("Ispell dictionary supports only \"default\", \"long\", and \"num\" flag values")), n, "affix"),
                }
            }
        }
        // sposób zapisu oznaczeń jest znany dopiero po całym pliku
        if self.flags == Flags::Number {
            for (flag, _) in &mut self.compound {
                *flag = flag_number(flag)?.0;
            }
        }
        let flags = self.flags;
        self.compound.sort_by(|a, b| flags.compare(&a.0, &b.0));

        let mut header = (false, 0);
        // zapowiedziana liczba skrótów
        let mut declared = 0;
        for (n, line) in useful() {
            at_line(self.hunspell_line(line, &mut header, &mut declared), n, "affix")?;
        }
        match &self.aliases {
            Some(list) if list.len() as i64 != declared + 1 => Err(wrong(format!("number of aliases is less than specified number {declared}"))),
            _ => Ok(()),
        }
    }

    fn hunspell_line(&mut self, line: &str, header: &mut (bool, u8), declared: &mut i64) -> Result<()> {
        let fields: Vec<&str> = line.split(space).filter(|f| !f.is_empty()).take_while(|f| !f.starts_with('#')).take(5).collect();
        let kind = lower(fields.first().copied().unwrap_or_default());
        let flag = fields.get(1).copied().unwrap_or_default();
        if kind.starts_with("af") {
            match &mut self.aliases {
                None => {
                    *declared = number(flag).map_or(0, |n| n.0);
                    if *declared <= 0 {
                        return Err(wrong("invalid number of flag vector aliases"));
                    }
                    self.aliases = Some(vec![String::new()]);
                }
                Some(list) if list.len() as i64 > *declared => return Err(wrong(format!("number of aliases exceeds specified number {declared}"))),
                Some(list) => list.push(flag.into()),
            }
            return Ok(());
        }
        let suffix = kind.starts_with("sfx");
        if fields.len() < 4 || !(suffix || kind.starts_with("pfx")) {
            return Ok(());
        }
        if flag.len() > 1 && self.flags == Flags::Char || flag.len() > 2 && self.flags == Flags::Long {
            return Ok(());
        }
        let [_, _, strip, add, mask] = fields[..] else {
            *header = (suffix, if fields[2].starts_with(['y', 'Y']) { place::CROSS } else { 0 });
            return Ok(());
        };
        let (added, flags) = add.split_once('/').unwrap_or((add, ""));
        let flags = self.expand(flags, *declared)?;
        // bez wyrazów złożonych te oznaczenia nic nie znaczą, więc ich nie czytamy
        let place = if self.compound.is_empty() { 0 } else { self.compound_value(&self.flags.split(flags)?) };
        let allows = header.1 | place;
        let text = |s: &str| if s.starts_with('0') { String::new() } else { lower(s) };
        self.rule(header.0, flag.into(), allows, &lower(mask), text(strip), text(added))
    }

    /// Zbiór oznaczeń podany wprost albo numerem skrótu.
    fn expand<'t>(&'t self, flags: &'t str, declared: i64) -> Result<&'t str> {
        let Some(aliases) = self.aliases.as_ref().filter(|_| !flags.is_empty()) else { return Ok(flags) };
        let bad = || wrong(format!("invalid affix alias \"{flags}\""));
        match number(flags).ok_or_else(bad)?.0 {
            n if n > 0 && n <= declared => aliases.get(n as usize).map(String::as_str).ok_or_else(bad),
            n if n > declared + 1 => Err(bad()),
            _ => Ok(""),
        }
    }

    /// Co oznaczenia mówią o wyrazach złożonych.
    fn compound_value(&self, flags: &[String]) -> u8 {
        let find = |flag: &String| {
            // gdy jedno oznaczenie ma kilka znaczeń, o wybranym decyduje przebieg wyszukiwania, jak w PostgreSQL
            let (mut from, mut to) = (0, self.compound.len());
            while from < to {
                let middle = (from + to) / 2;
                match self.flags.compare(flag, &self.compound[middle].0) {
                    Ordering::Equal => return self.compound[middle].1,
                    Ordering::Less => to = middle,
                    Ordering::Greater => from = middle + 1,
                }
            }
            0
        };
        flags.iter().map(find).fold(0, |a, b| a | b)
    }

    fn rule(&mut self, suffix: bool, mark: String, mut allows: u8, mask: &str, strip: String, add: String) -> Result<()> {
        if allows & (place::ONLY | place::PERMIT) != 0 && allows & place::ANY == 0 {
            allows |= place::ANY;
        }
        let test = if matches!(mask, "" | ".") {
            0
        } else if let Some(n) = self.known_tests.get(&(suffix, mask.to_string())) {
            *n
        } else {
            self.tests.push(match letters(mask) {
                Some(l) => Test::Letters(l),
                None => Test::Regex(Box::new(regex::compile(&if suffix { format!("{mask}$") } else { format!("^{mask}") }, false)?)),
            });
            let n = self.tests.len() as u32 - 1;
            self.known_tests.insert((suffix, mask.to_string()), n);
            n
        };
        self.rules.push((suffix, Draft { mark, allows, strip, add, test }));
        Ok(())
    }
}

/// Warunek z samych liter i zbiorów liter; `None` = trzeba wyrażenia regularnego.
fn letters(mask: &str) -> Option<Vec<(bool, Vec<char>)>> {
    let mut out = Vec::new();
    let mut chars = mask.chars();
    while let Some(c) = chars.next() {
        if c.is_alphabetic() {
            out.push((true, vec![c]));
            continue;
        }
        if c != '[' {
            return None;
        }
        let mut set = Vec::new();
        let mut positive = true;
        let mut first = true;
        loop {
            match chars.next()? {
                '^' if first => positive = false,
                ']' if !first => break,
                c if c.is_alphabetic() => set.push(c),
                _ => return None,
            }
            first = false;
        }
        out.push((positive, set));
    }
    Some(out)
}

/// Reguła w dawnym zapisie: `warunek > -zabierz,dodaj`. `None` = linia nic nie znaczy.
fn ispell_rule(line: &str) -> Result<Option<(String, String, String)>> {
    #[derive(PartialEq)]
    enum At {
        Mask,
        Change,
        Strip,
        Add,
        /// Pierwsza litera już była.
        Adding,
    }
    let (mut mask, mut strip, mut add) = (String::new(), String::new(), String::new());
    let mut at = At::Mask;
    for c in line.chars() {
        if space(c) {
            continue;
        }
        match (&at, c) {
            (At::Mask, '#') if mask.is_empty() => return Ok(None),
            // znak `>` na samym początku należy do warunku
            (At::Mask, '>') if !mask.is_empty() => at = At::Change,
            (At::Mask, _) => mask.push(c),
            (At::Change, '-') => at = At::Strip,
            (At::Strip, ',') => at = At::Add,
            // `-y,-` = nic nie dodawaj
            (At::Add, '-') | (At::Adding, '#') => break,
            (At::Strip, _) if c.is_alphabetic() => strip.push(c),
            // apostrof tylko na początku, jak w angielskim `'s`
            (At::Change, '\'') => (add, at) = (c.into(), At::Adding),
            (At::Change | At::Add | At::Adding, _) if c.is_alphabetic() => {
                add.push(c);
                at = At::Adding;
            }
            _ => return Err(wrong("syntax error")),
        }
    }
    Ok((!mask.is_empty() && !(strip.is_empty() && add.is_empty())).then_some((mask, strip, add)))
}

impl Rules {
    fn push(&mut self, r: Rule) {
        self.longest = self.longest.max(r.add.len());
        self.by_added.entry(r.add.clone()).or_default().push(self.list.len() as u32);
        self.list.push(r);
    }

    /// Reguły, które mogły dać to słowo: od tych, które nic nie dodają, do najdłuższych.
    fn matching<'a>(&'a self, word: &'a str, suffix: bool) -> impl Iterator<Item = &'a Rule> {
        let parts = (0..=self.longest.min(word.len())).filter_map(move |n| if suffix { word.get(word.len() - n..) } else { word.get(..n) });
        parts.filter_map(|p| self.by_added.get(p)).flatten().map(|i| &self.list[*i as usize])
    }
}

/// Zadanie przy dzieleniu wyrazu złożonego: części już znalezione i skąd szukać dalej.
struct Split {
    /// Szukanie dłuższego słowa od tego samego miejsca.
    node: Option<Node>,
    stems: Vec<String>,
    start: usize,
    /// Słowo musi się skończyć za tym miejscem.
    after: Option<usize>,
}

impl Ispell {
    /// Buduje słownik z treści plików `.dict` i `.affix`.
    pub fn build(dict: &str, affix: &str) -> Result<Ispell> {
        let affixes = Affixes::read(affix)?;
        let mut words: Vec<(String, &str, usize)> = Vec::new();
        for (n, line) in lines(dict) {
            let (word, flags) = line.split_once('/').unwrap_or((line, ""));
            let flags = flags.split(|c: char| !c.is_ascii_graphic()).next().unwrap_or_default();
            words.push((lower(until_space(word)), flags, n));
        }
        words.sort_by(|a, b| a.0.cmp(&b.0));

        let mut out = Ispell {
            text: String::with_capacity(words.iter().map(|w| w.0.len()).sum()),
            words: Vec::with_capacity(words.len()),
            sets: Vec::new(),
            prefixes: Rules::default(),
            suffixes: Rules::default(),
            tests: Vec::new(),
            joints: Vec::new(),
            compound: !affixes.compound.is_empty(),
        };
        let mut marks: HashMap<String, u32> = HashMap::new();
        let mut places: Vec<u8> = Vec::new();
        let mut add_set = |out: &mut Ispell, flags: Vec<String>| {
            places.push(affixes.compound_value(&flags) & place::MASK);
            let number = |f: String| {
                let next = marks.len() as u32;
                *marks.entry(f).or_insert(next)
            };
            let mut set: Vec<u32> = flags.into_iter().map(number).collect();
            set.sort_unstable();
            set.dedup();
            out.sets.push(set);
            (out.sets.len() as u32 - 1, *places.last().unwrap_or(&0))
        };
        // ten sam zapis oznaczeń ma zwykle wiele słów
        let mut known: HashMap<&str, (u32, u8)> = HashMap::new();
        let mut merged: HashMap<Vec<(u32, u8)>, (u32, u8)> = HashMap::new();
        let mut aliases = Vec::new();
        for list in affixes.aliases.iter().flatten() {
            aliases.push(add_set(&mut out, affixes.flags.split(list)?));
        }
        for same in words.chunk_by(|a, b| a.0 == b.0) {
            let mut sets: Vec<(u32, u8)> = Vec::with_capacity(1);
            for (_, flags, line) in same {
                let set = match known.get(flags) {
                    Some(s) => *s,
                    None => {
                        let set = if affixes.aliases.is_some() {
                            let index = if flags.is_empty() { Some(0) } else { number(flags).filter(|(_, rest)| rest.is_empty()).map(|(n, _)| n) };
                            let found = index.and_then(|i| usize::try_from(i).ok()).and_then(|i| aliases.get(i).copied());
                            at_line(found.ok_or_else(|| wrong(format!("invalid affix alias \"{flags}\""))), *line, "dictionary")?
                        } else {
                            add_set(&mut out, at_line(affixes.flags.split(flags), *line, "dictionary")?)
                        };
                        known.insert(*flags, set);
                        set
                    }
                };
                if !sets.contains(&set) {
                    sets.push(set);
                }
            }
            let word = &same[0].0;
            if word.is_empty() {
                continue;
            }
            // słowo podane kilka razy ma oznaczenia ze wszystkich linii, a „tylko w złożonych” musi być w każdej
            let only = sets.iter().all(|s| s.1 & place::ONLY != 0);
            let (set, mut place) = match sets[..] {
                [one] => one,
                _ => match merged.get(&sets) {
                    Some(s) => *s,
                    None => {
                        let mut all: Vec<u32> = sets.iter().flat_map(|s| out.sets[s.0 as usize].iter().copied()).collect();
                        all.sort_unstable();
                        all.dedup();
                        out.sets.push(all);
                        let s = (out.sets.len() as u32 - 1, sets.iter().fold(0, |a, s| a | s.1));
                        merged.insert(sets, s);
                        s
                    }
                },
            };
            if place & place::ONLY != 0 && place & place::ANY == 0 {
                place |= place::ANY;
            }
            if !only {
                place &= !place::ONLY;
            }
            out.words.push(Word { start: out.text.len() as u32, set, place });
            out.text.push_str(word);
        }
        out.add_rules(affixes, &marks);
        Ok(out)
    }

    fn add_rules(&mut self, affixes: Affixes, marks: &HashMap<String, u32>) {
        let mut rules = affixes.rules;
        // przedrostki po kolei, końcówki porównywane od końca
        rules.sort_by(|(sa, a), (sb, b)| {
            sa.cmp(sb).then_with(|| if *sa { a.add.bytes().rev().cmp(b.add.bytes().rev()) } else { a.add.cmp(&b.add) })
        });
        self.tests = affixes.tests;
        for (suffix, d) in rules {
            let mark = if d.mark.is_empty() { Mark::Every } else { marks.get(&d.mark).map_or(Mark::Unused, |n| Mark::Number(*n)) };
            if d.allows & place::ANY != 0 && !d.add.is_empty() && mark != Mark::Unused {
                // wystarczy najkrótsza z końcówek, które kończą się tak samo
                let covered = self.joints.last().is_some_and(|(last, s)| *s == suffix && d.add.ends_with(&**last));
                if !covered {
                    self.joints.push((d.add.as_str().into(), suffix));
                }
            }
            let rule = Rule { mark, allows: d.allows, strip: d.strip.into(), add: d.add.into(), test: d.test };
            if suffix { self.suffixes.push(rule) } else { self.prefixes.push(rule) }
        }
    }

    fn word(&self, i: usize) -> &str {
        let end = self.words.get(i + 1).map_or(self.text.len(), |w| w.start as usize);
        &self.text[self.words[i].start as usize..end]
    }

    /// Czy słowo jest na liście z tym oznaczeniem i może stać w tym miejscu (0 = samodzielnie).
    fn has(&self, word: &str, mark: Mark, place: u8) -> bool {
        let (mut from, mut to) = (0, self.words.len());
        while from < to {
            let middle = (from + to) / 2;
            match self.word(middle).cmp(word) {
                Ordering::Less => from = middle + 1,
                Ordering::Greater => to = middle,
                Ordering::Equal => {
                    let w = self.words[middle];
                    let allowed = if place == 0 { w.place & place::ONLY == 0 } else { w.place & place != 0 };
                    return allowed
                        && match mark {
                            Mark::Every => true,
                            Mark::Unused => false,
                            Mark::Number(n) => self.sets[w.set as usize].binary_search(&n).is_ok(),
                        };
                }
            }
        }
        false
    }

    /// Cofa regułę: `skies` → `sky`. `kept` = ile bajtów słowa zostawiła wcześniejsza końcówka.
    fn undo(&self, r: &Rule, suffix: bool, word: &str, place: u8, kept: Option<usize>) -> Option<String> {
        let a = r.allows;
        let allowed = match place {
            0 => a & place::ONLY == 0,
            place::BEGIN => a & place::FORBID == 0 && (a & place::BEGIN != 0 || !suffix),
            place::MIDDLE => a & place::FORBID == 0 && a & place::MIDDLE != 0,
            _ => a & place::FORBID == 0 && (a & place::LAST != 0 || suffix),
        };
        let rest = word.len().checked_sub(r.add.len())?;
        if !allowed || rest + r.strip.len() >= 2 * MAX_WORD {
            return None;
        }
        let base = if suffix {
            [&word[..rest], &r.strip].concat()
        } else {
            // z samego przedrostka i końcówki słowa nie ma
            if kept.is_some_and(|k| k + r.strip.len() <= r.add.len()) {
                return None;
            }
            [&r.strip, &word[r.add.len()..]].concat()
        };
        let fits = match &self.tests[r.test as usize] {
            Test::Always => true,
            Test::Letters(list) => {
                let one = |((positive, set), c): (&(bool, Vec<char>), char)| set.contains(&c) == *positive;
                let n = base.chars().count();
                n >= list.len() && list.iter().zip(base.chars().skip(if suffix { n - list.len() } else { 0 })).all(one)
            }
            Test::Regex(regex) => regex.is_match(&base).unwrap_or(false),
        };
        fits.then_some(base)
    }

    /// Słowa podstawowe, od których może pochodzić ta forma.
    fn forms(&self, word: &str, place: u8) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if word.len() > MAX_WORD {
            return out;
        }
        let mut add = |w: String| {
            if out.len() < MAX_FORMS && out.last() != Some(&w) {
                out.push(w);
            }
        };
        if self.has(word, Mark::Every, place) {
            add(word.into());
        }
        for p in self.prefixes.matching(word, false) {
            if let Some(base) = self.undo(p, false, word, place, None)
                && self.has(&base, p.mark, place)
            {
                add(base);
            }
        }
        for s in self.suffixes.matching(word, true) {
            let Some(base) = self.undo(s, true, word, place, None) else { continue };
            if self.has(&base, s.mark, place) {
                add(base.clone());
            }
            let kept = word.len() - s.add.len();
            for p in self.prefixes.matching(&base, false) {
                let mark = if p.allows & s.allows & place::CROSS != 0 { Mark::Every } else { p.mark };
                if let Some(both) = self.undo(p, false, &base, place, Some(kept))
                    && self.has(&both, mark, place)
                {
                    add(both);
                }
            }
        }
        out
    }

    /// Odpowiedź na słowo zapisane małymi literami.
    pub fn lexize(&self, word: &str) -> Option<Vec<Lex>> {
        if word.is_empty() {
            return None;
        }
        let mut variant = 1;
        let mut out: Vec<Lex> = Vec::new();
        for f in self.forms(word, 0) {
            out.push(Lex { variant, ..Lex::new(f) });
            variant += 1;
        }
        if self.compound {
            self.split(word, |stems| {
                let Some((last, first)) = stems.split_last().filter(|(_, f)| !f.is_empty()) else { return true };
                for end in self.forms(last, place::LAST) {
                    let parts = first.iter().cloned().chain([end]).map(|w| Lex { variant, ..Lex::new(w) });
                    out.extend(parts.take(MAX_FORMS - out.len()));
                    variant += 1;
                }
                out.len() < MAX_FORMS
            });
        }
        (!out.is_empty()).then_some(out)
    }

    /// Następna litera (bajt) słowa: słowo z listy, które się na niej kończy, i dłuższe o tym samym początku.
    fn step(&self, node: Node, byte: u8) -> (Option<Word>, Option<Node>) {
        let at = |i: usize| self.word(i).as_bytes().get(node.depth).copied();
        let bound = |after: bool| {
            let (mut from, mut to) = (node.from, node.to);
            while from < to {
                let middle = (from + to) / 2;
                if at(middle) < Some(byte) || after && at(middle) == Some(byte) { from = middle + 1 } else { to = middle }
            }
            from
        };
        let (mut from, to) = (bound(false), bound(true));
        let exact = (from < to && self.word(from).len() == node.depth + 1).then(|| self.words[from]);
        from += usize::from(exact.is_some());
        (exact, (from < to).then_some(Node { from, to, depth: node.depth + 1 }))
    }

    /// Podziały wyrazu na słowa z listy. `found` dostaje je po kolei i mówi, czy szukać dalej.
    fn split(&self, word: &str, mut found: impl FnMut(&[String]) -> bool) {
        let mut waiting = vec![Split { node: None, stems: Vec::new(), start: 0, after: None }];
        let mut steps = 0;
        while let Some(task) = waiting.pop() {
            // następne zadania powstają w kolejności wyników, a stos oddaje je od końca
            let mark = waiting.len();
            let stems = self.split_once(word, task, &mut waiting, &mut steps);
            waiting[mark..].reverse();
            if !found(&stems) || steps > MAX_STEPS {
                return;
            }
        }
    }

    /// Jeden podział: przy każdym miejscu, gdzie dałoby się podzielić inaczej, dopisuje zadanie i idzie dalej.
    fn split_once(&self, word: &str, task: Split, waiting: &mut Vec<Split>, steps: &mut usize) -> Vec<String> {
        let root = (!self.words.is_empty()).then_some(Node { from: 0, to: self.words.len(), depth: 0 });
        let Split { node, mut stems, mut start, after } = task;
        let mut level = if node.is_some() { after.unwrap_or(0) } else { start };
        let mut node = node.or(root);
        let bytes = word.as_bytes();
        let last = bytes.len() - 1;
        let beyond = |level: usize| after.is_none_or(|a| level > a);
        // końce, które już próbowano
        let mut tried = vec![false; bytes.len()];
        while level < bytes.len() {
            *steps += 1;
            // końcówka albo przedrostek łączący części; gdy żadne słowo już nie pasuje, także dalej w wyrazie
            if level > start && let Some(rest) = word.get(level..) {
                for (joint, suffix) in &self.joints {
                    let found = if node.is_some() { rest.starts_with(&**joint).then_some(0) } else { rest.find(&**joint) };
                    let Some(offset) = found.filter(|_| rest.len() > joint.len()) else { continue };
                    let end = level + if *suffix { offset + joint.len() } else { 0 };
                    let length = end - start;
                    if tried[end - 1] || !beyond(level + length - 1) || length >= MAX_WORD {
                        continue;
                    }
                    let place = if level == last { place::LAST } else { place::MIDDLE };
                    *steps += 1;
                    let forms = self.forms(&word[start..end], place);
                    if !forms.is_empty() {
                        tried[end - 1] = true;
                        waiting.push(Split { node: None, stems: stems.iter().cloned().chain(forms).collect(), start: end, after: Some(end) });
                    }
                }
            }
            let Some(here) = node else { break };
            let (exact, longer) = self.step(here, bytes[level]);
            let place = match () {
                () if start == 0 => place::BEGIN,
                () if level == last => place::LAST,
                () => place::MIDDLE,
            };
            if exact.is_some_and(|w| w.place & place != 0) && !tried[level] && beyond(level) {
                if level == last {
                    stems.push(word[start..].into());
                    return stems;
                }
                // osobno: dłuższe słowo od tego samego miejsca
                waiting.push(Split { node: Some(here), stems: stems.clone(), start, after: Some(level) });
                level += 1;
                stems.push(word[start..level].into());
                node = root;
                start = level;
                continue;
            }
            node = longer;
            level += 1;
        }
        stems.push(word[start..].into());
        stems
    }
}
