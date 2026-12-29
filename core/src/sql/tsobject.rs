//! Konfiguracje i słowniki pełnego tekstu utworzone przez użytkownika (0.14.0, 26g): `CREATE`, `ALTER` i `DROP TEXT SEARCH ...`, ich zapis w katalogu
//! i wyszukiwanie po nazwie. Co słownik robi ze słowami, opisuje [`super::tsdict`], a wbudowane konfiguracje są w [`super::tsconfig`].
//!
//! Wartość `regconfig` i `regdictionary` to numer obiektu, więc zmiana nazwy niczego w tabelach nie psuje. Definicje leżą w mapie typów wątku
//! ([`super::domain`]), bo potrzebuje ich liczenie wyrażeń, które nie ma dostępu do bazy.
//!
//! W zapisanych tekstach (CHECK, indeksy, widoki...) nazwa obiektu użytkownika jest zawsze ze schematem: dopisują go `names::anchor` i
//! `view::normalize`, a nazwa bez schematu, której nie rozpoznały, jest przy tworzeniu błędem. Nazwa wbudowana wygrywa z każdą inną bez schematu.
//!
//! ```text
//! konfiguracja: klucz [19] schemat 00 nazwa → [1][na każdy z 23 rodzajów tokenów: liczba varint, numery słowników u32 LE][komentarz][oid u32 LE]
//! słownik:      klucz [20] schemat 00 nazwa → [1][rodzaj u8][numer słownika tezaurusa u32 LE, 0 = brak][liczba opcji varint, na każdą nazwa i wartość]
//!                 [SHA-256 treści][komentarz][oid u32 LE]
//! treść list:   klucz [21] oid u32 BE → [liczba varint] i na każdą [numer u8][tekst] (tylko, gdy słownik ma listę z pliku)
//! ```

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Bound as Limit;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::ast::{ConfigChange, Name, ObjectName};
use super::catalog::{self, Comment, put_str};
use super::codec::{Reader, put_varint};
use super::exec::{Env, set_detail};
use super::extension::unaccent::{self, Unaccent};
use super::expr::{Bound, parse_regclass};
use super::oid::{Reg, RegKind};
use super::privileges::{self, Object};
use super::routine::{self, Target};
use super::tsconfig::{self, Builtin, Config};
use super::tsdict::{Engine, Ready, Template, is_option};
use super::tsparse::Kind;
use super::types::Value;
use super::{ddl, domain, extension, names, operator, pg, temp, view, zone};
use crate::btree::{BTree, Iter, Root, Source, prefix_end};
use crate::cache::lock;
use crate::error::{Error, Result, SqlError, sql_err, sql_err_at};
use crate::pager::{PageRead, PageWrite, WriteView};
use crate::sync::{Arc, Mutex, OnceLock, Weak};

pub const CONFIG_TAG: u8 = 19;
pub const DICTIONARY_TAG: u8 = 20;
pub(super) const CONTENT_TAG: u8 = 21;
const VERSION: u8 = 1;
const KINDS: usize = Kind::ALL.len();
/// Największy plik z listą słów.
const MAX_FILE: u64 = 64 << 20;
/// Katalog z listami słów obok pliku bazy, jak w PostgreSQL.
pub const DIRECTORY: &str = "tsearch_data";

/// Rodzaj obiektu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    Configuration,
    Dictionary,
}

impl What {
    pub fn shown(self) -> &'static str {
        if self == What::Configuration { "text search configuration" } else { "text search dictionary" }
    }

    pub fn key(self, schema: &str, name: &str) -> Vec<u8> {
        catalog::obj_key(if self == What::Configuration { CONFIG_TAG } else { DICTIONARY_TAG }, schema, name)
    }

    pub fn reg(self) -> RegKind {
        if self == What::Configuration { RegKind::Config } else { RegKind::Dictionary }
    }

    pub fn of(kind: RegKind) -> Option<What> {
        match kind {
            RegKind::Config => Some(What::Configuration),
            RegKind::Dictionary => Some(What::Dictionary),
            _ => None,
        }
    }

    /// Numer wbudowanego obiektu o tej nazwie.
    pub fn builtin(self, name: &str) -> Option<u32> {
        match self {
            What::Configuration => tsconfig::configurations().find(|c| c.0 == name).map(|c| c.1),
            What::Dictionary => tsconfig::dictionaries().find(|d| d.0 == name).map(|d| d.1),
        }
    }

    pub fn builtin_name(self, oid: u32) -> Option<String> {
        match self {
            What::Configuration => tsconfig::configurations().find(|c| c.1 == oid).map(|c| c.0.into()),
            What::Dictionary => tsconfig::dictionaries().find(|d| d.1 == oid).map(|d| d.0),
        }
    }

    pub fn missing(self, name: &str) -> Error {
        sql_err("42704", format!("{} \"{name}\" does not exist", self.shown()))
    }
}

/// Konfiguracja użytkownika: słowniki dla każdego rodzaju tokenu.
#[derive(Debug, Clone)]
pub struct TextConfig {
    pub schema: String,
    pub name: String,
    /// Numery słowników według [`Kind::index`].
    pub map: Vec<Vec<u32>>,
    /// To samo z gotowymi słownikami.
    pub engines: Vec<Vec<(u32, Ready)>>,
    pub comment: Comment,
    pub oid: u32,
}

#[derive(Debug, Clone)]
pub struct TextDictionary {
    pub schema: String,
    pub name: String,
    pub template: Template,
    /// Nazwy małymi literami. Opcja `dictionary` tezaurusa ma zawsze obecną nazwę słownika `sub`.
    pub options: Vec<(String, String)>,
    /// Słownik, przez który tezaurus przepuszcza swoje słowa; `0` = nie dotyczy.
    pub sub: u32,
    digest: [u8; 32],
    pub engine: Ready,
    pub comment: Comment,
    pub oid: u32,
}

/// Wszystkie obiekty użytkownika.
#[derive(Debug, Clone, Default)]
pub struct TextObjects {
    pub configs: Vec<Arc<TextConfig>>,
    pub dictionaries: Vec<Arc<TextDictionary>>,
}

/// Obiekt dowolnego rodzaju: schemat, nazwa, numer i komentarz.
#[derive(Debug, Clone)]
pub enum TextObject {
    Configuration(TextConfig),
    Dictionary(TextDictionary),
}

impl TextObject {
    fn what(&self) -> What {
        if let TextObject::Configuration(_) = self { What::Configuration } else { What::Dictionary }
    }

