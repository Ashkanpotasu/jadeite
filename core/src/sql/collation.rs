//! Porównania tekstów (`COLLATE`) przez ICU4X oraz wbudowane reguły bajtowe.
//!
//! Domyślne porównanie (`Collation` = `None`) porównuje bajty UTF-8 bez żadnego narzutu.
//! Sortowania językowe i bez wielkości liter / akcentów korzystają z przypiętego `icu_collator`.

use std::cmp::Ordering;
use std::collections::HashMap;
use crate::sync::{Arc, OnceLock, RwLock};

use icu_collator::options::{AlternateHandling, CaseLevel, CollatorOptions, MaxVariable, Strength};
use icu_collator::preferences::{CollationCaseFirst, CollationNumericOrdering};
use icu_collator::{Collator, CollatorBorrowed, CollatorPreferences};
use icu_locale_core::Locale;

use super::ast::Name;
use super::codec::Reader;
use super::expr::Ty;
use super::record::Shape;
use super::types::{DataType, Value, compare};
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::interrupt;

/// Wersja zapisu definicji w katalogu (klucz `[7] "public" 00 nazwa`).
/// Wersja 2 (22e) ma na końcu komentarz.
const COLLATION_VERSION: u8 = 3;
const MAX_CACHE: usize = 256;

/// Dostawca reguł sortowania (jak `collprovider` w PostgreSQL).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Builtin = 1,
    Icu = 2,
}

impl Provider {
    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(b: u8) -> Option<Self> {
        match b {
            1 => Some(Provider::Builtin),
            2 => Some(Provider::Icu),
            _ => None,
        }
    }
}

/// Zapis definicji użytkownika w katalogu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollationDef {
    pub schema: String,
    pub name: String,
    pub provider: Provider,
    pub locale: String,
    pub deterministic: bool,
    pub comment: super::catalog::Comment,
    /// Numer z `pg_catalog` ([`super::catalog::Table::oid`]).
    pub oid: u32,
}

impl CollationDef {
    pub fn encode(&self, oid: u32) -> Vec<u8> {
        let mut out = vec![COLLATION_VERSION, self.provider.code(), u8::from(self.deterministic)];
        super::codec::put_varint(&mut out, self.locale.len() as u64);
        out.extend(self.locale.as_bytes());
        // miejsce na przyszłe reguły własne (ICU tailoring)
        out.push(0);
        let comment = self.comment.as_deref().unwrap_or_default();
        super::codec::put_varint(&mut out, comment.len() as u64);
        out.extend(comment.as_bytes());
        out.extend_from_slice(&oid.to_le_bytes());
        out
    }

    pub fn decode(schema: &str, name: &str, data: &[u8]) -> Result<Self> {
        let corrupt = || Error::Corruption(format!("malformed catalog entry of collation \"{name}\""));
        let mut r = Reader(data);
        let version = r.u8().map_err(|_| corrupt())?;
        if !(1..=COLLATION_VERSION).contains(&version) {
            return Err(corrupt());
        }
        let provider = Provider::from_code(r.u8().map_err(|_| corrupt())?).ok_or_else(corrupt)?;
        let flags = r.u8().map_err(|_| corrupt())?;
        if flags & !1 != 0 {
            return Err(corrupt());
        }
        let locale = r.string().map_err(|_| corrupt())?;
        let _rules = r.string().map_err(|_| corrupt())?;
        let comment = if version >= 2 { r.string().map_err(|_| corrupt())? } else { String::new() };
        let comment = (!comment.is_empty()).then(|| comment.into());
        let oid = if version >= 3 { super::catalog::read_oid(&mut r, &corrupt).map_err(|_| corrupt())? } else { super::catalog::oid_of_name(&[schema, name]) };
        r.finish().map_err(|_| corrupt())?;
        Ok(CollationDef { schema: schema.to_string(), name: name.to_string(), provider, locale, deterministic: flags & 1 != 0, comment, oid })
    }

    /// Zwraca skompilowane `NamedCollation` dla tej definicji.
    pub fn compile(&self) -> Result<NamedCollation> {
        let collation = match self.provider {
            Provider::Builtin => Collation::default(),
            Provider::Icu => compile_icu(&self.locale, self.deterministic)?,
        };
        Ok(NamedCollation { schema: self.schema.clone(), name: self.name.clone(), collation })
    }
}

