//! Podwójny metaphone (Lawrence Philips): dwa kody brzmienia słowa, po najwyżej cztery znaki. Zasady jak w `fuzzystrmatch`, kod własny.

/// Słowo wielkimi literami, dopełnione spacjami. Miejsca liczymy w bajtach; ujemne i te za końcem niczego nie zawierają.
struct Word {
    text: Vec<u8>,
    /// Długość przed dopełnieniem.
    length: isize,
}

impl Word {
    fn new(word: &str) -> Word {
        let upper = |c: char| {
            let mut u = c.to_uppercase();
            u.next().filter(|_| u.next().is_none()).unwrap_or(c)
        };
        let mut text: String = word.chars().map(upper).collect();
        text.push_str("     ");
        Word { text: text.into_bytes(), length: word.len() as isize }
    }

    fn from(&self, i: isize) -> &[u8] {
        usize::try_from(i).ok().and_then(|i| self.text.get(i..)).unwrap_or(&[])
    }

    /// Czy od miejsca `i` stoi któryś z tych (oddzielonych przecinkami) napisów?
    fn at(&self, i: isize, list: &str) -> bool {
        let rest = self.from(i);
        list.split(',').any(|s| rest.starts_with(s.as_bytes()))
    }

    fn vowel(&self, i: isize) -> bool {
        matches!(self.from(i).first(), Some(b'A' | b'E' | b'I' | b'O' | b'U' | b'Y'))
    }

    fn slavic(&self) -> bool {
        (0..self.text.len() as isize).any(|i| self.at(i, "W,K,CZ"))
    }

    fn germanic(&self) -> bool {
        self.at(0, "VAN ,VON ,SCH")
    }
}

type Rule = (&'static str, &'static str, isize);

/// Ten sam kod w obu wynikach.
fn both(code: &'static str, step: isize) -> Rule {
    (code, code, step)
}

pub fn codes(word: &str) -> (String, String) {
    let w = Word::new(word);
    let (mut first, mut second) = (String::new(), String::new());
    let mut i = isize::from(w.at(0, "GN,KN,PN,WR,PS"));
    if w.at(0, "X") {
        (first, second, i) = ("S".into(), "S".into(), 1);
    }
    while (first.len() < 4 || second.len() < 4) && i < w.length {
        // `W` na początku ma własny kod, a potem i tak przechodzi przez zwykłe zasady
        if i == 0 && w.at(0, "W") && !w.at(0, "WR") && (w.vowel(1) || w.at(0, "WH")) {
            first.push('A');
            second.push(if w.vowel(1) { 'F' } else { 'A' });
        }
        let (a, b, step) = rule(&w, i);
        first.push_str(a);
        second.push_str(b);
        i += step;
    }
    first.truncate(4);
    second.truncate(4);
    (first, second)
}

