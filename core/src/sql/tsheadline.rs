//! `ts_headline`: fragment dokumentu z zaznaczonymi słowami zapytania, wybierany tak jak w PostgreSQL.
//!
//! Dokument jest dzielony parserem na tokeny; tokeny, których leksem pasuje do słowa zapytania, są „ciekawe”.
//! Najpierw szukamy „pokryć” – najkrótszych ciągów tokenów spełniających zapytanie – a potem wybieramy najlepsze
//! (z największą liczbą ciekawych słów) i poszerzamy je do `MinWords`–`MaxWords` słów, unikając końca na krótkim
//! słowie albo liczbie. Z `MaxFragments` > 0 wybieranych jest kilka fragmentów, rozdzielonych `FragmentDelimiter`.

use super::tsconfig::Config;
use super::tsearch::{MAX_LEXEME, MAX_POS, Node, Operand, TsQuery};
use super::tsparse::{self, Kind, Token};
use crate::error::{Result, sql_err};

struct Options {
    max_words: i32,
    min_words: i32,
    short_word: i32,
    highlight_all: bool,
    max_fragments: i32,
    start: String,
    stop: String,
    delimiter: String,
}

/// Opcje `klucz=wartość` rozdzielone przecinkami; wartość może być w cudzysłowie (`" ... "`).
fn options(text: &str) -> Result<Options> {
    let mut o = Options {
        max_words: 35,
        min_words: 15,
        short_word: 3,
        highlight_all: false,
        max_fragments: 0,
        start: "<b>".into(),
        stop: "</b>".into(),
        delimiter: " ... ".into(),
    };
    for (key, value) in pairs(text)? {
        let number = || -> Result<i32> {
            value.trim().parse().map_err(|_| sql_err("22023", format!("invalid value for parameter \"{key}\": \"{value}\"")))
        };
        match key.to_ascii_lowercase().as_str() {
            "maxwords" => o.max_words = number()?,
            "minwords" => o.min_words = number()?,
            "shortword" => o.short_word = number()?,
            "maxfragments" => o.max_fragments = number()?,
            "startsel" => o.start = value,
            "stopsel" => o.stop = value,
            "fragmentdelimiter" => o.delimiter = value,
            "highlightall" => {
                o.highlight_all = matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "t" | "yes" | "y");
            }
            _ => return Err(sql_err("22023", format!("unrecognized headline parameter: \"{key}\""))),
        }
    }
    if !o.highlight_all {
        if o.min_words >= o.max_words {
            return Err(sql_err("22023", "MinWords should be less than MaxWords"));
        }
        if o.min_words <= 0 {
            return Err(sql_err("22023", "MinWords should be positive"));
        }
        if o.short_word < 0 {
            return Err(sql_err("22023", "ShortWord should be >= 0"));
        }
        if o.max_fragments < 0 {
            return Err(sql_err("22023", "MaxFragments should be >= 0"));
        }
    }
    Ok(o)
}

fn pairs(text: &str) -> Result<Vec<(String, String)>> {
    let bad = || sql_err("22023", format!("invalid parameter list format: \"{text}\""));
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace() || *c == ',') {
            chars.next();
        }
        if chars.peek().is_none() {
            return Ok(out);
        }
        let mut key = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() || c == '=' {
                break;
            }
            key.push(c);
            chars.next();
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.next() != Some('=') || key.is_empty() {
            return Err(bad());
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let mut value = String::new();
        match chars.peek() {
            Some(&q @ ('"' | '\'')) => {
                chars.next();
                loop {
                    match chars.next() {
                        None => return Err(bad()),
                        Some(c) if c == q => {
                            if chars.peek() == Some(&q) {
                                value.push(q);
                                chars.next();
                            } else {
                                break;
                            }
                        }
                        Some(c) => value.push(c),
                    }
                }
            }
            _ => {
                while let Some(&c) = chars.peek() {
                    if c == ',' {
                        break;
                    }
                    value.push(c);
                    chars.next();
                }
                value.truncate(value.trim_end().len());
            }
        }
        out.push((key, value));
    }
}