/// Wewnętrzny obiekt ICU; współdzielony przez `Arc`.
#[derive(Debug)]
struct IcuCollation {
    locale: String,
    deterministic: bool,
    /// `None` = porównanie małych liter ([`Collation::fold`]).
    collator: Option<CollatorBorrowed<'static>>,
}

/// Reguły porównywania napisów. `None` = porównanie bajtowe (`default`, `C`, `POSIX`, `C.UTF-8`).
#[derive(Clone, Default, Debug)]
pub struct Collation(Option<Arc<IcuCollation>>);

impl PartialEq for Collation {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || (a.locale == b.locale && a.deterministic == b.deterministic),
            _ => false,
        }
    }
}

impl Eq for Collation {}

/// Nazwa i reguły porównywania znane podczas wiązania wyrażeń (do wykrywania konfliktów `42P21`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedCollation {
    pub schema: String,
    pub name: String,
    pub collation: Collation,
}

impl NamedCollation {
    pub fn same(&self, other: &NamedCollation) -> bool {
        self.schema == other.schema && self.name == other.name
    }
}

/// Dziedziczenie reguł sortowania w wyrażeniu (jak `collstate` w PostgreSQL).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Derivation {
    /// Typ nie ma reguł sortowania (np. `integer`).
    #[default]
    None,
    /// Typ tekstowy lub tablica tekstów z domyślnym sortowaniem.
    Default,
    /// Niejawne sortowanie z kolumny tabeli albo podzapytania.
    Implicit(Arc<NamedCollation>),
    /// Sprzeczne niejawne sortowania – błąd dopiero przy użyciu w porównaniu / sortowaniu.
    Conflict,
    /// Jawnie podane `... COLLATE "..."`.
    Explicit(Arc<NamedCollation>),
    /// Pola wiersza (typ `record` albo tablica wierszy). Wędrują z wyrażeniem tą samą drogą co sortowanie.
    Fields(Arc<Shape>),
    /// Typ `citext`: zawsze bez wielkości liter. Obok zwykłego tekstu przegrywa, bo wtedy PostgreSQL porównuje teksty.
    Fold,
}

// wchodzi w wynik każdego poziomu rekurencyjnego wiązania wyrażeń, więc musi być małe (stos wątku Javy)
const _: () = assert!(std::mem::size_of::<Derivation>() == 16);

impl Derivation {
    pub fn for_ty(ty: Ty) -> Self {
        match ty {
            Ty::Is(t) => Derivation::None.fit(t),
            Ty::Unknown => Derivation::None,
        }
    }

    pub fn from_column(collation_schema: Option<&str>, collation_name: Option<&str>, collation: &Collation) -> Self {
        match collation_name {
            None => Derivation::Default,
            Some("default") if collation_schema.is_none_or(|s| s == "pg_catalog") => Derivation::Default,
            Some(name) => {
                let schema = collation_schema.unwrap_or(if is_builtin(name) { "pg_catalog" } else { "public" }).to_string();
                Derivation::Implicit(Arc::new(NamedCollation { schema, name: name.to_string(), collation: collation.clone() }))
            }
        }
    }

    /// Reguły tekstu, którym staje się ta wartość: `citext` zamieniony na `text` rozróżnia wielkość liter.
    pub fn into_text(self) -> Derivation {
        if self == Derivation::Fold { Derivation::Default } else { self }
    }

    /// To, co z reguł zostaje przy typie `t`: sortowanie przy tekstach, pola przy wierszach.
    pub fn fit(self, t: DataType) -> Derivation {
        let elem = t.element().unwrap_or(t);
        if let DataType::Composite(id) = elem.unwrap_domain() {
            return Derivation::Fields(super::composite::shape(id));
        }
        if elem.folds_case() {
            return Derivation::Fold;
        }
        let row = elem == DataType::Record;
        match self {
            Derivation::Fields(_) if row => self,
            _ if row => Derivation::Fields(Shape::unknown()),
            Derivation::None | Derivation::Fields(_) | Derivation::Fold if t.is_collatable() => Derivation::Default,
            d if t.is_collatable() => d,
            _ => Derivation::None,
        }
    }

    /// Obniża jawne `COLLATE` do niejawnego po wyjściu z widoku / podzapytania / CTE.
    pub fn into_implicit(self) -> Self {
        match self {
            Derivation::Explicit(n) if n.schema == "pg_catalog" && n.name == "default" => Derivation::Default,
            Derivation::Explicit(n) => Derivation::Implicit(n),
            other => other,
        }
    }

