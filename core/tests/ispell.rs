//! Słowniki `ispell` (0.14.0, 26g2): reguły odmiany w zapisie Ispell i Hunspell. Zgodność z PostgreSQL: `tests/data/postgres/ispell.sql`.

use jadeite::{Db, Session, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn run(s: &Session, sql: &str) {
    s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn one(s: &Session, sql: &str) -> String {
    let mut rows = s.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let row = rows.next().unwrap().unwrap_or_else(|e| panic!("{sql}: {e}"));
    row.values().iter().map(|v| if v.is_null() { "NULL".into() } else { v.to_string() }).collect::<Vec<_>>().join("|")
}

fn lex(s: &Session, dictionary: &str, word: &str) -> String {
    s.query("SELECT ts_lexize($1::regdictionary, $2)", &[Value::Text(dictionary.into()), Value::Text(word.into())]).unwrap().next().unwrap().unwrap()[0].to_string()
}

fn define(s: &Session, dict: &str, affix: &str) -> Result<u64, jadeite::Error> {
    s.execute("DROP TEXT SEARCH DICTIONARY IF EXISTS d", &[]).unwrap();
    let quote = |t: &str| t.replace('\'', "''");
    s.execute(&format!("CREATE TEXT SEARCH DICTIONARY d (TEMPLATE = ispell, DictList = '{}', AffList = '{}')", quote(dict), quote(affix)), &[])
}

const DICT: &str = "sky/A\nbook/SG\nfoot/Z\nball/ZS\nkot/B\nżółw/B\n";
const AFFIX: &str = "compoundwords controlled z\nsuffixes\nflag *A:\n[^aeiou]y > -y,ies\nflag *S:\n[^sxzhy] > s\nflag *G:\n. > ing\nflag *B:\n. > a\n. > 'y\n";

/// Dawny zapis podany wprost w SQL, także z listą słów pomijanych, tezaurusem na wierzchu i w wyrażeniu indeksu.
#[test]
fn rules_written_in_sql() {
    let db = Db::memory().unwrap();
    let s = &db.session();
    define(s, DICT, AFFIX).unwrap();
    for (word, base) in [("skies", "{sky}"), ("Books", "{book}"), ("booking", "{book}"), ("footballs", "NULL"), ("kota", "{kot}"), ("żółwa", "{żółw}"), ("kot'y", "{kot}"), ("skys", "NULL")] {
        assert_eq!(lex(s, "d", word), base, "{word}");
    }
    // flaga wyrazów złożonych to `z`, a słowa mają `Z`, więc dopiero teraz da się je łączyć
    define(s, DICT, &AFFIX.replace("controlled z", "controlled Z")).unwrap();
    assert_eq!(lex(s, "d", "footballs"), "{foot,ball}");
    run(s, "ALTER TEXT SEARCH DICTIONARY d (StopWordList = 'foot, book')");
    assert_eq!(lex(s, "d", "footballs"), "{ball}");
    assert_eq!(lex(s, "d", "books"), "{}");
    run(s, "CREATE TEXT SEARCH DICTIONARY th (TEMPLATE = thesaurus, ThesaurusList = 'skies kot : heaven', Dictionary = simple)");
    run(s, "ALTER TEXT SEARCH DICTIONARY th (ThesaurusList = 'skies kota : *heaven', Dictionary = d)");
    run(s, "CREATE TEXT SEARCH CONFIGURATION c (COPY = simple)");
    run(s, "ALTER TEXT SEARCH CONFIGURATION c ALTER MAPPING FOR asciiword, word WITH th, d, simple");
    assert_eq!(one(s, "SELECT to_tsvector('c', 'sky kot footballs books other'), to_tsquery('c', 'ballfoot')"), "'ball':2 'heaven':1 'other':4|'ball'");
    run(s, "CREATE TABLE t (id int PRIMARY KEY, b text)");
    run(s, "CREATE INDEX i ON t USING gin (to_tsvector('c', b))");
    run(s, "INSERT INTO t VALUES (1, 'balls'), (2, 'skies')");
    assert_eq!(one(s, "SELECT id FROM t WHERE to_tsvector('c', b) @@ to_tsquery('c', 'sky')"), "2");
    // po zmianie reguł indeks jest budowany od nowa
    run(s, "ALTER TEXT SEARCH DICTIONARY d (DictList = 'sky/A\nkot/B')");
    assert_eq!(one(s, "SELECT count(*) FROM t WHERE to_tsvector('c', b) @@ 'balls'"), "1");
    // tezaurus przestałby znać swoje słowo, więc zmiana jest odrzucana w całości
    assert_eq!(s.execute("ALTER TEXT SEARCH DICTIONARY d (DictList = 'dog')", &[]).unwrap_err().sqlstate(), "F0000");
    assert_eq!(lex(s, "d", "skies"), "{sky}");
    db.check_integrity().unwrap();
    for (sql, code) in [
        ("CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = ispell, DictList = 'a')", "22023"),
        ("CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = ispell, AffList = 'a')", "22023"),
        ("CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = ispell, AffList = 'a', DictList = 'a', DictFile = a)", "22023"),
        ("CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = ispell, AffFile = a, DictList = 'a')", "F0000"),
        ("ALTER TEXT SEARCH DICTIONARY d (AffList)", "22023"),
        ("ALTER TEXT SEARCH DICTIONARY d (AffList = 'SFX A Y 1\nSFX A 0 x (')", "2201B"),
    ] {
        assert_eq!(s.execute(sql, &[]).expect_err(sql).sqlstate(), code, "{sql}");
    }
    db.check_integrity().unwrap();
}

/// Przykład ze strony projektu (`site/docs/features.md`).
#[test]
fn documented_example() {
    let page = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../site/docs/features.md")).unwrap().replace("\r\n", "\n");
    let db = Db::memory().unwrap();
    let s = &db.session();
    let from = page.find("CREATE TEXT SEARCH DICTIONARY my_stop").unwrap();
    let mut results = Vec::new();
    for block in page[from..].split("```").step_by(2).take(2) {
        for statement in block.trim_start_matches("sql").split(';').map(str::trim) {
            let statement = statement.trim_start_matches(|c| c != 'C' && c != 'A' && c != 'S');
            match statement {
                "" => {}
                q if q.starts_with("SELECT") => results.push(one(s, q)),
                q => run(s, q),
            }
        }
    }
    assert_eq!(results.len(), 2);
    for r in results {
        assert!(page.contains(&format!("-- {r}\n")), "{r}");
    }
}

/// Pliki są potrzebne tylko przy tworzeniu; słownik działa po ponownym otwarciu bez nich.
#[test]
fn rules_from_files() {
    let dir = std::env::temp_dir().join(format!("jadeite-ispell-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tsearch_data")).unwrap();
    // z BOM-em i końcami linii z Windows
    std::fs::write(dir.join("tsearch_data/own.dict"), format!("\u{feff}{}", DICT.replace('\n', "\r\n"))).unwrap();
    std::fs::write(dir.join("tsearch_data/own.affix"), AFFIX.replace('\n', "\r\n")).unwrap();
    let path = dir.join("db.jdt");
    {
        let db = Db::open(&path).unwrap();
        run(&db.session(), "CREATE TEXT SEARCH DICTIONARY d (TEMPLATE = ispell, DictFile = own, AffFile = own)");
        assert_eq!(lex(&db.session(), "d", "skies"), "{sky}");
    }
    std::fs::remove_dir_all(dir.join("tsearch_data")).unwrap();
    {
        let db = Db::open(&path).unwrap();
        let s = &db.session();
        assert_eq!(lex(s, "d", "skies"), "{sky}");
        run(s, "ALTER TEXT SEARCH DICTIONARY d (StopWordList = 'kot')");
        assert_eq!((lex(s, "d", "kota"), lex(s, "d", "books")), ("{}".into(), "{book}".into()));
        db.check_integrity().unwrap();
        run(s, "DROP TEXT SEARCH DICTIONARY d");
        db.check_integrity().unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

fn settings() -> (u64, u64) {
    let env = |name: &str, or: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    (env("JADEITE_ISPELL_ROUNDS", 150), env("JADEITE_ISPELL_SEED", 11).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
}

fn random(mut x: u64) -> impl FnMut(usize) -> usize {
    move |n| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 11) as usize % n
    }
}

struct Rule {
    suffix: bool,
    flag: char,
    cross: bool,
    strip: String,
    add: String,
    /// Dozwolone litery przy zmienianym końcu; puste = każde słowo.
    mask: String,
}

impl Rule {
    /// Reguła zastosowana do słowa podstawowego.
    fn apply(&self, word: &str) -> Option<String> {
        let edge = if self.suffix { word.chars().last() } else { word.chars().next() };
        if !self.mask.is_empty() && !edge.is_some_and(|c| self.mask.contains(c)) {
            return None;
        }
        if self.suffix {
            Some(word.strip_suffix(&*self.strip)?.to_string() + &self.add)
        } else {
            Some(self.add.clone() + word.strip_prefix(&*self.strip)?)
        }
    }
}

/// Model odmienia każde słowo w przód wszystkimi regułami; słownik musi z każdej formy wrócić dokładnie do słów, które ją dają.
#[test]
fn random_rules_match_a_model() {
    let (rounds, seed) = settings();
    let mut next = random(seed);
    let db = Db::memory().unwrap();
    let s = &db.session();
    const LETTERS: [char; 5] = ['a', 'b', 'ż', 'o', 'k'];
    for round in 0..rounds {
        let mut text = |from: usize, to: usize| -> String { (0..from + next(to - from + 1)).map(|_| LETTERS[next(5)]).collect() };
        let words: Vec<(String, String)> = (0..12).map(|_| (text(1, 4), text(0, 3).replace('ż', "c"))).collect();
        let rules: Vec<Rule> = (0..10)
            .map(|i| Rule { suffix: i % 3 != 0, flag: LETTERS[(i / 2) % 5], cross: i / 2 % 2 == 0, strip: text(0, 1), add: text(0, 2), mask: text(0, 2) })
            .map(|r| Rule { flag: if r.flag == 'ż' { 'c' } else { r.flag }, ..r })
            .collect();
        let or_zero = |t: &str| if t.is_empty() { "0".to_string() } else { t.to_string() };
        let mut affix = String::new();
        for r in &rules {
            let kind = if r.suffix { "SFX" } else { "PFX" };
            // co druga reguła ma warunek zapisany tak, że trzeba wyrażenia regularnego
            let mask = match r.mask.as_str() {
                "" => ".".to_string(),
                m if r.cross => format!("[{m}]"),
                m => format!("[{m}]{{1}}"),
            };
            affix += &format!("{kind} {} {} 1\n{kind} {} {} {} {mask}\n", r.flag, if r.cross { 'Y' } else { 'N' }, r.flag, or_zero(&r.strip), or_zero(&r.add));
        }
        let dict: String = words.iter().map(|(w, f)| format!("{w}/{f}\n")).collect();
        define(s, &dict, &affix).unwrap();

        let has = |word: &str, flag: char| words.iter().any(|(w, f)| w == word && f.contains(flag));
        let mut forms: Vec<(String, &str)> = Vec::new();
        for (w, _) in &words {
            forms.push((w.clone(), w));
            forms.extend(rules.iter().filter(|r| has(w, r.flag)).filter_map(|r| Some((r.apply(w)?, w.as_str()))));
            for p in rules.iter().filter(|r| !r.suffix) {
                for x in rules.iter().filter(|r| r.suffix) {
                    let Some(form) = p.apply(w).filter(|_| p.cross && x.cross || has(w, p.flag)).and_then(|f| x.apply(&f)) else { continue };
                    // coś ze słowa podstawowego musi zostać
                    if form.len() - x.add.len() + p.strip.len() > p.add.len() {
                        forms.push((form, w));
                    }
                }
            }
        }
        let tried: BTreeSet<String> = forms.iter().map(|f| f.0.clone()).chain((0..20).map(|_| text(1, 6))).filter(|f| !f.is_empty()).collect();
        for form in tried {
            let expected: BTreeSet<&str> = forms.iter().filter(|f| f.0 == form).map(|f| f.1).collect();
            let got = lex(s, "d", &form);
            let got: BTreeSet<&str> = if got == "NULL" { BTreeSet::new() } else { got.trim_matches(['{', '}']).split(',').collect() };
            assert_eq!(got, expected, "round {round}: {form}\n{dict}{affix}");
        }
    }
}

/// Zepsute i przypadkowe pliki: wynik albo zwykły błąd, nigdy panika ani długie liczenie.
#[test]
fn damaged_files_never_panic() {
    let (rounds, seed) = settings();
    let mut next = random(seed ^ 0xabcd);
    let db = Db::memory().unwrap();
    let s = &db.session();
    let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/postgres/tsearch_data");
    let read = |name: &str| std::fs::read_to_string(samples.join(name)).unwrap();
    let names = ["pl", "hun", "long", "num"];
    let pieces = ["/", "\n", "0", "ż", " ", "Y", "99999999999999999999", ",", "[", "^", "]", "~", "flag ", "AF 2\n", "FLAG long\n", "FLAG num\n", "COMPOUNDFLAG Z\n", "\u{0}1", "-", ">", "(", "SFX Z Y 1\n", "\\", "'"];
    let mut accepted = 0;
    for _ in 0..rounds {
        let mut damaged = |ext: &str| {
            let mut t: Vec<char> = read(&format!("jd_{}.{ext}", names[next(4)])).chars().collect();
            for _ in 0..next(6) {
                let at = next(t.len());
                match next(3) {
                    0 => drop(t.drain(at..(at + next(12)).min(t.len()))),
                    1 => drop(t.splice(at..at, pieces[next(pieces.len())].chars())),
                    _ => {
                        let copy: Vec<char> = t[at..(at + 20).min(t.len())].to_vec();
                        let to = next(t.len());
                        drop(t.splice(to..to, copy));
                    }
                }
            }
            t.into_iter().filter(|c| *c != '\0').collect::<String>()
        };
        let (dict, affix) = (damaged("dict"), damaged("affix"));
        match define(s, &dict, &affix) {
            Err(e) => assert!(matches!(e.sqlstate(), "F0000" | "2201B" | "2201C" | "54001"), "{e}\n{affix}"),
            Ok(_) => {
                accepted += 1;
                let words: Vec<&str> = dict.split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty()).collect();
                for w in &words {
                    let other = words[w.len() * 7 % words.len()];
                    for x in [w.to_string(), format!("{w}{other}s"), format!("re{w}{other}{w}ż")] {
                        lex(s, "d", &x);
                    }
                }
            }
        }
    }
    assert!(accepted > rounds / 10, "{accepted}");
    // liczba podziałów rośnie wykładniczo, a słowo może mieć setki liter
    define(s, "a/Z\naa/Z\naaa/Z\nb\n", "COMPOUNDFLAG Z\nSFX Z Y 1\nSFX Z 0 aa/Z .\n").unwrap();
    let start = std::time::Instant::now();
    lex(s, "d", &("a".repeat(2000) + "x"));
    lex(s, "d", &"a".repeat(200));
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format30_ispell.jdt")
}

/// Plik wzorcowy ze słownikiem z plików i podanym wprost; uruchamiany ręcznie, raz na wersję formatu.
#[test]
#[ignore = "writes tests/data/format30_ispell.jdt"]
fn write_format30_ispell() {
    assert!(!fixture().exists(), "remove the old file first");
    let words = fixture().with_file_name("tsearch_data");
    std::fs::create_dir(&words).unwrap();
    std::fs::write(words.join("own.dict"), DICT).unwrap();
    std::fs::write(words.join("own.affix"), AFFIX).unwrap();
    std::fs::write(words.join("own.stop"), "kot\n").unwrap();
    let db = Db::open(fixture()).unwrap();
    let s = &db.session();
    define(s, DICT, AFFIX).unwrap();
    run(s, "CREATE TEXT SEARCH DICTIONARY f (TEMPLATE = ispell, DictFile = own, AffFile = own, StopWords = own)");
    db.checkpoint().unwrap();
    std::fs::remove_dir_all(words).unwrap();
}

#[test]
fn format30_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-format30-ispell-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        let s = &db.session();
        assert_eq!([lex(s, "d", "kota"), lex(s, "f", "kota"), lex(s, "f", "skies")], ["{kot}", "{}", "{sky}"]);
    }
    std::fs::remove_file(&path).unwrap();
    let _ = std::fs::remove_file(path.with_extension("jdt-wal"));
}
