//! Trójki znaków (0.15.0, 27e2): na nich polega rozszerzenie `pg_trgm` i klasa indeksu `gin_trgm_ops`.
//!
//! Tekst dzieli się na słowa (same litery i cyfry), małymi literami. Każde słowo dostaje dwa odstępy z przodu i jeden z tyłu, a potem rozpada się na
//! wszystkie trójki sąsiednich znaków: `kot` → `"  k"`, `" ko"`, `"kot"`, `"ot "`. Im więcej wspólnych trójek, tym bardziej podobne teksty.
//!
//! PostgreSQL trzyma trójkę w 3 bajtach, więc litery spoza ASCII zamienia w skrót. U nas to zawsze trzy prawdziwe znaki: wyniki są te same, a `show_trgm`
//! pokazuje litery zamiast `0x7f7fd3`.

use super::regex::{is_alnum, lower};
use crate::error::{Result, sql_err};
use crate::interrupt;

pub type Trigram = [char; 3];

/// Progi z ustawień `pg_trgm.*`, od których dwa teksty są „podobne”.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub similarity: f64,
    pub word: f64,
    pub strict_word: f64,
}

impl Limits {
    pub const DEFAULT: Limits = Limits { similarity: 0.3, word: 0.6, strict_word: 0.5 };
}

/// Trójka tekstu i jej miejsce w słowie.
struct Placed {
    trigram: Trigram,
    /// Pierwsza w swoim słowie.
    first: bool,
    /// Ostatnia w swoim słowie.
    last: bool,
}

/// Woła `f` na każdej trójce znaków `text` po kolei. `open` = czy przed początkiem i za końcem `text` może stać dalszy ciąg słowa: wtedy odstępów tam nie ma.
fn each(text: &str, open: (bool, bool), mut f: impl FnMut(Placed)) {
    let mut word: Vec<char> = Vec::new();
    let mut rest = text.chars().peekable();
    let mut inside = false;
    while let Some(c) = rest.peek().copied() {
        if !is_alnum(c) {
            rest.next();
            inside = true;
            continue;
        }
        word.clear();
        if inside || !open.0 {
            word.extend([' ', ' ']);
        }
        inside = true;
        while let Some(c) = rest.next_if(|c| is_alnum(*c)) {
            word.push(lower(c));
        }
        if rest.peek().is_some() || !open.1 {
            word.push(' ');
        }
        let n = word.len().saturating_sub(2);
        for (i, w) in word.windows(3).enumerate() {
            f(Placed { trigram: [w[0], w[1], w[2]], first: i == 0, last: i + 1 == n });
        }
    }
}

fn sorted(mut list: Vec<Trigram>) -> Vec<Trigram> {
    list.sort_unstable();
    list.dedup();
    list
}

/// Różne trójki tekstu, rosnąco.
pub fn set(text: &str) -> Vec<Trigram> {
    /// Tyle trójek naraz w pamięci: przy ogromnym tekście prawie wszystkie są powtórzeniami.
    const BATCH: usize = 1 << 20;
    let mut out = Vec::new();
    each(text, (false, false), |p| {
        if out.len() == out.capacity() && out.len() >= BATCH {
            out = sorted(std::mem::take(&mut out));
            out.reserve(BATCH);
        }
        out.push(p.trigram);
    });
    sorted(out)
}

/// Trójki, które ma każdy tekst zawierający `piece`. `open` jak w [`each`].
pub fn required(piece: &str, open: (bool, bool)) -> Vec<Trigram> {
    let mut out = Vec::new();
    each(piece, open, |p| out.push(p.trigram));
    sorted(out)
}

/// Udział wspólnych trójek (`common`) we wszystkich różnych, gdy jedna strona ma ich `a`, a druga `b`.
fn share(common: usize, a: usize, b: usize) -> f32 {
    if common == 0 { 0.0 } else { common as f32 / (a + b - common) as f32 }
}

/// `similarity(a, b)`: od 0 (nic wspólnego) do 1 (te same trójki).
pub fn similarity(a: &str, b: &str) -> f32 {
    let (a, b) = (set(a), set(b));
    let (mut i, mut j, mut common) = (0, 0, 0);
    while let (Some(x), Some(y)) = (a.get(i), b.get(j)) {
        common += usize::from(x == y);
        i += usize::from(x <= y);
        j += usize::from(y <= x);
    }
    share(common, a.len(), b.len())
}

/// Najmniej wspólnych trójek, przy których tekst o `n` trójkach może osiągnąć podobieństwo `limit`; `None` = nigdy.
pub fn needed(n: usize, limit: f64) -> Option<usize> {
    // najwięcej wychodzi, gdy druga strona nie ma nic ponad to, co wspólne
    (0..=n).find(|&common| f64::from(share(common, n, common)) >= limit)
}

