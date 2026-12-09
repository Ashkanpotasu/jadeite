//! Dopasowanie `tsvector @@ tsquery` i ranking (`ts_rank`, `ts_rank_cd`) – zachowanie jak w PostgreSQL.
//!
//! Dopasowanie ma trzy wyniki (jak w PostgreSQL): tak, nie i „może” – gdy słowo jest w dokumencie, ale bez pozycji
//! (`strip`), więc nie da się sprawdzić frazy ani wagi. Na koniec „może” liczy się jako dopasowanie, poza frazą, która
//! bez pozycji nie pasuje nigdy. We frazie (`a <-> b`) każda część daje listę pozycji, na których się kończy,
//! i swoją szerokość; NOT we frazie oznacza „wszystkie pozycje poza tymi”.
//!
//! Wzory rankingu i ich arytmetyka (co liczone jako `real`, a co jako `double precision`) są takie jak w PostgreSQL,
//! żeby wyniki zgadzały się co do ostatniej cyfry.

use super::tsearch::{Lexeme, MAX_POS, Node, Operand, Position, TsQuery, TsVector};

/// Domyślne wagi D, C, B, A.
pub(crate) const WEIGHTS: [f32; 4] = [0.1, 0.2, 0.4, 1.0];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ans {
    No,
    Yes,
    Maybe,
}

/// Pozycje, na których kończy się dopasowanie części frazy; `negate` = wszystkie pozycje poza tymi.
#[derive(Debug)]
struct Hits {
    pos: Vec<u32>,
    negate: bool,
    width: u32,
}

enum Phr {
    No,
    Yes(Hits),
    Maybe,
}

/// Słowo zapytania w źródle: czy jest (z wagami) i na jakich pozycjach (`None` = bez informacji o pozycjach).
struct Hit {
    exists: Ans,
    positions: Option<Vec<u32>>,
}

/// Leksemy pasujące do słowa zapytania (z `:*` – wszystkie zaczynające się od niego; są obok siebie, bo kolejność
/// leksemów to kolejność bajtów).
pub(crate) fn entries<'a>(v: &'a TsVector, o: &Operand) -> &'a [Lexeme] {
    &v.lexemes()[entry_range(v, o)]
}

fn entry_range(v: &TsVector, o: &Operand) -> std::ops::Range<usize> {
    let all = v.lexemes();
    let start = all.partition_point(|l| *l.word < *o.word);
    let end = if o.prefix {
        start + all[start..].partition_point(|l| l.word.starts_with(&*o.word))
    } else {
        start + usize::from(all.get(start).is_some_and(|l| l.word == o.word))
    };
    start..end
}

fn weight_ok(o: &Operand, p: Position) -> bool {
    o.weights == 0 || o.weights & (1 << p.weight()) != 0
}

/// Słowo w dokumencie.
fn vector_hit(v: &TsVector, o: &Operand) -> Hit {
    let found = entries(v, o);
    if found.is_empty() {
        return Hit { exists: Ans::No, positions: Some(Vec::new()) };
    }
    let mut pos = Vec::new();
    let mut unknown = false;
    for l in found {
        if l.positions.is_empty() {
            unknown = true;
        }
        pos.extend(l.positions.iter().filter(|p| weight_ok(o, **p)).map(|p| u32::from(p.pos())));
    }
    if unknown {
        // bez pozycji nie wiadomo, jaką wagę ma słowo
        let exists = if o.weights == 0 || !pos.is_empty() { Ans::Yes } else { Ans::Maybe };
        return Hit { exists, positions: None };
    }
    pos.sort_unstable();
    pos.dedup();
    Hit { exists: if pos.is_empty() { Ans::No } else { Ans::Yes }, positions: Some(pos) }
}

/// `tsvector @@ tsquery`; puste zapytanie nie pasuje do niczego.
pub(crate) fn matches(v: &TsVector, q: &TsQuery) -> bool {
    match q.root() {
        None => false,
        Some(n) => exec(n, &|o| vector_hit(v, o)) != Ans::No,
    }
}

/// Zapytanie na innym źródle słów (fragment dokumentu w `ts_headline`): pozycje słowa, pusta lista = brak.
pub(crate) fn matches_with(root: &Node, src: &dyn Fn(&Operand) -> Vec<u32>) -> bool {
    exec(root, &|o| {
        let pos = src(o);
        Hit { exists: if pos.is_empty() { Ans::No } else { Ans::Yes }, positions: Some(pos) }
    }) != Ans::No
}