    /// Łączy reguły dwóch operandów według priorytetu PostgreSQL.
    pub fn combine(&self, other: &Derivation) -> Result<Derivation> {
        Ok(match (self, other) {
            (Derivation::Fields(a), Derivation::Fields(b)) => Derivation::Fields(if a == b { a.clone() } else { Shape::unknown() }),
            (Derivation::Fields(a), Derivation::None) | (Derivation::None, Derivation::Fields(a)) => Derivation::Fields(a.clone()),
            (Derivation::Fields(_), d) | (d, Derivation::Fields(_)) => d.clone(),
            (Derivation::Explicit(a), Derivation::Explicit(b)) => {
                if a.same(b) {
                    Derivation::Explicit(a.clone())
                } else {
                    let msg = format!("collation mismatch between explicit collations \"{}\" and \"{}\"", a.name, b.name);
                    return Err(sql_err("42P21", msg));
                }
            }
            (Derivation::Explicit(a), _) | (_, Derivation::Explicit(a)) => Derivation::Explicit(a.clone()),
            (Derivation::Conflict, _) | (_, Derivation::Conflict) => Derivation::Conflict,
            (Derivation::Implicit(a), Derivation::Implicit(b)) => {
                if a.same(b) {
                    Derivation::Implicit(a.clone())
                } else {
                    Derivation::Conflict
                }
            }
            (Derivation::Implicit(a), _) | (_, Derivation::Implicit(a)) => Derivation::Implicit(a.clone()),
            (Derivation::Default, _) | (_, Derivation::Default) => Derivation::Default,
            (Derivation::Fold, _) | (_, Derivation::Fold) => Derivation::Fold,
            (Derivation::None, Derivation::None) => Derivation::None,
        })
    }

    pub fn combine_all<'a>(iter: impl IntoIterator<Item = &'a Derivation>) -> Result<Derivation> {
        let mut acc = Derivation::None;
        for d in iter {
            acc = acc.combine(d)?;
        }
        Ok(acc)
    }

    /// Dwa różne niejawne sortowania dają w UNION, INTERSECT i EXCEPT (poza UNION ALL) błąd 42P21 zamiast [`Derivation::Conflict`].
    pub fn combine_strict(&self, other: &Derivation) -> Result<Derivation> {
        if let (Derivation::Implicit(a), Derivation::Implicit(b)) = (self, other)
            && !a.same(b)
        {
            let msg = format!("collation mismatch between implicit collations \"{}\" and \"{}\"", a.name, b.name);
            let hint = "You can choose the collation by applying the COLLATE clause to one or both expressions.";
            return Err(sql_err("42P21", msg).with_hint(hint));
        }
        self.combine(other)
    }

    /// Rozstrzyga reguły przed operacją `what`, która potrzebuje konkretnej kolejności lub równości. PostgreSQL zgłasza
    /// ten błąd dopiero przy wykonaniu, my już przy wiązaniu.
    pub fn resolve(&self, what: &str) -> Result<Collation> {
        match self {
            Derivation::Explicit(n) | Derivation::Implicit(n) => Ok(n.collation.clone()),
            Derivation::Default | Derivation::None => Ok(Collation::default()),
            Derivation::Fold => Ok(Collation::fold()),
            Derivation::Fields(s) => {
                s.check_comparable(matches!(what, "=" | "<>" | "IN" | "CASE" | "IS DISTINCT FROM" | "SELECT DISTINCT" | "GROUP BY"))?;
                Ok(Collation::default())
            }
            Derivation::Conflict => {
                let what = match what {
                    "LIKE" | "ILIKE" | "regular expression" => what,
                    _ => "string comparison",
                };
                let e = sql_err("42P22", format!("could not determine which collation to use for {what}"));
                Err(e.with_hint("Use the COLLATE clause to set the collation explicitly."))
            }
        }
    }
}

/// Skompilowane sortowania: (zapis reguł, deterministyczne).
type Cache = RwLock<HashMap<(String, bool), Arc<IcuCollation>>>;

static CACHE: OnceLock<Cache> = OnceLock::new();

