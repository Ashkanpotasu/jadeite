//! Kody brzmienia słów: soundex, metaphone i soundex Daitcha–Mokotoffa. Zasady jak w `fuzzystrmatch`, kod własny.

use crate::error::{Result, sql_err};

// ---------------------------------------------------------------- soundex

/// Cyfra litery (od A); `0` = pomijana.
const DIGITS: &[u8; 26] = b"01230120022455012623010202";

fn digit(c: u8) -> u8 {
    let c = c.to_ascii_uppercase();
    if c.is_ascii_uppercase() { DIGITS[usize::from(c - b'A')] } else { c }
}

/// Pierwsza litera i trzy cyfry; pusty tekst, gdy nie ma żadnej litery.
pub fn soundex(word: &str) -> String {
    let word = word.as_bytes();
    let Some(start) = word.iter().position(u8::is_ascii_alphabetic) else { return String::new() };
    let mut out = String::from(char::from(word[start].to_ascii_uppercase()));
    // powtórzenie liczy się względem sąsiedniego znaku, więc każdy inny znak je przerywa
    let changes = word[start..].windows(2).filter(|w| w[1].is_ascii_alphabetic() && digit(w[0]) != digit(w[1]));
    out.extend(changes.map(|w| char::from(digit(w[1]))).filter(|d| *d != '0').take(3));
    while out.len() < 4 {
        out.push('0');
    }
    out
}

/// Ile znaków kodów soundex się zgadza (0–4).
pub fn difference(a: &str, b: &str) -> i32 {
    let (a, b) = (soundex(a), soundex(b));
    if a.is_empty() && b.is_empty() { 4 } else { a.bytes().zip(b.bytes()).filter(|(x, y)| x == y).count() as i32 }
}

// ---------------------------------------------------------------- metaphone

const MAX_BYTES: usize = 255;

pub fn metaphone(word: &str, length: i32) -> Result<String> {
    if word.is_empty() {
        return Ok(String::new());
    }
    if word.len() > MAX_BYTES {
        return Err(sql_err("22023", format!("argument exceeds the maximum length of {MAX_BYTES} bytes")));
    }
    if length > MAX_BYTES as i32 {
        return Err(sql_err("22023", format!("output exceeds the maximum length of {MAX_BYTES} bytes")));
    }
    if length <= 0 {
        return Err(sql_err("2200F", "output cannot be empty string"));
    }
    let word = word.to_ascii_uppercase();
    let word = word.as_bytes();
    // poza słowem jest zero, czyli „żadna litera”
    let at = |i: usize| word.get(i).copied().unwrap_or(0);
    let back = |i: usize, n: usize| i.checked_sub(n).map_or(0, at);
    let vowel = |c: u8| matches!(c, b'A' | b'E' | b'I' | b'O' | b'U');
    let soft = |c: u8| matches!(c, b'E' | b'I' | b'Y');

    let Some(mut i) = word.iter().position(u8::is_ascii_alphabetic) else { return Ok(String::new()) };
    let mut out = String::new();
    // na początku słowa obowiązują osobne zasady
    let (first, skip) = match (at(i), at(i + 1)) {
        (b'A', b'E') => ("E", 2),
        (b'A', _) => ("A", 1),
        (b'G' | b'K' | b'P', b'N') => ("N", 2),
        (b'W', b'H') => ("H", 2),
        (b'W', b'R') => ("R", 2),
        (b'W', n) if vowel(n) => ("W", 2),
        (b'X', _) => ("S", 1),
        (b'E', _) => ("E", 1),
        (b'I', _) => ("I", 1),
        (b'O', _) => ("O", 1),
        (b'U', _) => ("U", 1),
        _ => ("", 0),
    };
    out.push_str(first);
    i += skip;
    while i < word.len() && out.len() < length as usize {
        let (c, next, after, prev) = (at(i), at(i + 1), at(i + 2), back(i, 1));
        i += 1;
        if !c.is_ascii_alphabetic() || (c == prev && c != b'C') {
            continue;
        }
        // kod i liczba następnych liter, które już obejmuje
        let (code, skip) = match c {
            b'B' if prev == b'M' => ("", 0),
            b'B' => ("B", 0),
            b'C' if soft(next) => match (next, after) {
                (b'I', b'A') => ("X", 0),
                _ if prev == b'S' => ("", 0),
                _ => ("S", 0),
            },
            b'C' if next == b'H' => (if after == b'R' || prev == b'S' { "K" } else { "X" }, 1),
            b'C' => ("K", 0),
            b'D' if next == b'G' && soft(after) => ("J", 1),
            b'D' => ("T", 0),
            b'G' if next == b'H' => match matches!(back(i - 1, 3), b'B' | b'D' | b'H') || back(i - 1, 4) == b'H' {
                true => ("", 0),
                false => ("F", 1),
            },
            b'G' if next == b'N' => (if !after.is_ascii_alphabetic() || (after == b'E' && at(i + 2) == b'D') { "" } else { "K" }, 0),
            b'G' if soft(next) && prev != b'G' => ("J", 0),
            b'G' => ("K", 0),
            b'H' if vowel(next) && !matches!(prev, b'C' | b'G' | b'P' | b'S' | b'T') => ("H", 0),
            b'K' if prev != b'C' => ("K", 0),
            b'P' => (if next == b'H' { "F" } else { "P" }, 0),
            b'Q' => ("K", 0),
            b'S' if next == b'I' && matches!(after, b'O' | b'A') => ("X", 0),
            b'S' if next == b'H' => ("X", 1),
            b'S' if next == b'C' && after == b'H' && at(i + 2) == b'W' => ("X", 2),
            b'S' | b'Z' => ("S", 0),
            b'T' if next == b'I' && matches!(after, b'O' | b'A') => ("X", 0),
            b'T' if next == b'H' => ("0", 1),
            b'T' => ("T", 0),
            b'V' | b'F' => ("F", 0),
            b'W' if vowel(next) => ("W", 0),
            b'X' => ("KS", 0),
            b'Y' if vowel(next) => ("Y", 0),
            b'J' => ("J", 0),
            b'L' => ("L", 0),
            b'M' => ("M", 0),
            b'N' => ("N", 0),
            b'R' => ("R", 0),
            _ => ("", 0),
        };
        out.push_str(code);
        i += skip;
    }
    out.truncate(length as usize);
    Ok(out)
}