    pub fn schema(&self) -> &str {
        match self {
            TextObject::Configuration(c) => &c.schema,
            TextObject::Dictionary(d) => &d.schema,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            TextObject::Configuration(c) => &c.name,
            TextObject::Dictionary(d) => &d.name,
        }
    }

    pub fn oid(&self) -> u32 {
        match self {
            TextObject::Configuration(c) => c.oid,
            TextObject::Dictionary(d) => d.oid,
        }
    }

    pub fn key(&self) -> Vec<u8> {
        self.what().key(self.schema(), self.name())
    }

    /// Jak w komunikatach: `text search configuration nasza`.
    pub fn shown(&self) -> String {
        format!("{} {}", self.what().shown(), catalog::display_object(self.schema(), self.name()))
    }

    pub fn with_comment(mut self, text: Comment) -> TextObject {
        match &mut self {
            TextObject::Configuration(c) => c.comment = text,
            TextObject::Dictionary(d) => d.comment = text,
        }
        self
    }

    fn place(&mut self, schema: &str, name: &str) {
        let (s, n) = match self {
            TextObject::Configuration(c) => (&mut c.schema, &mut c.name),
            TextObject::Dictionary(d) => (&mut d.schema, &mut d.name),
        };
        (*s, *n) = (schema.into(), name.into());
    }

    pub fn save(&self, w: &mut WriteView) -> Result<()> {
        match self {
            TextObject::Configuration(c) => save_config(w, c),
            TextObject::Dictionary(d) => save_dictionary(w, d, None),
        }
    }
}

impl TextObjects {
    pub fn is_empty(&self) -> bool {
        self.configs.is_empty() && self.dictionaries.is_empty()
    }

    pub fn oids(&self) -> impl Iterator<Item = u32> + '_ {
        self.configs.iter().map(|c| c.oid).chain(self.dictionaries.iter().map(|d| d.oid))
    }

    /// Schemat, nazwa i numer obiektów tego rodzaju.
    pub fn list(&self, what: What) -> Vec<(&str, &str, u32)> {
        match what {
            What::Configuration => self.configs.iter().map(|c| (&*c.schema, &*c.name, c.oid)).collect(),
            What::Dictionary => self.dictionaries.iter().map(|d| (&*d.schema, &*d.name, d.oid)).collect(),
        }
    }

    pub fn object(&self, what: What, oid: u32) -> Option<TextObject> {
        match what {
            What::Configuration => self.configs.iter().find(|c| c.oid == oid).map(|c| TextObject::Configuration((**c).clone())),
            What::Dictionary => self.dictionaries.iter().find(|d| d.oid == oid).map(|d| TextObject::Dictionary((**d).clone())),
        }
    }

    /// Wszystkie obiekty z tego schematu; konfiguracje i tezaurusy przed tym, z czego korzystają.
    pub fn in_schema(&self, schema: &str) -> Vec<TextObject> {
        let configs = self.configs.iter().map(|c| TextObject::Configuration((**c).clone()));
        let mut dictionaries: Vec<_> = self.dictionaries.iter().map(|d| (**d).clone()).collect();
        dictionaries.sort_by_key(|d| d.sub == 0);
        configs.chain(dictionaries.into_iter().map(TextObject::Dictionary)).filter(|o| o.schema() == schema).collect()
    }

    /// Nazwa do pokazania w opisie innego obiektu (np. opcja `Dictionary`).
    fn name_of(&self, what: What, oid: u32) -> String {
        if let Some(n) = what.builtin_name(oid) {
            return n;
        }
        let found = self.list(what).into_iter().find(|o| o.2 == oid);
        found.map_or_else(|| oid.to_string(), |(s, n, _)| qualified(s, n))
    }
}

fn qualified(schema: &str, name: &str) -> String {
    format!("{}.{}", super::parser::quote_ident(schema), super::parser::quote_ident(name))
}

// ---------------------------------------------------------------- katalog

fn corrupt() -> Error {
    Error::Corruption("malformed catalog entry of a text search object".into())
}

fn read_u32(r: &mut Reader) -> Result<u32> {
    Ok(u32::from_le_bytes(r.array()?))
}

fn save_config<P: PageWrite>(p: &mut P, c: &TextConfig) -> Result<()> {
    let oid = catalog::assigned(p, c.oid)?;
    let mut out = vec![VERSION];
    for list in &c.map {
        put_varint(&mut out, list.len() as u64);
        list.iter().for_each(|d| out.extend_from_slice(&d.to_le_bytes()));
    }
    catalog::put_comment(&mut out, &c.comment);
    out.extend_from_slice(&oid.to_le_bytes());
    BTree::new(&mut *p, Root::Catalog).insert(&What::Configuration.key(&c.schema, &c.name), &out)?;
    p.header_mut().schema_version += 1;
    Ok(())
}

pub(super) fn decode_config(schema: &str, name: &str, data: &[u8]) -> Result<TextConfig> {
    let mut r = Reader(data);
    if r.u8()? != VERSION {
        return Err(corrupt());
    }
    let mut map = Vec::with_capacity(KINDS);
    for _ in 0..KINDS {
        let n = r.len()?;
        map.push((0..n).map(|_| read_u32(&mut r)).collect::<Result<Vec<_>>>()?);
    }
    let comment = catalog::read_comment(&mut r)?;
    let oid = catalog::read_oid(&mut r, &corrupt)?;
    r.finish()?;
    Ok(TextConfig { schema: schema.into(), name: name.into(), map, engines: Vec::new(), comment, oid })
}

pub(super) fn content_key(oid: u32) -> Vec<u8> {
    [&[CONTENT_TAG], &oid.to_be_bytes()[..]].concat()
}

/// Zapisuje słownik. `content` = nowa treść list z plików (`None` = bez zmian).
fn save_dictionary<P: PageWrite>(p: &mut P, d: &TextDictionary, content: Option<&[(u8, String)]>) -> Result<()> {
    let oid = catalog::assigned(p, d.oid)?;
    let mut digest = d.digest;
    if let Some(list) = content {
        let mut out = Vec::new();
        put_varint(&mut out, list.len() as u64);
        for (slot, text) in list {
            out.push(*slot);
            put_str(&mut out, text);
        }
        digest = Sha256::digest(&out).into();
        let mut cat = BTree::new(&mut *p, Root::Catalog);
        if list.is_empty() { cat.delete(&content_key(oid)).map(drop)? } else { cat.insert(&content_key(oid), &out)? }
    }
    let mut out = vec![VERSION, d.template.code()];
    out.extend_from_slice(&d.sub.to_le_bytes());
    put_varint(&mut out, d.options.len() as u64);
    for (name, value) in &d.options {
        put_str(&mut out, name);
        put_str(&mut out, value);
    }
    out.extend_from_slice(&digest);
    catalog::put_comment(&mut out, &d.comment);
    out.extend_from_slice(&oid.to_le_bytes());
    BTree::new(&mut *p, Root::Catalog).insert(&What::Dictionary.key(&d.schema, &d.name), &out)?;
    p.header_mut().schema_version += 1;
    Ok(())
}