fn cache() -> &'static Cache {
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Kompiluje reguły ICU z zapisu BCP-47 lub starszego `@colStrength=...`.
pub fn compile_icu(raw_locale: &str, deterministic: bool) -> Result<Collation> {
    let key = (raw_locale.to_string(), deterministic);
    if let Some(hit) = cache().read().unwrap_or_else(|e| e.into_inner()).get(&key).cloned() {
        return Ok(Collation(Some(hit)));
    }
    let collator = build_icu(raw_locale)?;
    let arc = Arc::new(IcuCollation { locale: raw_locale.to_string(), deterministic, collator: Some(collator) });
    let mut map = cache().write().unwrap_or_else(|e| e.into_inner());
    if map.len() >= MAX_CACHE {
        map.clear();
    }
    map.insert(key, arc.clone());
    Ok(Collation(Some(arc)))
}

fn invalid_locale(raw: &str) -> Error {
    sql_err("22023", format!("could not parse locale \"{raw}\": invalid locale name"))
}

fn build_icu(raw_locale: &str) -> Result<CollatorBorrowed<'static>> {
    let (base_raw, attrs_raw) = match raw_locale.split_once('@') {
        Some((b, a)) => (b.trim(), Some(a.trim())),
        None => (raw_locale.trim(), None),
    };
    let base_raw = base_raw.split('.').next().unwrap_or(base_raw);
    let mut normalized = if base_raw.is_empty() || base_raw.eq_ignore_ascii_case("root") {
        "und".to_string()
    } else {
        base_raw.replace('_', "-")
    };

    let mut options = CollatorOptions::default();
    let mut legacy_case_first: Option<CollationCaseFirst> = None;
    let mut legacy_numeric: Option<CollationNumericOrdering> = None;

    if let Some(attrs) = attrs_raw {
        for part in attrs.split(';').filter(|p| !p.trim().is_empty()) {
            let (k, v) = part.split_once('=').ok_or_else(|| invalid_locale(raw_locale))?;
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_ascii_lowercase());
            match k.as_str() {
                "colstrength" => {
                    options.strength = Some(match v.as_str() {
                        "primary" | "1" => Strength::Primary,
                        "secondary" | "2" => Strength::Secondary,
                        "tertiary" | "3" => Strength::Tertiary,
                        "quaternary" | "4" => Strength::Quaternary,
                        "identical" | "5" => Strength::Identical,
                        _ => return Err(invalid_locale(raw_locale)),
                    });
                }
                "colcaselevel" => {
                    options.case_level = Some(match v.as_str() {
                        "yes" | "true" => CaseLevel::On,
                        "no" | "false" => CaseLevel::Off,
                        _ => return Err(invalid_locale(raw_locale)),
                    });
                }
                "colalternate" => {
                    options.alternate_handling = Some(match v.as_str() {
                        "shifted" => AlternateHandling::Shifted,
                        "non-ignorable" => AlternateHandling::NonIgnorable,
                        _ => return Err(invalid_locale(raw_locale)),
                    });
                }
                "colmaxvariable" => {
                    options.max_variable = Some(match v.as_str() {
                        "space" => MaxVariable::Space,
                        "punct" => MaxVariable::Punctuation,
                        "symbol" => MaxVariable::Symbol,
                        "currency" => MaxVariable::Currency,
                        _ => return Err(invalid_locale(raw_locale)),
                    });
                }
                "colnumeric" => {
                    legacy_numeric = Some(match v.as_str() {
                        "yes" | "true" => CollationNumericOrdering::True,
                        "no" | "false" => CollationNumericOrdering::False,
                        _ => return Err(invalid_locale(raw_locale)),
                    });
                }
                "colcasefirst" => {
                    legacy_case_first = Some(match v.as_str() {
                        "upper" => CollationCaseFirst::Upper,
                        "lower" => CollationCaseFirst::Lower,
                        "no" | "false" => CollationCaseFirst::False,
                        _ => return Err(invalid_locale(raw_locale)),
                    });
                }
                "collation" => {
                    if normalized.contains("-u-") {
                        normalized.push_str(&format!("-co-{v}"));
                    } else {
                        normalized.push_str(&format!("-u-co-{v}"));
                    }
                }
                "colbackwards" if matches!(v.as_str(), "no" | "false") => {}
                _ => return Err(invalid_locale(raw_locale)),
            }
        }
    }

    let locale = Locale::try_from_str(&normalized).map_err(|_| invalid_locale(raw_locale))?;
    // opcje `strength`, `case_level`, `alternate_handling` i `max_variable` z rozszerzenia `-u-`
    for (key, val) in locale.extensions.unicode.keywords.iter() {
        let v = val.to_string();
        match key.as_str() {
            "ks" => {
                options.strength = Some(match v.as_str() {
                    "level1" => Strength::Primary,
                    "level2" => Strength::Secondary,
                    "level3" => Strength::Tertiary,
                    "level4" => Strength::Quaternary,
                    "identic" => Strength::Identical,
                    _ => return Err(invalid_locale(raw_locale)),
                });
            }
            "kc" => {
                options.case_level = Some(match v.as_str() {
                    "" | "true" => CaseLevel::On,
                    "false" => CaseLevel::Off,
                    _ => return Err(invalid_locale(raw_locale)),
                });
            }
            "ka" => {
                options.alternate_handling = Some(match v.as_str() {
                    "shifted" => AlternateHandling::Shifted,
                    "noignore" => AlternateHandling::NonIgnorable,
                    _ => return Err(invalid_locale(raw_locale)),
                });
            }
            "kv" => {
                options.max_variable = Some(match v.as_str() {
                    "space" => MaxVariable::Space,
                    "punct" => MaxVariable::Punctuation,
                    "symbol" => MaxVariable::Symbol,
                    "currency" => MaxVariable::Currency,
                    _ => return Err(invalid_locale(raw_locale)),
                });
            }
            _ => {}
        }
    }
    let mut prefs = CollatorPreferences::from(&locale);
    if legacy_case_first.is_some() {
        prefs.case_first = legacy_case_first;
    }
    if legacy_numeric.is_some() {
        prefs.numeric_ordering = legacy_numeric;
    }
    Collator::try_new(prefs, options).map_err(|_| invalid_locale(raw_locale))
}