// ---------------------------------------------------------------- Daitch–Mokotoff

/// Kody jednego wiersza tablicy: na początku słowa, przed samogłoską i w pozostałych miejscach; `X` = nic.
type Codes = [&'static str; 3];

/// Tablica z <https://www.jewishgen.org/InfoFiles/Soundex.html>, z `UE` tak, jak kodują je wszystkie znane implementacje. Drugi zestaw
/// kodów to inna możliwa wymowa: słowo ma wtedy kilka wyników.
const CHART: &[(&str, &[Codes])] = &[
    ("AI AJ AY EI EJ EY OI OJ OY UI UJ UY UE", &[["0", "1", "X"]]),
    ("AU", &[["0", "7", "X"]]),
    ("Ą Ę", &[["X", "X", "6"], ["X", "X", "X"]]),
    ("A E I O U", &[["0", "X", "X"]]),
    ("EU", &[["1", "1", "X"]]),
    ("IA IE IO IU Y", &[["1", "X", "X"]]),
    ("J", &[["1", "X", "X"], ["4", "4", "4"]]),
    ("B FB F P PF PH V W", &[["7", "7", "7"]]),
    ("CHS KS X", &[["5", "54", "54"]]),
    ("CH C", &[["5", "5", "5"], ["4", "4", "4"]]),
    ("CK", &[["5", "5", "5"], ["45", "45", "45"]]),
    ("G KH K Q", &[["5", "5", "5"]]),
    ("H", &[["5", "5", "X"]]),
    ("CZ CS CSZ CZS DRZ DRS DS DSH DSZ DZ DZH DZS SCH SH SZ S TCH TTCH TTSCH TRZ TRS TSCH TSH TS TTS TTSZ TC TZ TTZ TZS TSZ ZH ZS ZSCH ZSH Z", &[["4", "4", "4"]]),
    ("D DT TH T", &[["3", "3", "3"]]),
    ("Ţ", &[["3", "3", "3"], ["4", "4", "4"]]),
    ("L", &[["8", "8", "8"]]),
    ("MN NM", &[["66", "66", "66"]]),
    ("M N", &[["6", "6", "6"]]),
    ("RZ RS", &[["94", "94", "94"], ["4", "4", "4"]]),
    ("R", &[["9", "9", "9"]]),
    ("SCHTSCH SCHTSH SCHTCH SHTCH SHCH SHTSH STCH STSCH SC STRZ STRS STSH SZCZ SZCS ZDZ ZDZH ZHDZH", &[["2", "4", "4"]]),
    ("SHT SCHT SCHD ST SZT SHD SZD SD ZD ZHD", &[["2", "43", "43"]]),
];

/// Najdłuższy ciąg liter w [`CHART`].
const LONGEST: usize = 7;

const CODE_LENGTH: usize = 6;

/// Litera, którą zna tablica; reszta znaków jest pomijana, a litery z akcentami tracą je.
fn letter(c: char) -> Option<char> {
    Some(match c.to_ascii_uppercase() {
        c @ 'A'..='Z' => c,
        'Ą' | 'ą' => 'Ą',
        'Ę' | 'ę' => 'Ę',
        'Ţ' | 'ţ' | 'Ț' | 'ț' => 'Ţ',
        'À'..='Å' | 'à'..='å' => 'A',
        'Æ' | 'æ' | 'È'..='Ë' | 'è'..='ë' => 'E',
        'Ç' | 'ç' => 'C',
        'Ì'..='Ï' | 'ì'..='ï' => 'I',
        'Ð' | 'ð' | 'Þ' | 'þ' => 'D',
        'Ñ' | 'ñ' => 'N',
        'Ò'..='Ö' | 'ò'..='ö' | 'Ø' | 'ø' => 'O',
        'Ù'..='Ü' | 'ù'..='ü' => 'U',
        'Ý' | 'ý' | 'ÿ' => 'Y',
        'ß' => 'S',
        _ => return None,
    })
}

/// Zdejmuje z początku najdłuższy ciąg liter, który jest w tablicy.
fn next_sound(word: &mut &[char]) -> Option<&'static [Codes]> {
    for n in (1..=word.len().min(LONGEST)).rev() {
        let (head, rest) = word.split_at(n);
        if let Some((_, codes)) = CHART.iter().find(|(names, _)| names.split(' ').any(|s| s.chars().eq(head.iter().copied()))) {
            *word = rest;
            return Some(codes);
        }
    }
    None
}