/// Kody litery z miejsca `i` i liczba liter, które obejmują.
fn rule(w: &Word, i: isize) -> Rule {
    let last = w.length - 1;
    // podwojona litera liczy się raz
    let step = |c: &str| if w.at(i + 1, c) { 2 } else { 1 };
    match w.from(i).first().copied().unwrap_or(0) {
        b'A' | b'E' | b'I' | b'O' | b'U' | b'Y' => both(if i == 0 { "A" } else { "" }, 1),
        b'B' => both("P", step("B")),
        // zapis Ç i Ñ w Latin-1; w UTF-8 tak zaczynają się inne litery, ale PostgreSQL porównuje bajty tak samo
        0xC7 => both("S", 1),
        0xD1 => both("N", 1),
        b'C' => c(w, i),
        b'D' if w.at(i, "DG") => if w.at(i + 2, "I,E,Y") { both("J", 3) } else { both("TK", 2) },
        b'D' => both("T", step("T,D")),
        b'F' => both("F", step("F")),
        b'G' => g(w, i),
        b'H' if (i == 0 || w.vowel(i - 1)) && w.vowel(i + 1) => both("H", 2),
        b'J' => j(w, i),
        b'K' => both("K", step("K")),
        b'L' if w.at(i, "LL") => {
            let spanish = (i == w.length - 3 && w.at(i - 1, "ILLO,ILLA,ALLE")) || ((w.at(last - 1, "AS,OS") || w.at(last, "A,O")) && w.at(i - 1, "ALLE"));
            if spanish { ("L", "", 2) } else { both("L", 2) }
        }
        b'L' => both("L", 1),
        b'M' if w.at(i - 1, "UMB") && (i + 1 == last || w.at(i + 2, "ER")) => both("M", 2),
        b'M' => both("M", step("M")),
        b'N' => both("N", step("N")),
        b'P' if w.at(i, "PH") => both("F", 2),
        b'P' => both("P", step("P,B")),
        b'Q' => both("K", step("Q")),
        b'R' if i == last && !w.slavic() && w.at(i - 2, "IE") && !w.at(i - 4, "ME,MA") => ("", "R", step("R")),
        b'R' => both("R", step("R")),
        b'S' => s(w, i),
        b'T' if w.at(i, "TION,TIA,TCH") => both("X", 3),
        b'T' if w.at(i, "TH,TTH") => if w.at(i + 2, "OM,AM") || w.germanic() { both("T", 2) } else { ("0", "T", 2) },
        b'T' => both("T", step("T,D")),
        b'V' => both("F", step("V")),
        b'W' if w.at(i, "WR") => both("R", 2),
        b'W' if (i == last && w.vowel(i - 1)) || w.at(i - 1, "EWSKI,EWSKY,OWSKI,OWSKY") || w.at(0, "SCH") => ("", "F", 1),
        b'W' if w.at(i, "WICZ,WITZ") => ("TS", "FX", 4),
        b'X' if i == last && (w.at(i - 3, "IAU,EAU") || w.at(i - 2, "AU,OU")) => both("", step("C,X")),
        b'X' => both("KS", step("C,X")),
        b'Z' if w.at(i, "ZH") => both("J", 2),
        b'Z' if w.at(i + 1, "ZO,ZI,ZA") || (w.slavic() && i > 0 && !w.at(i - 1, "T")) => ("S", "TS", step("Z")),
        b'Z' => both("S", step("Z")),
        _ => both("", 1),
    }
}

fn c(w: &Word, i: isize) -> Rule {
    if i > 1 && !w.vowel(i - 2) && w.at(i - 1, "ACH") && !w.at(i + 2, "I") && (!w.at(i + 2, "E") || w.at(i - 2, "BACHER,MACHER")) {
        return both("K", 2);
    }
    if i == 0 && w.at(0, "CAESAR") {
        return both("S", 2);
    }
    if w.at(i, "CHIA") {
        return both("K", 2);
    }
    if w.at(i, "CH") {
        if i > 0 && w.at(i, "CHAE") {
            return ("K", "X", 2);
        }
        let greek = i == 0 && w.at(1, "HARAC,HARIS,HOR,HYM,HIA,HEM") && !w.at(0, "CHORE");
        let hard = w.germanic()
            || w.at(i - 2, "ORCHES,ARCHIT,ORCHID")
            || w.at(i + 2, "T,S")
            || ((i == 0 || w.at(i - 1, "A,O,U,E")) && w.at(i + 2, "L,R,N,M,B,H,F,V,W, "));
        return match i {
            _ if greek || hard => both("K", 2),
            0 => both("X", 2),
            _ if w.at(0, "MC") => both("K", 2),
            _ => ("X", "K", 2),
        };
    }
    if w.at(i, "CZ") && !w.at(i - 2, "WICZ") {
        return ("S", "X", 2);
    }
    if w.at(i + 1, "CIA") {
        return both("X", 3);
    }
    if w.at(i, "CC") && !(i == 1 && w.at(0, "M")) {
        if !w.at(i + 2, "I,E,H") || w.at(i + 2, "HU") {
            return both("K", 2);
        }
        let hard = (i == 1 && w.at(0, "A")) || w.at(i - 1, "UCCEE,UCCES");
        return both(if hard { "KS" } else { "X" }, 3);
    }
    if w.at(i, "CK,CG,CQ") {
        return both("K", 2);
    }
    if w.at(i, "CI,CE,CY") {
        return ("S", if w.at(i, "CIO,CIE,CIA") { "X" } else { "S" }, 2);
    }
    let step = if w.at(i + 1, " C, Q, G") {
        3
    } else if w.at(i + 1, "C,K,Q") && !w.at(i + 1, "CE,CI") {
        2
    } else {
        1
    };
    both("K", step)
}