/// Token dokumentu w nagłówku.
struct Word<'a, 'q> {
    kind: Kind,
    text: &'a str,
    pos: u32,
    /// Słowa zapytania, do których pasuje leksem tokenu.
    items: Vec<&'q Operand>,
    /// Kopia tokenu dla kolejnego pasującego słowa zapytania (nie trafia do wyniku).
    repeated: bool,
    selected: bool,
    in_fragment: bool,
    replace: bool,
    skip: bool,
}

/// Odstęp, znacznik albo token złożony – nie liczy się jako słowo nagłówka.
fn non_word(k: Kind) -> bool {
    matches!(k, Kind::Blank | Kind::Tag) || k.is_compound()
}

/// Token, na którym nagłówek nie powinien się kończyć (poza ciekawymi słowami).
fn no_end(k: Kind) -> bool {
    non_word(k)
        || matches!(k, Kind::SFloat | Kind::Version | Kind::Float | Kind::Int | Kind::UInt | Kind::Protocol | Kind::Entity)
}

struct Doc<'a, 'q> {
    words: Vec<Word<'a, 'q>>,
    short_word: i32,
}

impl Doc<'_, '_> {
    fn interesting(&self, i: usize) -> bool {
        !self.words[i].items.is_empty() && !self.words[i].repeated
    }

    fn bad_end(&self, i: usize) -> bool {
        let w = &self.words[i];
        (no_end(w.kind) || w.text.len() as i32 <= self.short_word) && !self.interesting(i)
    }

    fn counts(&self, i: usize) -> bool {
        !non_word(self.words[i].kind)
    }

    /// Czy tokeny `a..=b` spełniają zapytanie.
    fn satisfies(&self, root: &Node, a: usize, b: usize) -> bool {
        super::tsmatch::matches_with(root, &|o| {
            let mut pos: Vec<u32> = Vec::new();
            for w in &self.words[a..=b] {
                if w.items.contains(&o) && pos.last().is_none_or(|&l| l < w.pos) {
                    pos.push(w.pos);
                }
            }
            pos
        })
    }

    /// Najwcześniejsze, najkrótsze pokrycie zaczynające się nie wcześniej niż `p`.
    fn cover(&self, root: &Node, max_cover: usize, p: usize) -> Option<(usize, usize)> {
        let n = self.words.len();
        // oba końce pokrycia to słowa z zapytania
        let mut pmin = (p..n).find(|&i| !self.words[i].items.is_empty())?;
        while pmin < n {
            let mut next_min = None;
            let mut pmax = pmin;
            loop {
                if self.satisfies(root, pmin, pmax) {
                    return Some((pmin, pmax));
                }
                let next = (pmax + 1..n).find(|&i| !self.words[i].items.is_empty());
                if next_min.is_none() {
                    next_min = next;
                }
                match next {
                    Some(i) if i - pmin < max_cover => pmax = i,
                    _ => break,
                }
            }
            pmin = next_min?;
        }
        None
    }

    fn mark(&mut self, highlight_all: bool, from: usize, to: usize) {
        for w in self.words.iter_mut().take(to + 1).skip(from) {
            if !w.items.is_empty() {
                w.selected = true;
            }
            if !highlight_all && w.kind == Kind::Tag {
                w.replace = true;
            } else if w.kind.is_compound() {
                w.skip = true;
            }
            w.in_fragment = !w.repeated;
        }
    }