fn exec(n: &Node, src: &dyn Fn(&Operand) -> Hit) -> Ans {
    match n {
        Node::Word(o) => src(o).exists,
        Node::Not(c) => match exec(c, src) {
            Ans::Yes => Ans::No,
            Ans::No => Ans::Yes,
            Ans::Maybe => Ans::Maybe,
        },
        Node::And(cs) => {
            let mut out = Ans::Yes;
            for c in cs {
                match exec(c, src) {
                    Ans::No => return Ans::No,
                    Ans::Maybe => out = Ans::Maybe,
                    Ans::Yes => {}
                }
            }
            out
        }
        Node::Or(cs) => {
            let mut out = Ans::No;
            for c in cs {
                match exec(c, src) {
                    Ans::Yes => return Ans::Yes,
                    Ans::Maybe => out = Ans::Maybe,
                    Ans::No => {}
                }
            }
            out
        }
        // fraza bez pozycji („może”) nie pasuje
        Node::Phrase(..) => match phrase(n, src) {
            Phr::Yes(_) => Ans::Yes,
            Phr::No | Phr::Maybe => Ans::No,
        },
    }
}

#[derive(Clone, Copy)]
enum Kind {
    And,
    Or,
    Phrase(u32),
}

fn phrase(n: &Node, src: &dyn Fn(&Operand) -> Hit) -> Phr {
    match n {
        Node::Word(o) => {
            let hit = src(o);
            match (hit.exists, hit.positions) {
                (Ans::No, _) => Phr::No,
                (_, None) => Phr::Maybe,
                (_, Some(pos)) if pos.is_empty() => Phr::No,
                (_, Some(pos)) => Phr::Yes(Hits { pos, negate: false, width: 0 }),
            }
        }
        Node::Not(c) => match phrase(c, src) {
            Phr::No => Phr::Yes(Hits { pos: Vec::new(), negate: true, width: 0 }),
            Phr::Yes(h) if !h.pos.is_empty() => Phr::Yes(Hits { negate: !h.negate, ..h }),
            Phr::Yes(_) => Phr::No,
            Phr::Maybe => Phr::Maybe,
        },
        Node::And(cs) => fold(cs, |_| Kind::And, src),
        Node::Or(cs) => fold(cs, |_| Kind::Or, src),
        Node::Phrase(cs, ds) => fold(cs, |i| Kind::Phrase(u32::from(ds[i - 1])), src),
    }
}

fn fold(cs: &[Node], kind: impl Fn(usize) -> Kind, src: &dyn Fn(&Operand) -> Hit) -> Phr {
    let mut acc = phrase(&cs[0], src);
    for (i, c) in cs.iter().enumerate().skip(1) {
        acc = combine(kind(i), acc, phrase(c, src));
    }
    acc
}

const BOTH: u8 = 1;
const L_ONLY: u8 = 2;
const R_ONLY: u8 = 4;

/// Złączenie dwóch list pozycji przesuniętych o `lo` i `ro`: pozycje obu (`BOTH`), tylko lewej, tylko prawej.
fn output(l: &Hits, r: &Hits, emit: u8, lo: u32, ro: u32) -> Vec<u32> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < l.pos.len() && j < r.pos.len() {
        let (a, b) = (l.pos[i] + lo, r.pos[j] + ro);
        if a < b {
            if emit & L_ONLY != 0 {
                out.push(a);
            }
            i += 1;
        } else if a > b {
            if emit & R_ONLY != 0 {
                out.push(b);
            }
            j += 1;
        } else {
            if emit & BOTH != 0 {
                out.push(a);
            }
            i += 1;
            j += 1;
        }
    }
    if emit & L_ONLY != 0 {
        out.extend(l.pos[i..].iter().map(|p| p + lo));
    }
    if emit & R_ONLY != 0 {
        out.extend(r.pos[j..].iter().map(|p| p + ro));
    }
    out
}

