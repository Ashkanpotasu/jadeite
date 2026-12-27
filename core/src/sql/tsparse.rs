//! Parser tekstu dla wyszukiwania pełnotekstowego: dzieli dokument na tokeny takich rodzajów jak domyślny parser
//! PostgreSQL (słowa, liczby, e-maile, hosty, URL-e, ścieżki, słowa z łącznikiem, znaczniki HTML...).
//!
//! Kod jest nasz (decyzja właściciela, grudzień 2026): zamiast tablic stanów PostgreSQL każda postać tokenu ma
//! własną funkcję rozpoznającą, a kolejność prób na początku tokenu ustala, która wygrywa. Zgodność sprawdza test
//! `tests/postgres.rs` na wynikach prawdziwego PostgreSQL. Znane różnice dotyczą rzadkich przypadków: znaczniki HTML
//! z nietypową składnią, numery wersji ze znakiem, liczby przed `/`, znaki łączące spoza najczęstszych pism
//! (glibc uznaje je za litery, my – tylko z listy zakresów w [`is_mark`]).

/// Rodzaj tokenu (nazwy jak w PostgreSQL: `ts_token_type('default')`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    AsciiWord,
    Word,
    NumWord,
    AsciiHword,
    Hword,
    NumHword,
    HwordAsciiPart,
    HwordPart,
    HwordNumPart,
    Email,
    Protocol,
    Url,
    Host,
    UrlPath,
    File,
    SFloat,
    Float,
    Int,
    UInt,
    Version,
    Tag,
    Entity,
    Blank,
}

impl Kind {
    /// Wszystkie rodzaje według numerów z PostgreSQL (od 1).
    pub(crate) const ALL: [Kind; 23] = [
        Kind::AsciiWord, Kind::Word, Kind::NumWord, Kind::Email, Kind::Url, Kind::Host, Kind::SFloat, Kind::Version, Kind::HwordNumPart, Kind::HwordPart,
        Kind::HwordAsciiPart, Kind::Blank, Kind::Tag, Kind::Protocol, Kind::NumHword, Kind::AsciiHword, Kind::Hword, Kind::UrlPath, Kind::File, Kind::Float,
        Kind::Int, Kind::UInt, Kind::Entity,
    ];

    /// Miejsce w [`Kind::ALL`]; numer w PostgreSQL jest o jeden większy.
    pub(crate) fn index(self) -> usize {
        Kind::ALL.iter().position(|k| *k == self).unwrap_or_default()
    }

    /// Nazwa i opis z `ts_token_type`.
    pub(crate) fn names(self) -> (&'static str, &'static str) {
        match self {
            Kind::AsciiWord => ("asciiword", "Word, all ASCII"),
            Kind::Word => ("word", "Word, all letters"),
            Kind::NumWord => ("numword", "Word, letters and digits"),
            Kind::Email => ("email", "Email address"),
            Kind::Url => ("url", "URL"),
            Kind::Host => ("host", "Host"),
            Kind::SFloat => ("sfloat", "Scientific notation"),
            Kind::Version => ("version", "Version number"),
            Kind::HwordNumPart => ("hword_numpart", "Hyphenated word part, letters and digits"),
            Kind::HwordPart => ("hword_part", "Hyphenated word part, all letters"),
            Kind::HwordAsciiPart => ("hword_asciipart", "Hyphenated word part, all ASCII"),
            Kind::Blank => ("blank", "Space symbols"),
            Kind::Tag => ("tag", "XML tag"),
            Kind::Protocol => ("protocol", "Protocol head"),
            Kind::NumHword => ("numhword", "Hyphenated word, letters and digits"),
            Kind::AsciiHword => ("asciihword", "Hyphenated word, all ASCII"),
            Kind::Hword => ("hword", "Hyphenated word, all letters"),
            Kind::UrlPath => ("url_path", "URL path"),
            Kind::File => ("file", "File or path name"),
            Kind::Float => ("float", "Decimal notation"),
            Kind::Int => ("int", "Signed integer"),
            Kind::UInt => ("uint", "Unsigned integer"),
            Kind::Entity => ("entity", "XML entity"),
        }
    }

    /// Token złożony: po nim idą jego części (słowo z łącznikiem, URL). W `ts_headline` pomijany – tekst tworzą części.
    pub(crate) fn is_compound(self) -> bool {
        matches!(self, Kind::AsciiHword | Kind::Hword | Kind::NumHword | Kind::Url)
    }