fn g(w: &Word, i: isize) -> Rule {
    if w.at(i, "GH") {
        if i > 0 && !w.vowel(i - 1) {
            return both("K", 2);
        }
        if i == 0 {
            return both(if w.at(2, "I") { "J" } else { "K" }, 2);
        }
        if w.at(i - 2, "B,H,D") || w.at(i - 3, "B,H,D") || w.at(i - 4, "B,H") {
            return both("", 2);
        }
        if i > 2 && w.at(i - 1, "U") && w.at(i - 3, "C,G,L,R,T") {
            return both("F", 2);
        }
        return both(if w.at(i - 1, "I") { "" } else { "K" }, 2);
    }
    if w.at(i, "GN") {
        return match w.slavic() {
            false if i == 1 && w.vowel(0) => ("KN", "N", 2),
            false if !w.at(i + 2, "EY") => ("N", "KN", 2),
            _ => both("KN", 2),
        };
    }
    if w.at(i + 1, "LI") && !w.slavic() {
        return ("KL", "L", 2);
    }
    if i == 0 && w.at(1, "Y,ES,EP,EB,EL,EY,IB,IL,IN,IE,EI,ER") {
        return ("K", "J", 2);
    }
    if w.at(i + 1, "ER,Y") && !w.at(0, "DANGER,RANGER,MANGER") && !w.at(i - 1, "E,I,RGY,OGY") {
        return ("K", "J", 2);
    }
    if w.at(i + 1, "E,I,Y") || w.at(i - 1, "AGGI,OGGI") {
        if w.germanic() || w.at(i + 1, "ET") {
            return both("K", 2);
        }
        return ("J", if w.at(i + 1, "IER ") { "J" } else { "K" }, 2);
    }
    both("K", if w.at(i, "GG") { 2 } else { 1 })
}

fn j(w: &Word, i: isize) -> Rule {
    let san = w.at(0, "SAN ");
    if san || w.at(i, "JOSE") {
        return if san || (i == 0 && w.at(4, " ")) { both("H", 1) } else { ("J", "H", 1) };
    }
    let step = if w.at(i, "JJ") { 2 } else { 1 };
    if i == 0 {
        ("J", "A", step)
    } else if w.vowel(i - 1) && !w.slavic() && w.at(i + 1, "A,O") {
        ("J", "H", step)
    } else if i == w.length - 1 {
        ("J", "", step)
    } else if w.at(i + 1, "L,T,K,S,N,M,B,Z") || w.at(i - 1, "S,K,L") {
        both("", step)
    } else {
        both("J", step)
    }
}

fn s(w: &Word, i: isize) -> Rule {
    if w.at(i - 1, "ISL,YSL") {
        return both("", 1);
    }
    if i == 0 && w.at(0, "SUGAR") {
        return ("X", "S", 1);
    }
    if w.at(i, "SH") {
        return both(if w.at(i + 1, "HEIM,HOEK,HOLM,HOLZ") { "S" } else { "X" }, 2);
    }
    if w.at(i, "SIO,SIA") {
        return ("S", if w.slavic() { "S" } else { "X" }, 3);
    }
    if w.at(i, "SZ") {
        return ("S", "X", 2);
    }
    if i == 0 && w.at(1, "M,N,L,W") {
        return ("S", "X", 1);
    }
    if w.at(i, "SCH") {
        return match () {
            () if w.at(i + 3, "ER,EN") => ("X", "SK", 3),
            () if w.at(i + 3, "OO,UY,ED,EM") => both("SK", 3),
            () if i == 0 && !w.vowel(3) && !w.at(3, "W") => ("X", "S", 3),
            () => both("X", 3),
        };
    }
    if w.at(i, "SC") {
        return both(if w.at(i + 2, "I,E,Y") { "S" } else { "SK" }, 3);
    }
    let step = if w.at(i + 1, "S,Z") { 2 } else { 1 };
    let silent = i == w.length - 1 && w.at(i - 2, "AI,OI");
    (if silent { "" } else { "S" }, "S", step)
}

#[cfg(test)]
mod tests {
    use super::codes;

    #[test]
    fn known_words() {
        for (word, first, second) in [
            ("gumbo", "KMP", "KMP"),
            ("Smith", "SM0", "XMT"),
            ("Schmidt", "XMT", "SMT"),
            ("Thompson", "TMPS", "TMPS"),
            ("Xavier", "SF", "SFR"),
            ("Wasserman", "ASRM", "FSRM"),
            ("Filipowicz", "FLPT", "FLPF"),
            ("Jose", "HS", "HS"),
            ("laugh", "LF", "LF"),
            ("Michael", "MKL", "MXL"),
            ("cabrillo", "KPRL", "KPR"),
            ("", "", ""),
            ("żółć", "", ""),
        ] {
            assert_eq!(codes(word), (first.into(), second.into()), "{word}");
        }
    }
}