fn not_ready() -> SqlError {
    match sql_err("XX000", "text search dictionary was not loaded") {
        Error::Sql(e) => *e,
        _ => unreachable!("sql_err gives an SQL error"),
    }
}

pub(super) fn decode_dictionary(schema: &str, name: &str, data: &[u8]) -> Result<TextDictionary> {
    let mut r = Reader(data);
    if r.u8()? != VERSION {
        return Err(corrupt());
    }
    let code = r.u8()?;
    let template = Template::ALL.into_iter().find(|t| t.code() == code).ok_or_else(corrupt)?;
    let sub = read_u32(&mut r)?;
    let n = r.len()?;
    let options = (0..n).map(|_| Ok((r.string()?, r.string()?))).collect::<Result<Vec<_>>>()?;
    let digest = r.array()?;
    let comment = catalog::read_comment(&mut r)?;
    let oid = catalog::read_oid(&mut r, &corrupt)?;
    r.finish()?;
    if (template == Template::Thesaurus) != (sub != 0) || template.check(&options).is_err() {
        return Err(corrupt());
    }
    Ok(TextDictionary { schema: schema.into(), name: name.into(), template, options, sub, digest, engine: Err(not_ready()), comment, oid })
}

pub(super) fn content(p: &mut dyn PageRead, d: &TextDictionary) -> Result<Vec<(u8, String)>> {
    let data = BTree::new(p, Root::Catalog).get(&content_key(d.oid))?.unwrap_or_else(|| vec![0]);
    let digest: [u8; 32] = Sha256::digest(&data).into();
    if digest != d.digest {
        return Err(Error::Corruption(format!("word lists of text search dictionary \"{}\" are damaged", d.name)));
    }
    let mut r = Reader(&data);
    let n = r.len()?;
    let list = (0..n).map(|_| Ok((r.u8()?, r.string()?))).collect::<Result<Vec<_>>>()?;
    r.finish()?;
    Ok(list)
}

fn entries(p: &mut dyn PageRead, tag: u8) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let prefix = &[tag];
    let mut it = Iter::new(Source::Borrowed(p), Root::Catalog, Limit::Included(prefix), Limit::Unbounded);
    it.set_end(prefix_end(prefix));
    it.collect()
}

fn named(key: &[u8], tag: u8) -> Result<(&str, &str)> {
    if key.first() != Some(&tag) {
        return Err(corrupt());
    }
    let (schema, name) = catalog::parts_of_key(key).map_err(|_| corrupt())?;
    let name = std::str::from_utf8(name).map_err(|_| corrupt())?;
    if schema.is_empty() || name.is_empty() { Err(corrupt()) } else { Ok((schema, name)) }
}

type EngineCache = Mutex<HashMap<[u8; 32], Weak<Engine>>>;

/// Gotowy słownik z pamięci albo zbudowany z opisu. Klucz to skrót wszystkiego, od czego zależy wynik, więc zmiana innego obiektu w schemacie nie
/// każe czytać dużej listy od nowa.
fn prepare(p: &mut dyn PageRead, d: &TextDictionary, sub: Option<(&[u8; 32], Ready)>) -> Result<([u8; 32], Ready)> {
    static CACHE: OnceLock<EngineCache> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    let mut h = Sha256::new();
    h.update([d.template.code()]);
    for (name, value) in d.options.iter().filter(|o| o.0 != "dictionary") {
        for part in [name, value] {
            h.update((part.len() as u64).to_le_bytes());
            h.update(part);
        }
    }
    h.update(d.digest);
    let sub = match sub {
        None => None,
        Some((key, ready)) => {
            h.update(key);
            match ready {
                Ok(e) => Some(e),
                Err(e) => return Ok((h.finalize().into(), Err(e))),
            }
        }
    };
    let key: [u8; 32] = h.finalize().into();
    if let Some(e) = lock(cache).get(&key).and_then(Weak::upgrade) {
        return Ok((key, Ok(e)));
    }
    let lists = content(p, d)?;
    let built = Engine::build(d.template, &d.options, &|slot| lists.iter().find(|l| l.0 == slot).map(|l| l.1.clone()), sub);
    Ok(match built {
        Ok(e) => {
            let e = Arc::new(e);
            let mut cache = lock(cache);
            cache.retain(|_, w| w.strong_count() > 0);
            cache.insert(key, Arc::downgrade(&e));
            (key, Ok(e))
        }
        Err(Error::Sql(e)) => (key, Err(*e)),
        Err(e) => return Err(e),
    })
}

/// Słowniki z ostatniego wczytania. Transakcja, która zmieniła schemat, czyta go przy każdej instrukcji i nikt inny by ich między instrukcjami nie
/// trzymał, a zbudowanie dużego słownika `ispell` trwa kilkadziesiąt milisekund.
static RECENT: Mutex<Vec<Arc<Engine>>> = Mutex::new(Vec::new());