    /// Słowo „pisane” (nie liczba, nie adres) – tylko takie przechodzą przez słownik języka.
    pub(crate) fn is_word(self) -> bool {
        matches!(
            self,
            Kind::AsciiWord | Kind::Word | Kind::AsciiHword | Kind::Hword | Kind::HwordAsciiPart | Kind::HwordPart
        )
    }

    /// Słowo z samych liter ASCII (w konfiguracji `russian` idą przez słownik angielski).
    pub(crate) fn is_ascii_word(self) -> bool {
        matches!(self, Kind::AsciiWord | Kind::AsciiHword | Kind::HwordAsciiPart)
    }

    /// Token pomijany przy indeksowaniu (nie dostaje pozycji).
    pub(crate) fn is_skipped(self) -> bool {
        matches!(self, Kind::Tag | Kind::Entity | Kind::Blank | Kind::Protocol)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Token<'a> {
    pub kind: Kind,
    pub text: &'a str,
}

/// Dzieli tekst na tokeny. Złożony token idzie przed swoimi częściami; odstępy między tokenami to `Blank`.
pub(crate) fn tokenize(text: &str) -> Vec<Token<'_>> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut sc = Scan { text, chars, out: Vec::new() };
    let n = sc.chars.len();
    let (mut i, mut blank) = (0, None);
    while i < n {
        let mut found = Vec::new();
        match sc.token(i, &mut found) {
            Some(end) if end > i => {
                if let Some(b) = blank.take() {
                    sc.push(Kind::Blank, b, i);
                }
                for (kind, a, b) in found {
                    sc.push(kind, a, b);
                }
                i = end;
            }
            _ => {
                blank.get_or_insert(i);
                i += 1;
            }
        }
    }
    if let Some(b) = blank {
        sc.push(Kind::Blank, b, n);
    }
    sc.out
}

/// Litera w rozumieniu parsera: litera ASCII, a poza ASCII każda litera, cyfra (jak w glibc) i znak łączący.
pub(crate) fn is_alpha(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphabetic();
    }
    c.is_alphanumeric() || is_mark(c)
}

/// Znaki łączące (akcenty, znaki samogłosek i wirama pism indyjskich itp.), które glibc zalicza do liter.
fn is_mark(c: char) -> bool {
    matches!(
        u32::from(c),
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06ED
            | 0x0900..=0x0963
            | 0x0966..=0x0DFF
            | 0x0E31..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0x3099..=0x309A
            | 0xFE20..=0xFE2F
    )
}

fn is_alnum(c: char) -> bool {
    c.is_ascii_digit() || is_alpha(c)
}

/// Znak dozwolony w ścieżce URL-a (RFC 3986: drukowalne ASCII bez `"<>\^`{|}`).
fn is_url_char(c: char) -> bool {
    c.is_ascii_graphic() && !matches!(c, '"' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}')
}

fn is_file_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')
}

/// Zakresy w znakach (nie bajtach); `found` dostaje tokeny jako (rodzaj, początek, koniec).
type Found = Vec<(Kind, usize, usize)>;

struct Scan<'a> {
    text: &'a str,
    chars: Vec<(usize, char)>,
    out: Vec<Token<'a>>,
}

impl<'a> Scan<'a> {
    fn c(&self, i: usize) -> Option<char> {
        self.chars.get(i).map(|p| p.1)
    }

    fn is(&self, i: usize, f: impl Fn(char) -> bool) -> bool {
        self.c(i).is_some_and(f)
    }

    fn byte(&self, i: usize) -> usize {
        self.chars.get(i).map_or(self.text.len(), |p| p.0)
    }

    fn push(&mut self, kind: Kind, a: usize, b: usize) {
        let text = &self.text[self.byte(a)..self.byte(b)];
        self.out.push(Token { kind, text });
    }

    fn run(&self, mut i: usize, f: impl Fn(char) -> bool) -> usize {
        while self.is(i, &f) {
            i += 1;
        }
        i
    }

    fn starts(&self, i: usize, s: &str) -> bool {
        s.chars().enumerate().all(|(k, c)| self.c(i + k) == Some(c))
    }

    fn starts_ignore_case(&self, i: usize, s: &str) -> bool {
        s.chars().enumerate().all(|(k, c)| self.c(i + k).is_some_and(|x| x.eq_ignore_ascii_case(&c)))
    }