/// `COLLATE` przy typie bez sortowania. `citext` je przyjmuje, ale zmienia ono tylko kolejność małych liter, więc sortowanie po bajtach
/// (`C`, `default`) nie zmienia niczego, a innych nie obsługujemy.
pub fn without_collation(ty: DataType, named: &Collation, pos: usize) -> Result<()> {
    if !ty.folds_case() {
        return Err(sql_err_at("42804", format!("collations are not supported by type {}", ty.shown()), pos));
    }
    if named.is_default() {
        return Ok(());
    }
    Err(sql_err_at("0A000", format!("type {} supports only collations that compare bytes, such as \"C\"", ty.shown()), pos))
}

/// 42704 jak w PostgreSQL (nasze bazy są zawsze w UTF-8).
pub fn unknown(name: &Name) -> Error {
    sql_err_at("42704", format!("collation \"{}\" for encoding \"UTF8\" does not exist", name.text), name.pos)
}

/// Wbudowane reguły bytewise albo nazwy `pg_catalog`.
pub fn is_builtin_bytewise(name: &str) -> bool {
    matches!(name, "default" | "C" | "POSIX" | "C.UTF-8" | "C.utf8" | "ucs_basic" | "pg_c_utf8" | "pg_unicode_fast")
}

/// Czy nazwa jest wbudowanym sortowaniem systemowym (`pg_catalog`), którego nie wolno usunąć?
pub fn is_builtin(name: &str) -> bool {
    is_builtin_bytewise(name) || name == "unicode" || parse_icu_builtin_tag(name).is_some()
}

fn parse_icu_builtin_tag(name: &str) -> Option<&str> {
    let tag = name.strip_suffix("-x-icu")?;
    if tag == "und" {
        return Some(tag);
    }
    let mut parts = tag.split('-');
    let lang = parts.next()?;
    if !(2..=3).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    for sub in parts {
        if sub.is_empty() || !sub.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
    }
    Some(tag)
}

/// Rozpoznaje wbudowane sortowania z `pg_catalog` (`"default"`, `"C"`, `"POSIX"`, `"C.UTF-8"`,
/// `"ucs_basic"`, `"unicode"`, `"<tag>-x-icu"`).
pub fn builtin(name: &str) -> Result<Option<NamedCollation>> {
    if is_builtin_bytewise(name) {
        return Ok(Some(NamedCollation { schema: "pg_catalog".to_string(), name: name.to_string(), collation: Collation::default() }));
    }
    if name == "unicode" {
        return Ok(Some(NamedCollation { schema: "pg_catalog".to_string(), name: "unicode".to_string(), collation: compile_icu("und", true)? }));
    }
    if let Some(tag) = parse_icu_builtin_tag(name)
        && Locale::try_from_str(tag).is_ok()
    {
        return Ok(Some(NamedCollation { schema: "pg_catalog".to_string(), name: name.to_string(), collation: compile_icu(tag, true)? }));
    }
    Ok(None)
}