/// Wczytuje wszystkie konfiguracje i słowniki.
pub fn load(p: &mut dyn PageRead) -> Result<TextObjects> {
    let mut raw = Vec::new();
    for (k, v) in entries(&mut *p, DICTIONARY_TAG)? {
        let (schema, name) = named(&k, DICTIONARY_TAG)?;
        raw.push(decode_dictionary(schema, name, &v)?);
    }
    let mut ready: HashMap<u32, ([u8; 32], Ready)> = HashMap::new();
    // tezaurus potrzebuje gotowego słownika, a sam nie może nim być
    raw.sort_by_key(|d| d.sub != 0);
    let names = TextObjects { configs: Vec::new(), dictionaries: raw.iter().map(|d| Arc::new(d.clone())).collect() };
    let mut out = TextObjects::default();
    for mut d in raw {
        let sub = match d.sub {
            0 => None,
            oid => match (tsconfig::dictionary(oid), ready.get(&oid)) {
                (Some(e), _) => Some(([oid as u8; 32], Ok(e))),
                (None, Some((key, r))) if names.object(What::Dictionary, oid).is_some_and(|o| matches!(o, TextObject::Dictionary(s) if s.sub == 0)) => Some((*key, r.clone())),
                _ => return Err(corrupt()),
            },
        };
        if d.sub != 0 {
            let name = names.name_of(What::Dictionary, d.sub);
            d.options.iter_mut().filter(|o| o.0 == "dictionary").for_each(|o| o.1.clone_from(&name));
        }
        let (key, engine) = prepare(&mut *p, &d, sub.as_ref().map(|(k, r)| (k, r.clone())))?;
        ready.insert(d.oid, (key, engine.clone()));
        d.engine = engine;
        out.dictionaries.push(Arc::new(d));
    }
    if !out.dictionaries.is_empty() {
        let engines = out.dictionaries.iter().filter_map(|d| d.engine.clone().ok()).collect();
        // poprzednie zwalniają się dopiero po oddaniu blokady
        let _before = std::mem::replace(&mut *lock(&RECENT), engines);
    }
    out.dictionaries.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
    for (k, v) in entries(&mut *p, CONFIG_TAG)? {
        let (schema, name) = named(&k, CONFIG_TAG)?;
        let mut c = decode_config(schema, name, &v)?;
        for list in &c.map {
            let engine = |oid: &u32| match tsconfig::dictionary(*oid) {
                Some(e) => Ok((*oid, Ok(e))),
                None => ready.get(oid).map(|r| (*oid, r.1.clone())).ok_or_else(corrupt),
            };
            c.engines.push(list.iter().map(engine).collect::<Result<_>>()?);
        }
        out.configs.push(Arc::new(c));
    }
    Ok(out)
}