    /// Token zaczynający się w `i`: koniec i znalezione tokeny; `None` = znak `i` to odstęp.
    fn token(&self, i: usize, found: &mut Found) -> Option<usize> {
        let c = self.c(i)?;
        macro_rules! one {
            ($kind:expr, $end:expr) => {{
                let end = $end;
                found.push(($kind, i, end));
                Some(end)
            }};
        }
        match c {
            '<' => return self.tag(i).and_then(|e| one!(Kind::Tag, e)),
            '&' => return self.entity(i).and_then(|e| one!(Kind::Entity, e)),
            '-' | '+' if self.is(i + 1, |c| c.is_ascii_digit()) => {
                return self.number(i).and_then(|(e, kind)| one!(kind, e));
            }
            '/' => return self.file(i).and_then(|e| one!(Kind::File, e)),
            _ => {}
        }
        if c.is_ascii_alphanumeric() {
            if let Some(e) = self.protocol(i) {
                return one!(Kind::Protocol, e);
            }
            if let Some(e) = self.email(i) {
                return one!(Kind::Email, e);
            }
            if let Some(h) = self.host(i) {
                let h = self.port(h);
                if let Some(e) = self.url_path(h) {
                    found.extend([(Kind::Url, i, e), (Kind::Host, i, h), (Kind::UrlPath, h, e)]);
                    return Some(e);
                }
                return one!(Kind::Host, h);
            }
            if c.is_ascii_alphabetic()
                && let Some(e) = self.file(i)
            {
                return one!(Kind::File, e);
            }
            if c.is_ascii_digit()
                && let Some((e, kind)) = self.number(i)
            {
                return one!(kind, e);
            }
        }
        if is_alnum(c) {
            return Some(self.hword(i, found).unwrap_or_else(|| {
                let e = self.run(i, is_alnum);
                found.push((self.word_kind(i, e), i, e));
                e
            }));
        }
        None
    }

    /// `<nazwa atrybuty>`, `</nazwa>`, `<!...>`, `<?...>`, komentarz `<!-- -->`; `<script>` i `<style>` razem z treścią.
    fn tag(&self, i: usize) -> Option<usize> {
        if self.starts(i, "<!--") {
            let mut j = i + 4;
            while self.c(j).is_some() {
                if self.starts(j, "-->") {
                    return Some(j + 3);
                }
                j += 1;
            }
            return None;
        }
        let mut j = i + 1;
        let closing = self.c(j) == Some('/');
        if matches!(self.c(j), Some('/' | '!' | '?')) {
            j += 1;
        }
        if !self.is(j, |c| c.is_ascii_alphabetic()) {
            return None;
        }
        let name_end = self.run(j, |c| c.is_ascii_alphanumeric() || c == '-' || c == ':');
        let name: String = self.chars[j..name_end].iter().map(|p| p.1.to_ascii_lowercase()).collect();
        let mut k = name_end;
        let end = loop {
            match self.c(k)? {
                '>' => break k + 1,
                '<' => return None,
                q @ ('"' | '\'') => {
                    k += 1;
                    while self.c(k)? != q {
                        k += 1;
                    }
                    k += 1;
                }
                _ => k += 1,
            }
        };
        if closing || !matches!(name.as_str(), "script" | "style") {
            return Some(end);
        }
        // treść skryptu i stylu nie jest tekstem dokumentu
        let close = format!("</{name}");
        let mut k = end;
        while self.c(k).is_some() {
            if self.starts_ignore_case(k, &close) && !self.is(k + close.len(), |c| c.is_ascii_alphanumeric()) {
                let mut e = k + close.len();
                while self.c(e).is_some_and(|c| c != '>') {
                    e += 1;
                }
                return Some((e + 1).min(self.chars.len()));
            }
            k += 1;
        }
        Some(end)
    }

    /// `&nazwa;`, `&#123;`, `&#x7B;`
    fn entity(&self, i: usize) -> Option<usize> {
        let mut j = i + 1;
        let start;
        if self.c(j) == Some('#') {
            j += 1;
            if matches!(self.c(j), Some('x' | 'X')) {
                j += 1;
                start = j;
                j = self.run(j, |c| c.is_ascii_hexdigit());
            } else {
                start = j;
                j = self.run(j, |c| c.is_ascii_digit());
            }
        } else {
            if !self.is(j, |c| c.is_ascii_alphabetic()) {
                return None;
            }
            start = j;
            j = self.run(j, |c| c.is_ascii_alphanumeric());
        }
        (j > start && self.c(j) == Some(';')).then_some(j + 1)
    }