fn combine(kind: Kind, l: Phr, r: Phr) -> Phr {
    let (l, r) = match (kind, l, r) {
        (Kind::Or, Phr::No, Phr::No) => return Phr::No,
        (Kind::And | Kind::Phrase(_), Phr::No, _) | (Kind::And | Kind::Phrase(_), _, Phr::No) => return Phr::No,
        (_, Phr::Maybe, _) | (_, _, Phr::Maybe) => return Phr::Maybe,
        // OR z niedopasowaną stroną: pusta lista o szerokości drugiej strony
        (Kind::Or, Phr::No, Phr::Yes(r)) => (Hits { pos: Vec::new(), negate: false, width: r.width }, r),
        (Kind::Or, Phr::Yes(l), Phr::No) => {
            let w = l.width;
            (l, Hits { pos: Vec::new(), negate: false, width: w })
        }
        (_, Phr::Yes(l), Phr::Yes(r)) => (l, r),
    };
    let yes = |pos: Vec<u32>, width| if pos.is_empty() { Phr::No } else { Phr::Yes(Hits { pos, negate: false, width }) };
    let neg = |pos, width| Phr::Yes(Hits { pos, negate: true, width });
    match kind {
        Kind::Phrase(d) => {
            // prawa strona zaczyna się `d` pozycji za końcem lewej
            let (lo, width) = (d + r.width, d + l.width + r.width);
            match (l.negate, r.negate) {
                (true, true) => neg(output(&l, &r, BOTH | L_ONLY | R_ONLY, lo, 0), width),
                (true, false) => yes(output(&l, &r, R_ONLY, lo, 0), width),
                (false, true) => yes(output(&l, &r, L_ONLY, lo, 0), width),
                (false, false) => yes(output(&l, &r, BOTH, lo, 0), width),
            }
        }
        Kind::And | Kind::Or => {
            let width = l.width.max(r.width);
            let (lo, ro) = (width - l.width, width - r.width);
            let and = matches!(kind, Kind::And);
            match (l.negate, r.negate, and) {
                (true, true, true) => neg(output(&l, &r, BOTH | L_ONLY | R_ONLY, lo, ro), width),
                (true, false, true) => yes(output(&l, &r, R_ONLY, lo, ro), width),
                (false, true, true) => yes(output(&l, &r, L_ONLY, lo, ro), width),
                (false, false, true) => yes(output(&l, &r, BOTH, lo, ro), width),
                (true, true, false) => neg(output(&l, &r, BOTH, lo, ro), width),
                (true, false, false) => neg(output(&l, &r, L_ONLY, lo, ro), width),
                (false, true, false) => neg(output(&l, &r, R_ONLY, lo, ro), width),
                (false, false, false) => yes(output(&l, &r, BOTH | L_ONLY | R_ONLY, lo, ro), width),
            }
        }
    }
}

/// Słowa zapytania (także pod NOT), posortowane po bajtach, bez powtórzeń (jak `SortAndUniqItems`).
fn query_words(q: &TsQuery) -> Vec<&Operand> {
    fn walk<'a>(n: &'a Node, out: &mut Vec<&'a Operand>) {
        match n {
            Node::Word(o) => out.push(o),
            Node::Not(c) => walk(c, out),
            Node::And(cs) | Node::Or(cs) | Node::Phrase(cs, _) => cs.iter().for_each(|c| walk(c, out)),
        }
    }
    let mut out = Vec::new();
    if let Some(n) = q.root() {
        walk(n, &mut out);
    }
    out.sort_by(|a, b| a.word.cmp(&b.word));
    out.dedup_by(|a, b| a.word == b.word);
    out
}

/// Liczba pozycji w dokumencie (słowo bez pozycji liczy się raz).
fn positions_count(v: &TsVector) -> usize {
    v.lexemes().iter().map(|l| l.positions.len().max(1)).sum()
}

fn wpos(w: &[f32; 4], p: Position) -> f32 {
    w[usize::from(p.weight())]
}

/// Pozycje słowa do rankingu; słowo bez pozycji udaje jedną pozycję `null_pos` o wadze D.
fn rank_positions(l: &Lexeme, null_pos: u16) -> (Vec<Position>, bool) {
    if l.positions.is_empty() {
        (vec![Position::new(null_pos, 0)], true)
    } else {
        (l.positions.to_vec(), false)
    }
}

