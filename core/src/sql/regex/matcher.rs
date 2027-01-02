//! Dopasowanie wzorca do tekstu (0.17.3, krok 31d).
//!
//! Zasady jak w PostgreSQL: najpierw wybierana jest **najwcześniejsza** pozycja, potem długość całego dopasowania (najdłuższa, a gdy
//! pierwszy kwantyfikator wzorca jest niezachłanny – najkrótsza), a dopiero potem ten odcinek jest dzielony między części wzorca:
//! od lewej, każdej tyle, ile woli ona sama.
//!
//! Zbiory pozycji zamiast próbowania po kolei: [`Run::walk`] mówi, dokąd można dojść ze zbioru pozycji, więc czas zależy od długości
//! tekstu, nie od liczby sposobów dopasowania (`(a*)*b` też jest szybkie). Cofać się trzeba tylko przy `\1`–`\9`.

use super::{ClassItem, Node, Regex, WordKind, byte_offsets, class_contains, err, is_word, same, same_text};
use crate::error::{Result, sql_err};
use crate::interrupt;

/// Przechwyty w znakach; pole 0 jest puste.
type Spans = Vec<Option<(usize, usize)>>;

pub struct Match {
    /// pozycje w bajtach
    pub start: usize,
    pub end: usize,
    pub caps: Spans,
}

impl Match {
    pub fn whole<'a>(&self, s: &'a str) -> &'a str {
        &s[self.start..self.end]
    }

    pub fn cap<'a>(&self, s: &'a str, n: usize) -> Option<&'a str> {
        self.caps.get(n).copied().flatten().map(|(a, b)| &s[a..b])
    }

    /// Przechwyty jako tekst: brak grup → całe dopasowanie; nieustawiona grupa → `None` (NULL).
    pub fn captures(&self, s: &str, ncap: usize) -> Vec<Option<String>> {
        if ncap == 0 {
            return vec![Some(self.whole(s).to_string())];
        }
        (1..=ncap).map(|n| self.cap(s, n).map(str::to_string)).collect()
    }
}

/// Ile razy wolno próbować innego podziału (tylko wzorce z `\1`–`\9`).
const MAX_TRIES: usize = 2_000_000;
/// Pierwszy odcinek, na którym szukany jest koniec dopasowania; potem cztery razy dłuższy i tak dalej.
const WINDOW: usize = 32;

/// Cechy części wzorca: są w niej kwantyfikatory zachłanne, niezachłanne, grupy albo odwołania do nich.
const LONG: u8 = 1;
const SHORT: u8 = 2;
const CAPTURES: u8 = 4;
const BACKREFS: u8 = 8;

fn traits(n: &Node) -> u8 {
    match n {
        Node::Concat(l) => l.iter().fold(0, |t, n| t | traits(n)),
        Node::Alt(l) => l.iter().fold(LONG, |t, n| t | traits(n)),
        Node::Repeat { node, greedy, .. } => traits(node) | greedy.map_or(0, |g| if g { LONG } else { SHORT }),
        Node::Group { n, node } => traits(node) | if n.is_some() { CAPTURES } else { 0 },
        Node::Backref(_) => BACKREFS,
        _ => 0,
    }
}

/// Czy część woli dopasowanie najkrótsze; decyduje jej pierwszy kwantyfikator, a alternatywa jest zawsze zachłanna.
fn is_short(n: &Node) -> bool {
    fn preference(n: &Node) -> Option<bool> {
        match n {
            Node::Concat(l) => l.iter().find_map(preference),
            Node::Alt(_) => Some(true),
            Node::Repeat { node, greedy, .. } => greedy.or_else(|| preference(node)),
            Node::Group { node, .. } => preference(node),
            _ => None,
        }
    }
    preference(n) == Some(false)
}