    /// `http://`, `ftp://`... (litery ASCII i `://`)
    fn protocol(&self, i: usize) -> Option<usize> {
        let e = self.run(i, |c| c.is_ascii_alphabetic());
        (e > i && self.starts(e, "://")).then_some(e + 3)
    }

    /// Część nazwy hosta: litery i cyfry ASCII, w środku `-` i `_`.
    fn label(&self, i: usize) -> Option<usize> {
        if !self.is(i, |c| c.is_ascii_alphanumeric()) {
            return None;
        }
        let mut e = self.run(i, |c| c.is_ascii_alphanumeric());
        while matches!(self.c(e), Some('-' | '_')) && self.is(e + 1, |c| c.is_ascii_alphanumeric()) {
            e = self.run(e + 1, |c| c.is_ascii_alphanumeric());
        }
        Some(e)
    }

    /// Części rozdzielone kropkami: końce kolejnych części.
    fn labels(&self, i: usize) -> Vec<usize> {
        let mut ends = Vec::new();
        let mut at = i;
        while let Some(e) = self.label(at) {
            ends.push(e);
            if self.c(e) == Some('.') && self.is(e + 1, |c| c.is_ascii_alphanumeric()) {
                at = e + 1;
            } else {
                break;
            }
        }
        ends
    }

    /// Nazwa hosta: co najmniej dwie części, pierwsza z literą (`192.168.0.1` to numer wersji, nie host).
    fn host(&self, i: usize) -> Option<usize> {
        let ends = self.labels(i);
        let first_has_letter = self.chars[i..*ends.first()?].iter().any(|p| p.1.is_ascii_alphabetic());
        (ends.len() >= 2 && first_has_letter).then(|| *ends.last().unwrap_or(&i))
    }

    fn port(&self, h: usize) -> usize {
        if self.c(h) == Some(':') && self.is(h + 1, |c| c.is_ascii_digit()) {
            return self.run(h + 1, |c| c.is_ascii_digit());
        }
        h
    }

    fn url_path(&self, h: usize) -> Option<usize> {
        (self.c(h) == Some('/') && self.is(h + 1, is_url_char)).then(|| self.run(h + 1, is_url_char))
    }

    /// `nazwa@host` (nazwa: części jak w hoście, rozdzielone kropkami).
    fn email(&self, i: usize) -> Option<usize> {
        let at = *self.labels(i).last()?;
        if self.c(at) != Some('@') {
            return None;
        }
        let ends = self.labels(at + 1);
        (ends.len() >= 2).then(|| *ends.last().unwrap_or(&at))
    }