/// Zgodność opisów ze sobą i z listami słów (dla `check_integrity`).
pub fn check(p: &mut dyn PageRead, schemas: &dyn Fn(&str) -> bool) -> Result<()> {
    let all = load(&mut *p)?;
    let lost = |what: What, name: &str| Error::Corruption(format!("{} \"{name}\" belongs to a missing schema", what.shown()));
    for what in [What::Configuration, What::Dictionary] {
        for (schema, name, _) in all.list(what) {
            if !schemas(schema) {
                return Err(lost(what, name));
            }
        }
    }
    for d in &all.dictionaries {
        if let Err(e) = &d.engine {
            return Err(Error::Corruption(format!("text search dictionary \"{}\" cannot be used: {}", d.name, e.message)));
        }
        content(&mut *p, d)?;
    }
    for (k, _) in entries(p, CONTENT_TAG)? {
        let oid = k.get(1..).and_then(|b| <[u8; 4]>::try_from(b).ok()).map(u32::from_be_bytes);
        if !all.dictionaries.iter().any(|d| Some(d.oid) == oid) {
            return Err(Error::Corruption("word lists without their text search dictionary".into()));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- nazwy w wątku

thread_local! {
    /// `search_path` instrukcji, gdy baza ma własne konfiguracje albo słowniki.
    static PATH: RefCell<Option<Arc<[String]>>> = const { RefCell::new(None) };
    /// Wiązany tekst jest dopiero zapisywany, więc nazwy bez schematu znaczą jeszcze to, co w sesji ([`first_reading`]).
    static FRESH: Cell<bool> = const { Cell::new(false) };
}

pub struct InPath(Option<Arc<[String]>>);

impl Drop for InPath {
    fn drop(&mut self) {
        PATH.replace(self.0.take());
    }
}

/// Definicje z aktywnej mapy typów; `None` = baza nie ma żadnych.
pub fn active() -> Option<Arc<TextObjects>> {
    domain::has_map().then(|| domain::active(|m| m.texts.clone())).flatten()
}

/// Ustawia ścieżkę, według której instrukcja szuka konfiguracji i słowników. Wołać po ustawieniu mapy typów; bez własnych obiektów nic nie robi.
#[must_use]
pub fn in_path(path: &[String]) -> Option<InPath> {
    active().map(|_| InPath(PATH.replace(Some(path.into()))))
}

/// Obiekty zmieniły się w trakcie instrukcji: dalsza jej część ma je znaleźć na swojej ścieżce.
pub fn set_path(path: &[String]) {
    if active().is_some() {
        PATH.set(Some(path.into()));
    }
}

/// Ścieżka do przechowania w wyniku czytanym po kawałku.
pub fn current_path() -> Option<Arc<[String]>> {
    if domain::has_map() { PATH.with_borrow(Clone::clone) } else { None }
}

pub struct Fresh(bool);

impl Drop for Fresh {
    fn drop(&mut self) {
        FRESH.set(self.0);
    }
}

/// Pierwsze wiązanie zapytania widoku: schematy w jego tekście pojawią się dopiero po nim.
#[must_use]
pub fn first_reading() -> Fresh {
    Fresh(FRESH.replace(true))
}

/// Obiekt użytkownika o tej nazwie, widoczny na ścieżce sesji: jego schemat i numer.
pub fn visible(what: What, name: &str) -> Option<(String, u32)> {
    let all = active()?;
    if what.builtin(name).is_some() {
        return None;
    }
    let list = all.list(what);
    let path = PATH.with_borrow(Clone::clone);
    let default = [catalog::DEFAULT_SCHEMA.to_string()];
    let path = path.as_deref().unwrap_or(&default);
    path.iter().find_map(|s| list.iter().find(|o| o.0 == s && o.1 == name)).map(|o| (o.0.to_string(), o.2))
}

/// Numer obiektu o tej nazwie; `None` = nie ma takiego.
fn find(what: What, schema: Option<&str>, name: &str) -> Result<Option<u32>> {
    if matches!(schema, None | Some(pg::PG_CATALOG))
        && let Some(oid) = what.builtin(name)
    {
        return Ok(Some(oid));
    }
    let Some(all) = active() else { return Ok(None) };
    let found = match schema {
        Some(s) => all.list(what).into_iter().find(|o| o.0 == s && o.1 == name).map(|o| (s.to_string(), o.2)),
        None => {
            if zone::is_stored()
                && !FRESH.get()
                && let Some((s, ..)) = all.list(what).into_iter().find(|o| o.1 == name)
            {
                let e = sql_err("0A000", format!("{} \"{name}\" must be written with its schema in a stored expression", what.shown()));
                return Err(e.with_hint(format!("Write '{}'::{}.", qualified(s, name), what.reg().name())));
            }
            visible(what, name)
        }
    };
    if let Some((s, _)) = &found {
        operator::trace(|| what.key(s, name));
    }
    Ok(found.map(|f| f.1))
}

/// Tekst wartości `regconfig` albo `regdictionary`: ze schematem, gdy sama nazwa znaczyłaby co innego.
fn text_of(what: What, oid: u32) -> String {
    if oid == 0 {
        return "-".into();
    }
    if let Some(n) = what.builtin_name(oid) {
        return n;
    }
    let all = active();
    match all.iter().flat_map(|a| a.list(what)).find(|o| o.2 == oid) {
        None => oid.to_string(),
        Some((_, n, _)) if visible(what, n).is_some_and(|v| v.1 == oid) => super::parser::quote_ident(n),
        Some((s, n, _)) => qualified(s, n),
    }
}

pub fn value(what: What, oid: u32) -> Value {
    Value::Reg(Box::new(Reg { kind: what.reg(), oid, text: text_of(what, oid).into() }))
}

/// `'nazwa'::regconfig`: nazwa, numer albo `-`.
pub fn parse(what: What, text: &str) -> Result<Value> {
    let t = text.trim();
    if t == "-" {
        return Ok(value(what, 0));
    }
    if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
        let range = || sql_err("22003", format!("value \"{text}\" is out of range for type oid"));
        return t.parse().map(|oid| value(what, oid)).map_err(|_| range());
    }
    let (schema, name) = parse_regclass(text)?;
    find(what, schema.as_deref(), &name)?.map(|oid| value(what, oid)).ok_or_else(|| what.missing(text))
}

impl Config {
    pub(crate) fn by_oid(oid: u32) -> Result<Config> {
        if let Some(b) = Builtin::by_oid(oid) {
            return Ok(Config::Builtin(b));
        }
        let found = active().and_then(|a| a.configs.iter().find(|c| c.oid == oid).cloned());
        found.map(Config::User).ok_or_else(|| What::Configuration.missing(&oid.to_string()))
    }

    /// Konfiguracja podana ze schematem (argument `tsvector_update_trigger`).
    pub(crate) fn named(schema: &str, name: &str) -> Result<Option<Config>> {
        find(What::Configuration, Some(schema), name)?.map(Config::by_oid).transpose()
    }
}

/// Gotowy słownik o tym numerze.
pub fn engine(oid: u32) -> Result<Arc<Engine>> {
    if let Some(e) = tsconfig::dictionary(oid) {
        return Ok(e);
    }
    let all = active();
    let found = all.as_ref().and_then(|a| a.dictionaries.iter().find(|d| d.oid == oid));
    let found = found.ok_or_else(|| What::Dictionary.missing(&oid.to_string()))?;
    found.engine.clone().map_err(|e| Error::Sql(Box::new(e)))
}

/// Ustawienie `default_text_search_config`: pełna nazwa; `None` = `pg_catalog.english`.
pub fn default_setting(value: &str, path: &[String]) -> Result<Option<Arc<str>>> {
    let _path = in_path(path);
    let invalid = || super::settings::invalid("default_text_search_config", value);
    let (schema, name) = parse_regclass(value).map_err(|_| invalid())?;
    match find(What::Configuration, schema.as_deref(), &name)? {
        None => Err(invalid()),
        Some(oid) if What::Configuration.builtin(ENGLISH) == Some(oid) => Ok(None),
        Some(_) if matches!(schema.as_deref(), None | Some(pg::PG_CATALOG)) && What::Configuration.builtin(&name).is_some() => Ok(Some(qualified(pg::PG_CATALOG, &name).into())),
        Some(_) => {
            let schema = schema.or_else(|| visible(What::Configuration, &name).map(|v| v.0)).unwrap_or_default();
            Ok(Some(qualified(&schema, &name).into()))
        }
    }
}

const ENGLISH: &str = "english";
/// Domyślna wartość `default_text_search_config`.
pub const DEFAULT_CONFIG: &str = "pg_catalog.english";

/// Konfiguracja, której używają funkcje bez niej podanej.
pub fn current_config() -> Result<Value> {
    let set = zone::text_config();
    let name = set.as_deref().unwrap_or(DEFAULT_CONFIG);
    let (schema, name) = parse_regclass(name)?;
    let shown = || What::Configuration.missing(&qualified(schema.as_deref().unwrap_or_default(), &name));
    find(What::Configuration, schema.as_deref(), &name)?.map(|oid| value(What::Configuration, oid)).ok_or_else(shown)
}

/// Czy wynik wyrażenia zależy od konfiguracji albo słowników?
pub fn reads_text(e: &Bound) -> bool {
    e.any(&|e| matches!(e, Bound::Ts(_) | Bound::User(_)) || e.any_check(&reads_text))
}

// ---------------------------------------------------------------- instrukcje

/// Obiekt użytkownika o tej nazwie; `None` = nie ma go albo jest wbudowany.
pub fn resolve(w: &mut WriteView, env: Env, what: What, name: &ObjectName) -> Result<Option<TextObject>> {
    let real = match &name.schema {
        Some(s) if s.text == pg::PG_CATALOG => return Ok(None),
        Some(s) => Some(ddl::require_existing_schema(w, env, s)?),
        None => None,
    };
    let all = load(&mut *w)?;
    let hit = |schema: &str| all.list(what).into_iter().find(|o| o.0 == schema && o.1 == name.name.text).and_then(|o| all.object(what, o.2));
    Ok(match real {
        Some(s) => hit(&s),
        None if what.builtin(&name.name.text).is_some() => None,
        None => env.search_path().iter().filter(|s| !temp::skipped(s)).find_map(|s| hit(s)),
    })
}

fn is_builtin(what: What, name: &ObjectName) -> bool {
    matches!(name.schema_str(), None | Some(pg::PG_CATALOG)) && what.builtin(&name.name.text).is_some()
}

/// Obiekt użytkownika do zmiany.
pub fn required(w: &mut WriteView, env: Env, what: What, name: &ObjectName) -> Result<TextObject> {
    if is_builtin(what, name) {
        return Err(sql_err_at("0A000", format!("cannot change built-in {} \"{}\"", what.shown(), name.name.text), name.pos()));
    }
    resolve(w, env, what, name)?.ok_or_else(|| missing(what, name))
}

fn missing(what: What, name: &ObjectName) -> Error {
    let shown = name.schema_str().map_or_else(|| name.name.text.clone(), |s| format!("{s}.{}", name.name.text));
    sql_err_at("42704", format!("{} \"{shown}\" does not exist", what.shown()), name.pos())
}

/// Numer obiektu podanego w instrukcji, także wbudowanego.
fn reference(w: &mut WriteView, env: Env, what: What, name: &ObjectName) -> Result<u32> {
    if is_builtin(what, name)
        && let Some(oid) = what.builtin(&name.name.text)
    {
        return Ok(oid);
    }
    resolve(w, env, what, name)?.map(|o| o.oid()).ok_or_else(|| missing(what, name))
}

/// Schemat dla nowego obiektu; sprawdza, że nazwa jest wolna.
fn vacant(w: &mut WriteView, env: Env, what: What, name: &ObjectName) -> Result<String> {
    let schema = ddl::target_schema(w, env, name)?;
    if catalog::has_key(&mut *w, &what.key(&schema, &name.name.text))? {
        // PostgreSQL trafia tu na swój indeks unikalny, stąd kod 23505
        return Err(sql_err_at("23505", format!("{} \"{}\" already exists", what.shown(), name.name.text), name.pos()));
    }
    Ok(schema)
}

/// Po zmianie, od której zależy wynik wyszukiwania: nowe mapy typów i indeksy na wyrażeniach, które z niej korzystają.
fn refresh(w: &mut WriteView, env: Env, rebuild: bool) -> Result<()> {
    ddl::refresh_types(w, env)?;
    for d in load(&mut *w)?.dictionaries {
        if let Err(e) = &d.engine {
            return Err(Error::Sql(Box::new(e.clone())));
        }
    }
    if rebuild { routine::rebuild_text_indexes(w, env) } else { Ok(()) }
}

pub fn create_config(w: &mut WriteView, env: Env, name: &ObjectName, copy: Option<&ObjectName>) -> Result<()> {
    let schema = vacant(w, env, What::Configuration, name)?;
    let map = match copy {
        None => vec![Vec::new(); KINDS],
        Some(from) => {
            let oid = reference(w, env, What::Configuration, from)?;
            match Builtin::by_oid(oid) {
                Some(b) => Kind::ALL.iter().map(|k| b.dictionary_for(*k).into_iter().collect()).collect(),
                None => load(&mut *w)?.configs.iter().find(|c| c.oid == oid).map(|c| c.map.clone()).unwrap_or_default(),
            }
        }
    };
    let c = TextConfig { schema, name: name.name.text.clone(), map, engines: Vec::new(), comment: None, oid: 0 };
    save_config(w, &c)?;
    privileges::created(w, &What::Configuration.key(&c.schema, &c.name))?;
    refresh(w, env, false)
}

/// Numery rodzajów tokenów z listy `FOR`, bez powtórzeń.
fn kinds(names: &[Name]) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    for n in names {
        let i = Kind::ALL.iter().position(|k| k.names().0 == n.text);
        let i = i.ok_or_else(|| sql_err_at("22023", format!("token type \"{}\" does not exist", n.text), n.pos))?;
        if !out.contains(&i) {
            out.push(i);
        }
    }
    Ok(out)
}

pub fn alter_config(w: &mut WriteView, env: Env, name: &ObjectName, change: &ConfigChange) -> Result<()> {
    let TextObject::Configuration(mut c) = required(w, env, What::Configuration, name)? else { return Err(corrupt()) };
    match change {
        ConfigChange::Set { tokens, dictionaries, add } => {
            let tokens = kinds(tokens)?;
            let list = dictionaries.iter().map(|d| reference(w, env, What::Dictionary, d)).collect::<Result<Vec<_>>>()?;
            for t in tokens {
                if *add && !c.map[t].is_empty() {
                    return Err(sql_err("23505", format!("mapping for token type \"{}\" already exists", Kind::ALL[t].names().0)));
                }
                c.map[t].clone_from(&list);
            }
        }
        ConfigChange::Replace { tokens, old, new } => {
            let tokens = tokens.as_ref().map(|t| kinds(t)).transpose()?;
            let (old, new) = (reference(w, env, What::Dictionary, old)?, reference(w, env, What::Dictionary, new)?);
            for (t, list) in c.map.iter_mut().enumerate() {
                if tokens.as_ref().is_none_or(|k| k.contains(&t)) {
                    list.iter_mut().filter(|d| **d == old).for_each(|d| *d = new);
                }
            }
        }
        ConfigChange::Drop { tokens, if_exists } => {
            for t in kinds(tokens)? {
                if c.map[t].is_empty() {
                    let message = format!("mapping for token type \"{}\" does not exist", Kind::ALL[t].names().0);
                    if !*if_exists {
                        return Err(sql_err("42704", message));
                    }
                    routine::emit_notice(super::Notice { code: "00000", message: format!("{message}, skipping"), detail: None, hint: None });
                }
                c.map[t].clear();
            }
        }
    }
    save_config(w, &c)?;
    refresh(w, env, true)
}

/// Treść list z plików, na które wskazują opcje. `kept` = treść zapisana wcześniej, gdy pliku już nie ma.
fn read_lists(env: Env, template: Template, options: &[(String, String)], kept: &dyn Fn(u8, &str) -> Option<String>) -> Result<Vec<(u8, String)>> {
    let mut out = Vec::new();
    for s in template.sources() {
        let Some((_, name)) = options.iter().find(|o| is_option(&o.0, s.file)) else { continue };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
            return Err(sql_err("22023", format!("invalid text search configuration file name \"{name}\"")));
        }
        let file = format!("{name}.{}", s.extension);
        let inline = s.inline;
        let own = env.shared.text_directory().map(|d| read_file(&d.join(&file), s.what)).transpose()?.flatten();
        let builtin = || match template {
            Template::Unaccent => (name == unaccent::NAME).then(unaccent::rules),
            _ => (s.slot == 1).then(|| tsconfig::stop_file(name)).flatten().map(String::from),
        };
        let text = own.or_else(|| kept(s.slot, name)).or_else(builtin).ok_or_else(|| {
            let e = sql_err("F0000", format!("could not open {} \"{DIRECTORY}/{file}\": No such file or directory", s.what));
            e.with_hint(match env.shared.text_directory() {
                Some(_) => format!("Put the file in the directory \"{DIRECTORY}\" next to the database file, or give the list in the option {inline}."),
                None => format!("A database in memory has no directory for such files. Give the list in the option {inline}."),
            })
        })?;
        out.push((s.slot, text));
    }
    Ok(out)
}