    /// Jeden fragment (`MaxFragments` = 0).
    fn mark_words(&mut self, root: &Node, o: &Options, max_cover: usize) {
        let n = self.words.len();
        if o.highlight_all {
            if n > 0 {
                self.mark(true, 0, n - 1);
            }
            return;
        }
        let (max, min) = (o.max_words, o.min_words);
        let (mut best_b, mut best_e, mut best_len, mut best_cover) = (0usize, 0usize, -1i32, false);
        let mut p = 0;
        while let Some((cp, cq)) = self.cover(root, max_cover, p) {
            let (mut curlen, mut poslen) = (0i32, 0i32);
            let (mut posb, mut pose) = (cp, cp);
            let mut i = cp;
            while i <= cq && curlen < max {
                curlen += i32::from(self.counts(i));
                poslen += i32::from(self.interesting(i));
                pose = i;
                i += 1;
            }
            if curlen < max {
                // jest miejsce: idziemy w prawo do dobrego końca albo pełnej długości
                let mut i = i - 1;
                while i < n && curlen < max {
                    if i > cq {
                        curlen += i32::from(self.counts(i));
                        poslen += i32::from(self.interesting(i));
                    }
                    pose = i;
                    if !self.bad_end(i) && curlen >= min {
                        break;
                    }
                    i += 1;
                }
                if curlen < min {
                    // koniec tekstu, a nagłówek za krótki: w lewo
                    let mut i = cp as isize - 1;
                    while i >= 0 {
                        let k = i as usize;
                        curlen += i32::from(self.counts(k));
                        poslen += i32::from(self.interesting(k));
                        if curlen >= max {
                            break;
                        }
                        if !self.bad_end(k) && curlen >= min {
                            break;
                        }
                        i -= 1;
                    }
                    posb = i.max(0) as usize;
                }
            } else {
                // za długi: skracamy, żeby nie kończyć na złym słowie (`i` – pierwszy token za pętlą wyżej)
                let mut i = i.min(cq);
                while curlen > min {
                    if !self.bad_end(i) {
                        break;
                    }
                    curlen -= i32::from(self.counts(i));
                    poslen -= i32::from(self.interesting(i));
                    pose = i.saturating_sub(1);
                    i = i.saturating_sub(1);
                }
            }
            let covered = posb <= cp && pose >= cq;
            if covered && !best_cover
                || (covered == best_cover && poslen > best_len)
                || (covered == best_cover && poslen == best_len && !self.bad_end(pose) && self.bad_end(best_e))
            {
                (best_b, best_e, best_len, best_cover) = (posb, pose, poslen, covered);
            }
            p = cp + 1;
        }
        if best_len < 0 {
            // nic nie pasuje: pierwsze MinWords słów
            let (mut curlen, mut pose) = (0, 0);
            let mut i = 0;
            while i < n && curlen < min {
                curlen += i32::from(self.counts(i));
                pose = i;
                i += 1;
            }
            (best_b, best_e) = (0, pose);
        }
        if n > 0 {
            self.mark(false, best_b, best_e);
        }
    }

    /// Fragment pokrycia `start..=end` o co najwyżej `max` słowach, od ciekawego słowa do ciekawego słowa.
    fn next_fragment(&self, start: &mut usize, end: &mut usize, max: i32) -> (i32, i32) {
        let mut i = *start;
        while i <= *end {
            *start = i;
            if self.interesting(i) {
                break;
            }
            i += 1;
        }
        let (mut curlen, mut poslen) = (0, 0);
        let mut i = *start;
        while i <= *end && curlen < max {
            curlen += i32::from(self.counts(i));
            poslen += i32::from(self.interesting(i));
            i += 1;
        }
        if *end > i {
            *end = i;
            let mut k = *end as isize;
            while k >= *start as isize {
                let j = k as usize;
                *end = j;
                if self.interesting(j) {
                    break;
                }
                curlen -= i32::from(self.counts(j));
                k -= 1;
            }
        }
        (curlen, poslen)
    }

