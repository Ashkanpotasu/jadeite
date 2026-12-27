//! Typy `oid`, `regclass`, `regtype` i pokrewne (0.13.0, 25c): numery obiektów widoczne w `pg_catalog`. Wartość `reg*` pamięta obok numeru
//! tekst do wyświetlenia, bo sam numer bez spisu obiektów ([`super::pg`]) nic nie mówi.

use std::fmt;

/// Do jakiego katalogu wskazuje numer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RegKind {
    /// `regclass`: tabela, widok, indeks albo sekwencja.
    Class,
    Type,
    /// `regproc`: funkcja według samej nazwy.
    Proc,
    /// `regprocedure`: funkcja z typami argumentów.
    Procedure,
    Namespace,
    Role,
    Collation,
    /// `regconfig`: konfiguracja pełnego tekstu. Numery tych dwóch rodzajów zna [`super::tsobject`], nie spis [`super::pg`], i wolno je trzymać w tabelach.
    Config,
    /// `regdictionary`: słownik pełnego tekstu.
    Dictionary,
}

impl RegKind {
    pub const ALL: [RegKind; 9] = [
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

    pub const fn array_udt(self) -> &'static str {
        self.names()[2]
    }

    pub fn named(name: &str) -> Option<RegKind> {
        RegKind::ALL.into_iter().find(|k| k.name() == name)
    }

    /// Czy kolumna tabeli może mieć ten typ? Pozostałe zapisują obiekty, których numer nie przeżywa usunięcia i odtworzenia z zrzutu.
    pub fn is_storable(self) -> bool {
        matches!(self, RegKind::Config | RegKind::Dictionary)
    }

    /// Numer w zapisie typu kolumny.
    pub fn code(self) -> u32 {
        RegKind::ALL.iter().position(|k| *k == self).unwrap_or_default() as u32 + 1
    }

    pub fn from_code(n: u32) -> Option<RegKind> {
        RegKind::ALL.get((n as usize).checked_sub(1)?).copied()
    }
}

/// Wartość typu `reg*`. Równość i kolejność zależą tylko od numeru.
#[derive(Debug, Clone)]
pub struct Reg {
    pub kind: RegKind,
    pub oid: u32,
    /// Nazwa jak w PostgreSQL: ze schematem, gdy bez niego ścieżka znalazłaby co innego; sam numer, gdy takiego obiektu nie ma.
    pub text: Box<str>,
}

impl PartialEq for Reg {
    fn eq(&self, other: &Reg) -> bool {
        (self.kind, self.oid) == (other.kind, other.oid)
    }
}

impl fmt::Display for Reg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}
