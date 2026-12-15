//! Podział wzorca daty i czasu na pola, wspólny dla `to_char`, `to_date` i `to_timestamp`.
//! `FM`/`TM` działają tylko na następne pole, `TH`/`th` (i `SP`, ignorowane) tylko na poprzednie. Słowo kluczowe musi być
//! całe wielkimi albo całe małymi literami (nazwy dni i miesięcy także `Month`, `Dy`); wszystko inne jest zwykłym tekstem.

use super::{Case, apply_case, case_of};

/// Słowa kluczowe, najdłuższe najpierw.
pub(super) const WORDS: &[&str] = &[
    "Y,YYY", "MONTH", "SSSSS", "IYYY", "YYYY", "SSSS", "IDDD", "HH24", "HH12", "A.M.", "P.M.", "A.D.", "B.C.", "DDD", "DAY", "YYY", "IYY",
    "MON", "TZH", "TZM", "FF1", "FF2", "FF3", "FF4", "FF5", "FF6", "YY", "IY", "RM", "WW", "IW", "ID", "CC", "HH", "MI", "SS", "MS", "US",
    "AM", "PM", "AD", "BC", "MM", "DD", "DY", "OF", "TZ", "FX", "Y", "I", "D", "W", "J", "Q",
];

pub(super) struct Key {
    pub(super) word: &'static str,
    pub(super) case: Case,
    /// `FM`: bez zer i spacji dopełniających.
    pub(super) fm: bool,
    /// `TM`: nazwy w języku bazy; u nas zawsze angielskie, ale bez spacji dopełniających.
    pub(super) tm: bool,
    pub(super) th: Option<Case>,
}

impl Key {
    /// Czy w tekście to pole jest liczbą (`TZH` nie, bo zaczyna się od znaku).
    pub(super) fn is_number(&self) -> bool {
        !matches!(
            self.word,
            "AM" | "PM" | "A.M." | "P.M." | "AD" | "BC" | "A.D." | "B.C." | "MONTH" | "MON" | "DAY" | "DY" | "RM" | "TZ" | "TZH" | "OF" | "FX"
        )
    }
}

pub(super) enum Node {
    Key(Key),
    /// Zwykły znak; `quoted` = z cudzysłowu (przy czytaniu nie jest wtedy separatorem).
    Lit { c: char, quoted: bool },
}

fn keyword(rest: &str) -> Option<(&'static str, Case)> {
    WORDS.iter().find_map(|word| {
        let text = rest.get(..word.len())?;
        let titled = matches!(*word, "MONTH" | "MON" | "DAY" | "DY") && text == apply_case(word, Case::Title);
        (text == *word || titled || text == word.to_ascii_lowercase()).then(|| (*word, if titled { Case::Title } else { case_of(text) }))
    })
}

pub(super) fn parse(pattern: &str) -> Vec<Node> {
    let mut out = Vec::new();
    let mut rest = pattern;
    while !rest.is_empty() {
        let (mut fm, mut tm) = (false, false);
        if let Some(r) = rest.strip_prefix("FM").or_else(|| rest.strip_prefix("fm")) {
            (fm, rest) = (true, r);
        } else if let Some(r) = rest.strip_prefix("TM").or_else(|| rest.strip_prefix("tm")) {
            (tm, rest) = (true, r);
        }
        if let Some((word, case)) = keyword(rest) {
            rest = &rest[word.len()..];
            let mut th = None;
            for (suffix, case) in [("TH", Some(Case::Upper)), ("th", Some(Case::Lower)), ("SP", None)] {
                if let Some(r) = rest.strip_prefix(suffix) {
                    th = case;
                    rest = r;
                    break;
                }
            }
            out.push(Node::Key(Key { word, case, fm, tm, th }));
        } else if let Some(quoted) = rest.strip_prefix('"') {
            let mut chars = quoted.chars();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    // ukośnik na samym końcu wzorca jest zwykłym znakiem
                    '\\' => out.push(Node::Lit { c: chars.next().unwrap_or('\\'), quoted: true }),
                    c => out.push(Node::Lit { c, quoted: true }),
                }
            }
            rest = chars.as_str();
        } else {
            // poza cudzysłowem ukośnik znaczy coś tylko przed `"`
            let mut chars = rest.strip_prefix('\\').filter(|r| r.starts_with('"')).unwrap_or(rest).chars();
            out.extend(chars.next().map(|c| Node::Lit { c, quoted: false }));
            rest = chars.as_str();
        }
    }
    out
}