fn rank_or(w: &[f32; 4], v: &TsVector, q: &TsQuery) -> f32 {
    let words = query_words(q);
    let mut res: f32 = 0.0;
    for o in &words {
        for l in entries(v, o) {
            let (post, _) = rank_positions(l, 0);
            let (mut resj, mut wjm, mut jm): (f32, f32, i32) = (0.0, -1.0, 0);
            for (j, p) in post.iter().enumerate() {
                let j = j as i32;
                resj += wpos(w, *p) / ((j + 1) * (j + 1)) as f32;
                if wpos(w, *p) > wjm {
                    wjm = wpos(w, *p);
                    jm = j;
                }
            }
            // granica sumy 1/i² to π²/6
            let part = wjm + resj - wjm / ((jm + 1) * (jm + 1)) as f32;
            res = (f64::from(res) + f64::from(part) / 1.644_934_066_85) as f32;
        }
    }
    if !words.is_empty() {
        res /= words.len() as f32;
    }
    res
}

fn word_distance(d: i32) -> f32 {
    if d > 100 {
        return 1e-30;
    }
    (1.0 / (1.005 + 0.05 * (f64::from(d as f32) / 1.5 - 2.0).exp())) as f32
}

fn rank_and(w: &[f32; 4], v: &TsVector, q: &TsQuery) -> f32 {
    let words = query_words(q);
    if words.len() < 2 {
        return rank_or(w, v, q);
    }
    let mut pos: Vec<Option<(Vec<Position>, bool)>> = vec![None; words.len()];
    let mut res: f32 = -1.0;
    for i in 0..words.len() {
        for l in entries(v, words[i]) {
            pos[i] = Some(rank_positions(l, MAX_POS));
            let (post, null_i) = pos[i].as_ref().map(|p| (p.0.as_slice(), p.1)).unwrap_or_default();
            for (ct, null_k) in pos[..i].iter().flatten() {
                for a in post {
                    for b in ct {
                        let mut dist = (i32::from(a.pos()) - i32::from(b.pos())).abs();
                        if dist != 0 || null_i || *null_k {
                            if dist == 0 {
                                dist = i32::from(MAX_POS) + 1;
                            }
                            let curw = f64::from(wpos(w, *a) * wpos(w, *b) * word_distance(dist)).sqrt() as f32;
                            res = if res < 0.0 {
                                curw
                            } else {
                                (1.0 - (1.0 - f64::from(res)) * (1.0 - f64::from(curw))) as f32
                            };
                        }
                    }
                }
            }
        }
    }
    res
}

/// `ts_rank(wagi, dokument, zapytanie, normalizacja)`.
pub(crate) fn rank(w: &[f32; 4], v: &TsVector, q: &TsQuery, method: i32) -> f32 {
    let Some(root) = q.root() else { return 0.0 };
    if v.lexemes().is_empty() {
        return 0.0;
    }
    let mut res = match root {
        Node::And(_) | Node::Phrase(..) => rank_and(w, v, q),
        _ => rank_or(w, v, q),
    };
    if res < 0.0 {
        res = 1e-20;
    }
    let size = v.lexemes().len();
    if method & 1 != 0 {
        res = (f64::from(res) / (((positions_count(v) + 1) as f64).ln() / 2f64.ln())) as f32;
    }
    if method & 2 != 0 {
        let len = positions_count(v);
        if len > 0 {
            res /= len as f32;
        }
    }
    if method & 8 != 0 {
        res /= size as f32;
    }
    if method & 16 != 0 {
        res = (f64::from(res) / (((size + 1) as f64).ln() / 2f64.ln())) as f32;
    }
    if method & 32 != 0 {
        res /= res + 1.0;
    }
    res
}

/// Pozycja dokumentu w `ts_rank_cd`: słowa zapytania, które na niej są.
struct DocPos<'q> {
    pos: u16,
    weight: u8,
    words: Vec<&'q Operand>,
}

/// Stan szukania pokrycia: słowa już widziane i ich pozycje.
struct Seen<'q>(Vec<(&'q Operand, Vec<u32>)>);

impl<'q> Seen<'q> {
    fn fill(&mut self, d: &DocPos<'q>) {
        for o in &d.words {
            let p = u32::from(d.pos);
            match self.0.iter_mut().find(|e| e.0 == *o) {
                Some(e) => {
                    if !e.1.contains(&p) {
                        e.1.push(p);
                    }
                }
                None => self.0.push((o, vec![p])),
            }
        }
    }

    fn satisfies(&self, root: &Node) -> bool {
        exec(root, &|o| match self.0.iter().find(|e| e.0 == o) {
            Some(e) => {
                let mut pos = e.1.clone();
                pos.sort_unstable();
                Hit { exists: Ans::Yes, positions: Some(pos) }
            }
            None => Hit { exists: Ans::No, positions: Some(Vec::new()) },
        }) != Ans::No
    }
}

