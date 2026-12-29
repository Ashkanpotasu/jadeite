//! Typy, które istnieją dopiero po `CREATE EXTENSION` (0.15.0, 27e): `citext`, `hstore`, `ltree`, `lquery`, `ltxtquery`.
//!
//! Zachowują się jak wbudowane ([`DataType::Base`] nie ma numeru, bo rozszerzenie można włączyć tylko raz), ale nazwę, schemat i numer mają w
//! katalogu, obok typów użytkownika. Dlatego baza bez rozszerzenia nie zna nazwy `citext`, a typ użytkownika, który się tak nazywa, działa dalej.

use crate::error::Result;
use super::catalog::{self, Comment, quote_ident};
use super::domain::{self, DomainMap};
use super::lexer::{Tok, tokenize};
use super::types::DataType;

/// Extension-provided base type. Numeric discriminant is persisted in the database file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BaseKind {
    /// Case-insensitive text (`citext`).
    Citext = 1,
    /// Key-value map (`hstore`).
    Hstore = 2,
    /// Hierarchical label path (`ltree`).
    Ltree = 3,
    /// Label path pattern (`lquery`).
    Lquery = 4,
    /// Boolean label query (`ltxtquery`).
    Ltxtquery = 5,
}

impl BaseKind {
    pub(crate) const LIST: [BaseKind; 5] = [BaseKind::Citext, BaseKind::Hstore, BaseKind::Ltree, BaseKind::Lquery, BaseKind::Ltxtquery];

    pub(crate) fn code(self) -> u8 {
        self as u8
    }

    pub(crate) fn from_code(code: u32) -> Option<BaseKind> {
        BaseKind::LIST.into_iter().find(|k| *k as u32 == code)
    }

    pub const fn name(self) -> &'static str {
        match self {
            BaseKind::Citext => "citext",
            BaseKind::Hstore => "hstore",
            BaseKind::Ltree => "ltree",
            BaseKind::Lquery => "lquery",
            BaseKind::Ltxtquery => "ltxtquery",
        }
    }

    /// `typcategory` w `pg_type`.
    pub(crate) fn category(self) -> char {
        match self {
            BaseKind::Citext => 'S',
            BaseKind::Hstore | BaseKind::Ltree | BaseKind::Lquery | BaseKind::Ltxtquery => 'U',
        }
    }

    /// Funkcja czytająca typ z tekstu, jak ją nazywa PostgreSQL.
    pub(crate) fn input(self) -> &'static str {
        match self {
            BaseKind::Citext => "citextin",
            BaseKind::Hstore => "hstore_in",
            BaseKind::Ltree => "ltree_in",
            BaseKind::Lquery => "lquery_in",
            BaseKind::Ltxtquery => "ltxtq_in",
        }
    }

    /// Numer typu tam, gdzie typy użytkownika szukają się po numerach (zależności); prawdziwe numery idą od 1 w górę.
    pub(crate) fn id(self) -> u32 {
        u32::MAX - self as u32
    }
}

/// Typ włączonego rozszerzenia.
#[derive(Debug, Clone, PartialEq)]
pub struct BaseDef {
    pub kind: BaseKind,
    pub schema: String,
    pub comment: Comment,
    pub oid: u32,
}

impl BaseDef {
    pub fn display_name(&self) -> String {
        catalog::display_object(&self.schema, self.kind.name())
    }
}

/// Rodzaj typu `ty` albo jego elementów.
pub fn kind_of(ty: DataType) -> Option<BaseKind> {
    if let DataType::Base(k) = ty.element().unwrap_or(ty) { Some(k) } else { None }
}

/// Typ o tej nazwie z podanej mapy.
pub fn named(map: &DomainMap, schema: &str, name: &str) -> Option<DataType> {
    map.bases.iter().find(|b| b.schema == schema && b.kind.name() == name).map(|b| DataType::Base(b.kind))
}

/// Tekst instrukcji, w której parametry typu z rozszerzenia mają rzutowanie `$1::citext`; `None`, gdy takich nie ma. Wartość `citext` to
/// zwykły tekst i sama nie zna swojego typu, więc bez rzutowania porównywałaby się z wielkością liter. `ty` = typ parametru (od 0).
pub fn with_casts(sql: &str, ty: impl Fn(usize) -> Option<DataType>) -> Result<Option<String>> {
    let Some(map) = domain::current().filter(|m| !m.bases.is_empty()) else { return Ok(None) };
    let (mut text, mut from) = (String::new(), 0);
    for t in tokenize(sql)? {
        let Tok::Param(n) = t.tok else { continue };
        let Some(DataType::Base(kind @ BaseKind::Citext)) = ty(n - 1).map(DataType::storage_type) else { continue };
        let Some(b) = map.bases.iter().find(|b| b.kind == kind) else { continue };
        text.push_str(&sql[from..t.end]);
        text.push_str(&format!("::{}.{}", quote_ident(&b.schema), quote_ident(kind.name())));
        from = t.end;
    }
    if from == 0 {
        return Ok(None);
    }
    text.push_str(&sql[from..]);
    Ok(Some(text))
}

/// Czy rozszerzenie z tym typem jest włączone?
pub fn is_enabled(kind: BaseKind) -> bool {
    domain::current().is_some_and(|m| m.bases.iter().any(|b| b.kind == kind))
}