    /// Kilka fragmentów (`MaxFragments` > 0).
    fn mark_fragments(&mut self, root: &Node, o: &Options, max_cover: usize) {
        struct Cover {
            start: usize,
            end: usize,
            curlen: i32,
            poslen: i32,
            chosen: bool,
            excluded: bool,
        }
        let n = self.words.len();
        let mut covers: Vec<Cover> = Vec::new();
        let mut p = 0;
        while let Some((cp, cq)) = self.cover(root, max_cover, p) {
            let (mut start, mut end) = (cp, cq);
            while start <= end {
                let (curlen, poslen) = self.next_fragment(&mut start, &mut end, o.max_words);
                covers.push(Cover { start, end, curlen, poslen, chosen: false, excluded: false });
                start = end + 1;
                end = cq;
            }
            p = cp + 1;
        }
        let mut marked = 0;
        for _ in 0..o.max_fragments {
            let (mut max_items, mut min_words, mut pick) = (0, i32::MAX, None);
            for (i, c) in covers.iter().enumerate() {
                if !c.chosen && !c.excluded && (max_items < c.poslen || (max_items == c.poslen && min_words > c.curlen)) {
                    (max_items, min_words, pick) = (c.poslen, c.curlen, Some(i));
                }
            }
            let Some(m) = pick else { break };
            covers[m].chosen = true;
            let (mut start, mut end, mut curlen) = (covers[m].start, covers[m].end, covers[m].curlen);
            if curlen < o.max_words {
                // poszerzenie po połowie w obie strony
                let max_stretch = (o.max_words - curlen) / 2;
                let (mut stretch, mut marker) = (0, start);
                let mut i = start as isize - 1;
                while i >= 0 && stretch < max_stretch && !self.words[i as usize].in_fragment {
                    if self.counts(i as usize) {
                        curlen += 1;
                        stretch += 1;
                    }
                    marker = i as usize;
                    i -= 1;
                }
                let mut i = marker;
                while i < start && self.bad_end(i) {
                    curlen -= i32::from(self.counts(i));
                    i += 1;
                }
                start = i;
                let mut marker = end;
                let mut i = end + 1;
                while i < n && curlen < o.max_words && !self.words[i].in_fragment {
                    curlen += i32::from(self.counts(i));
                    marker = i;
                    i += 1;
                }
                let mut i = marker;
                while i > end && self.bad_end(i) {
                    curlen -= i32::from(self.counts(i));
                    i -= 1;
                }
                end = i;
            }
            (covers[m].start, covers[m].end, covers[m].curlen) = (start, end, curlen);
            self.mark(o.highlight_all, start, end);
            marked += 1;
            for (i, c) in covers.iter_mut().enumerate() {
                if i != m
                    && ((c.start >= start && c.start <= end)
                        || (c.end >= start && c.end <= end)
                        || (c.start < start && c.end > end))
                {
                    c.excluded = true;
                }
            }
        }
        if marked == 0 && n > 0 {
            let (mut curlen, mut end) = (0, None);
            let mut i = 0;
            while i < n && curlen < o.min_words {
                curlen += i32::from(self.counts(i));
                end = Some(i);
                i += 1;
            }
            if let Some(end) = end {
                self.mark(o.highlight_all, 0, end);
            }
        }
    }
}

/// Wszystkie słowa zapytania (z powtórzeniami), w kolejności drzewa.
fn query_words<'q>(n: &'q Node, out: &mut Vec<&'q Operand>) {
    match n {
        Node::Word(o) => out.push(o),
        Node::Not(c) => query_words(c, out),
        Node::And(cs) | Node::Or(cs) | Node::Phrase(cs, _) => cs.iter().for_each(|c| query_words(c, out)),
    }
}

fn operand_matches(o: &Operand, lexeme: &str) -> bool {
    if o.prefix { lexeme.starts_with(&*o.word) } else { *o.word == *lexeme }
}

fn blank<'a, 'q>(t: &Token<'a>) -> Word<'a, 'q> {
    Word { kind: t.kind, text: t.text, pos: 0, items: Vec::new(), repeated: false, selected: false, in_fragment: false, replace: false, skip: false }
}