fn read_file(path: &Path, what: &str) -> Result<Option<String>> {
    let failed = |e: std::io::Error| sql_err("F0000", format!("could not read {what} \"{}\": {e}", path.display()));
    let size = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(e)),
    };
    if size > MAX_FILE {
        return Err(sql_err("54000", format!("{what} \"{}\" is too large (maximum {} MiB)", path.display(), MAX_FILE >> 20)));
    }
    let bytes = std::fs::read(path).map_err(failed)?;
    String::from_utf8(bytes).map(Some).map_err(|_| sql_err("22021", format!("{what} \"{}\" is not valid UTF-8", path.display())))
}

/// Numer słownika z opcji `Dictionary` tezaurusa.
fn subdictionary(w: &mut WriteView, env: Env, template: Template, options: &[(String, String)], own: u32) -> Result<u32> {
    let Some((_, name)) = options.iter().find(|o| template == Template::Thesaurus && o.0 == "dictionary") else { return Ok(0) };
    let parsed = super::parser::parse_name(name)?;
    let oid = reference(w, env, What::Dictionary, &parsed)?;
    let nested = oid == own || matches!(load(&mut *w)?.object(What::Dictionary, oid), Some(TextObject::Dictionary(d)) if d.sub != 0);
    if nested {
        return Err(sql_err("0A000", format!("text search dictionary \"{name}\" is a thesaurus and cannot be used by another one")));
    }
    Ok(oid)
}