    /// Ścieżka: od `/` albo od słowa, w którym jest `/` (`/usr/bin/psql`, `a/b.c`). Kropka i `/` na końcu nie należą.
    fn file(&self, i: usize) -> Option<usize> {
        let mut e = self.run(i, is_file_char);
        while e > i && matches!(self.c(e - 1), Some('.' | '/' | '-')) {
            e -= 1;
        }
        let slash = self.chars[i..e].iter().position(|p| p.1 == '/')? + i;
        let after_slash = self.is(slash + 1, |c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
        (after_slash && e > slash + 1).then_some(e)
    }

    /// Liczba: całkowita (ze znakiem lub bez), dziesiętna, z wykładnikiem, numer wersji (`1.2.3`). `None`, gdy po
    /// cyfrach jest litera (to słowo, np. `123abc`).
    fn number(&self, i: usize) -> Option<(usize, Kind)> {
        let signed = matches!(self.c(i), Some('-' | '+'));
        let start = i + usize::from(signed);
        let mut e = self.run(start, |c| c.is_ascii_digit());
        if e == start {
            return None;
        }
        let mut kind = if signed { Kind::Int } else { Kind::UInt };
        let mut dotted = false;
        if self.c(e) == Some('.') && self.is(e + 1, |c| c.is_ascii_digit()) {
            e = self.run(e + 1, |c| c.is_ascii_digit());
            kind = Kind::Float;
            dotted = true;
            while !signed && self.c(e) == Some('.') && self.is(e + 1, |c| c.is_ascii_digit()) {
                e = self.run(e + 1, |c| c.is_ascii_digit());
                kind = Kind::Version;
            }
        }
        if kind != Kind::Version && matches!(self.c(e), Some('e' | 'E')) {
            let m = e + 1 + usize::from(matches!(self.c(e + 1), Some('-' | '+')));
            if self.is(m, |c| c.is_ascii_digit()) {
                return Some((self.run(m, |c| c.is_ascii_digit()), Kind::SFloat));
            }
        }
        if !dotted && self.is(e, is_alpha) {
            return None;
        }
        Some((e, kind))
    }

    /// Rodzaj słowa z zakresu: z cyfrą – `numword`, same litery ASCII – `asciiword`, inaczej `word`.
    fn word_kind(&self, a: usize, b: usize) -> Kind {
        let part = &self.chars[a..b];
        if part.iter().any(|p| p.1.is_ascii_digit()) {
            Kind::NumWord
        } else if part.iter().all(|p| p.1.is_ascii()) {
            Kind::AsciiWord
        } else {
            Kind::Word
        }
    }

    /// Część słowa z łącznikiem: zaczyna się literą albo cyframi, po których jest litera (`covid-19` to nie słowo
    /// z łącznikiem, `beta-2a` tak).
    fn hword_part(&self, j: usize) -> Option<usize> {
        let c = self.c(j)?;
        if c.is_ascii_digit() {
            let d = self.run(j, |c| c.is_ascii_digit());
            if !self.is(d, is_alpha) {
                return None;
            }
        } else if !is_alpha(c) {
            return None;
        }
        Some(self.run(j, is_alnum))
    }

    /// Słowo z łącznikiem (`foo-bar`, `naïve-café`): najdłuższy ciąg poprawnych części, co najmniej dwie. Najpierw
    /// całość, potem części i łączniki między nimi.
    fn hword(&self, i: usize, found: &mut Found) -> Option<usize> {
        let first = self.run(i, is_alnum);
        if !self.chars[i..first].iter().any(|p| is_alpha(p.1)) {
            return None;
        }
        let mut parts = vec![(i, first)];
        let mut e = first;
        while self.c(e) == Some('-') {
            let Some(end) = self.hword_part(e + 1) else { break };
            parts.push((e + 1, end));
            e = end;
        }
        if parts.len() < 2 {
            return None;
        }
        let kinds: Vec<Kind> = parts.iter().map(|&(a, b)| self.word_kind(a, b)).collect();
        let whole = if kinds.contains(&Kind::NumWord) {
            Kind::NumHword
        } else if kinds.contains(&Kind::Word) {
            Kind::Hword
        } else {
            Kind::AsciiHword
        };
        found.push((whole, i, e));
        for (n, (&(a, b), kind)) in parts.iter().zip(kinds).enumerate() {
            if n > 0 {
                found.push((Kind::Blank, a - 1, a));
            }
            let part = match kind {
                Kind::NumWord => Kind::HwordNumPart,
                Kind::Word => Kind::HwordPart,
                _ => Kind::HwordAsciiPart,
            };
            found.push((part, a, b));
        }
        Some(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(text: &str) -> String {
        tokenize(text)
            .iter()
            .filter(|t| t.kind != Kind::Blank)
            .map(|t| format!("{:?}:{}", t.kind, t.text))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn token_kinds() {
        assert_eq!(show("foo-bar 3.14 -17 1.2.3 x@y.org"), "AsciiHword:foo-bar HwordAsciiPart:foo HwordAsciiPart:bar \
            Float:3.14 Int:-17 Version:1.2.3 Email:x@y.org");
        assert_eq!(show("http://a.com/x?y <b>z</b> &amp;"), "Protocol:http:// Url:a.com/x?y Host:a.com UrlPath:/x?y \
            Tag:<b> AsciiWord:z Tag:</b> Entity:&amp;");
        assert_eq!(show("covid-19 8.4beta1 1e10 /usr/bin ~/a.txt"), "AsciiWord:covid Int:-19 Float:8.4 NumWord:beta1 \
            SFloat:1e10 File:/usr/bin File:/a.txt");
        // tekst złożony z tokenów (bez złożonych) to cały dokument
        let text = "Zażółć <i x='>'>gęślą</i> a-b http://x.y/z  end.";
        let back: String = tokenize(text).iter().filter(|t| !t.kind.is_compound()).map(|t| t.text).collect();
        assert_eq!(back, text);
    }
}
