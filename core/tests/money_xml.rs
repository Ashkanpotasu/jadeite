//! Kwoty `money` i dokumenty `xml` (0.13.0, 25e). Rundy i ziarno testów losowych: `JADEITE_XML_ROUNDS`, `JADEITE_XML_SEED`.

use jadeite::{Db, Error, Money, Value, Xml};
use std::path::PathBuf;

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    run(&db, setup);
    db
}

fn run(db: &Db, list: &[&str]) {
    for sql in list {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

fn text(v: &Value) -> String {
    if v.is_null() { "NULL".into() } else { v.to_string() }
}

fn try_rows(db: &Db, sql: &str) -> Result<Vec<String>, Error> {
    let rows = db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>())?;
    Ok(rows.iter().map(|r| r.values().iter().map(text).collect::<Vec<_>>().join("|")).collect())
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    try_rows(db, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// Kod i treść błędu.
fn error(db: &Db, sql: &str) -> String {
    match try_rows(db, sql) {
        Err(Error::Sql(e)) => format!("{} {}", e.code, e.message),
        other => panic!("expected an SQL error for {sql}, got {other:?}"),
    }
}

fn check(db: &Db, list: &[(&str, &str)]) {
    for (sql, expected) in list {
        assert_eq!(rows(db, &format!("SELECT {sql}")).join(" ; "), *expected, "{sql}");
    }
}

fn check_errors(db: &Db, list: &[(&str, &str)]) {
    for (sql, expected) in list {
        assert_eq!(error(db, &format!("SELECT {sql}")), *expected, "{sql}");
    }
}

struct Rng(u64);

impl Rng {
    fn new(salt: u64) -> Rng {
        let seed = std::env::var("JADEITE_XML_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1u64);
        Rng((seed ^ salt).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

fn rounds(default: usize) -> usize {
    std::env::var("JADEITE_XML_ROUNDS").ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

// ---------------------------------------------------------------- money

#[test]
fn money_text_and_arithmetic() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("'1234.567'::money, '-$1,234.5'::money, '(12)'::money, 12::money, 12.345::numeric::money", "$1,234.57|-$1,234.50|-$12.00|$12.00|$12.35"),
        ("'12.5'::money + '1'::money, '12.5'::money - '20'::money, '12.5'::money * 3, 2.5::float8 * '1.00'::money", "$13.50|-$7.50|$37.50|$2.50"),
        ("'10'::money / 4, '10'::money / '4'::money, '7'::money / 2::smallint", "$2.50|2.5|$3.50"),
        ("'12.34'::money::numeric, '12.34'::money::text, pg_typeof('1'::money)", "12.34|$12.34|money"),
        ("'-92233720368547758.08'::money, '92233720368547758.07'::money", "-$92,233,720,368,547,758.08|$92,233,720,368,547,758.07"),
        ("cash_words('1.50')", "One dollar and fifty cents"),
        ("'{1,\"$2,000.00\",NULL}'::money[]", "{$1.00,\"$2,000.00\",NULL}"),
    ]);
    check_errors(&db, &[
        ("'abc'::money", "22P02 invalid input syntax for type money: \"abc\""),
        ("'92233720368547758.08'::money", "22003 value \"92233720368547758.08\" is out of range for type money"),
        ("'92233720368547758.07'::money + '0.01'::money", "22003 money out of range"),
        ("'1'::money / 0", "22012 division by zero"),
        ("1.5::float8::money", "42846 cannot cast type double precision to money"),
    ]);
}

#[test]
fn money_in_tables_matches_a_model() {
    let db = db(&["CREATE TABLE t (id int PRIMARY KEY, a money, u money UNIQUE)", "CREATE INDEX ON t (a DESC)", "CREATE INDEX ON t USING gin (a)"]);
    let mut rng = Rng::new(7);
    let mut model = std::collections::BTreeMap::new();
    for i in 0..rounds(300) {
        let (id, cents) = (rng.next(60) as i32, rng.next(2001) as i64 - 1000);
        match rng.next(3) {
            0 => {
                db.execute("DELETE FROM t WHERE id = $1", &[id.into()]).unwrap();
                model.remove(&id);
            }
            _ => {
                let args = [id.into(), Value::Money(Money(cents)), Value::Money(Money(i as i64))];
                db.execute("INSERT INTO t VALUES ($1, $2, $3) ON CONFLICT (id) DO UPDATE SET a = excluded.a", &args).unwrap();
                model.insert(id, cents);
            }
        }
        let limit = Money(rng.next(2001) as i64 - 1000);
        let sql = "SELECT count(*), sum(a), min(a), max(a) FROM t WHERE a >= $1";
        let row = db.query(sql, &[Value::Money(limit)]).unwrap().next().unwrap().unwrap();
        let kept: Vec<i64> = model.values().copied().filter(|&c| c >= limit.0).collect();
        let money = |v: Option<i64>| v.map_or(Value::Null, |c| Value::Money(Money(c)));
        let sum = (!kept.is_empty()).then(|| kept.iter().sum());
        assert_eq!(row.values(), [Value::BigInt(kept.len() as i64), money(sum), money(kept.iter().min().copied()), money(kept.iter().max().copied())]);
    }
    let mut sorted: Vec<i64> = model.values().copied().collect();
    sorted.sort_unstable();
    let got: Vec<Value> = db.query("SELECT a FROM t ORDER BY a", &[]).unwrap().map(|r| r.unwrap()[0].clone()).collect();
    assert_eq!(got, sorted.into_iter().map(|c| Value::Money(Money(c))).collect::<Vec<_>>());
    db.check_integrity().unwrap();
}

// ---------------------------------------------------------------- xml

#[test]
fn xml_type() {
    let db = db(&["CREATE TABLE t (id int PRIMARY KEY, x xml)", "INSERT INTO t VALUES (1, '<a>1</a>'), (2, 'text &amp; <b/>'), (3, NULL)"]);
    assert_eq!(rows(&db, "SELECT x, x::text, x IS DOCUMENT FROM t ORDER BY id"), ["<a>1</a>|<a>1</a>|true", "text &amp; <b/>|text &amp; <b/>|false", "NULL|NULL|NULL"]);
    // deklaracja zostaje w tekście, ale nie w wyniku, jak w PostgreSQL
    check(&db, &[("x, x::text FROM (SELECT '<?xml version=\"1.0\"?><a/>'::xml AS x) q", "<a/>|<?xml version=\"1.0\"?><a/>")]);
    assert_eq!(db.query("SELECT x FROM t WHERE id = 1", &[]).unwrap().next().unwrap().unwrap()[0], Value::Xml(Xml::parse("<a>1</a>").unwrap()));
    for (sql, code) in [
        ("SELECT x = x FROM t", "42883"),
        ("SELECT x FROM t ORDER BY x", "42883"),
        ("SELECT DISTINCT x FROM t", "42883"),
        ("SELECT x FROM t GROUP BY x", "42883"),
        ("SELECT max(x) FROM t", "42883"),
        ("CREATE INDEX ON t (x)", "42704"),
        ("CREATE TABLE u (x xml PRIMARY KEY)", "42704"),
        ("SELECT '<a>'::xml", "2200N"),
        ("SELECT '<a></b>'::xml", "2200N"),
        ("SELECT '<a b=\"1\" b=\"2\"/>'::xml", "2200N"),
        ("SELECT '&nope;'::xml", "2200N"),
        ("INSERT INTO t VALUES (4, '<a')", "2200N"),
        ("SELECT cursor_to_xml('c', 1, true, true, '')", "0A000"),
    ] {
        let result = if sql.starts_with("SELECT") { try_rows(&db, sql).map(drop) } else { db.execute(sql, &[]).map(drop) };
        assert_eq!(result.unwrap_err().sqlstate(), code, "{sql}");
    }
}

#[test]
fn building_xml() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("xmlelement(name foo), xmlelement(name foo, NULL), xmlelement(name foo, '')", "<foo/>|<foo/>|<foo></foo>"),
        ("xmlelement(name \"a b\", xmlattributes('x<\"y' AS \"c:d\", NULL AS n), 'a<b', true, date '2020-01-02')", "<a_x0020_b c:d=\"x&lt;&quot;y\">a&lt;btrue2020-01-02</a_x0020_b>"),
        ("xmlelement(name a, timestamp '2020-01-02 03:04:05', '\\x0102'::bytea, ARRAY[1, NULL, 3])", "<a>2020-01-02T03:04:05AQI=<element>1</element><element>3</element></a>"),
        ("xmlforest(a, a + 1 AS b, NULL AS c, \"xmlD\") FROM (VALUES (1, 'q')) t (a, \"xmlD\")", "<a>1</a><b>2</b><_x0078_mlD>q</_x0078_mlD>"),
        ("xmlforest(NULL AS a) IS NULL, xmlconcat(NULL, NULL) IS NULL", "true|true"),
        ("xmlconcat('<?xml version=\"1.1\"?><b/>', '<?xml version=\"1.1\" standalone=\"no\"?><c/>')", "<?xml version=\"1.1\"?><b/><c/>"),
        ("xmlroot('<a/>', version '1.1', standalone yes), xmlroot('<?xml version=\"1.1\"?><a/>', version no value)", "<?xml version=\"1.1\" standalone=\"yes\"?><a/>|<a/>"),
        ("xmlpi(name php, ' echo;'), xmlpi(name a), xmlpi(name a, NULL) IS NULL, xmlcomment('hi'), xmltext('a<&>')", "<?php echo;?>|<?a?>|true|<!--hi-->|a&lt;&amp;&gt;"),
        ("'<p:a/>'::xml, xpath('0.1 + 0.2', '<a/>'), xmltext('\"')", "<p:a/>|{0.30000000000000004}|&quot;"),
        ("xmlagg(x ORDER BY i DESC), xmlagg(x) FILTER (WHERE i > 9) FROM (VALUES (1, '<a/>'::xml), (2, 'b'), (3, NULL)) t (i, x)", "b<a/>|NULL"),
        ("xmlserialize(document '<a><b><c>x</c></b><d/></a>'::xml AS text indent)", "<a>\n  <b>\n    <c>x</c>\n  </b>\n  <d/>\n</a>"),
        ("xmlserialize(content 'x<a/>'::xml AS varchar(9)), xmlparse(document '<a/>' strip whitespace), xmlparse(content 'q')", "x<a/>|<a/>|q"),
    ]);
    check_errors(&db, &[
        ("xmlelement(name a, xmlattributes(1 AS a, 2 AS a))", "42601 XML attribute name \"a\" appears more than once"),
        ("xmlelement(name a, xmlattributes(1 + 1))", "42601 unnamed XML attribute value must be a column reference"),
        ("xmlforest(1)", "42601 unnamed XML element value must be a column reference"),
        ("xmlcomment('a--b')", "2200S invalid XML comment"),
        ("xmlpi(name xml, 'x')", "2200T invalid XML processing instruction"),
        ("xmlparse(document 'a')", "2200M invalid XML document"),
        ("xmlserialize(document 'a'::xml AS text)", "2200L not an XML document"),
        ("xmlserialize(content 'a'::xml AS int)", "42846 cannot cast XMLSERIALIZE result to integer"),
        ("xmlconcat(1)", "42804 argument of XMLCONCAT must be type xml, not type integer"),
    ]);
}

const BOOKS: &str = "<r xmlns:p=\"u\"><i n=\"1\"><t>a</t><t>b</t></i><i n=\"2\" m=\"x&amp;y\"><t>c&lt;</t></i><p:i/><!--z--></r>";

#[test]
fn xpath_expressions() {
    let db = db(&["CREATE TABLE d (x xml)"]);
    db.execute("INSERT INTO d VALUES ($1::xml)", &[BOOKS.into()]).unwrap();
    for (path, expected) in [
        ("/r/i[1]/t[last()]/text()", "{b}"),
        ("//i[@n = 2]/t", "{<t>c&lt;</t>}"),
        ("//@m", "{x&amp;y}"),
        ("count(//t)", "{3}"),
        ("sum(//@n) div 2", "{1.5}"),
        ("//i[t = ''b'']/@n", "{1}"),
        ("//t[not(following-sibling::t)][position() > 1]", "{}"),
        ("string(//i[2]/@m)", "{x&amp;y}"),
        ("//t[contains(., ''c'')]/../@n", "{2}"),
        ("//comment()", "{<!--z-->}"),
        ("//*[local-name() = ''i''][namespace-uri() = ''u'']", "{\"<p:i xmlns:p=\\\"u\\\"/>\"}"),
        ("//i[@n=1] | //i[@n=1]/t[1] | //i[@n=1]", "{\"<i n=\\\"1\\\"><t>a</t><t>b</t></i>\",<t>a</t>}"),
        ("boolean(//zz)", "{false}"),
        ("translate(''abc'', ''ab'', ''B'')", "{Bc}"),
    ] {
        assert_eq!(rows(&db, &format!("SELECT xpath('{path}', x) FROM d")), [expected], "{path}");
    }
    assert_eq!(rows(&db, "SELECT cardinality(xpath('//q:i', x, ARRAY[ARRAY['q', 'u']])), xpath_exists('//t', x), xmlexists('//zz' PASSING BY VALUE x) FROM d"), ["1|true|false"]);
    assert_eq!(rows(&db, "SELECT xpath('1.5E-3', x), xpath('2e+1', x), xmltext(E'a\\r') FROM d"), ["{0.0015}|{20}|a&#13;"]);
    for (call, code) in [
        ("xpath('//[', x)", "10608"),
        ("xpath('', x)", "10608"),
        ("xpath('nope()', x)", "10608"),
        ("xpath('//u:i', x)", "10608"),
        ("xpath('$v', x)", "10608"),
        ("xpath('1e', x)", "10608"),
        ("xpath('1e+', x)", "10608"),
        ("xpath('//t', x, ARRAY['a', 'b'])", "22000"),
        ("xpath('//t', x, ARRAY[ARRAY['a', NULL]])", "22004"),
        ("xpath('//t', 'not a document')", "2200M"),
        ("xpath('/*', '<p:a/>')", "2200M"),
    ] {
        assert_eq!(try_rows(&db, &format!("SELECT {call} FROM d")).unwrap_err().sqlstate(), code, "{call}");
    }
}

#[test]
fn xmltable_rows() {
    let db = db(&["CREATE TABLE d (id int PRIMARY KEY, x xml)", "INSERT INTO d VALUES (2, NULL), (3, '<r/>')", "CREATE DOMAIN small AS int CHECK (VALUE < 2)"]);
    db.execute("INSERT INTO d VALUES (1, $1::xml)", &[BOOKS.into()]).unwrap();
    let table = |columns: &str| format!("SELECT id, t.* FROM d, XMLTABLE('/r/i' PASSING x COLUMNS {columns}) t ORDER BY id, 2");
    assert_eq!(rows(&db, &table("o FOR ORDINALITY, n int PATH '@n', m text PATH '@m' DEFAULT 'none', t xml PATH 't'")), ["1|1|1|none|<t>a</t><t>b</t>", "1|2|2|x&y|<t>c&lt;</t>"]);
    assert_eq!(rows(&db, &table("n int PATH '@n * 2', b boolean PATH 'count(t) = 2'")), ["1|2|true", "1|4|false"]);
    assert_eq!(rows(&db, "SELECT id, n FROM d LEFT JOIN XMLTABLE('//i' PASSING x COLUMNS n int PATH '@n') t ON true ORDER BY 1, 2"), ["1|1", "1|2", "2|NULL", "3|NULL"]);
    assert_eq!(rows(&db, "SELECT * FROM XMLTABLE(XMLNAMESPACES('u' AS q), '//q:i' PASSING '<r xmlns=\"u\"><i>5</i></r>' COLUMNS v int PATH '.', \"q:i\" text)"), ["5|NULL"]);
    for (columns, code) in [("t text", "21000"), ("m text PATH '@m' NOT NULL", "22004"), ("n small PATH '@n'", "23514"), ("m int PATH '@m' DEFAULT 0", "22P02"), ("n int PATH NULL", "22004")] {
        assert_eq!(try_rows(&db, &table(columns)).unwrap_err().sqlstate(), code, "{columns}");
    }
    run(&db, &["CREATE VIEW v AS SELECT id, n FROM d, XMLTABLE('//i' PASSING d.x COLUMNS n int PATH '@n' DEFAULT 1 + 1) t", "ALTER TABLE d RENAME COLUMN x TO body"]);
    assert_eq!(rows(&db, "SELECT * FROM v ORDER BY n"), ["1|1", "1|2"]);
}

#[test]
fn renamed_columns_keep_element_names_in_views() {
    let db = db(&["CREATE TABLE t (a int, b text)", "INSERT INTO t VALUES (1, 'x')", "CREATE VIEW v AS SELECT xmlelement(name e, xmlattributes(a, b AS c), b) AS e, xmlforest(t.b, a) AS f FROM t"]);
    let before = rows(&db, "SELECT * FROM v");
    assert_eq!(before, ["<e a=\"1\" c=\"x\">x</e>|<b>x</b><a>1</a>"]);
    run(&db, &["ALTER TABLE t RENAME COLUMN a TO a2", "ALTER TABLE t RENAME COLUMN b TO \"b 2\""]);
    assert_eq!(rows(&db, "SELECT * FROM v"), before);
    db.check_integrity().unwrap();
}

/// Losowe drzewo: tekst XML i to, co powinny o nim powiedzieć ścieżki.
#[derive(Default)]
struct Model {
    xml: String,
    elements: Vec<(usize, u8)>,
    texts: String,
}

fn grow(rng: &mut Rng, m: &mut Model, depth: usize) {
    let name = b"abc"[rng.next(3)];
    m.elements.push((depth, name));
    m.xml += &format!("<{}", name as char);
    if rng.next(3) == 0 {
        m.xml += &format!(" n='{}'", rng.next(9));
    }
    m.xml += if rng.next(5) == 0 { " >" } else { ">" };
    for _ in 0..rng.next(if depth > 5 { 1 } else { 4 }) {
        match rng.next(5) {
            0 => (m.xml += "<!-- c -->", ()).1,
            1 => {
                let (raw, plain) = [("x&amp;y", "x&y"), ("&#65;", "A"), ("<![CDATA[<z>]]>", "<z>"), (" ż ", " ż "), ("&quot;", "\"")][rng.next(5)];
                m.xml += raw;
                m.texts += plain;
            }
            _ => grow(rng, m, depth + 1),
        }
    }
    m.xml += &format!("</{}>", name as char);
}

#[test]
fn random_documents_match_a_model() {
    let db = Db::memory().unwrap();
    let mut rng = Rng::new(3);
    for _ in 0..rounds(400) {
        let mut m = Model::default();
        grow(&mut rng, &mut m, 1);
        let ask = |sql: &str| db.query(sql, &[m.xml.as_str().into()]).and_then(|mut r| r.next().unwrap()).unwrap_or_else(|e| panic!("{sql} {}: {e}", m.xml));
        let count = |f: &dyn Fn(&(usize, u8)) -> bool| m.elements.iter().filter(|e| f(e)).count();
        let row = ask("SELECT xpath('count(//*)', $1::xml), xpath('count(//b)', $1::xml), xpath('count(/*/*/c)', $1::xml), xpath('count(//a//*)', $1::xml), (xpath('string(/)', $1::xml))[1]::text");
        assert_eq!(text(&row[0]), format!("{{{}}}", m.elements.len()));
        assert_eq!(text(&row[1]), format!("{{{}}}", count(&|e| e.1 == b'b')));
        assert_eq!(text(&row[2]), format!("{{{}}}", count(&|e| e.0 == 3 && e.1 == b'c')));
        // potomkowie `a`: w kolejności dokumentu wszystko głębsze za nim, aż do końca jego poddrzewa
        let below = (0..m.elements.len()).filter(|&i| {
            let mut depth = m.elements[i].0;
            m.elements[..i].iter().rev().any(|e| e.0 < depth && { depth = e.0; e.1 == b'a' })
        });
        assert_eq!(text(&row[3]), format!("{{{}}}", below.count()));
        assert_eq!(text(&row[4]), m.texts.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"), "{}", m.xml);
        // zapisany element czyta się tak samo, a wcięcia nie zmieniają elementów
        let again = ask("SELECT (xpath('/*', $1::xml))[1]::text, xpath('/*', (xpath('/*', $1::xml))[1])::text = xpath('/*', $1::xml)::text, xpath('count(//*)', xmlserialize(document $1::xml AS text indent)::xml)");
        assert_eq!(again[1], Value::Boolean(true), "{}", m.xml);
        assert_eq!(text(&again[2]), format!("{{{}}}", m.elements.len()));
    }
}

/// Psucie tekstu: nigdy panika, a przyjęty dokument daje się czytać ścieżką.
#[test]
fn broken_documents_and_paths_give_errors() {
    let db = Db::memory().unwrap();
    let mut rng = Rng::new(5);
    let pieces = ["<", ">", "/", "&", ";", "\"", "'", "a", " ", "=", "<!--", "-->", "<![CDATA[", "]]>", "<?", "?>", "xml", "ż", "\u{1}", "&#0;", "&#x10FFFF;", "xmlns:a", ":", "<!DOCTYPE a>", "[", "]", "(", ")", "@", "::", "*", "|", "1", "$"];
    for _ in 0..rounds(3000) {
        let mut parts = [BOOKS.to_string(), "//i[@n = 1]/t[position() < last()] | //p:i".to_string()];
        for s in &mut parts {
            for _ in 0..=rng.next(3) {
                let mut at: Vec<usize> = s.char_indices().map(|c| c.0).collect();
                at.push(s.len());
                let (a, b) = (at[rng.next(at.len())], at[rng.next(at.len())]);
                let b = if rng.next(2) == 0 { a } else { b.clamp(a, s[a..].char_indices().nth(4).map_or(s.len(), |c| a + c.0)) };
                s.replace_range(a..b, pieces[rng.next(pieces.len())]);
            }
        }
        let good = db.query("SELECT xml_is_well_formed_document($1)", &[parts[0].as_str().into()]).unwrap().next().unwrap().unwrap()[0] == Value::Boolean(true);
        for (doc, path, may_fail) in [(parts[0].as_str(), "//t", !good), (BOOKS, parts[1].as_str(), true)] {
            let r = db.query("SELECT xpath($2, $1::xml, '{{p,u}}')", &[doc.into(), path.into()]).and_then(|mut r| r.next().unwrap());
            match r {
                Err(Error::Sql(e)) if (may_fail || e.message == "could not parse XML document") && ["2200M", "2200N", "10608", "54001"].contains(&e.code) => {}
                Err(e) => panic!("{doc} {path}: {e}"),
                Ok(_) => {}
            }
        }
    }
}

/// Wzajemne potomki potomków nie mogą liczyć się w nieskończoność ani zwracać powtórzeń.
#[test]
fn long_paths_can_be_cancelled_and_stay_unique() {
    let db = Db::memory().unwrap();
    let doc = format!("<r>{}</r>", "<a><b/></a>".repeat(300));
    let count = |path: &str| text(&db.query("SELECT xpath($2, $1::xml)", &[doc.as_str().into(), path.into()]).unwrap().next().unwrap().unwrap()[0]);
    assert_eq!(count("count(//*//*//*)"), "{300}");
    assert_eq!(count("count(//b/preceding::b)"), "{299}");
    assert_eq!(count("count(//b/ancestor::*)"), "{301}");
}

// ---------------------------------------------------------------- plik

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format29_money_xml.jdt")
}

/// Wynik funkcji `*_to_xml` bez znaków nowej linii, spacji wcięć i deklaracji przestrzeni nazw.
fn flat(v: &str) -> String {
    v.lines().map(str::trim).collect::<String>().replace(" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"", "")
}

/// Dokładny kształt wyniku sprawdza sonda `xml.sql`; tu jest to, co zależy od nas: transakcje, role, polityki, zagnieżdżenie.
#[test]
fn tables_as_xml() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, who text, x xml)",
        "INSERT INTO t VALUES (1, 'ann', NULL), (2, 'bob', '<q/>')",
        "CREATE FUNCTION add_row() RETURNS int LANGUAGE plpgsql AS 'BEGIN INSERT INTO t VALUES (9); RETURN 1; END'",
        "CREATE SEQUENCE sq",
        "CREATE FUNCTION endless() RETURNS xml LANGUAGE sql AS $$ SELECT query_to_xml('SELECT endless()', false, false, '') $$",
        "CREATE VIEW v AS SELECT query_to_xml('SELECT count(*) AS n FROM t', false, true, '') AS x",
        "CREATE ROLE ann",
        "CREATE ROLE bob",
        "GRANT SELECT ON t TO ann",
        "GRANT SELECT ON v TO bob",
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
        "CREATE POLICY own ON t USING (who = current_user)",
    ]);
    const ALL: &str = "SELECT table_to_xml('t', false, true, '')";
    let whole = "<t><id>1</id><who>ann</who></t><t><id>2</id><who>bob</who><x><q/></x></t>";
    assert_eq!(flat(&rows(&db, ALL)[0]), whole);
    for (sql, code) in [
        ("SELECT query_to_xml('SELECT add_row()', false, false, '')", "0A000"),
        ("SELECT query_to_xml('SELECT nextval(''sq'')', false, false, '')", "0A000"),
        ("SELECT query_to_xml('INSERT INTO t VALUES (9) RETURNING id', false, false, '')", "0A000"),
        ("SELECT query_to_xml('SELECT 1 / (id - 1) FROM t', false, false, '')", "22012"),
        ("SELECT query_to_xml('SELECT $1', false, false, '')", "42P02"),
        ("SELECT endless()", "54001"),
        ("SELECT table_to_xml(99999999, false, false, '')", "42P01"),
        ("CREATE TABLE u (a int, CHECK (query_to_xml('SELECT 1', false, false, '') IS NOT NULL))", "0A000"),
        ("CREATE INDEX ON t ((query_to_xml(who, false, false, '')::text))", "0A000"),
    ] {
        let result = if sql.starts_with("SELECT") { try_rows(&db, sql).map(drop) } else { db.execute(sql, &[]).map(drop) };
        assert_eq!(result.unwrap_err().sqlstate(), code, "{sql}");
    }
    assert_eq!(rows(&db, "SELECT count(*), nextval('sq') FROM t"), ["2|1"]);

    // rola widzi tylko to, co pokazałby jej zwykły SELECT
    let s = db.session();
    let ask = |sql: &str| -> Result<String, Error> {
        let rows = s.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>())?;
        Ok(flat(&text(&rows[0][0])))
    };
    s.execute("SET ROLE ann", &[]).unwrap();
    assert_eq!(ask(ALL).unwrap(), "<t><id>1</id><who>ann</who></t>");
    assert_eq!(ask("SELECT schema_to_xml('public', false, true, '')").unwrap(), "<public><t><id>1</id><who>ann</who></t></public>");
    s.execute("SET ROLE bob", &[]).unwrap();
    assert_eq!(ask(ALL).unwrap_err().sqlstate(), "42501");
    assert_eq!(ask("SELECT x FROM v").unwrap_err().sqlstate(), "42501");
    s.execute("RESET ROLE", &[]).unwrap();
    assert_eq!(ask("SELECT x FROM v").unwrap(), "<row><n>2</n></row>");

    // w transakcji widać własne zmiany, także tabelę, której nikt inny jeszcze nie zna
    let mut tx = db.begin().unwrap();
    tx.execute("CREATE TABLE fresh (a int)", &[]).unwrap();
    tx.execute("INSERT INTO fresh SELECT generate_series(1, 3)", &[]).unwrap();
    tx.execute("UPDATE t SET x = query_to_xml('SELECT sum(a) AS s FROM fresh', false, true, '') WHERE id = 1", &[]).unwrap();
    let got: Vec<_> = tx.query("SELECT schema_to_xml('public', false, true, ''), x FROM t WHERE id = 1", &[]).unwrap().collect::<Result<_, _>>().unwrap();
    assert!(flat(&text(&got[0][0])).starts_with("<public><fresh><a>1</a></fresh><fresh><a>2</a></fresh><fresh><a>3</a></fresh><t>"));
    assert_eq!(flat(&text(&got[0][1])), "<row><s>6</s></row>");
    tx.rollback();
    assert_eq!(flat(&rows(&db, ALL)[0]), whole);

    // cudzysłów w przestrzeni nazw nie może zepsuć dokumentu
    assert_eq!(rows(&db, "SELECT query_to_xml('SELECT 1 AS a', false, false, 'u\"v<') IS DOCUMENT, query_to_xmlschema('SELECT 1 AS a', false, false, 'u\"v<') IS DOCUMENT"), ["true|true"]);
    db.check_integrity().unwrap();
}