/// Bajty tekstu małymi literami, znak po znaku jak `lower` w PostgreSQL (`Σ` na końcu słowa to też `σ`).
fn folded(s: &str) -> impl Iterator<Item = u8> {
    s.chars().flat_map(char::to_lowercase).flat_map(|c| {
        let mut buffer = [0; 4];
        let len = c.encode_utf8(&mut buffer).len();
        buffer.into_iter().take(len)
    })
}

impl Collation {
    /// Porównanie po bajtach, do miejsc, które potrzebują referencji.
    pub const DEFAULT: &'static Collation = &Collation(None);

    /// Porównanie małych liter bajt po bajcie (typ `citext`).
    pub fn fold() -> Collation {
        static FOLD: OnceLock<Arc<IcuCollation>> = OnceLock::new();
        let make = || Arc::new(IcuCollation { locale: "citext".into(), deterministic: false, collator: None });
        Collation(Some(FOLD.get_or_init(make).clone()))
    }

    /// Czy to porównanie typu `citext`?
    pub fn is_fold(&self) -> bool {
        self.0.as_ref().is_some_and(|c| c.collator.is_none())
    }

    /// Porównanie, które `ty` ma na stałe.
    pub fn of_type(ty: DataType) -> Collation {
        if ty.folds_case() { Collation::fold() } else { Collation::default() }
    }

    pub fn is_default(&self) -> bool {
        self.0.is_none()
    }

    pub fn is_deterministic(&self) -> bool {
        self.0.as_ref().is_none_or(|c| c.deterministic)
    }

    #[inline]
    pub fn compare_str(&self, a: &str, b: &str) -> Ordering {
        match self.0.as_deref() {
            None => a.cmp(b),
            Some(IcuCollation { collator: None, .. }) => folded(a).cmp(folded(b)),
            Some(IcuCollation { collator: Some(collator), deterministic, .. }) => {
                let o = collator.compare(a, b);
                if o.is_eq() && *deterministic { a.cmp(b) } else { o }
            }
        }
    }

    #[inline]
    pub fn compare_value(&self, a: &Value, b: &Value) -> Ordering {
        if self.0.is_none() {
            return compare(a, b);
        }
        match (a, b) {
            (Value::Text(_) | Value::Char(_), Value::Text(_) | Value::Char(_)) => {
                self.compare_str(a.as_str().unwrap_or_default(), b.as_str().unwrap_or_default())
            }
            (Value::Array(la), Value::Array(rb)) => la.compare_with(rb, self),
            _ => compare(a, b),
        }
    }

    /// Dopisuje napis do klucza B+drzewa: sort key (00 → 00 FF, koniec 00 00) i dla
    /// sortowania deterministycznego dokładne bajty UTF-8 + 00 do rozstrzygania remisów.
    pub fn push_str_key(&self, s: &str, out: &mut Vec<u8>) {
        let Some(c) = &self.0 else {
            out.extend(s.as_bytes());
            out.push(0);
            return;
        };
        let Some(collator) = &c.collator else {
            // tekst nie zawiera zera, więc wystarczy jedno na końcu
            out.extend(folded(s));
            out.push(0);
            return;
        };
        let mut sk = Vec::new();
        let _ = collator.write_sort_key_utf8_to(s.as_bytes(), &mut sk);
        for b in sk {
            out.push(b);
            if b == 0 {
                out.push(0xFF);
            }
        }
        out.extend([0, 0]);
        if c.deterministic {
            out.extend(s.as_bytes());
            out.push(0);
        }
    }

    /// Przeskakuje klucz napisu zapisany przez [`Collation::push_str_key`].
    pub fn skip_str_key(&self, r: &mut Reader<'_>) -> Result<()> {
        let Some(c) = self.0.as_ref().filter(|c| c.collator.is_some()) else {
            return skip_zero(r);
        };
        loop {
            skip_zero(r)?;
            match r.u8()? {
                0 => break,
                0xFF => {}
                _ => return Err(Error::Corruption("malformed table row or catalog entry".into())),
            }
        }
        if c.deterministic {
            skip_zero(r)?;
        }
        Ok(())
    }