/// `ts_rank_cd`: suma po kolejnych najkrótszych fragmentach („pokryciach”) spełniających zapytanie.
pub(crate) fn rank_cd(w: &[f32; 4], v: &TsVector, q: &TsQuery, method: i32) -> f32 {
    let Some(root) = q.root() else { return 0.0 };
    let inv: Vec<f64> = w.iter().map(|&x| 1.0 / f64::from(x)).collect();
    // dokument z samych pozycji słów zapytania, po pozycji, wadze i leksemie
    let mut raw: Vec<(u16, u8, usize, &Operand)> = Vec::new();
    let words = {
        let mut all = Vec::new();
        collect(root, &mut all);
        all
    };
    for o in &words {
        for entry in entry_range(v, o) {
            let l = &v.lexemes()[entry];
            for p in l.positions.iter().filter(|p| weight_ok(o, **p)) {
                raw.push((p.pos(), p.weight(), entry, o));
            }
        }
    }
    if raw.is_empty() {
        return 0.0;
    }
    raw.sort_by_key(|r| (r.0, r.1, r.2));
    let mut doc: Vec<DocPos> = Vec::new();
    let mut last = None;
    for (pos, weight, entry, o) in raw {
        if last == Some((pos, weight, entry)) {
            if let Some(d) = doc.last_mut()
                && !d.words.contains(&o)
            {
                d.words.push(o);
            }
        } else {
            doc.push(DocPos { pos, weight, words: vec![o] });
            last = Some((pos, weight, entry));
        }
    }
    let (mut wdoc, mut sum_dist, mut prev, mut extents) = (0.0f64, 0.0f64, 0.0f64, 0usize);
    let mut at = 0usize;
    while at < doc.len() {
        // koniec pokrycia: pierwsza pozycja, po której zapytanie jest spełnione
        let mut seen = Seen(Vec::new());
        let Some(end) = (at..doc.len()).find(|&i| {
            seen.fill(&doc[i]);
            seen.satisfies(root)
        }) else {
            break;
        };
        // początek: idąc od końca w lewo
        let mut seen = Seen(Vec::new());
        let begin = (at..=end).rev().find(|&i| {
            seen.fill(&doc[i]);
            seen.satisfies(root)
        });
        let Some(begin) = begin else {
            at += 1;
            continue;
        };
        let (p, q) = (i32::from(doc[begin].pos), i32::from(doc[end].pos));
        if p > q {
            at += 1;
            continue;
        }
        at = begin + 1;
        let inv_sum: f64 = doc[begin..=end].iter().map(|d| inv[usize::from(d.weight)]).sum();
        let cpos = (end - begin + 1) as f64 / inv_sum;
        let mut noise = (q - p) - (end - begin) as i32;
        if noise < 0 {
            noise = (end - begin) as i32 / 2;
        }
        wdoc += cpos / f64::from(1 + noise);
        let cur = f64::from(q + p) / 2.0;
        if extents > 0 && cur > prev {
            sum_dist += 1.0 / (cur - prev);
        }
        prev = cur;
        extents += 1;
    }
    let size = v.lexemes().len();
    if method & 1 != 0 && size > 0 {
        wdoc /= ((positions_count(v) + 1) as f64).ln();
    }
    if method & 2 != 0 {
        let len = positions_count(v);
        if len > 0 {
            wdoc /= len as f64;
        }
    }
    if method & 4 != 0 && extents > 0 && sum_dist > 0.0 {
        wdoc /= extents as f64 / sum_dist;
    }
    if method & 8 != 0 && size > 0 {
        wdoc /= size as f64;
    }
    if method & 16 != 0 && size > 0 {
        wdoc /= ((size + 1) as f64).ln() / 2f64.ln();
    }
    if method & 32 != 0 {
        wdoc /= wdoc + 1.0;
    }
    wdoc as f32
}