/// Plik wzorcowy; uruchamiany ręcznie, raz na wersję formatu.
#[test]
#[ignore = "writes tests/data/format29_money_xml.jdt"]
fn write_format29_money_xml() {
    let path = fixture();
    assert!(!path.exists(), "remove the old file first");
    let db = Db::open(&path).unwrap();
    run(&db, &[
        "CREATE TABLE bill (amount money PRIMARY KEY, tax money, body xml, parts money[], docs xml[])",
        "CREATE INDEX bill_tax ON bill (tax DESC)",
        "CREATE INDEX bill_parts ON bill USING gin (parts, tax)",
        "INSERT INTO bill VALUES ('-1.50', '0.10', '<?xml version=\"1.0\"?><a>ż</a>', '{1,2}', '{<b/>,NULL}'), ('1,000,000', NULL, 'x &amp; y', NULL, NULL), ('0', '-3', NULL, '{}', '{}')",
        "CREATE VIEW v AS SELECT xmlelement(name bill, xmlattributes(amount), body) AS x FROM bill",
    ]);
    db.close().unwrap();
}

#[test]
fn format29_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-format29-money-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    for i in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert_eq!(
            rows(&db, "SELECT amount, tax, body::text, parts, docs FROM bill WHERE amount < '2,000,000' ORDER BY amount"),
            ["-$1.50|$0.10|<?xml version=\"1.0\"?><a>ż</a>|{$1.00,$2.00}|{<b/>,NULL}", "$0.00|-$3.00|NULL|{}|{}", "$1,000,000.00|NULL|x &amp; y|NULL|NULL"]
        );
        assert_eq!(rows(&db, "SELECT amount FROM bill WHERE tax BETWEEN '-5' AND '0.5' ORDER BY tax DESC"), ["-$1.50", "$0.00"]);
        assert_eq!(rows(&db, "SELECT amount FROM bill WHERE parts @> '{2}'"), ["-$1.50"]);
        assert_eq!(rows(&db, "SELECT x FROM v LIMIT 1"), ["<bill amount=\"-$1.50\"><a>ż</a></bill>"]);
        db.execute(&format!("INSERT INTO bill VALUES ('{}', 1, '<n/>')", 3_000_000 + i), &[]).unwrap();
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    for end in ["", "-wal"] {
        let _ = std::fs::remove_file(format!("{}{end}", path.display()));
    }
}