pub fn create_dictionary(w: &mut WriteView, env: Env, name: &ObjectName, template: &ObjectName, options: &[(String, Option<String>)]) -> Result<()> {
    let schema = vacant(w, env, What::Dictionary, name)?;
    let template = find_template(w, env, template)?;
    let options: Vec<_> = options.iter().map(|(n, v)| (n.clone(), v.clone().unwrap_or_else(|| "true".into()))).collect();
    template.check(&options)?;
    let sub = subdictionary(w, env, template, &options, 0)?;
    let lists = read_lists(env, template, &options, &|_, _| None)?;
    warn(template, &options, &lists);
    let d = TextDictionary { schema, name: name.name.text.clone(), template, options, sub, digest: [0; 32], engine: Err(not_ready()), comment: None, oid: 0 };
    save_dictionary(w, &d, Some(&lists))?;
    privileges::created(w, &What::Dictionary.key(&d.schema, &d.name))?;
    refresh(w, env, false)
}

/// `ALTER TEXT SEARCH DICTIONARY n (opcja = wartość, opcja)`: sama nazwa usuwa opcję. Pliki są czytane od nowa, jeśli dalej istnieją.
pub fn alter_dictionary(w: &mut WriteView, env: Env, name: &ObjectName, changes: &[(String, Option<String>)]) -> Result<()> {
    let TextObject::Dictionary(mut d) = required(w, env, What::Dictionary, name)? else { return Err(corrupt()) };
    let before = d.options.clone();
    for (n, value) in changes {
        d.options.retain(|o| o.0 != *n);
        d.options.extend(value.clone().map(|v| (n.clone(), v)));
    }
    d.template.check(&d.options)?;
    d.sub = subdictionary(w, env, d.template, &d.options, d.oid)?;
    let old = content(&mut *w, &d)?;
    let same = |slot: u8, file: &str| d.template.sources().iter().any(|s| s.slot == slot && before.iter().any(|o| is_option(&o.0, s.file) && o.1 == file));
    let lists = read_lists(env, d.template, &d.options, &|slot, file| old.iter().find(|l| l.0 == slot && same(slot, file)).map(|l| l.1.clone()))?;
    warn(d.template, &d.options, &lists);
    save_dictionary(w, &d, Some(&lists))?;
    refresh(w, env, true)
}

/// Wzorzec o tej nazwie; ten z rozszerzenia jest w jego schemacie.
fn find_template(w: &mut WriteView, env: Env, name: &ObjectName) -> Result<Template> {
    if let Some(t) = Template::ALL.into_iter().find(|t| t.name() == name.name.text) {
        let there = match (extension::template_schema(&mut *w, t)?, name.schema_str()) {
            (None, given) => t.extension().is_none() && matches!(given, None | Some(pg::PG_CATALOG)),
            (Some(schema), Some(given)) => schema == given,
            (Some(schema), None) => env.search_path().contains(&schema),
        };
        if there {
            return Ok(t);
        }
    }
    let shown = name.schema_str().map_or_else(|| name.name.text.clone(), |s| format!("{s}.{}", name.name.text));
    Err(sql_err_at("42704", format!("text search template \"{shown}\" does not exist"), name.pos()))
}

/// Ostrzeżenia o pominiętych liniach listy.
fn warn(template: Template, options: &[(String, String)], lists: &[(u8, String)]) {
    if template != Template::Unaccent {
        return;
    }
    let inline = options.iter().find(|o| is_option(&o.0, template.sources()[0].inline)).map(|o| o.1.as_str());
    let text = inline.or_else(|| lists.first().map(|l| l.1.as_str())).unwrap_or_default();
    for message in Unaccent::problems(super::tsdict::entries(text, inline.is_some())) {
        routine::emit_notice(routine::Notice { code: "F0000", message: message.into(), detail: None, hint: None });
    }
}

/// Słownik rozszerzenia `unaccent`; wynik to jego numer. Reguły zapisuje się w bazie, więc nowsza wersja silnika nie zmieni po cichu wyników.
pub fn create_unaccent(w: &mut WriteView, env: Env, schema: &str, pos: usize) -> Result<u32> {
    let part = |text: &str| Name { text: text.into(), pos };
    let name = ObjectName::qualified(part(schema), part(unaccent::NAME));
    let schema = vacant(w, env, What::Dictionary, &name)?;
    let options = vec![("rules".to_string(), unaccent::NAME.to_string())];
    let lists = read_lists(env, Template::Unaccent, &options, &|_, _| None)?;
    warn(Template::Unaccent, &options, &lists);
    let oid = catalog::assigned(w, 0)?;
    let d = TextDictionary { schema, name: unaccent::NAME.into(), template: Template::Unaccent, options, sub: 0, digest: [0; 32], engine: Err(not_ready()), comment: None, oid };
    save_dictionary(w, &d, Some(&lists))?;
    privileges::created_for(w, &What::Dictionary.key(&d.schema, &d.name), super::roles::ADMIN)?;
    refresh(w, env, false)?;
    Ok(oid)
}