    /// `LIKE` zgodny z niedeterministycznym sortowaniem (PostgreSQL 18+).
    pub fn like(&self, text: &str, pattern: &str, escape: Option<char>) -> Result<bool> {
        enum Tok {
            Percent,
            Underscore,
            Literal(String),
        }
        let mut tokens: Vec<Tok> = Vec::new();
        let mut chars = pattern.chars();
        while let Some(c) = chars.next() {
            if Some(c) == escape {
                let next = chars.next().ok_or_else(|| sql_err("22025", "LIKE pattern must not end with escape character"))?;
                match tokens.last_mut() {
                    Some(Tok::Literal(s)) => s.push(next),
                    _ => tokens.push(Tok::Literal(next.to_string())),
                }
            } else if c == '%' {
                if !matches!(tokens.last(), Some(Tok::Percent)) {
                    tokens.push(Tok::Percent);
                }
            } else if c == '_' {
                tokens.push(Tok::Underscore);
            } else {
                match tokens.last_mut() {
                    Some(Tok::Literal(s)) => s.push(c),
                    _ => tokens.push(Tok::Literal(c.to_string())),
                }
            }
        }
        if tokens.is_empty() {
            return Ok(self.compare_str(text, "").is_eq());
        }
        let offsets: Vec<usize> = text.char_indices().map(|(i, _)| i).chain([text.len()]).collect();
        let n = offsets.len() - 1;
        let mut cur = vec![false; n + 1];
        cur[n] = true;
        for tok in tokens.iter().rev() {
            interrupt::check()?;
            let mut next = vec![false; n + 1];
            match tok {
                Tok::Percent => {
                    next[n] = cur[n];
                    for ci in (0..n).rev() {
                        next[ci] = cur[ci] || next[ci + 1];
                    }
                }
                Tok::Underscore => {
                    next[..n].copy_from_slice(&cur[1..]);
                }
                Tok::Literal(lit) => {
                    let valid_ends: Vec<usize> = (0..=n).filter(|&e| cur[e]).collect();
                    for ci in 0..=n {
                        if ci & 63 == 63 {
                            interrupt::check()?;
                        }
                        for &end_ci in &valid_ends {
                            if end_ci >= ci && self.compare_str(&text[offsets[ci]..offsets[end_ci]], lit).is_eq() {
                                next[ci] = true;
                                break;
                            }
                        }
                    }
                }
            }
            if !next.iter().any(|&b| b) {
                return Ok(false);
            }
            cur = next;
        }
        Ok(cur[0])
    }

    /// Pierwsze dopasowanie `needle` w `haystack` (zakres bajtów); dla niedeterministycznych
    /// szuka najkrótszego wycinka od najwcześniejszej pozycji.
    pub fn find_match(&self, haystack: &str, needle: &str) -> Result<Option<(usize, usize)>> {
        if self.is_deterministic() {
            return Ok(haystack.find(needle).map(|i| (i, i + needle.len())));
        }
        if needle.is_empty() {
            return Ok(Some((0, 0)));
        }
        let offsets: Vec<usize> = haystack.char_indices().map(|(i, _)| i).chain([haystack.len()]).collect();
        for (i, &start) in offsets[..offsets.len() - 1].iter().enumerate() {
            interrupt::check()?;
            for &end in &offsets[i + 1..] {
                if self.compare_str(&haystack[start..end], needle).is_eq() {
                    return Ok(Some((start, end)));
                }
            }
        }
        Ok(None)
    }

    pub fn position(&self, s: &str, sub: &str) -> Result<i32> {
        if sub.is_empty() {
            return Ok(1);
        }
        Ok(match self.find_match(s, sub)? {
            Some((byte, _)) => s[..byte].chars().count() as i32 + 1,
            None => 0,
        })
    }