// ---------------------------------------------------------------- waluty (`lc_monetary`)

/// Wiersze zapytania wykonanego w sesji. Kwotę zamieniaj na tekst w SQL: poza instrukcją wartość wypisuje się w dolarach.
fn in_session(s: &jadeite::Session, sql: &str) -> Vec<String> {
    let rows = s.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows.map(|r| r.unwrap_or_else(|e| panic!("{sql}: {e}")).values().iter().map(text).collect::<Vec<_>>().join("|")).collect()
}

fn session_error(s: &jadeite::Session, sql: &str) -> String {
    let done = if sql.starts_with("SELECT") { s.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>().map(drop)) } else { s.execute(sql, &[]).map(drop) };
    done.expect_err(sql).sqlstate().into()
}

/// Ta sama kwota w każdej walucie: tekst wraca do tej samej liczby groszy, a liczba nie zależy od waluty.
#[test]
fn every_currency_reads_what_it_writes() {
    let db = db(&[]);
    let s = db.session();
    let names = match s.execute("SET lc_monetary = 'xx_XX'", &[]) {
        Err(Error::Sql(e)) => {
            assert_eq!((e.code, &*e.message), ("22023", "invalid value for parameter \"lc_monetary\": \"xx_XX\""));
            e.hint.unwrap().trim_start_matches("Available values: ").trim_end_matches('.').to_string()
        }
        other => panic!("{other:?}"),
    };
    let mut seen = 0;
    for name in names.split(", ").skip(1) {
        s.execute(&format!("SET lc_monetary = '{name}.UTF-8'"), &[]).unwrap();
        assert_eq!(in_session(&s, "SHOW lc_monetary"), [name]);
        let sql = "SELECT count(*) FROM (SELECT (n * 7919 - 5000000)::numeric / 100 AS n FROM generate_series(1, 2000) n
                   UNION ALL VALUES (92233720368547758.07), (-92233720368547758.08), (0), (-0.01)) t
                   WHERE n::money::text::money::numeric = n AND replace(n::money::text, chr(8239), ' ')::money = n::money AND n::money::numeric = n";
        assert_eq!(in_session(&s, sql), ["2004"], "{name}");
        seen += 1;
    }
    assert!(seen > 30, "{names}");
}