fn collect<'a>(n: &'a Node, out: &mut Vec<&'a Operand>) {
    match n {
        Node::Word(o) => {
            if !out.contains(&o) {
                out.push(o);
            }
        }
        Node::Not(c) => collect(c, out),
        Node::And(cs) | Node::Or(cs) | Node::Phrase(cs, _) => cs.iter().for_each(|c| collect(c, out)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::tsearch::{Lexeme, Op};

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    const WORDS: [&str; 5] = ["a", "b", "c", "d", "e"];

    fn word(r: &mut Rng) -> Node {
        let w = WORDS[r.below(5) as usize];
        Node::Word(Operand { word: w.into(), weights: 0, prefix: false })
    }

    fn query(r: &mut Rng, depth: u32) -> Node {
        if depth == 0 || r.below(3) == 0 {
            return word(r);
        }
        match r.below(5) {
            0 => Node::Not(Box::new(query(r, depth - 1))),
            1 => Node::binary(Op::And, query(r, depth - 1), query(r, depth - 1)),
            2 => Node::binary(Op::Or, query(r, depth - 1), query(r, depth - 1)),
            _ => Node::binary(Op::Phrase(r.below(3) as u16), query(r, depth - 1), query(r, depth - 1)),
        }
    }

    /// Model: dla każdego węzła zbiór pozycji (od `LO` do `HI`), na których kończy się jego dopasowanie, i szerokość.
    /// Pozycje ≤ 0 i spoza dokumentu – brak słów. Jak w PostgreSQL szerokość węzła, który nigdzie nie pasuje, to 0
    /// (ma znaczenie pod NOT i w OR).
    const LO: i64 = -60;
    const HI: i64 = 100;

    fn get(set: &[bool], p: i64) -> bool {
        set[(p.clamp(LO, HI) - LO) as usize]
    }

    fn model_eval(doc: &[(String, u32)], n: &Node) -> (Vec<bool>, i64) {
        let range = || LO..=HI;
        let (set, width): (Vec<bool>, i64) = match n {
            Node::Word(o) => (range().map(|p| doc.iter().any(|(w, q)| *w == *o.word && i64::from(*q) == p)).collect(), 0),
            Node::Not(c) => {
                let (set, w) = model_eval(doc, c);
                (set.iter().map(|x| !x).collect(), w)
            }
            Node::And(cs) | Node::Or(cs) => {
                let kids: Vec<_> = cs.iter().map(|c| model_eval(doc, c)).collect();
                let w = kids.iter().map(|k| k.1).max().unwrap_or(0);
                let and = matches!(n, Node::And(_));
                let set = range()
                    .map(|p| {
                        let mut it = kids.iter().map(|(s, cw)| get(s, p - (w - cw)));
                        if and { it.all(|x| x) } else { it.any(|x| x) }
                    })
                    .collect();
                (set, w)
            }
            Node::Phrase(cs, ds) => {
                let mut acc = model_eval(doc, &cs[0]);
                for (i, c) in cs.iter().enumerate().skip(1) {
                    let (rs, rw) = model_eval(doc, c);
                    let d = i64::from(ds[i - 1]);
                    let set = range().map(|p| get(&rs, p) && get(&acc.0, p - d - rw)).collect();
                    let w = if acc.0.iter().any(|x| *x) && rs.iter().any(|x| *x) { acc.1 + d + rw } else { 0 };
                    acc = (set, w);
                }
                acc
            }
        };
        let width = if set.iter().any(|x| *x) { width } else { 0 };
        (set, width)
    }

    fn model(doc: &[(String, u32)], n: &Node) -> bool {
        match n {
            Node::Word(o) => doc.iter().any(|(w, _)| *w == *o.word),
            Node::Not(c) => !model(doc, c),
            Node::And(cs) => cs.iter().all(|c| model(doc, c)),
            Node::Or(cs) => cs.iter().any(|c| model(doc, c)),
            Node::Phrase(..) => model_eval(doc, n).0.iter().any(|x| *x),
        }
    }

    #[test]
    fn matching_agrees_with_position_model() {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15);
        for _ in 0..20_000 {
            let doc: Vec<(String, u32)> =
                (0..r.below(12)).map(|_| (WORDS[r.below(5) as usize].to_string(), 1 + r.below(20) as u32)).collect();
            let lexemes = doc
                .iter()
                .map(|(w, p)| Lexeme { word: w.as_str().into(), positions: vec![Position::new(*p as u16, 0)].into() })
                .collect();
            let v = TsVector::build(lexemes).unwrap();
            let n = query(&mut r, 4);
            let q = TsQuery::new(Some(n.clone())).unwrap();
            assert_eq!(matches(&v, &q), model(&doc, &n), "{v} @@ {q}");
        }
    }
}