/// Rodzaj dźwięku przed następnym: samogłoska albo reszta. `J` bywa jednym i drugim.
const VOWEL: u8 = 1;
const OTHER: u8 = 2;

fn kind(c: &Codes) -> u8 {
    if c[0] <= "1" { VOWEL } else { OTHER }
}

/// Początek kodu. Wszystkie leżą w jednym drzewie, więc ten sam kod powstaje raz, a jego miejsce w wyniku wyznacza pierwsza droga do niego.
#[derive(Default)]
struct Prefix {
    code: String,
    children: [Option<usize>; 10],
    /// Numer dźwięku, dla którego liczone są pola niżej.
    step: usize,
    /// Cyfry, którymi doszło się tu przy poprzednim i przy tym dźwięku (bit = cyfra, bit 10 = `X`).
    before: u16,
    now: u16,
    /// Jaki dźwięk zakładały drogi, którymi doszło się tu poprzednio i teraz.
    expected: u8,
    expects: u8,
    /// Czy stąd idzie następny dźwięk?
    is_open: bool,
}

struct Tree {
    list: Vec<Prefix>,
    /// Miejsca, z których idzie następny dźwięk.
    open: Vec<usize>,
    done: Vec<String>,
}

impl Tree {
    fn enter(&mut self, at: usize, step: usize) {
        let p = &mut self.list[at];
        if p.step < step {
            (p.before, p.now) = (p.now, 0);
            (p.expected, p.expects) = (p.expects, 0);
            p.is_open = false;
            p.step = step;
        }
    }

    /// Dopisuje cyfrę; `None` = kod jest już cały.
    fn child(&mut self, at: usize, digit: u8) -> Option<usize> {
        let slot = usize::from(digit - b'0');
        if let Some(c) = self.list[at].children[slot] {
            return (self.list[c].code.len() < CODE_LENGTH).then_some(c);
        }
        let code = format!("{}{}", self.list[at].code, char::from(digit));
        let c = self.list.len();
        self.list[at].children[slot] = Some(c);
        let full = code.len() == CODE_LENGTH;
        if full {
            self.done.push(code.clone());
        }
        self.list.push(Prefix { code, ..Prefix::default() });
        (!full).then_some(c)
    }