#[test]
fn currency_belongs_to_the_session() {
    let db = db(&["CREATE TABLE bill (id int PRIMARY KEY, amount money)", "INSERT INTO bill VALUES (1, 1234.56), (2, -0.5)"]);
    let (pl, us) = (db.session(), db.session());
    pl.execute("SET lc_monetary = 'pl_PL'", &[]).unwrap();
    // ten sam tekst SQL: plan z pamięci nie może przejść do sesji w innej walucie
    for _ in 0..3 {
        assert_eq!(in_session(&pl, "SELECT amount::text FROM bill ORDER BY id"), ["1\u{202f}234,56 zł", "-0,50 zł"]);
        assert_eq!(in_session(&us, "SELECT amount::text FROM bill ORDER BY id"), ["$1,234.56", "-$0.50"]);
        assert_eq!(in_session(&pl, "SELECT id FROM bill WHERE amount = '1 234,56 zł'"), ["1"]);
        assert_eq!(in_session(&us, "SELECT id FROM bill WHERE amount = '$1,234.56'"), ["1"]);
    }
    for (value, amount) in [("12,5", "12.50"), ("(1\u{a0}000zł)", "-1000.00"), ("7 zł -", "-7.00"), ("- zł 0,005", "-0.01"), ("3", "3.00")] {
        assert_eq!(in_session(&pl, &format!("SELECT '{value}'::money::numeric")), [amount], "{value}");
    }
    for bad in ["$1", "12.5", "1,5,5", "1 euro"] {
        assert_eq!(session_error(&pl, &format!("SELECT '{bad}'::money")), "22P02", "{bad}");
    }
    assert_eq!(in_session(&pl, "SELECT to_json(amount), '{\"1,5\"}'::money[]::text, cash_words(amount) FROM bill WHERE id = 2"), [
        "\"-0,50 zł\"|{\"1,50 zł\"}|Minus zero dollars and fifty cents",
    ]);
    // strefa i waluta są niezależne
    let noon = "SELECT timestamptz '2024-07-01 12:00Z'::text, 1::money::text";
    pl.execute("SET TIME ZONE 'Europe/Warsaw'", &[]).unwrap();
    assert_eq!(in_session(&pl, noon), ["2024-07-01 14:00:00+02|1,00 zł"]);
    pl.execute("RESET lc_monetary", &[]).unwrap();
    assert_eq!(in_session(&pl, noon), ["2024-07-01 14:00:00+02|$1.00"]);
    pl.execute("SET lc_monetary = 'de_DE'", &[]).unwrap();
    pl.execute("RESET TIME ZONE", &[]).unwrap();
    assert_eq!(in_session(&pl, noon), ["2024-07-01 12:00:00+00|1,00 €"]);
    assert_eq!(in_session(&pl, "SHOW TIME ZONE"), ["UTC"]);
    // zasięg jak przy każdym ustawieniu
    let mut tx = pl.begin().unwrap();
    tx.execute("SET LOCAL lc_monetary = 'en_GB'", &[]).unwrap();
    let inside: Vec<_> = tx.query("SELECT 1::money::text", &[]).unwrap().map(|r| text(&r.unwrap()[0])).collect();
    assert_eq!(inside, ["£1.00"]);
    tx.commit().unwrap();
    assert_eq!(in_session(&pl, "SELECT current_setting('lc_monetary'), 1::money::text"), ["de_DE|1,00 €"]);
    for default in ["C", "POSIX", "en_US.utf8", ""] {
        pl.execute(&format!("SET lc_monetary = '{default}'"), &[]).unwrap();
        assert_eq!(in_session(&pl, "SHOW lc_monetary"), ["en_US"]);
    }
}