/// Czy wzorzec zaczyna się od `^` lub `\A`, więc może pasować tylko od początku tekstu.
fn begins_text(n: &Node) -> bool {
    match n {
        Node::Anchor { start, string_only } => *start && *string_only,
        Node::Concat(l) => l.first().is_some_and(begins_text),
        Node::Group { node, .. } => begins_text(node),
        _ => false,
    }
}

/// Sprawdza, czy odwołania wskazują grupy zamknięte wcześniej (jak w PostgreSQL).
pub(super) fn check_backrefs(node: &Node, closed: &mut Vec<usize>) -> Result<()> {
    match node {
        Node::Backref(n) if !closed.contains(n) => Err(err("invalid backreference number")),
        Node::Concat(parts) | Node::Alt(parts) => parts.iter().try_for_each(|p| check_backrefs(p, closed)),
        Node::Repeat { node, .. } | Node::Look { node, .. } => check_backrefs(node, closed),
        Node::Group { n, node } => {
            check_backrefs(node, closed)?;
            closed.extend(n);
            Ok(())
        }
        _ => Ok(()),
    }
}

fn group(node: &Node, wanted: usize) -> Option<&Node> {
    match node {
        Node::Group { n: Some(n), node } if *n == wanted => Some(node),
        Node::Concat(l) | Node::Alt(l) => l.iter().find_map(|n| group(n, wanted)),
        Node::Repeat { node, .. } | Node::Group { node, .. } => group(node, wanted),
        _ => None,
    }
}

/// Zapomina przechwyty zrobione w tej części.
fn forget(node: &Node, caps: &mut Spans) {
    match node {
        Node::Concat(l) | Node::Alt(l) => l.iter().for_each(|n| forget(n, caps)),
        Node::Repeat { node, .. } => forget(node, caps),
        Node::Group { n, node } => {
            if let Some(n) = n {
                caps[*n] = None;
            }
            forget(node, caps);
        }
        _ => {}
    }
}

impl Regex {
    pub fn is_match(&self, s: &str) -> Result<bool> {
        let chars: Vec<char> = s.chars().collect();
        let mut run = Run::new(self, &chars);
        if traits(&self.root) & BACKREFS != 0 {
            return Ok(run.next(0)?.is_some());
        }
        let end = chars.len();
        Ok(!run.walk(&self.root, (0..=end).collect(), end, false)?.is_empty())
    }

    /// Pierwsze dopasowanie.
    #[cfg(test)]
    pub fn find(&self, s: &str) -> Result<Option<Match>> {
        self.find_from(s, 0)
    }

    /// Dopasowanie od pozycji `start` (w znakach).
    pub fn find_from(&self, s: &str, start: usize) -> Result<Option<Match>> {
        Ok(self.matches(s, start, 1)?.pop())
    }

    /// Wszystkie dopasowania od `start` (w znakach); puste dopasowanie przesuwa o jeden znak.
    pub fn find_all_from(&self, s: &str, start: usize) -> Result<Vec<Match>> {
        self.matches(s, start, usize::MAX)
    }

    fn matches(&self, s: &str, start: usize, limit: usize) -> Result<Vec<Match>> {
        let chars: Vec<char> = s.chars().collect();
        let offs = byte_offsets(s);
        let mut run = Run::new(self, &chars);
        let mut out = Vec::new();
        let mut at = start;
        while at <= chars.len() && out.len() < limit {
            let Some((a, b, caps)) = run.next(at)? else { break };
            let caps = caps.into_iter().map(|c| c.map(|(x, y)| (offs[x], offs[y]))).collect();
            out.push(Match { start: offs[a], end: offs[b], caps });
            at = if a == b { b + 1 } else { b };
        }
        Ok(out)
    }
}

/// Jeden tekst sprawdzany jednym wzorcem.
struct Run<'a> {
    re: &'a Regex,
    s: &'a [char],
    /// Pozycje, od których może zaczynać się dopasowanie.
    starts: Option<Vec<usize>>,
    /// Ostatnie przejście doszło do granicy odcinka, więc dalej mogą być następne wyniki.
    clipped: bool,
    tries: usize,
    /// Przechodzimy przez grupę w imieniu odwołania (`\1`): liczą się same znaki, bo warunki (`^`, `\M`...) dotyczyły tamtego miejsca.
    copies: usize,
}