/// Słownik rozszerzenia `unaccent` w tym schemacie, którego używa `unaccent(text)`.
pub fn unaccent_dictionary(schema: &str) -> Result<u32> {
    let own = active().and_then(|a| a.list(What::Dictionary).into_iter().find(|d| d.0 == schema && d.1 == unaccent::NAME).map(|d| d.2));
    own.ok_or_else(|| What::Dictionary.missing(&format!("{schema}.{}", unaccent::NAME)))
}

/// Usuwa obiekt razem z tym, co z niego korzysta (`CASCADE`), albo odmawia.
pub fn drop_with_dependents(w: &mut WriteView, env: Env, o: &TextObject, cascade: bool) -> Result<()> {
    let all = load(&mut *w)?;
    let mut users: Vec<TextObject> = Vec::new();
    if let TextObject::Dictionary(d) = o {
        let configs = all.configs.iter().filter(|c| c.map.iter().any(|l| l.contains(&d.oid)));
        users.extend(configs.map(|c| TextObject::Configuration((**c).clone())));
        users.extend(all.dictionaries.iter().filter(|x| x.sub == d.oid).map(|x| TextObject::Dictionary((**x).clone())));
    }
    let key = o.key();
    let list = routine::dependents(w, env, Target::Text(&key))?;
    if !cascade && !(list.is_empty() && users.is_empty()) {
        let mut e = sql_err("2BP01", format!("cannot drop {} because other objects depend on it", o.shown()));
        let lines: Vec<String> = users.iter().map(TextObject::shown).chain(list.iter().map(|d| d.to_string())).map(|d| format!("{d} depends on {}", o.shown())).collect();
        set_detail(&mut e, lines.join("\n"));
        return Err(e.with_hint(ddl::CASCADE_HINT));
    }
    routine::drop_list(w, env, &list)?;
    for u in &users {
        // poprzedni mógł pociągnąć ten za sobą
        if catalog::has_key(&mut *w, &u.key())? {
            drop_with_dependents(w, env, u, true)?;
        }
    }
    if !catalog::has_key(&mut *w, &key)? {
        return Ok(());
    }
    let mut cat = BTree::new(&mut *w, Root::Catalog);
    cat.delete(&key)?;
    if o.what() == What::Dictionary {
        cat.delete(&content_key(o.oid()))?;
    }
    w.header_mut().schema_version += 1;
    // indeks, który bierze konfigurację z kolumny, mógł używać właśnie tej: wtedy błąd od razu, a nie przy usuwaniu wiersza
    refresh(w, env, o.what() == What::Configuration).map_err(|e| match e.sqlstate() {
        "42704" => sql_err("2BP01", format!("cannot drop {} because an index uses it for rows of a table", o.shown()))
            .with_hint("Change or delete the rows whose regconfig column names this configuration, or drop the index."),
        _ => e,
    })
}

pub fn drop_objects(w: &mut WriteView, env: Env, what: What, list: &[ObjectName], if_exists: bool, cascade: bool) -> Result<()> {
    for name in list {
        match required(w, env, what, name) {
            Ok(o) => {
                extension::check_drop_member(&mut *w, extension::Member::Dictionary, o.oid(), || o.shown())?;
                drop_with_dependents(w, env, &o, cascade)?;
            }
            Err(Error::Sql(e)) if if_exists && matches!(e.code, "42704" | "3F000") => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Nowe miejsce obiektu: poprawia zapisane teksty, uprawnienia i sam wpis.
pub fn relocate(w: &mut WriteView, env: Env, o: &TextObject, schema: &str, name: &str) -> Result<()> {
    let (what, key) = (o.what(), o.key());
    if catalog::has_key(&mut *w, &what.key(schema, name))? {
        return Err(sql_err("42710", format!("{} \"{name}\" already exists in schema \"{schema}\"", what.shown())));
    }
    let kind = names::Kind::Text(what);
    names::moved(w, &names::Moves::one(kind, [o.schema(), o.name()], [schema, name]))?;
    view::reference_moved(w, kind, [o.schema(), o.name()], [schema, name])?;
    BTree::new(&mut *w, Root::Catalog).delete(&key)?;
    let mut new = o.clone();
    new.place(schema, name);
    new.save(w)?;
    privileges::moved(w, &key, &new.key())?;
    refresh(w, env, false)?;
    // miejsce w zapisanym tekście, którego nie znalazło wyszukiwanie po słowach, wskazuje teraz na nic
    super::labels::verify(w, env)
}

pub fn rename(w: &mut WriteView, env: Env, what: What, name: &ObjectName, to: &Name) -> Result<()> {
    let o = required(w, env, what, name)?;
    relocate(w, env, &o, o.schema(), &to.text)
}

/// `SET SCHEMA` po sprawdzeniu schematu docelowego.
pub fn set_schema(w: &mut WriteView, env: Env, what: What, name: &ObjectName, to: &str) -> Result<()> {
    let o = required(w, env, what, name)?;
    if o.schema() == to { Ok(()) } else { relocate(w, env, &o, to, o.name()) }
}

/// Nowa nazwa schematu. Teksty poprawiają `names` i `view`, a uprawnienia `privileges`.
pub fn schema_renamed(w: &mut WriteView, old: &str, new: &str) -> Result<()> {
    for mut o in load(&mut *w)?.in_schema(old) {
        BTree::new(&mut *w, Root::Catalog).delete(&o.key())?;
        let name = o.name().to_string();
        o.place(new, &name);
        o.save(w)?;
    }
    Ok(())
}

/// Rodzaj obiektu spod klucza katalogu.
pub fn what_of_key(key: &[u8]) -> Option<What> {
    match *key.first()? {
        CONFIG_TAG => Some(What::Configuration),
        DICTIONARY_TAG => Some(What::Dictionary),
        _ => None,
    }
}

/// Obiekt spod tego klucza; `None` = już go nie ma.
pub fn at_key(w: &mut WriteView, key: &[u8]) -> Result<Option<TextObject>> {
    let Some(what) = what_of_key(key) else { return Ok(None) };
    let (schema, _) = catalog::parts_of_key(key)?;
    Ok(load(&mut *w)?.in_schema(schema).into_iter().find(|o| o.what() == what && o.key() == key))
}

/// Obiekt do sprawdzenia uprawnień.
pub fn privilege_object(o: &TextObject) -> Object {
    Object::text(o.what(), o.schema(), o.name())
}