/// To, co zapisane w pliku, znaczy to samo w każdej walucie.
#[test]
fn stored_expressions_do_not_depend_on_the_currency() {
    let db = db(&["CREATE TABLE bill (id int PRIMARY KEY, amount money, n numeric)", "INSERT INTO bill VALUES (1, 1234.56, 1), (2, 10, 2)"]);
    let s = db.session();
    s.execute("CREATE VIEW big AS SELECT id FROM bill WHERE amount > '1,000.00'", &[]).unwrap();
    s.execute("SET lc_monetary = 'de_DE'", &[]).unwrap();
    assert_eq!(in_session(&s, "SELECT id FROM big"), ["1"]);
    for sql in [
        "CREATE VIEW v AS SELECT id FROM bill WHERE amount > '1.000,00'",
        "ALTER TABLE bill ADD CHECK (amount < '9.999')",
        "ALTER TABLE bill ALTER amount SET DEFAULT '1,50 €'",
    ] {
        assert_eq!(session_error(&s, sql), "0A000", "{sql}");
    }
    s.execute("ALTER TABLE bill ALTER amount SET DEFAULT '7'", &[]).unwrap();
    s.execute("CREATE INDEX ON bill (amount) WHERE amount > '5'", &[]).unwrap();
    for sql in [
        "CREATE INDEX ON bill ((amount::text))", "CREATE INDEX ON bill ((amount::numeric))", "CREATE INDEX ON bill ((n::money))",
        "CREATE INDEX ON bill ((ARRAY[amount]::text[]))", "ALTER TABLE bill ADD g text GENERATED ALWAYS AS (amount::text) STORED",
        "CREATE INDEX ON bill (id) WHERE amount > 1::money",
    ] {
        assert_eq!(session_error(&s, sql), "42P17", "{sql}");
    }
    db.check_integrity().unwrap();
}