/// Zbiór pozycji, do których doszło powtarzanie.
#[derive(Default)]
struct Seen {
    first: usize,
    bits: Vec<u64>,
}

impl Seen {
    /// `false`, gdy pozycja już tu jest.
    fn add(&mut self, p: usize) -> bool {
        let (word, bit) = ((p - self.first) / 64, 1 << ((p - self.first) % 64));
        if word >= self.bits.len() {
            self.bits.resize(word + 1, 0);
        }
        let new = self.bits[word] & bit == 0;
        self.bits[word] |= bit;
        new
    }

    fn sorted(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for (i, word) in self.bits.iter().enumerate() {
            let mut w = *word;
            while w != 0 {
                out.push(self.first + i * 64 + w.trailing_zeros() as usize);
                w &= w - 1;
            }
        }
        out
    }
}

impl<'a> Run<'a> {
    fn new(re: &'a Regex, s: &'a [char]) -> Run<'a> {
        Run { re, s, starts: None, clipped: false, tries: 0, copies: 0 }
    }

    /// Te same pozycje liczone od drugiego końca tekstu.
    fn mirrored(&self, mut set: Vec<usize>) -> Vec<usize> {
        set.reverse();
        set.iter_mut().for_each(|p| *p = self.s.len() - *p);
        set
    }

    /// Pozycje (rosnąco), od których część `n` może dojść do którejś z `ends`, nie wcześniejsze niż `from`.
    fn walk_back(&mut self, n: &Node, ends: Vec<usize>, from: usize) -> Result<Vec<usize>> {
        let set = self.mirrored(ends);
        let out = self.walk(n, set, self.s.len() - from, true)?;
        Ok(self.mirrored(out))
    }

    /// Pozycje (rosnąco, bez powtórzeń), do których część `n` może dojść z pozycji `set`, nie dalsze niż `to`. Przy `back` idzie od końca
    /// tekstu do początku i wszystkie pozycje są liczone od końca. Odwołanie (`\1`) pasuje tu do wszystkiego, do czego pasuje jego grupa.
    fn walk(&mut self, n: &Node, mut set: Vec<usize>, to: usize, back: bool) -> Result<Vec<usize>> {
        if set.is_empty() {
            return Ok(set);
        }
        interrupt::check()?;
        let len = self.s.len();
        match n {
            Node::Empty => {}
            Node::Char(_) | Node::Any | Node::Class { .. } => self.step(n, &mut set, to, back),
            Node::Concat(parts) => {
                for i in 0..parts.len() {
                    let part = if back { &parts[parts.len() - 1 - i] } else { &parts[i] };
                    set = self.walk(part, set, to, back)?;
                }
            }
            Node::Alt(branches) => {
                let mut out = Vec::new();
                for b in branches {
                    out.extend(self.walk(b, set.clone(), to, back)?);
                }
                out.sort_unstable();
                out.dedup();
                set = out;
            }
            Node::Group { node, .. } => set = self.walk(node, set, to, back)?,
            Node::Backref(n) => {
                if let Some(node) = group(&self.re.root, *n) {
                    self.copies += 1;
                    let found = self.walk(node, set, to, back);
                    self.copies -= 1;
                    set = found?;
                }
            }
            Node::Anchor { .. } | Node::Word { .. } | Node::Look { .. } if self.copies > 0 => {}
            Node::Repeat { node, min, max, .. } => set = self.repeat(node, *min, *max, set, to, back)?,
            Node::Anchor { start, string_only } => set.retain(|p| {
                let p = if back { len - p } else { *p };
                if *start { p == 0 || (!string_only && self.s[p - 1] == '\n') } else { p == len || (!string_only && self.s[p] == '\n') }
            }),
            Node::Word { kind, neg } => set.retain(|p| {
                let p = if back { len - p } else { *p };
                let (before, after) = (p > 0 && is_word(self.s[p - 1]), p < len && is_word(self.s[p]));
                let boundary = match kind {
                    WordKind::Start => !before && after,
                    WordKind::End => before && !after,
                    WordKind::Both => before != after,
                };
                boundary != *neg
            }),
            Node::Look { neg, behind, node } => {
                let real = if back { self.mirrored(set) } else { set };
                let clipped = self.clipped;
                let good = if real.len() > 8 {
                    // dużo pozycji: jedno przejście przez cały tekst w drugą stronę mówi o wszystkich naraz
                    let all: Vec<usize> = (0..=len).collect();
                    if *behind { self.walk(node, all, len, false)? } else { self.walk_back(node, all, 0)? }
                } else {
                    let mut good = Vec::new();
                    for &p in &real {
                        let found = if *behind { self.walk_back(node, vec![p], 0)? } else { self.walk(node, vec![p], len, false)? };
                        if !found.is_empty() {
                            good.push(p);
                        }
                    }
                    good
                };
                self.clipped = clipped;
                let left = real.into_iter().filter(|p| good.binary_search(p).is_ok() != *neg).collect();
                set = if back { self.mirrored(left) } else { left };
            }
        }
        Ok(set)
    }

    /// Czy znak za pozycją `p` pasuje do jednoznakowej części wzorca.
    #[inline]
    fn fits(&mut self, n: &Node, p: usize, to: usize, back: bool) -> bool {
        if p >= to {
            self.clipped |= p < self.s.len();
            return false;
        }
        let c = if back { self.s[self.s.len() - 1 - p] } else { self.s[p] };
        let flags = self.re.flags;
        match n {
            Node::Char(x) => same(*x, c, flags.icase),
            Node::Any => c != '\n' || flags.dot_matches_newline(),
            Node::Class { neg, items } => class_contains(items as &[ClassItem], *neg, c, flags) && (c != '\n' || flags.dot_matches_newline() || !*neg),
            _ => false,
        }
    }

    fn step(&mut self, n: &Node, set: &mut Vec<usize>, to: usize, back: bool) {
        set.retain_mut(|p| {
            let ok = self.fits(n, *p, to, back);
            *p += 1;
            ok
        });
    }

    fn repeat(&mut self, n: &Node, min: u32, max: Option<u32>, mut set: Vec<usize>, to: usize, back: bool) -> Result<Vec<usize>> {
        let extra = max.map(|m| (m - min) as usize);
        if matches!(n, Node::Char(_) | Node::Any | Node::Class { .. }) {
            for _ in 0..min {
                self.step(n, &mut set, to, back);
            }
            return Ok(if extra == Some(0) { set } else { self.spread(n, &set, extra, to, back) });
        }
        for _ in 0..min {
            let next = self.walk(n, set.clone(), to, back)?;
            if next == set {
                break;
            }
            set = next;
        }
        let Some(&first) = set.first() else { return Ok(set) };
        let mut seen = Seen { first, bits: Vec::new() };
        set.iter().for_each(|p| {
            seen.add(*p);
        });
        let mut rounds = 0;
        while !set.is_empty() && extra.is_none_or(|e| rounds < e) {
            set = self.walk(n, set, to, back)?;
            set.retain(|p| seen.add(*p));
            rounds += 1;
        }
        Ok(seen.sorted())
    }

    /// Powtarzanie jednego znaku od 0 do `extra` razy.
    fn spread(&mut self, n: &Node, set: &[usize], extra: Option<usize>, to: usize, back: bool) -> Vec<usize> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < set.len() {
            let mut p = set[i];
            let mut near = p; // ostatni początek, z którego tu doszliśmy
            loop {
                if set.get(i) == Some(&p) {
                    near = p;
                    i += 1;
                }
                if extra.is_some_and(|e| p - near > e) {
                    break;
                }
                out.push(p);
                if !self.fits(n, p, to, back) {
                    break;
                }
                p += 1;
            }
        }
        out
    }

    /// Pierwsze dopasowanie zaczynające się nie wcześniej niż w `at`.
    fn next(&mut self, at: usize) -> Result<Option<(usize, usize, Spans)>> {
        let root = &self.re.root;
        let end = self.s.len();
        let starts = match self.starts.take() {
            Some(s) => s,
            None if begins_text(root) => vec![0],
            None => self.walk_back(root, (0..=end).collect(), 0)?,
        };
        let found = self.first_of(&starts[starts.partition_point(|p| *p < at)..]);
        self.starts = Some(starts);
        found
    }

    fn first_of(&mut self, starts: &[usize]) -> Result<Option<(usize, usize, Spans)>> {
        let root = &self.re.root;
        let (kinds, short) = (traits(root), is_short(root));
        for &a in starts {
            let mut caps = vec![None; self.re.ncap + 1];
            if kinds & BACKREFS == 0 {
                let Some(b) = self.end_of(root, a, short)? else { continue };
                self.divide(root, a, b, &mut caps)?;
                return Ok(Some((a, b, caps)));
            }
            let mut ends = self.walk(root, vec![a], self.s.len(), false)?;
            if !short {
                ends.reverse();
            }
            for b in ends {
                forget(root, &mut caps);
                if self.divide(root, a, b, &mut caps)? {
                    return Ok(Some((a, b, caps)));
                }
            }
        }
        Ok(None)
    }

    /// Koniec całego dopasowania zaczętego w `a`.
    fn end_of(&mut self, n: &Node, a: usize, short: bool) -> Result<Option<usize>> {
        let mut window = WINDOW;
        loop {
            let to = self.s.len().min(a.saturating_add(window));
            self.clipped = false;
            let ends = self.walk(n, vec![a], to, false)?;
            let found = if short { ends.first() } else { ends.last() };
            if !self.clipped || (short && found.is_some()) {
                return Ok(found.copied());
            }
            window = window.saturating_mul(4);
        }
    }

    /// Dzieli odcinek `a..b`, do którego pasuje `n`, między jej części i zapisuje przechwyty. `false` = nie zgadza się któreś odwołanie.
    fn divide(&mut self, n: &Node, a: usize, b: usize, caps: &mut Spans) -> Result<bool> {
        if traits(n) & (CAPTURES | BACKREFS) == 0 {
            return Ok(true);
        }
        match n {
            Node::Group { n, node } => {
                let ok = self.divide(node, a, b, caps)?;
                if let Some(n) = n
                    && ok
                {
                    caps[*n] = Some((a, b));
                }
                Ok(ok)
            }
            Node::Backref(n) => {
                let Some((x, y)) = caps[*n] else { return Ok(false) };
                let icase = self.re.flags.icase;
                Ok(y - x == b - a && self.s[x..y].iter().zip(&self.s[a..b]).all(|(p, q)| same_text(*p, *q, icase)))
            }
            Node::Alt(branches) => {
                for branch in branches {
                    if self.walk(branch, vec![a], b, false)?.last() == Some(&b) {
                        forget(n, caps);
                        if self.divide(branch, a, b, caps)? {
                            return Ok(true);
                        }
                    }
                }
                Ok(false)
            }
            Node::Concat(parts) => self.divide_parts(parts, a, b, caps),
            Node::Repeat { node, min, max, .. } => self.divide_repeat(n, node, *min as usize, max.map(|m| m as usize), (a, b), caps),
            _ => Ok(true),
        }
    }

    fn attempt(&mut self) -> Result<()> {
        interrupt::check()?;
        self.tries += 1;
        if self.tries > MAX_TRIES {
            return Err(sql_err("54000", "regular expression too complex"));
        }
        Ok(())
    }

    /// Części stojące po sobie. Sąsiednie części bez grup i o tej samej chęci dzielą odcinek jako całość, jak w PostgreSQL.
    fn divide_parts(&mut self, parts: &[Node], a: usize, b: usize, caps: &mut Spans) -> Result<bool> {
        const BOTH: u8 = LONG | SHORT;
        let mut units: Vec<(&[Node], bool)> = Vec::new();
        let (mut from, mut kinds) = (0, 0);
        for i in 0..=parts.len() {
            let t = parts.get(i).map_or(CAPTURES, traits);
            if t & (CAPTURES | BACKREFS) == 0 && (kinds | t) & BOTH != BOTH {
                kinds |= t;
                continue;
            }
            if from < i {
                units.push((&parts[from..i], kinds & SHORT != 0));
            }
            if let Some(part) = parts.get(i) {
                units.push((&parts[i..=i], is_short(part)));
            }
            (from, kinds) = (i + 1, 0);
        }
        // skąd reszta części dochodzi do końca odcinka
        let mut reach = vec![vec![b]; units.len()];
        for i in (1..units.len()).rev() {
            let mut set = reach[i].clone();
            for part in units[i].0.iter().rev() {
                set = self.walk_back(part, set, a)?;
            }
            reach[i - 1] = set;
        }
        if !units.iter().any(|u| u.0.iter().any(|n| traits(n) & BACKREFS != 0)) {
            let mut from = a;
            for (i, unit) in units.iter().enumerate() {
                let Some(e) = self.choices(*unit, from, b, &reach[i])?.pop() else { return Ok(false) };
                if unit.0.len() == 1 {
                    self.divide(&unit.0[0], from, e, caps)?;
                }
                from = e;
            }
            return Ok(true);
        }
        let mut at = vec![a];
        let mut lists = vec![self.choices(units[0], a, b, &reach[0])?];
        while let Some(list) = lists.last_mut() {
            let i = at.len() - 1;
            let Some(e) = list.pop() else {
                lists.pop();
                at.pop();
                continue;
            };
            self.attempt()?;
            units[i..].iter().for_each(|u| u.0.iter().for_each(|n| forget(n, caps)));
            if units[i].0.len() == 1 && !self.divide(&units[i].0[0], at[i], e, caps)? {
                continue;
            }
            if i + 1 == units.len() {
                return Ok(true);
            }
            at.push(e);
            lists.push(self.choices(units[i + 1], e, b, &reach[i + 1])?);
        }
        Ok(false)
    }

    /// Końce kolejnej części, najlepszy na końcu listy.
    fn choices(&mut self, (parts, short): (&[Node], bool), a: usize, b: usize, good: &[usize]) -> Result<Vec<usize>> {
        if *good == [b] && a <= b && parts.len() == 1 && matches!(parts[0], Node::Group { .. }) {
            return Ok(vec![b]); // ostatnia część dochodzi do końca, bo zmieściły się poprzednie
        }
        let mut set = vec![a];
        for part in parts {
            set = self.walk(part, set, b, false)?;
        }
        set.retain(|p| good.binary_search(p).is_ok());
        if short {
            set.reverse();
        }
        Ok(set)
    }

    /// Powtórzenia: każde kolejne bierze tyle, ile każe kwantyfikator, a w przechwytach zostaje ostatnie.
    fn divide_repeat(&mut self, whole: &Node, n: &Node, min: usize, max: Option<usize>, (a, b): (usize, usize), caps: &mut Spans) -> Result<bool> {
        if a == b {
            // puste powtórzenie liczy się, gdy część może być pusta
            let fits = self.walk(n, vec![a], a, false)?.contains(&a);
            return if fits && max != Some(0) { Ok(self.divide(n, a, b, caps)? || min == 0) } else { Ok(min == 0) };
        }
        // jak w PostgreSQL: `x{m,n}` bez odwołań to `x{m-1,n-1}` (bierze tyle, ile woli) i za nim jedno `x`, z którego są przechwyty
        if min > 0 && traits(n) & BACKREFS == 0 {
            let set = self.mirrored(vec![b]);
            let last = self.walk(n, set, self.s.len() - a, true)?;
            let last = self.mirrored(last);
            let before = self.repeat(n, min as u32 - 1, max.map(|m| m as u32 - 1), vec![a], b, false)?;
            let mut middles = before.into_iter().filter(|p| last.binary_search(p).is_ok());
            let middle = if is_short(whole) { middles.next() } else { middles.next_back() };
            return match middle {
                Some(m) => self.divide(n, m, b, caps),
                None => Ok(false),
            };
        }
        // puste powtórzenia liczą się tylko wtedy, gdy bez nich byłoby ich za mało
        let least = min.max(1);
        let most = max.unwrap_or(usize::MAX).min(b - a).max(least);
        // o długości pojedynczego powtórzenia decyduje to, co jest powtarzane, nie kwantyfikator na zewnątrz
        let short = is_short(n);
        let good = {
            let set = self.mirrored(vec![b]);
            let out = self.repeat(n, 0, None, set, self.s.len() - a, true)?;
            self.mirrored(out)
        };
        // bez odwołań i górnej granicy pierwszy wybór jest zawsze dobry
        let sure = max.is_none() && traits(n) & BACKREFS == 0;
        let mut at = vec![a];
        let mut lists: Vec<Vec<usize>> = Vec::new();
        loop {
            let k = at.len(); // numer powtórzenia, od 1
            let from = at[k - 1];
            if lists.len() < k {
                let mut list = self.walk(n, vec![from], b, false)?;
                list.retain(|&e| {
                    good.binary_search(&e).is_ok()
                        && if e == b { k >= least } else { k < most && (e > from || (k < least && least - k >= b - e)) }
                });
                if short {
                    list.reverse();
                }
                if sure && k >= least {
                    list.drain(..list.len().saturating_sub(1));
                }
                lists.push(list);
            }
            let Some(e) = lists[k - 1].pop() else {
                lists.pop();
                at.pop();
                if at.is_empty() {
                    return Ok(false);
                }
                continue;
            };
            self.attempt()?;
            if e != b {
                at.push(e);
                continue;
            }
            let mut ok = true;
            for i in 0..k {
                forget(n, caps);
                ok = self.divide(n, at[i], at.get(i + 1).copied().unwrap_or(b), caps)?;
                if !ok {
                    break;
                }
            }
            if ok {
                return Ok(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// Losowy wzorzec nad literami `a` i `b`.
    fn pattern(r: &mut Rng, depth: u32, groups: &mut usize, out: &mut String) {
        for i in 0..1 + r.below(3) {
            if i > 0 && r.below(5) == 0 {
                out.push('|');
            }
            match r.below(if depth == 0 { 6 } else { 11 }) {
                0 | 1 => out.push('a'),
                2 | 3 => out.push('b'),
                4 => out.push('.'),
                5 if *groups > 0 && depth == 3 && !out.contains("?=") => out.push_str("\\1"),
                5 => out.push_str("[ab]"),
                6 => {
                    out.push_str(["(?=", "(?!", "(?<=", "(?<!"][r.below(4) as usize]);
                    out.push_str(["a)", "b.)", "a*b)", "^a)"][r.below(4) as usize]);
                    continue;
                }
                7 => {
                    out.push_str(["^", "$", "\\y"][r.below(3) as usize]);
                    continue;
                }
                n => {
                    out.push_str(if n == 8 { "(?:" } else { "(" });
                    pattern(r, depth - 1, groups, out);
                    out.push(')');
                    *groups += usize::from(n != 8);
                }
            }
            if r.below(2) == 0 {
                out.push_str(["*", "+", "?", "*?", "+?", "??", "{2}", "{1,2}", "{0,2}?", "{2,}"][r.below(10) as usize]);
            }
        }
    }

    /// Wszystkie końce `n` od `p`, liczone wprost z definicji (bez odwołań).
    fn ends(run: &mut Run, n: &Node, p: usize) -> Vec<usize> {
        let mut out = match n {
            Node::Concat(l) => l.iter().fold(vec![p], |set, n| set.into_iter().flat_map(|p| ends(run, n, p)).collect()),
            Node::Alt(l) => l.iter().flat_map(|n| ends(run, n, p)).collect(),
            Node::Group { node, .. } => ends(run, node, p),
            Node::Repeat { node, min, max, .. } => {
                let (mut set, mut all) = (vec![p], Vec::new());
                for i in 0..=max.unwrap_or(min + run.s.len() as u32 + 1) {
                    if i >= *min {
                        all.extend(&set);
                    }
                    set = set.into_iter().flat_map(|p| ends(run, node, p)).collect();
                    set.sort_unstable();
                    set.dedup();
                }
                all
            }
            Node::Look { neg, behind, node } => {
                let found = if *behind { (0..=p).any(|q| ends(run, node, q).contains(&p)) } else { !ends(run, node, p).is_empty() };
                if found != *neg { vec![p] } else { Vec::new() }
            }
            n => run.walk(n, vec![p], run.s.len(), false).unwrap(),
        };
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Losowe wzorce: miejsce i długość dopasowania zgodne z definicją, a każdy przechwyt pasuje do swojej grupy.
    #[test]
    fn random_patterns_match_the_definition() {
        let rounds = std::env::var("JADEITE_REGEX_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000);
        let seed = std::env::var("JADEITE_REGEX_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(3101);
        let mut r = Rng(seed);
        let (mut matched, mut referring) = (0, 0);
        for _ in 0..rounds {
            let mut text = String::new();
            pattern(&mut r, 3, &mut 0, &mut text);
            let Ok(re) = super::super::compile(&text, false) else { continue };
            let s: String = (0..r.below(8)).map(|_| if r.below(2) == 0 { 'a' } else { 'b' }).collect();
            let chars: Vec<char> = s.chars().collect();
            let mut run = Run::new(&re, &chars);
            let found = re.find_from(&s, 0).unwrap();
            assert_eq!(found.is_some(), re.is_match(&s).unwrap(), "{text} {s}");
            if traits(&re.root) & BACKREFS != 0 {
                referring += usize::from(found.is_some());
            } else {
                let wanted = (0..=s.len()).find_map(|a| {
                    let e = ends(&mut run, &re.root, a);
                    if is_short(&re.root) { e.first() } else { e.last() }.map(|b| (a, *b))
                });
                assert_eq!(found.as_ref().map(|m| (m.start, m.end)), wanted, "{text} {s}");
            }
            let Some(m) = found else { continue };
            matched += 1;
            for (n, c) in m.caps.iter().enumerate() {
                if let Some((a, b)) = c {
                    let node = group(&re.root, n).unwrap();
                    assert!(m.start <= *a && a <= b && *b <= m.end, "{text} {s}");
                    assert!(run.walk(node, vec![*a], *b, false).unwrap().contains(b), "{text} {s}: {n}");
                }
            }
        }
        assert!(matched > rounds / 4 && referring > 0, "{matched} {referring}");
    }

    /// Wzorce, przy których próbowanie po kolei trwałoby wieki.
    #[test]
    fn hard_patterns_are_quick() {
        let s = "a".repeat(3000);
        for (p, hit) in [("(a*)*b", false), ("(a|aa)+$", true), ("(.*)(.*)(.*)(.*)x", false), ("^((a+)+)+$", true), ("(?:a?){50}a{50}", true)] {
            assert_eq!(super::super::compile(p, false).unwrap().find_from(&s, 0).unwrap().is_some(), hit, "{p}");
        }
    }
}
