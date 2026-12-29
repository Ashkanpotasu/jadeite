//! Typy `oid`, `regclass`, `regtype` i pokrewne (0.13.0, 25c): numery obiektów widoczne w `pg_catalog`. Wartość `reg*` pamięta obok numeru
//! tekst do wyświetlenia, bo sam numer bez spisu obiektów ([`super::pg`]) nic nie mówi.

use std::fmt;

/// Target catalog kind for an object reference (`reg*`) type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum RegKind {
    /// `regclass`: table, view, index, or sequence.
    Class,
    Type,
    /// `regproc`: function referenced by name only.
    Proc,
    /// `regprocedure`: function referenced with argument types.
    Procedure,
    Namespace,
    Role,
    Collation,
    /// `regconfig`: full-text search configuration. Numbers for these two kinds are tracked internally and may be stored in table columns.
    Config,
    /// `regdictionary`: full-text search dictionary.
    Dictionary,
}

impl RegKind {
    pub(crate) const ALL: [RegKind; 9] = [
        RegKind::Class, RegKind::Type, RegKind::Proc, RegKind::Procedure, RegKind::Namespace, RegKind::Role, RegKind::Collation, RegKind::Config, RegKind::Dictionary,
    ];

    /// Nazwa typu, typu tablicy i wewnętrzna nazwa typu tablicy.
    const fn names(self) -> [&'static str; 3] {
        match self {
            RegKind::Class => ["regclass", "regclass[]", "_regclass"],
            RegKind::Type => ["regtype", "regtype[]", "_regtype"],
            RegKind::Proc => ["regproc", "regproc[]", "_regproc"],
            RegKind::Procedure => ["regprocedure", "regprocedure[]", "_regprocedure"],
            RegKind::Namespace => ["regnamespace", "regnamespace[]", "_regnamespace"],
            RegKind::Role => ["regrole", "regrole[]", "_regrole"],
            RegKind::Collation => ["regcollation", "regcollation[]", "_regcollation"],
            RegKind::Config => ["regconfig", "regconfig[]", "_regconfig"],
            RegKind::Dictionary => ["regdictionary", "regdictionary[]", "_regdictionary"],
        }
    }

    pub const fn name(self) -> &'static str {
        self.names()[0]
    }

    pub const fn array_name(self) -> &'static str {
        self.names()[1]
    }

    pub(crate) const fn array_udt(self) -> &'static str {
        self.names()[2]
    }

    pub fn named(name: &str) -> Option<RegKind> {
        RegKind::ALL.into_iter().find(|k| k.name() == name)
    }

    /// Czy kolumna tabeli może mieć ten typ? Pozostałe zapisują obiekty, których numer nie przeżywa usunięcia i odtworzenia z zrzutu.
    pub(crate) fn is_storable(self) -> bool {
        matches!(self, RegKind::Config | RegKind::Dictionary)
    }

    /// Numer w zapisie typu kolumny.
    pub(crate) fn code(self) -> u32 {
        RegKind::ALL.iter().position(|k| *k == self).unwrap_or_default() as u32 + 1
    }

    pub(crate) fn from_code(n: u32) -> Option<RegKind> {
        RegKind::ALL.get((n as usize).checked_sub(1)?).copied()
    }
}

/// Value of a `reg*` object reference type. Equality and hashing depend only on `(kind, oid)`.
#[derive(Debug, Clone)]
pub struct Reg {
    pub kind: RegKind,
    pub oid: u32,
    /// Display name matching PostgreSQL formatting (schema-qualified when needed, or numeric OID if unresolved).
    pub text: Box<str>,
}

impl PartialEq for Reg {
    fn eq(&self, other: &Reg) -> bool {
        (self.kind, self.oid) == (other.kind, other.oid)
    }
}

impl Eq for Reg {}

impl std::hash::Hash for Reg {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (self.kind, self.oid).hash(state);
    }
}

impl fmt::Display for Reg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}