/// `word_similarity(word, text)`: największe podobieństwo `word` do ciągłego fragmentu trójek `text`. `strict` = fragment musi składać się z całych słów.
/// Po znalezieniu wyniku co najmniej `enough` dalej już nie szuka.
///
/// Fragment jest oknem, którego koniec przesuwa się po tekście, a początek tylko do przodu, zawsze tam, gdzie przy tym końcu podobieństwo jest największe.
/// Tak liczy PostgreSQL, więc w rzadkich tekstach wynik jest mniejszy niż prawdziwe maksimum.
pub fn word_similarity(word: &str, text: &str, strict: bool, enough: Option<f64>) -> Result<f32> {
    if text.len() > 1 << 26 {
        return Err(sql_err("54000", "text is too long for word similarity"));
    }
    let wanted = set(word);
    let mut places = Vec::new();
    each(text, (false, false), |p| places.push(p));
    let known = sorted(places.iter().map(|p| p.trigram).collect());
    // numer trójki zamiast niej samej; każda jest w `known`
    let ids: Vec<usize> = places.iter().map(|p| known.partition_point(|k| *k < p.trigram)).collect();
    let is_wanted: Vec<bool> = known.iter().map(|k| wanted.binary_search(k).is_ok()).collect();
    // ostatnie miejsce trójki w oknie
    let mut seen: Vec<Option<usize>> = vec![None; known.len()];
    let mut start = strict.then_some(0);
    let (mut common, mut distinct) = (0, 0);
    let mut most = 0.0f32;
    for (end, &id) in ids.iter().enumerate() {
        interrupt::check()?;
        if start.is_none() && is_wanted[id] {
            start = Some(end);
        }
        let Some(from) = start else { continue };
        if seen[id].replace(end).is_none() {
            distinct += 1;
            common += usize::from(is_wanted[id]);
        }
        if !(if strict { places[end].last } else { is_wanted[id] }) {
            continue;
        }
        let mut best = (share(common, wanted.len(), distinct), from, common, distinct);
        for at in from..=end {
            if !strict || places[at].first {
                let now = share(common, wanted.len(), distinct);
                if now > best.0 {
                    best = (now, at, common, distinct);
                }
                if enough.is_some_and(|e| f64::from(best.0) >= e) {
                    return Ok(best.0);
                }
            }
            // okno bez tego miejsca
            if seen[ids[at]] == Some(at) {
                distinct -= 1;
                common -= usize::from(is_wanted[ids[at]]);
            }
        }
        most = most.max(best.0);
        for at in from..best.1 {
            if seen[ids[at]] == Some(at) {
                seen[ids[at]] = None;
            }
        }
        (start, common, distinct) = (Some(best.1), best.2, best.3);
    }
    Ok(most)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(list: &[Trigram]) -> Vec<String> {
        list.iter().map(|t| t.iter().collect()).collect()
    }

    #[test]
    fn words_become_trigrams() {
        assert_eq!(text(&set("Kot!")), ["  k", " ko", "kot", "ot "]);
        assert_eq!(text(&set("a b")), ["  a", "  b", " a ", " b "]);
        assert_eq!(text(&set("ŻÓŁĆ")), ["  ż", " żó", "ółć", "łć ", "żół"]);
        assert!(set(" -- ").is_empty() && set("").is_empty());
    }

    #[test]
    fn pieces_of_patterns() {
        assert_eq!(text(&required("abcd", (true, true))), ["abc", "bcd"]);
        assert_eq!(text(&required("ab cd", (true, true))), ["  c", " cd", "ab "]);
        assert_eq!(text(&required("abc", (false, true))), ["  a", " ab", "abc"]);
        assert!(required("ab", (true, true)).is_empty());
        assert_eq!(text(&required(" a ", (true, true))), ["  a", " a "]);
    }

    #[test]
    fn numbers_from_the_documentation() {
        assert_eq!(similarity("word", "two words"), 0.363_636_37);
        assert_eq!(word_similarity("word", "two words", false, None).unwrap(), 0.8);
        assert_eq!(word_similarity("word", "two words", true, None).unwrap(), 0.571_428_6);
        assert_eq!(word_similarity("", "two words", true, None).unwrap(), 0.0);
        assert_eq!(word_similarity("word", "", false, None).unwrap(), 0.0);
        assert_eq!(similarity("", ""), 0.0);
        assert_eq!(needed(10, 0.3), Some(3));
        assert_eq!((needed(0, 0.3), needed(5, 0.0), needed(4, 1.0)), (None, Some(0), Some(4)));
    }
}