pub(crate) fn headline(config: &Config, text: &str, q: &TsQuery, options_text: &str) -> Result<String> {
    let o = options(options_text)?;
    let mut operands = Vec::new();
    if let Some(root) = q.root() {
        query_words(root, &mut operands);
    }
    let mut words: Vec<Word> = Vec::new();
    let mut pos = 0u32;
    let tokens = tsparse::tokenize(text);
    // za długie słowa zostają w tekście, ale słownik ich nie widzi
    let known: Vec<usize> = (0..tokens.len()).filter(|&i| tokens[i].text.len() < MAX_LEXEME).collect();
    let short: Vec<Token> = known.iter().map(|&i| tokens[i]).collect();
    let mut next = 0;
    config.groups(&short, |group, lexemes| {
        let end = known[group.end - 1] + 1;
        let start = pos + 1;
        pos += u32::from(lexemes.is_some());
        for t in &tokens[next..end] {
            let mut w = blank(t);
            let mut place = start;
            let mut found: Vec<(u32, &Operand)> = Vec::new();
            if t.text.len() < MAX_LEXEME {
                for l in lexemes.iter().flatten() {
                    place += u32::from(l.next_position);
                    w.pos = place.min(u32::from(MAX_POS));
                    found.extend(operands.iter().filter(|op| operand_matches(op, &l.word)).map(|op| (w.pos, *op)));
                }
            }
            let mut found = found.into_iter();
            if let Some((at, op)) = found.next() {
                (w.pos, w.items) = (at, vec![op]);
            }
            let copies: Vec<Word> = found.map(|(pos, op)| Word { pos, items: vec![op], repeated: true, ..clone_word(&w) }).collect();
            words.push(w);
            words.extend(copies);
        }
        pos += lexemes.iter().flatten().map(|l| u32::from(l.next_position)).sum::<u32>();
        next = end;
    })?;
    words.extend(tokens[next..].iter().map(blank));
    let mut doc = Doc { words, short_word: o.short_word };
    match q.root() {
        Some(root) => {
            let mut max_cover = (o.max_words * 10).max(100) as usize;
            if o.max_fragments > 0 {
                max_cover *= o.max_fragments as usize;
                doc.mark_fragments(root, &o, max_cover);
            } else {
                doc.mark_words(root, &o, max_cover);
            }
        }
        None => {
            // puste zapytanie: jak brak dopasowania
            let n = doc.words.len();
            if o.highlight_all {
                if n > 0 {
                    doc.mark(true, 0, n - 1);
                }
            } else {
                let (mut curlen, mut end) = (0, None);
                let mut i = 0;
                while i < n && curlen < o.min_words {
                    curlen += i32::from(doc.counts(i));
                    end = Some(i);
                    i += 1;
                }
                if let Some(end) = end {
                    doc.mark(false, 0, end);
                }
            }
        }
    }
    let mut out = String::new();
    let (mut in_fragment, mut fragments) = (false, 0);
    for w in &doc.words {
        if w.repeated {
            continue;
        }
        if !w.in_fragment {
            in_fragment = false;
            continue;
        }
        if !in_fragment {
            in_fragment = true;
            fragments += 1;
            if fragments > 1 {
                out.push_str(&o.delimiter);
            }
        }
        if w.replace {
            out.push(' ');
        } else if !w.skip {
            if w.selected {
                out.push_str(&o.start);
            }
            out.push_str(w.text);
            if w.selected {
                out.push_str(&o.stop);
            }
        }
    }
    Ok(out)
}

fn clone_word<'a, 'q>(w: &Word<'a, 'q>) -> Word<'a, 'q> {
    Word { kind: w.kind, text: w.text, pos: w.pos, items: w.items.clone(), repeated: w.repeated, selected: false, in_fragment: false, replace: false, skip: false }
}