    pub fn replace(&self, s: &str, from: &str, to: &str) -> Result<String> {
        if self.is_deterministic() {
            return Ok(if from.is_empty() { s.to_string() } else { s.replace(from, to) });
        }
        if from.is_empty() || self.compare_str(from, "").is_eq() {
            return Ok(s.to_string());
        }
        let mut out = String::with_capacity(s.len());
        let mut at = 0;
        while at < s.len() {
            interrupt::check()?;
            match self.find_match(&s[at..], from)? {
                Some((start, end)) if end > start => {
                    out.push_str(&s[at..at + start]);
                    out.push_str(to);
                    at += end;
                }
                _ => {
                    out.push_str(&s[at..]);
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }

    pub fn split<'a>(&self, s: &'a str, delim: &str) -> Result<Vec<&'a str>> {
        if self.is_deterministic() {
            return Ok(s.split(delim).collect());
        }
        if delim.is_empty() || self.compare_str(delim, "").is_eq() {
            return Ok(vec![s]);
        }
        let mut out = Vec::new();
        let mut at = 0;
        while at <= s.len() {
            interrupt::check()?;
            match self.find_match(&s[at..], delim)? {
                Some((start, end)) if end > start => {
                    out.push(&s[at..at + start]);
                    at += end;
                }
                _ => {
                    out.push(&s[at..]);
                    break;
                }
            }
        }
        Ok(out)
    }
}

fn skip_zero(r: &mut Reader<'_>) -> Result<()> {
    let corrupt = || Error::Corruption("malformed table row or catalog entry".into());
    let n = r.0.iter().position(|&b| b == 0).ok_or_else(corrupt)?;
    r.bytes(n + 1).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icu_sort_keys_match_compare() {
        let samples = [
            "", "a", "A", "ab", "aB", "Ab", "ą", "Ą", "b", "c", "ć", "e", "é", "e\u{0301}",
            "f2", "f10", "file 1", "file-1", "l", "ł", "ss", "ß", "z", "ź", "ż", "\u{0001}",
        ];
        for (locale, det) in [
            ("und", true),
            ("pl-PL", true),
            ("en-US", false),
            ("und-u-ks-level2", false),
            ("und-u-ks-level2", true),
            ("und-u-ks-level1", false),
            ("und-u-kn-true", false),
            ("und@colStrength=secondary;colCaseLevel=yes", false),
            ("und@colAlternate=shifted;colStrength=primary", false),
        ] {
            let c = compile_icu(locale, det).unwrap();
            for &a in &samples {
                for &b in &samples {
                    let (mut ka, mut kb) = (Vec::new(), Vec::new());
                    c.push_str_key(a, &mut ka);
                    c.push_str_key(b, &mut kb);
                    assert_eq!(ka.cmp(&kb), c.compare_str(a, b), "{locale} det={det}: {a:?} vs {b:?}");
                    let mut r = Reader(&ka);
                    c.skip_str_key(&mut r).unwrap();
                    assert!(r.0.is_empty(), "{locale} det={det}: {a:?} leftover bytes");
                }
            }
        }
    }

    #[test]
    fn nondeterministic_like_and_substrings() {
        let ci = compile_icu("und-u-ks-level2", false).unwrap();
        assert!(ci.like("Hello World", "hello%", Some('\\')).unwrap());
        assert!(ci.like("Café", "café", Some('\\')).unwrap());
        assert!(!ci.like("Cafe", "café", Some('\\')).unwrap());
        assert!(ci.like("e\u{0301}", "É", Some('\\')).unwrap());
        assert!(ci.like("abc", "a_c", Some('\\')).unwrap());
        assert!(ci.like("a%b", "a\\%B", Some('\\')).unwrap());
        assert_eq!(ci.like("a", "a\\", Some('\\')).unwrap_err().sqlstate(), "22025");

        let ai = compile_icu("und-u-ks-level1", false).unwrap();
        assert!(ai.like("Straße", "strasse", Some('\\')).unwrap());
        assert!(ai.like("Café", "cafe", Some('\\')).unwrap());
        assert_eq!(ai.position("Hello World", "WORLD").unwrap(), 7);
        assert_eq!(ai.replace("Foo BAR foo", "foo", "baz").unwrap(), "baz BAR baz");
        assert_eq!(ai.split("a::b::c", "::").unwrap(), vec!["a", "b", "c"]);
    }

    #[test]
    fn polish_and_german_and_numeric_order() {
        let pl = compile_icu("pl-x-icu".strip_suffix("-x-icu").unwrap(), true).unwrap();
        assert_eq!(pl.compare_str("a", "ą"), Ordering::Less);
        assert_eq!(pl.compare_str("ą", "b"), Ordering::Less);
        assert_eq!(pl.compare_str("ł", "m"), Ordering::Less);
        assert_eq!(pl.compare_str("z", "ż"), Ordering::Less);

        let sv = compile_icu("sv", true).unwrap();
        assert_eq!(sv.compare_str("z", "ö"), Ordering::Less);

        let num = compile_icu("en-u-kn-true", false).unwrap();
        assert_eq!(num.compare_str("file2", "file10"), Ordering::Less);
    }
}