    /// Dźwięk numer `step` rodzaju `sound`, zapisany cyframi `digits` od miejsca `i`; po nim ma przyjść dźwięk rodzaju `next`.
    fn add(&mut self, at: usize, step: usize, sound: u8, next: u8, digits: &[u8], mut i: usize) {
        self.enter(at, step);
        let p = &self.list[at];
        if p.expected != 0 && p.expected & sound == 0 {
            return;
        }
        let digit = digits[i];
        let bit = 1u16 << if digit == b'X' { 10 } else { digit - b'0' };
        let mut places = Vec::with_capacity(2);
        // ta sama cyfra co przy poprzednim dźwięku nie jest powtarzana
        if digit == b'X' || (i == 0 && p.before & bit != 0) {
            places.push(at);
        }
        if digit != b'X' && (i > 0 || p.before != bit) && let Some(c) = self.child(at, digit) {
            self.enter(c, step);
            places.push(c);
        }
        for at in places {
            let p = &mut self.list[at];
            p.expects |= next;
            p.now |= bit;
            // licznik rośnie też między miejscami, więc drugie dostaje tylko pierwszą z dwóch cyfr: tak samo liczy PostgreSQL
            i += 1;
            if i < digits.len() {
                self.add(at, step, sound, next, digits, i);
            } else if !p.is_open {
                p.is_open = true;
                self.open.push(at);
            }
        }
    }
}

/// Wszystkie kody słowa, w kolejności z PostgreSQL; pusta lista, gdy nie ma w nim liter.
pub fn daitch_mokotoff(word: &str) -> Vec<String> {
    let word: Vec<char> = word.chars().filter_map(letter).collect();
    let mut rest = &word[..];
    let mut tree = Tree { list: vec![Prefix::default()], open: vec![0], done: Vec::new() };
    let mut sound = next_sound(&mut rest);
    if sound.is_none() {
        return Vec::new();
    }
    let mut step = 0;
    while let Some(codes) = sound.filter(|_| !tree.open.is_empty()) {
        sound = next_sound(&mut rest);
        for at in std::mem::take(&mut tree.open) {
            for c in codes {
                for next in sound.unwrap_or(&[["X"; 3]]).iter().map(kind) {
                    let place = if step == 0 { 0 } else { usize::from(next) };
                    tree.add(at, step, kind(c), next, c[place].as_bytes(), 0);
                }
            }
        }
        step += 1;
    }
    // krótsze kody są dopełniane zerami
    let short = tree.open.iter().map(|&at| format!("{:0<CODE_LENGTH$}", tree.list[at].code));
    tree.done.iter().cloned().chain(short).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soundex_and_metaphone() {
        for (word, want) in [("hello world!", "H464"), ("Anne", "A500"), ("Andrew", "A536"), ("Margaret", "M626"), ("", ""), ("123", ""), ("--b", "B000")] {
            assert_eq!(soundex(word), want, "{word}");
        }
        assert_eq!((difference("Anne", "Ann"), difference("Anne", "Andrew"), difference("Anne", "Margaret"), difference("", "")), (4, 2, 0, 4));
        for (word, want) in [
            ("GUMBO", "KM"), ("Thompson", "0MPSN"), ("knight", "NFT"), ("which", "HX"), ("Schwartz", "XWRTS"), ("science", "SNS"), ("judge", "JJ"), ("xerox", "SRKS"),
        ] {
            assert_eq!(metaphone(word, 10).unwrap(), want, "{word}");
        }
        assert_eq!(metaphone("xxxx axax", 3).unwrap(), "SKS");
    }

    /// Przykłady z testów PostgreSQL i stron, na które się powołuje.
    #[test]
    fn daitch_mokotoff_examples() {
        for (word, want) in [
            ("Augsburg", "054795"),
            ("Breuer", "791900"),
            ("Freud", "793000"),
            ("Mannheim", "665600"),
            ("Kleinman", "586660"),
            ("Berlin", "798600"),
            ("Ceniow", "567000 467000"),
            ("Tsenyuv", "467000"),
            ("Holubica", "587500 587400"),
            ("Golubitsa", "587400"),
            ("Przemysl", "794648 746480"),
            ("Pshemeshil", "746480"),
            ("'OBrien", "079600"),
            ("O'Brien", "079600"),
            ("BESST", "743000"),
            ("BOUEY", "710000"),
            ("HANNMANN", "566600"),
            ("", ""),
            ("12 -", ""),
        ] {
            assert_eq!(daitch_mokotoff(word).join(" "), want, "{word}");
        }
    }
}
