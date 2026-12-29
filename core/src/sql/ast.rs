//! Drzewo składni (AST) – wynik parsera. Jeszcze bez wiedzy o tabelach i typach;
//! nazwy rozwiązuje `bind`.

use super::catalog::PolicyCommand;
use super::geo::GeoKind;
use super::tsobject::What;
use super::types::DataType;

/// Nazwa z pozycją w tekście SQL (do komunikatów o błędach).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    pub text: String,
    pub pos: usize,
}

/// Nazwa obiektu SQL z opcjonalnym schematem (`[schema.]name`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectName {
    pub schema: Option<Name>,
    pub name: Name,
}

impl ObjectName {
    pub fn unqualified(name: Name) -> ObjectName {
        ObjectName { schema: None, name }
    }

    pub fn qualified(schema: Name, name: Name) -> ObjectName {
        ObjectName { schema: Some(schema), name }
    }

    pub fn pos(&self) -> usize {
        self.schema.as_ref().unwrap_or(&self.name).pos
    }

    pub fn schema_str(&self) -> Option<&str> {
        self.schema.as_ref().map(|s| s.text.as_str())
    }

    /// Tabela z `information_schema` albo `pg_catalog`; ten drugi jest jak w PostgreSQL przeszukiwany przed `search_path`.
    pub fn is_system(&self) -> bool {
        match self.schema_str() {
            Some(s) => s == "information_schema" || s == "pg_catalog",
            None => super::pg::is_catalog(&self.name.text),
        }
    }

    /// Czy to tabela z `pg_catalog`?
    pub fn is_catalog(&self) -> bool {
        self.is_system() && self.schema_str() != Some("information_schema")
    }
}

/// Wartość w `SET`: identyfikator (w tym w podwójnym cudzysłowie) albo literał w apostrofach.
/// Rozróżnienie jest potrzebne dla `search_path`: `'a, b'` dzieli się po przecinku, `"a, b"` nie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetArg {
    Ident(String),
    String(String),
}

impl SetArg {
    pub fn as_str(&self) -> &str {
        match self {
            SetArg::Ident(s) | SetArg::String(s) => s,
        }
    }
}

/// Nazwa typu w AST (wbudowany albo użytkownika z `[schemat.]nazwa` – rozwiązywana przy wiązaniu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeName {
    Builtin(DataType),
    Custom { name: ObjectName, array: bool },
}

impl TypeName {
    pub fn array_of(self) -> TypeName {
        match self {
            TypeName::Builtin(d) => TypeName::Builtin(d.array_of()),
            TypeName::Custom { name, .. } => TypeName::Custom { name, array: true },
        }
    }

    pub fn builtin(&self) -> Option<DataType> {
        match self {
            TypeName::Builtin(d) => Some(*d),
            TypeName::Custom { .. } => None,
        }
    }

    /// Typ geometryczny podany bez schematu, gdy użytkownik nie ma typu o tej nazwie. Takie nazwy (`point`, `path`, `box`...) doszły dopiero
    /// w 0.15.0, a w starszym pliku mogą już należeć do typu użytkownika: wtedy znaczą to, co dotąd, więc plik i aplikacja działają dalej.
    /// Nowych typów o tych nazwach utworzyć się nie da (`ddl::may_name_type`), więc nic, co już zapisane, nie zmieni znaczenia.
    /// **Kto nie znajdzie typu użytkownika dla [`TypeName::Custom`], pyta tutaj, zanim zgłosi błąd.**
    pub fn geometric(name: &ObjectName, array: bool) -> Option<DataType> {
        let kind = name.schema_str().is_none().then(|| GeoKind::from_name(&name.name.text))??;
        let ty = DataType::Geo(kind);
        Some(if array { ty.array_of() } else { ty })
    }
}

/// Akcja w `ALTER TYPE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlterTypeAction {
    /// `ADD VALUE [IF NOT EXISTS] 'etykieta' [{BEFORE | AFTER} 'sąsiad']`; `bool` = `BEFORE`.
    AddValue { label: String, if_not_exists: bool, position: Option<(bool, String)> },
    RenameValue { old: String, new: String },
    RenameTo(Name),
    RenameAttribute { old: Name, new: Name },
    Attributes(Vec<AttributeAction>),
}

/// Atrybut typu złożonego.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeSpec {
    pub name: Name,
    pub ty: TypeName,
    pub collation: Option<ObjectName>,
}

/// Jedna ze zmian w `ALTER TYPE ... ADD ATTRIBUTE ..., DROP ATTRIBUTE ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttributeAction {
    Add(AttributeSpec),
    Drop { name: Name, if_exists: bool, cascade: bool },
    Alter(AttributeSpec),
}

/// Rodzaj ograniczenia w `CREATE DOMAIN` / `ALTER DOMAIN ... ADD`.
#[derive(Debug, Clone, PartialEq)]
pub enum DomainConstraintKind {
    NotNull,
    Null,
    Check(Expr, String),
}

/// Ograniczenie domeny z opcjonalną nazwą (`CONSTRAINT nazwa ...`).
#[derive(Debug, Clone, PartialEq)]
pub struct DomainConstraint {
    pub name: Option<Name>,
    pub kind: DomainConstraintKind,
}

/// Akcja w `ALTER DOMAIN`.
#[derive(Debug, Clone, PartialEq)]
pub enum AlterDomainAction {
    SetDefault(Expr, String),
    DropDefault,
    SetNotNull,
    DropNotNull,
    AddConstraint { constraint: DomainConstraint, not_valid: bool },
    DropConstraint { name: Name, if_exists: bool, cascade: bool },
    RenameConstraint { old: Name, new: Name },
    ValidateConstraint(Name),
    RenameTo(Name),
}

/// Rodzaj obiektu w `ALTER ... SET SCHEMA`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaObjKind {
    Sequence,
    Function,
    Procedure,
    Aggregate,
    Routine,
    Collation,
    Type,
    Domain,
    /// Typy argumentów jak w [`CommentOn::Operator`].
    Operator,
    /// Konfiguracja albo słownik pełnego tekstu.
    Text(What),
}

/// Zmiana przypisań w `ALTER TEXT SEARCH CONFIGURATION`: które słowniki dostaje rodzaj tokenu.
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigChange {
    /// `ADD | ALTER MAPPING FOR rodzaje WITH słowniki`.
    Set { tokens: Vec<Name>, dictionaries: Vec<ObjectName>, add: bool },
    /// `ALTER MAPPING [FOR rodzaje] REPLACE stary WITH nowy`.
    Replace { tokens: Option<Vec<Name>>, old: ObjectName, new: ObjectName },
    /// `DROP MAPPING [IF EXISTS] FOR rodzaje`.
    Drop { tokens: Vec<Name>, if_exists: bool },
}

/// Obiekt w `COMMENT ON`.
#[derive(Debug, Clone, PartialEq)]
pub enum CommentOn {
    Table(ObjectName),
    View(ObjectName),
    MatView(ObjectName),
    Index(ObjectName),
    Sequence(ObjectName),
    Column(ObjectName, Name),
    Constraint(Name, ObjectName),
    DomainConstraint(Name, ObjectName),
    Trigger(Name, ObjectName),
    Schema(Name),
    Type(ObjectName),
    Domain(ObjectName),
    Collation(ObjectName),
    Routine(FunctionRef, RoutineKind),
    /// Zawsze z typami: jeden = operator przedrostkowy.
    Operator(FunctionRef),
    Text(What, ObjectName),
    Role(RoleSpec),
    Policy(Name, ObjectName),
    Extension(Name),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateExtension {
    pub name: Name,
    pub if_not_exists: bool,
    pub schema: Option<Name>,
    pub version: Option<Name>,
}

/// `ALTER EXTENSION`.
#[derive(Debug, Clone, PartialEq)]
pub enum ExtensionAction {
    Update(Option<Name>),
    SetSchema(Name),
    /// `ADD` i `DROP` obiektu.
    Member,
}

/// Rola w instrukcji: nazwa albo `CURRENT_USER`/`CURRENT_ROLE` i `SESSION_USER`.
#[derive(Debug, Clone, PartialEq)]
pub enum RoleSpec {
    Name(Name),
    Current,
    Session,
}

/// `GRANT` i `REVOKE` na obiektach (0.13.0, 25a2).
#[derive(Debug, Clone, PartialEq)]
pub struct Privileges {
    pub grant: bool,
    /// `None` = `ALL [PRIVILEGES]`; za nazwą kolumny (puste = cały obiekt).
    pub list: Vec<(Option<Name>, Vec<Name>)>,
    pub on: GrantOn,
    /// `None` = `PUBLIC`.
    pub roles: Vec<Option<RoleSpec>>,
    /// `WITH GRANT OPTION` albo `GRANT OPTION FOR`.
    pub option: bool,
    pub by: Option<RoleSpec>,
    pub cascade: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GrantOn {
    Relations(Vec<ObjectName>),
    Sequences(Vec<ObjectName>),
    Routines(Vec<FunctionRef>, RoutineKind),
    Types(Vec<ObjectName>),
    Domains(Vec<ObjectName>),
    Schemas(Vec<Name>),
    Databases(Vec<Name>),
    AllTables(Vec<Name>),
    AllSequences(Vec<Name>),
    AllRoutines(Vec<Name>, RoutineKind),
}

/// `ALTER DEFAULT PRIVILEGES`: uprawnienia do obiektów, które dopiero powstaną.
#[derive(Debug, Clone, PartialEq)]
pub struct DefaultPrivileges {
    /// `FOR ROLE`: czyich nowych obiektów to dotyczy; puste = bieżącej roli.
    pub owners: Vec<RoleSpec>,
    /// `IN SCHEMA`; puste = cała baza.
    pub schemas: Vec<Name>,
    pub grant: bool,
    pub list: Vec<(Option<Name>, Vec<Name>)>,
    pub on: FutureKind,
    pub roles: Vec<Option<RoleSpec>>,
    pub option: bool,
    pub cascade: bool,
}

/// Rodzaj przyszłych obiektów.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FutureKind {
    Tables,
    Sequences,
    Functions,
    Types,
    Schemas,
}

/// Opcja `CREATE ROLE` i `ALTER ROLE`.
#[derive(Clone, PartialEq)]
pub enum RoleOption {
    /// Cecha z `roles.rs` (`SUPERUSER`...) i jej nowa wartość.
    Flag(u8, bool),
    /// `CONNECTION LIMIT`; -1 = bez limitu.
    Connections(i64),
    /// `None` = `PASSWORD NULL`.
    Password(Option<String>),
    ValidUntil(String),
    /// `IN ROLE`: nowa rola należy do tych ról.
    In(Vec<RoleSpec>),
    /// `ROLE`: te role należą do nowej.
    Members(Vec<RoleSpec>),
    /// `ADMIN`: to samo z prawem nadawania.
    Admins(Vec<RoleSpec>),
}

impl std::fmt::Debug for RoleOption {
    /// Bez wartości, bo opcją bywa hasło.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RoleOption")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RoleChange {
    Options(Vec<RoleOption>),
    Rename(Name),
    /// `SET parametr`; pusta lista = `DEFAULT`, `None` = `FROM CURRENT`.
    Set(Name, Option<Vec<SetArg>>),
    /// `RESET parametr`; `None` = `ALL`.
    Reset(Option<Name>),
}

/// Opcje `GRANT rola ... WITH`; przy `REVOKE ... OPTION FOR` odbierana opcja ma `Some`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RoleGrant {
    pub admin: Option<bool>,
    pub inherit: Option<bool>,
    pub set: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Składnia SQL/JSON.
    Json(Box<JsonExpr>),
    /// `nazwa => wartość` w wywołaniu funkcji użytkownika (wbudowanym układa argumenty od razu parser, `named.rs`).
    Named(Name, Box<Expr>),
    /// Literał `'...'` – typ wynika z kontekstu (jak w PostgreSQL).
    String(String),
    /// Liczba tak, jak zapisano (ze znakiem).
    Number(String),
    Boolean(bool),
    Null,
    /// `$1` → 0
    Param(usize),
    Column { schema: Option<Name>, table: Option<Name>, name: Name },
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    Neg(Box<Expr>, usize),
    Plus(Box<Expr>, usize),
    /// `builtin` = zapisane jako `OPERATOR(pg_catalog.x)`, więc operator użytkownika nie wchodzi w grę.
    Binary { op: BinOp, left: Box<Expr>, right: Box<Expr>, builtin: bool, pos: usize },
    /// Operator, którego nie ma w [`BinOp`], podany ze schematem (`OPERATOR(lib.+)`) albo nietypowy przedrostkowy (`left` = `None`).
    Operator { name: ObjectName, left: Option<Box<Expr>>, right: Box<Expr>, pos: usize },
    Distinct { left: Box<Expr>, right: Box<Expr>, not: bool, pos: usize },
    IsNull { expr: Box<Expr>, not: bool },
    /// `IS [NOT] TRUE/FALSE`
    IsBool { expr: Box<Expr>, value: bool, not: bool },
    /// `IS [NOT] UNKNOWN`
    IsUnknown { expr: Box<Expr>, not: bool },
    Like { expr: Box<Expr>, pattern: Box<Expr>, escape: Option<Box<Expr>>, not: bool, ci: bool, pos: usize },
    /// `x SIMILAR TO wzorzec` (wyrażenia SQL:2003, tłumaczone na ARE).
    SimilarTo { expr: Box<Expr>, pattern: Box<Expr>, escape: Option<Box<Expr>>, not: bool, pos: usize },
    In { expr: Box<Expr>, list: Vec<Expr>, not: bool, pos: usize },
    /// Kolumna `index` podzapytania z `SET (a, b) = (SELECT ...)`; zapytanie trzyma tylko kolumna 0.
    SetColumn { select: Option<Box<Select>>, index: usize, columns: usize, pos: usize },
    Between { expr: Box<Expr>, low: Box<Expr>, high: Box<Expr>, not: bool, symmetric: bool, pos: usize },
    Cast { expr: Box<Expr>, to: TypeName, pos: usize },
    /// `expr COLLATE [schema.]"nazwa"`
    Collate { expr: Box<Expr>, collation: ObjectName, pos: usize },
    /// `(a, b)` albo `ROW(a, b)`: wartość typu `record`, a obok drugiej krotki porównanie kolumn (`rowcmp`).
    Row(Vec<Expr>, usize),
    /// `(wyrażenie).pole`
    Field { expr: Box<Expr>, name: Name },
    /// Pole o tym numerze (z rozwinięcia `(wyrażenie).*`).
    FieldAt { expr: Box<Expr>, index: usize, name: String },
    /// Tabela z `t.*` albo `s.t.*` jako jeden wiersz.
    WholeRow { schema: Option<Name>, table: Name },
    /// Klucze wierszy tabel z FROM: ukryta kolumna zapytania kursora ([`cursor`](super::cursor)).
    RowKeys,
    /// `WHERE CURRENT OF kursor`
    CurrentOf(Name),
    /// `(wyrażenie).*`: w liście SELECT, ROW i VALUES zamienia się na wszystkie pola, gdzie indziej znaczy cały wiersz.
    Expand(Box<Expr>),
    /// `ARRAY[a, b]`; wewnętrzne `[...]` w `ARRAY[[1, 2], [3, 4]]` też są `Array`.
    Array(Vec<Expr>, usize),
    /// `ARRAY(SELECT ...)`
    ArraySelect(Box<Select>, usize),
    /// `a[i]`, `a[i:j]`, `a[1][2:3]`
    Subscript { expr: Box<Expr>, subs: Vec<Subscript>, pos: usize },
    /// `CASE [operand] WHEN ... THEN ... [ELSE ...] END`
    Case { operand: Option<Box<Expr>>, whens: Vec<(Expr, Expr)>, otherwise: Option<Box<Expr>>, pos: usize },
    /// `(SELECT ...)` jako wartość
    Scalar(Box<Select>, usize),
    Exists(Box<Select>),
    /// `expr op ANY (SELECT ...)`, `expr op ALL (SELECT ...)`; IN to `= ANY`, NOT IN to `<> ALL`.
    /// `named` = operator jak w [`Expr::Operator`]; `op` nic wtedy nie znaczy.
    Quantified { expr: Box<Expr>, op: BinOp, named: Option<Box<ObjectName>>, all: bool, select: Box<Select>, pos: usize },
    /// `expr op ANY (tablica)`, `expr op ALL (tablica)`
    QuantifiedArray { expr: Box<Expr>, op: BinOp, named: Option<Box<ObjectName>>, all: bool, array: Box<Expr>, pos: usize },
    /// Funkcja zwykła lub agregująca; `star` = `count(*)`.
    /// Funkcja (zawsze `Call`) z OVER.
    Window { call: Box<Expr>, over: Box<Over>, pos: usize },
    /// Funkcja zwykła lub agregująca; `star` = `count(*)`, `variadic` = ostatni argument z `VARIADIC`.
    Call { schema: Option<Name>, name: String, args: Vec<Expr>, star: bool, distinct: bool, variadic: bool, agg: Option<Box<AggSpec>>, pos: usize },
}

/// `CREATE TYPE nazwa AS RANGE (...)`.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateRange {
    pub name: ObjectName,
    pub subtype: TypeName,
    pub opclass: Option<ObjectName>,
    pub collation: Option<ObjectName>,
    pub canonical: Option<ObjectName>,
    /// Funkcja, którą PostgreSQL mierzy odległość końców w indeksie GiST. U nas niepotrzebna, więc tylko sprawdzamy, czy jest poprawna.
    pub diff: Option<ObjectName>,
    pub multirange: Option<ObjectName>,
}

/// Klauzule agregatu: `ORDER BY ...` oraz `FILTER (WHERE ...)`.
#[derive(Debug, Clone, PartialEq)]
pub struct AggSpec {
    pub order: Vec<OrderItem>,
    /// `WITHIN GROUP (ORDER BY ...)`: `order` stoi wtedy za nawiasem argumentów (0.11.0).
    pub within: bool,
    pub filter: Option<Expr>,
}

/// Indeks tablicy: `[i]` albo wycinek `[l:u]` (granice można pominąć).
#[derive(Debug, Clone, PartialEq)]
pub enum Subscript {
    Index(Expr),
    Slice(Option<Expr>, Option<Expr>),
    /// `.pole` typu złożonego; tylko z lewej strony `=` w SET.
    Field(Name),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    /// `^` – potęga (to samo co `power`)
    Pow,
    Concat,
    /// JSON: `->`, `->>`, `#>`, `#>>`, `@>`, `<@`, `?`, `?|`, `?&`, `#-`
    Get,
    GetText,
    Path,
    PathText,
    Contains,
    ContainedBy,
    Exists,
    ExistsAny,
    ExistsAll,
    DeletePath,
    /// Pełny tekst: `@@`, `&&` (AND zapytań), `<->` (fraza)
    Match,
    TsAnd,
    Phrase,
    /// `jsonb @? jsonpath` (czy ścieżka zwraca jakikolwiek element).
    JsonpathExists,
    /// Wyrażenia regularne: `~`, `~*`, `!~`, `!~*`
    Regex,
    RegexIc,
    NotRegex,
    NotRegexIc,
    /// Bitowe na liczbach całkowitych: `&`, `|`, `#`, `<<`, `>>`
    BitAnd,
    BitOr,
    BitXor,
    ShiftLeft,
    ShiftRight,
    /// Odległości pgvector: `<#>` (ujemny iloczyn skalarny), `<=>` (cosinus), `<+>` (L1), `<~>` (Hamming), `<%>` (Jaccard);
    /// `<->` (L2) to `Phrase`, rozróżniany po typach.
    NegInner,
    Cosine,
    L1Distance,
    Hamming,
    Jaccard,
    /// Zakresy: `&<` (nie wystaje w prawo), `&>` (nie wystaje w lewo), `-|-` (stykają się).
    Overleft,
    Overright,
    Adjacent,
    /// Adresy: `<<=` i `>>=`.
    InsideEq,
    AroundEq,
    /// `^@`, czyli `starts_with`.
    StartsWith,
    /// `~~`, `!~~`, `~~*`, `!~~*`: `LIKE`, `NOT LIKE`, `ILIKE` i `NOT ILIKE` zapisane jako operatory (tak pisze je `pg_dump`).
    Like,
    NotLike,
    ILike,
    NotILike,
}

impl BinOp {
    pub const ALL: [BinOp; 51] = [
        BinOp::Eq, BinOp::Ne, BinOp::Lt, BinOp::Le, BinOp::Gt, BinOp::Ge, BinOp::Add, BinOp::Sub, BinOp::Mul, BinOp::Div, BinOp::Mod, BinOp::Pow, BinOp::Concat,
        BinOp::Get, BinOp::GetText, BinOp::Path, BinOp::PathText, BinOp::Contains, BinOp::ContainedBy, BinOp::Exists, BinOp::ExistsAny, BinOp::ExistsAll,
        BinOp::DeletePath, BinOp::Match, BinOp::TsAnd, BinOp::Phrase, BinOp::JsonpathExists, BinOp::Regex, BinOp::RegexIc, BinOp::NotRegex, BinOp::NotRegexIc,
        BinOp::BitAnd, BinOp::BitOr, BinOp::BitXor, BinOp::ShiftLeft, BinOp::ShiftRight, BinOp::NegInner, BinOp::Cosine, BinOp::L1Distance, BinOp::Hamming,
        BinOp::Jaccard, BinOp::Overleft, BinOp::Overright, BinOp::Adjacent, BinOp::InsideEq, BinOp::AroundEq, BinOp::StartsWith, BinOp::Like, BinOp::NotLike,
        BinOp::ILike, BinOp::NotILike,
    ];

    pub fn of(symbol: &str) -> Option<BinOp> {
        BinOp::ALL.into_iter().find(|o| o.symbol() == symbol)
    }

    /// Porównanie, czyli operator, który ma sens dla każdego typu z kolejnością.
    pub fn compares(self) -> bool {
        matches!(self, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge)
    }

    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Eq => "=",
            BinOp::Ne => "<>",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Mod => "%",
            BinOp::Pow => "^",
            BinOp::Concat => "||",
            BinOp::Get => "->",
            BinOp::GetText => "->>",
            BinOp::Path => "#>",
            BinOp::PathText => "#>>",
            BinOp::Contains => "@>",
            BinOp::ContainedBy => "<@",
            BinOp::Exists => "?",
            BinOp::ExistsAny => "?|",
            BinOp::ExistsAll => "?&",
            BinOp::DeletePath => "#-",
            BinOp::Match => "@@",
            BinOp::JsonpathExists => "@?",
            BinOp::TsAnd => "&&",
            BinOp::Phrase => "<->",
            BinOp::Regex => "~",
            BinOp::RegexIc => "~*",
            BinOp::NotRegex => "!~",
            BinOp::NotRegexIc => "!~*",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "#",
            BinOp::ShiftLeft => "<<",
            BinOp::ShiftRight => ">>",
            BinOp::NegInner => "<#>",
            BinOp::Cosine => "<=>",
            BinOp::L1Distance => "<+>",
            BinOp::Hamming => "<~>",
            BinOp::Jaccard => "<%>",
            BinOp::Overleft => "&<",
            BinOp::Overright => "&>",
            BinOp::Adjacent => "-|-",
            BinOp::InsideEq => "<<=",
            BinOp::AroundEq => ">>=",
            BinOp::StartsWith => "^@",
            BinOp::Like => "~~",
            BinOp::NotLike => "!~~",
            BinOp::ILike => "~~*",
            BinOp::NotILike => "!~~*",
        }
    }
}

/// Opcje `EXPLAIN (...)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExplainOptions {
    /// Wykonaj instrukcję i pokaż pomiary.
    pub analyze: bool,
    /// Pokaż szacowane liczby wierszy.
    pub costs: bool,
    /// Pokaż czas każdego kroku.
    pub timing: bool,
    /// Pokaż na końcu czas planowania i wykonania.
    pub summary: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    /// Pusty tekst albo sam komentarz.
    Empty,
    /// `SET [SESSION | LOCAL] nazwa {TO | =} wartość[, ...]`; pusta lista = `DEFAULT`.
    Set { name: Name, values: Vec<SetArg>, local: bool },
    /// `RESET nazwa`; `None` = `RESET ALL`.
    Reset { name: Option<Name> },
    Show { name: Name },
    /// `SET [LOCAL] ROLE` i `SET SESSION AUTHORIZATION` (`session`); `None` = `NONE`, `DEFAULT` albo `RESET`.
    SetRole { session: bool, role: Option<Name>, local: bool },
    CreateRole { name: Name, options: Vec<RoleOption> },
    AlterRole { role: RoleSpec, change: RoleChange },
    DropRole { roles: Vec<RoleSpec>, if_exists: bool },
    /// `GRANT rola, ... TO rola, ...`.
    GrantRole { roles: Vec<RoleSpec>, members: Vec<RoleSpec>, options: RoleGrant, by: Option<RoleSpec> },
    RevokeRole { roles: Vec<RoleSpec>, members: Vec<RoleSpec>, option: Option<RoleGrant>, by: Option<RoleSpec>, cascade: bool },
    /// `GRANT`/`REVOKE ... ON obiekt`.
    Privileges(Box<Privileges>),
    DefaultPrivileges(Box<DefaultPrivileges>),
    ReassignOwned { roles: Vec<RoleSpec>, to: RoleSpec },
    DropOwned { roles: Vec<RoleSpec>, cascade: bool },
    /// `ALTER ... OWNER TO` (dla `ALTER TABLE`: [`Alter::Owner`]).
    Owner { on: CommentOn, if_exists: bool, to: RoleSpec },
    Listen(String),
    /// `None` = `UNLISTEN *`.
    Unlisten(Option<String>),
    Notify { channel: String, payload: String },
    /// `SAVEPOINT`, `RELEASE [SAVEPOINT]`, `ROLLBACK [WORK | TRANSACTION] TO [SAVEPOINT]` – wykonuje je transakcja.
    Savepoint(crate::sql::SavepointCommand),
    /// `SET CONSTRAINTS`; `None` = ALL.
    SetConstraints { names: Option<Vec<ObjectName>>, deferred: bool },
    /// Bez nazwy (`None`) schemat nazywa się jak jego właściciel.
    CreateSchema { name: Option<Name>, if_not_exists: bool, owner: Option<RoleSpec> },
    DropSchema { names: Vec<Name>, if_exists: bool, cascade: bool },
    AlterSchemaRename { name: Name, new_name: Name },
    SetSchema { kind: SchemaObjKind, name: ObjectName, args: Option<Vec<TypeName>>, if_exists: bool, schema: Name },
    /// `ALTER FUNCTION | PROCEDURE | ROUTINE | AGGREGATE ... RENAME TO`.
    RenameRoutine { target: FunctionRef, kind: RoutineKind, to: Name },
    /// `ALTER FUNCTION ... SECURITY DEFINER`, `STRICT`, `IMMUTABLE`...
    AlterRoutine { target: FunctionRef, kind: RoutineKind, if_exists: bool, options: RoutineOptions },
    CreateExtension(CreateExtension),
    AlterExtension { name: Name, action: ExtensionAction },
    DropExtension { names: Vec<Name>, if_exists: bool, cascade: bool },
    /// Instrukcja, która w Jadeite nic nie zmienia (np. `SET LOGGED`): sprawdza tylko, czy obiekt istnieje.
    NoEffect { on: Option<CommentOn>, if_exists: bool },
    CreateTableAs(Box<CreateTableAs>),
    /// `COMMENT ON ... IS`: `None` (także pusty tekst) usuwa komentarz.
    Comment { on: CommentOn, text: Option<String> },
    CreateType { name: ObjectName, labels: Vec<String> },
    CreateComposite { name: ObjectName, attributes: Vec<AttributeSpec> },
    CreateRange(Box<CreateRange>),
    AlterType { name: ObjectName, action: AlterTypeAction },
    DropType { names: Vec<ObjectName>, if_exists: bool, cascade: bool },
    CreateDomain {
        name: ObjectName,
        ty: TypeName,
        collation: Option<ObjectName>,
        default: Option<(Expr, String)>,
        not_null: bool,
        checks: Vec<(Option<Name>, Expr, String)>,
    },
    AlterDomain { name: ObjectName, action: AlterDomainAction },
    DropDomain { names: Vec<ObjectName>, if_exists: bool, cascade: bool },
    CreateTable(CreateTable),
    DropTable { names: Vec<ObjectName>, if_exists: bool, cascade: bool },
    /// `CREATE [OR REPLACE] VIEW nazwa [(kolumny)] AS zapytanie [WITH ... CHECK OPTION]`; `text` = tekst zapytania.
    CreateView { name: ObjectName, or_replace: bool, temporary: bool, columns: Vec<Name>, query: Box<Select>, text: String, options: ViewOptions },
    /// `CREATE MATERIALIZED VIEW nazwa [(kolumny)] AS zapytanie [WITH [NO] DATA]`; `data` = `WITH DATA`.
    CreateMatView { name: ObjectName, if_not_exists: bool, columns: Vec<Name>, query: Box<Select>, text: String, data: bool },
    /// `REFRESH MATERIALIZED VIEW [CONCURRENTLY] nazwa [WITH [NO] DATA]`.
    RefreshMatView { name: ObjectName, concurrently: bool, data: bool },
    /// `DROP [MATERIALIZED] VIEW`.
    DropView { names: Vec<ObjectName>, if_exists: bool, cascade: bool, materialized: bool },
    /// `ALTER [MATERIALIZED] VIEW ... RENAME [COLUMN] ...` lub `SET SCHEMA`.
    AlterView { name: ObjectName, if_exists: bool, action: Alter, materialized: bool },
    /// `only` = `ALTER TABLE ONLY`: bez partycji.
    AlterTable { name: ObjectName, if_exists: bool, only: bool, actions: Vec<Alter> },
    AlterSequence { name: ObjectName, if_exists: bool, increment: Option<i64>, restart: Option<Option<i64>>, owned_by: Option<OwnedBy> },
    Insert(Insert),
    Select(Box<Select>),
    /// `EXPLAIN [ANALYZE] instrukcja`: opis wykonania; z `ANALYZE` instrukcja naprawdę się wykonuje.
    Explain(ExplainOptions, Box<Statement>),
    Update(Update),
    Delete { table: TableRef, using: Option<From>, filter: Option<Expr>, returning: Returning },
    Merge(Box<Merge>),
    /// `WITH ... INSERT | UPDATE | DELETE | MERGE`; z `list` używane są tylko `with` i `recursive`.
    With { list: Box<Select>, body: Box<Statement> },
    /// `TRUNCATE [TABLE] [ONLY] nazwa [*], ... [RESTART | CONTINUE IDENTITY] [CASCADE | RESTRICT]`.
    /// `only` = numery nazw z ONLY.
    Truncate { names: Vec<ObjectName>, only: Vec<usize>, restart: bool, cascade: bool },
    CreateSequence { name: ObjectName, if_not_exists: bool, temporary: bool, options: SequenceOptions, owned_by: OwnedBy },
    DropSequence { names: Vec<ObjectName>, if_exists: bool, cascade: bool },
    CreateIndex {
        name: Option<Name>,
        if_not_exists: bool,
        concurrently: bool,
        unique: bool,
        table: ObjectName,
        /// `ON ONLY`: bez indeksów w partycjach.
        only: bool,
        /// `USING ...`
        method: AccessMethod,
        parts: Vec<IndexPart>,
        /// Kierunek i NULL-e każdej części: `(DESC, NULLS FIRST)`; domyślnie ASC NULLS LAST, DESC NULLS FIRST.
        options: Vec<(bool, bool)>,
        /// Kolumny INCLUDE (przechowywane we wpisie, nie w kluczu).
        include: Vec<Name>,
        /// `NULLS NOT DISTINCT` (tylko UNIQUE, w innym indeksie nic nie znaczy).
        nulls_equal: bool,
        /// Klasa operatorów podana za każdą częścią (`jsonb_path_ops`).
        opclasses: Vec<Option<Name>>,
        /// Kolacje podane jawnie za każdą częścią (`COLLATE "nazwa"`).
        collations: Vec<Option<ObjectName>>,
        /// Parametry `WITH (nazwa = wartość, ...)`; wartość `None` = sama nazwa.
        with: Vec<(Name, Option<String>)>,
        /// Indeks częściowy: `WHERE warunek` i jego tekst.
        predicate: Option<(Expr, String)>,
    },
    DropIndex { names: Vec<ObjectName>, if_exists: bool, concurrently: bool },
    /// `ALTER INDEX ... RENAME TO`.
    RenameIndex { name: ObjectName, if_exists: bool, new: Name },
    RenameSequence { name: ObjectName, if_exists: bool, new: Name },
    /// `ALTER INDEX nazwa ATTACH PARTITION indeks`.
    AttachIndex { name: ObjectName, partition: ObjectName },
    CreateCollation {
        name: ObjectName,
        if_not_exists: bool,
        from: Option<ObjectName>,
        options: Vec<(Name, String)>,
    },
    DropCollation { names: Vec<ObjectName>, if_exists: bool, cascade: bool },
    /// `REINDEX [(opcje)] INDEX | TABLE | SCHEMA | DATABASE [CONCURRENTLY] nazwa`.
    Reindex(Reindex),
    /// `VACUUM [(opcje)] [tabela ...]`.
    Vacuum(Vacuum),
    /// `ANALYZE [(opcje)] [tabela ...]`: nic nie robi, sprawdza tylko nazwy.
    Analyze(Vec<ObjectName>),
    Prepare(Box<Prepare>),
    Execute(Box<Execute>),
    /// `DEALLOCATE [PREPARE] nazwa | ALL`.
    Deallocate(Option<String>),
    Discard(Discard),
    LockTable(LockTable),
    Declare(Box<Declare>),
    /// `FETCH` i `MOVE`.
    Fetch(Fetch),
    /// `CLOSE nazwa | ALL`.
    CloseCursor(Option<String>),
    CreateFunction(Box<CreateFunction>),
    CreateAggregate(Box<CreateAggregate>),
    CreateOperator(Box<CreateOperator>),
    AlterOperator { target: FunctionRef, options: OperatorOptions },
    DropOperator { list: Vec<FunctionRef>, if_exists: bool, cascade: bool },
    /// `copy` = `None`: bez żadnych przypisań (`PARSER = default`).
    CreateTextConfig { name: ObjectName, copy: Option<ObjectName> },
    AlterTextConfig { name: ObjectName, change: ConfigChange },
    CreateTextDictionary { name: ObjectName, template: ObjectName, options: Vec<(String, Option<String>)> },
    /// Opcja bez wartości wraca do domyślnej.
    AlterTextDictionary { name: ObjectName, options: Vec<(String, Option<String>)> },
    RenameTextObject { what: What, name: ObjectName, to: Name },
    DropTextObject { what: What, list: Vec<ObjectName>, if_exists: bool, cascade: bool },
    /// `DROP FUNCTION|PROCEDURE|ROUTINE [IF EXISTS] nazwa [(typy)], ... [CASCADE | RESTRICT]`.
    DropFunction { list: Vec<FunctionRef>, if_exists: bool, cascade: bool, kind: RoutineKind },
    /// `DO [LANGUAGE lang] 'treść' [LANGUAGE lang]`.
    Do { language: Language, body: String },
    /// `CALL [schemat.]nazwa([arg, ...])`.
    Call { name: ObjectName, args: Vec<Expr>, variadic: bool },
    CreateTrigger(Box<CreateTrigger>),
    CreatePolicy(Box<CreatePolicy>),
    AlterPolicy(Box<AlterPolicy>),
    RenamePolicy { name: Name, table: ObjectName, to: Name },
    DropPolicy { name: Name, table: ObjectName, if_exists: bool },
    /// `DROP TRIGGER [IF EXISTS] nazwa ON tabela [CASCADE | RESTRICT]`.
    DropTrigger { name: Name, table: ObjectName, if_exists: bool, cascade: bool },
    /// `ALTER TRIGGER nazwa ON tabela RENAME TO nowa_nazwa`.
    AlterTriggerRename { name: Name, table: ObjectName, new_name: Name },
    /// `BACKUP TO 'plik'` (własne polecenie, PostgreSQL go nie ma): ścieżka to napis albo parametr.
    Backup(Expr),
    Copy(Box<Copy>),
    /// `RUNSCRIPT FROM 'plik' [(CONTINUE_ON_ERROR)]` (własne polecenie, jak w H2): wykonuje je transakcja.
    RunScript { file: Expr, continue_on_error: bool },
}

/// `COPY tabela [(kolumny)] FROM | TO ...` albo `COPY (zapytanie) TO ...` (0.11.0, 23g1).
#[derive(Debug, Clone, PartialEq)]
pub struct Copy {
    pub what: CopyWhat,
    /// `FROM`: czy dane trafiają do tabeli.
    pub from: bool,
    /// Plik: napis albo parametr. `None` = `STDIN` (dane są wtedy parametrem `$1`) albo `STDOUT` (dane są wynikiem).
    pub file: Option<Expr>,
    pub options: CopyOptions,
    pub filter: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CopyWhat {
    Table { name: ObjectName, columns: Option<Vec<Name>> },
    Query(Box<Statement>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFormat {
    Text,
    Csv,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyHeader {
    /// Tyle pierwszych linii `FROM` pomija; `TO` zapisuje jedną z nazwami kolumn.
    Lines(u64),
    /// Nazwy w pierwszej linii muszą się zgadzać z kolumnami.
    Match,
}

/// Co zrobić z wartością, której nie da się zamienić na typ kolumny.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyOnError {
    Stop,
    Ignore,
    SetNull,
}

/// Kolumny z `FORCE_...`: wszystkie (`*`) albo wymienione.
#[derive(Debug, Clone, PartialEq)]
pub enum CopyForce {
    All,
    Columns(Vec<Name>),
}

/// Opcje `COPY`, już sprawdzone i z wartościami domyślnymi formatu.
#[derive(Debug, Clone, PartialEq)]
pub struct CopyOptions {
    pub format: CopyFormat,
    pub delimiter: u8,
    pub null: String,
    pub default: Option<String>,
    pub header: CopyHeader,
    pub quote: u8,
    pub escape: u8,
    pub force_quote: Option<CopyForce>,
    pub force_not_null: Option<CopyForce>,
    pub force_null: Option<CopyForce>,
    /// JSON: wszystkie wiersze w jednej tablicy.
    pub force_array: bool,
    pub on_error: CopyOnError,
    pub reject_limit: Option<u64>,
    /// `LOG_VERBOSITY`: -1 `silent`, 0 `default`, 1 `verbose`.
    pub verbosity: i8,
}

/// Co przebudowuje `REINDEX`.
#[derive(Debug, Clone, PartialEq)]
pub enum Reindex {
    Index(ObjectName),
    Table(ObjectName),
    Schema(Name),
    /// Wszystkie tabele (`DATABASE`, `SYSTEM` – nie ma tabel systemowych, więc nic).
    Everything { system: bool },
}

/// `PREPARE nazwa [(typ, ...)] AS instrukcja`.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepare {
    pub name: String,
    pub types: Vec<TypeName>,
    /// Tekst za `AS`, już sprawdzony przez parser.
    pub text: String,
    /// Gdzie ten tekst się zaczyna.
    pub start: usize,
}

/// `EXECUTE nazwa [(wyrażenie, ...)]` i jego miejsce w tekście, w które wejdzie przygotowana instrukcja.
#[derive(Debug, Clone, PartialEq)]
pub struct Execute {
    pub name: String,
    pub args: Vec<Expr>,
    pub start: usize,
    pub end: usize,
}

/// Co zapomina `DISCARD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Discard {
    All,
    Plans,
    Sequences,
    Temp,
}

/// `LOCK [TABLE] [ONLY] nazwa [, ...] [IN tryb MODE] [NOWAIT]`.
#[derive(Debug, Clone, PartialEq)]
pub struct LockTable {
    pub tables: Vec<ObjectName>,
    pub mode: TableLock,
    pub nowait: bool,
}

/// Tryby `LOCK TABLE`, od najsłabszego.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TableLock {
    AccessShare,
    RowShare,
    RowExclusive,
    ShareUpdateExclusive,
    Share,
    ShareRowExclusive,
    Exclusive,
    AccessExclusive,
}

impl TableLock {
    /// Czy przy tym trybie nikt inny nie może zmieniać wierszy?
    pub fn stops_writers(self) -> bool {
        self >= TableLock::Share
    }
}

/// `VACUUM [(opcje)] [tabela [(kolumna ...)] ...]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Vacuum {
    pub tables: Vec<ObjectName>,
    pub truncate: bool,
}

/// Rodzaj indeksu w `CREATE INDEX ... USING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessMethod {
    BTree,
    Gin,
    Hnsw,
    Gist,
}

/// Część klucza w `CREATE INDEX`: kolumna albo wyrażenie (z tekstem, jak w CHECK).
#[derive(Debug, Clone, PartialEq)]
pub enum IndexPart {
    Column(Name),
    Expr { expr: Expr, text: String, pos: usize },
}

/// Parametry sekwencji, już z uzupełnionymi wartościami domyślnymi.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SequenceOptions {
    pub increment: i64,
    pub min: i64,
    pub max: i64,
    pub start: i64,
    pub cycle: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Identity {
    Always,
    ByDefault,
}

/// Rodzaj podziału na partycje.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    Range,
    List,
    Hash,
}

/// `PARTITION BY rodzaj (część [COLLATE ...] [klasa], ...)`
#[derive(Debug, Clone, PartialEq)]
pub struct PartitionBy {
    pub strategy: Strategy,
    pub keys: IndexKeys,
    pub pos: usize,
}

/// Granice partycji tak, jak zapisano w SQL.
#[derive(Debug, Clone, PartialEq)]
pub enum BoundSpec {
    Default,
    In(Vec<Expr>),
    Range(Vec<RangeLimit>, Vec<RangeLimit>),
    Hash { modulus: i64, remainder: i64 },
}

#[derive(Debug, Clone, PartialEq)]
pub enum RangeLimit {
    Min,
    Max,
    Value(Expr),
}

/// `PARTITION OF tabela granice`; `pos` = miejsce granic w tekście.
#[derive(Debug, Clone, PartialEq)]
pub struct PartitionOf {
    pub parent: ObjectName,
    pub bounds: BoundSpec,
    pub pos: usize,
}

/// `[CONSTRAINT nazwa] {PRIMARY KEY | UNIQUE} USING INDEX indeks`: ograniczenie z gotowego indeksu.
#[derive(Debug, Clone, PartialEq)]
pub struct FromIndex {
    pub name: Option<Name>,
    pub index: Name,
    pub primary: bool,
    pub defer: Deferral,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateTable {
    pub name: ObjectName,
    pub if_not_exists: bool,
    pub temporary: bool,
    /// `ON COMMIT` (tylko tabela tymczasowa).
    pub on_commit: Option<OnCommit>,
    pub columns: Vec<ColumnSpec>,
    pub like: Vec<Like>,
    pub primary_key: Option<PrimaryKey>,
    pub unique: Vec<Unique>,
    pub exclude: Vec<Exclusion>,
    pub checks: Vec<CheckSpec>,
    pub foreign: Vec<(Option<Name>, References)>,
    pub partition_by: Option<PartitionBy>,
    /// `ADD CONSTRAINT ... USING INDEX`.
    pub from_index: Option<FromIndex>,
    /// Typy w [`CreateTable::columns`] nic wtedy nie znaczą: są takie jak w tabeli nadrzędnej.
    pub partition_of: Option<PartitionOf>,
    /// `INHERITS (rodzic, ...)`
    pub inherits: Vec<ObjectName>,
}

/// `[CONSTRAINT nazwa] CHECK (warunek) [NO INHERIT]`
#[derive(Debug, Clone, PartialEq)]
pub struct CheckSpec {
    pub name: Option<Name>,
    pub expr: Expr,
    pub text: String,
    pub no_inherit: bool,
}

impl CreateTable {
    /// Tabela bez kolumn i ograniczeń.
    pub fn new(name: ObjectName) -> CreateTable {
        CreateTable {
            name,
            if_not_exists: false,
            temporary: false,
            on_commit: None,
            columns: Vec::new(),
            like: Vec::new(),
            primary_key: None,
            unique: Vec::new(),
            exclude: Vec::new(),
            checks: Vec::new(),
            foreign: Vec::new(),
            partition_by: None,
            from_index: None,
            partition_of: None,
            inherits: Vec::new(),
        }
    }
}

/// Klucz główny tabeli albo kolumny.
#[derive(Debug, Clone, PartialEq)]
pub struct PrimaryKey {
    pub name: Option<Name>,
    pub columns: Vec<Name>,
    /// `WITHOUT OVERLAPS` przy ostatniej kolumnie: ten sam klucz może mieć wiele wierszy, byle ich okresy na siebie nie zachodziły.
    pub period: bool,
    pub defer: Deferral,
}

/// Ograniczenie UNIQUE tabeli albo kolumny.
#[derive(Debug, Clone, PartialEq)]
pub struct Unique {
    pub name: Option<Name>,
    pub columns: Vec<Name>,
    /// Jak w [`PrimaryKey`].
    pub period: bool,
    /// `INCLUDE (...)`: kolumny trzymane w indeksie, ale spoza klucza.
    pub include: Vec<Name>,
    /// `NULLS NOT DISTINCT`: NULL jest równy NULL-owi.
    pub nulls_equal: bool,
    pub defer: Deferral,
}

/// Części klucza indeksu z tym, co stoi przy każdej z nich (wszystkie listy tej samej długości).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IndexKeys {
    pub parts: Vec<IndexPart>,
    pub opclasses: Vec<Option<Name>>,
    pub collations: Vec<Option<ObjectName>>,
    /// `(DESC, NULLS FIRST)`.
    pub options: Vec<(bool, bool)>,
}

/// `EXCLUDE [USING metoda] (część WITH operator, ...) [WHERE (warunek)]`
#[derive(Debug, Clone, PartialEq)]
pub struct Exclusion {
    pub name: Option<Name>,
    pub method: AccessMethod,
    pub keys: IndexKeys,
    /// Operator każdej części i jego miejsce w tekście.
    pub operators: Vec<(super::gist::Op, usize)>,
    pub predicate: Option<(Expr, String)>,
    pub defer: Deferral,
}

/// `LIKE wzór [{ INCLUDING | EXCLUDING } co ...]` w `CREATE TABLE`.
#[derive(Debug, Clone, PartialEq)]
pub struct Like {
    pub source: ObjectName,
    /// Ile kolumn podanych wprost stoi wcześniej.
    pub at: usize,
    pub comments: bool,
    pub constraints: bool,
    pub defaults: bool,
    pub generated: bool,
    pub identity: bool,
    pub indexes: bool,
}

/// `CREATE TABLE ... AS zapytanie [WITH [NO] DATA]`.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateTableAs {
    pub name: ObjectName,
    pub if_not_exists: bool,
    pub temporary: bool,
    pub on_commit: Option<OnCommit>,
    /// Nazwy kolumn podane za nazwą tabeli (może ich być mniej niż kolumn wyniku).
    pub columns: Vec<Name>,
    /// Zawsze [`Statement::Select`].
    pub query: Statement,
    pub data: bool,
}

/// Klucz obcy tak, jak zapisano w SQL.
#[derive(Debug, Clone, PartialEq)]
pub struct References {
    pub columns: Vec<Name>,
    pub table: ObjectName,
    /// Puste = klucz główny tabeli docelowej.
    pub target: Vec<Name>,
    /// `PERIOD` przy ostatniej kolumnie: tej tabeli i tabeli docelowej.
    pub period: (bool, bool),
    pub on_delete: Action,
    pub on_update: Action,
    pub defer: Deferral,
}

/// Co dzieje się z tabelą tymczasową przy zatwierdzeniu transakcji.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnCommit {
    #[default]
    PreserveRows,
    DeleteRows,
    Drop,
}

/// Kiedy sprawdzane jest ograniczenie (klucz obcy albo UNIQUE).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Deferral {
    /// NOT DEFERRABLE: zawsze na końcu instrukcji.
    #[default]
    Never,
    /// DEFERRABLE INITIALLY IMMEDIATE: na końcu instrukcji, chyba że transakcja wykona SET CONSTRAINTS ... DEFERRED.
    Immediate,
    /// DEFERRABLE INITIALLY DEFERRED: przy zatwierdzaniu transakcji.
    Deferred,
}

/// Co zrobić z wierszami wskazującymi na usuwany (zmieniany) wiersz.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    /// NO ACTION: błąd, jeśli na końcu instrukcji coś nadal wskazuje na brakujący wiersz.
    Nothing,
    /// Błąd od razu.
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

/// Jedna zmiana w ALTER TABLE.
#[derive(Debug, Clone, PartialEq)]
pub enum Alter {
    /// Element jak w CREATE TABLE: kolumna (z ograniczeniami) albo samo ograniczenie.
    Add { if_not_exists: bool, element: Box<CreateTable>, not_valid: bool },
    /// `VALIDATE CONSTRAINT`
    Validate(Name),
    /// Zmiana bez skutku; kolumna albo indeks muszą istnieć.
    NoEffect { column: Option<Name>, index: Option<Name> },
    /// `OWNER TO`
    Owner(RoleSpec),
    /// `ENABLE | DISABLE | FORCE | NO FORCE ROW LEVEL SECURITY`
    RowSecurity { force: bool, on: bool },
    DropColumn { name: Name, if_exists: bool, cascade: bool },
    DropConstraint { name: Name, if_exists: bool, cascade: bool },
    Type { column: Name, ty: TypeName, collation: Option<ObjectName>, using: Option<Expr> },
    /// `None` = DROP DEFAULT
    Default { column: Name, default: Option<(Expr, String)> },
    NotNull { column: Name, set: bool },
    /// `SET EXPRESSION AS (...)` albo `None` = `DROP EXPRESSION` kolumny generowanej.
    Expression { column: Name, if_exists: bool, expr: Option<(Expr, String)> },
    DropIdentity { column: Name, if_exists: bool },
    /// `ADD GENERATED { ALWAYS | BY DEFAULT } AS IDENTITY [(opcje)]`; granice sekwencji zależą od typu kolumny, więc opcje są tu dla
    /// smallint, integer i bigint (`Err` = komunikat, dlaczego nie pasują do tego typu).
    AddIdentity { column: Name, identity: Identity, options: [Result<SequenceOptions, String>; 3], sequence: Option<ObjectName> },
    /// `SET GENERATED ALWAYS | BY DEFAULT`, `SET INCREMENT BY n`, `RESTART [WITH n]` kolumny IDENTITY.
    Identity { column: Name, generated: Option<Identity>, increment: Option<i64>, restart: Option<Option<i64>> },
    RenameTable(Name),
    SetSchema(Name),
    /// `ALTER VIEW ... SET (...)` i `RESET (...)`.
    ViewOptions(ViewChange),
    RenameColumn(Name, Name),
    RenameConstraint(Name, Name),
    /// `ALTER CONSTRAINT nazwa [NOT] DEFERRABLE ...` klucza obcego.
    Constraint { name: Name, defer: Deferral },
    /// `ENABLE | DISABLE TRIGGER { name | ALL | USER }`.
    Trigger { target: TriggerTarget, enable: bool },
    /// `ATTACH PARTITION nazwa granice`; `pos` = miejsce granic.
    Attach { name: ObjectName, bounds: BoundSpec, pos: usize },
    /// `DETACH PARTITION nazwa [CONCURRENTLY | FINALIZE]`.
    Detach(ObjectName),
    /// `INHERIT rodzic`
    Inherit(ObjectName),
    /// `NO INHERIT rodzic`
    NoInherit(ObjectName),
}

/// `OWNED BY tabela.kolumna`; `None` = `NONE`.
pub type OwnedBy = Option<(ObjectName, Name)>;

#[derive(Debug, Clone, PartialEq)]
pub enum TriggerTarget {
    All,
    User,
    Name(Name),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColumnSpec {
    pub name: Name,
    pub ty: TypeName,
    pub collation: Option<ObjectName>,
    pub not_null: bool,
    /// Wyrażenie i jego tekst źródłowy (tekst trafia do katalogu).
    pub default: Option<(Expr, String)>,
    /// `default` to wyrażenie `GENERATED ALWAYS AS (...)`.
    pub generated: bool,
    /// Kolumna generowana bez `STORED`.
    pub is_virtual: bool,
    /// `None` w parze = SERIAL (zwykła wartość domyślna z własnej sekwencji).
    pub sequence: Option<(Option<Identity>, SequenceOptions)>,
}

impl ColumnSpec {
    pub fn new(name: Name, ty: TypeName) -> ColumnSpec {
        ColumnSpec { name, ty, collation: None, not_null: false, default: None, generated: false, is_virtual: false, sequence: None }
    }
}

/// Opcje widoku z `WITH (...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ViewOptions {
    pub check: Option<CheckOption>,
    /// `security_invoker`: tabele widoku czyta się z prawami tego, kto pyta, a nie właściciela widoku.
    pub invoker: bool,
}

/// Opcje widoku podane w instrukcji; `None` = nie było o nich mowy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ViewChange {
    pub check: Option<Option<CheckOption>>,
    pub invoker: Option<bool>,
}

/// `WITH [LOCAL | CASCADED] CHECK OPTION` widoku: nowy wiersz zapisany przez widok musi być w nim widoczny.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOption {
    /// Tylko warunek tego widoku (i widoków pod nim, które same mają CHECK OPTION).
    Local,
    /// Warunki tego widoku i wszystkich widoków pod nim.
    Cascaded,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableRef {
    pub name: ObjectName,
    pub alias: Option<String>,
    /// Nazwy początkowych kolumn za aliasem: `t AS x(a, b)`.
    pub columns: Vec<Name>,
    /// `ONLY`: bez wierszy z partycji i z tabel dziedziczących.
    pub only: bool,
    /// W tekście instrukcji jest słowo `tableoid`, więc tabela z dziećmi musi podać je w każdym wierszu ([`super::inherit`]).
    pub oid: bool,
    /// `TABLESAMPLE metoda (argumenty) [REPEATABLE (ziarno)]`.
    pub sample: Option<Box<TableSample>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableSample {
    pub method: ObjectName,
    pub args: Vec<Expr>,
    pub seed: Option<Expr>,
}

impl TableRef {
    pub fn system(&self) -> bool {
        self.name.is_system()
    }

    pub fn qualified(&self) -> bool {
        self.name.schema.is_some()
    }
}

/// Źródło wierszy w FROM.
#[derive(Debug, Clone, PartialEq)]
pub enum From {
    Table(TableRef),
    /// `(SELECT ...) [AS] alias (kolumny)`; `lateral` = podzapytanie widzi tabele po lewej.
    Select { select: Box<Select>, alias: Option<Name>, columns: Vec<Name>, lateral: bool },
    Join { left: Box<From>, right: Box<From>, kind: JoinKind, on: JoinOn },
    /// Funkcja zwracająca wiersze, np. `generate_series(1, 10) AS g(n)`.
    Function(Box<FuncRef>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FuncRef {
    pub name: ObjectName,
    pub args: Vec<Expr>,
    /// Ostatni argument ma słowo `VARIADIC`.
    pub variadic: bool,
    /// `WITH ORDINALITY`: dodatkowa kolumna z numerem wiersza.
    pub ordinality: bool,
    pub alias: Option<Name>,
    pub columns: Vec<Name>,
    /// Kolejne funkcje z `ROWS FROM (f(...), g(...))`; ich wiersze stoją obok siebie.
    pub others: Vec<FuncRef>,
    /// Lista kolumn z typami za aliasem (0.11.0, 23f); pusta = nie podano.
    pub fields: Vec<FieldDef>,
    pub json_table: Option<Box<JsonTable>>,
}

impl FuncRef {
    /// Argumenty wszystkich funkcji.
    pub fn all_args(&self) -> impl Iterator<Item = &Expr> {
        let defaults = self.json_columns().into_iter().filter_map(|c| c.value.as_ref()).flat_map(JsonExpr::exprs);
        self.args.iter().chain(self.others.iter().flat_map(|f| &f.args)).chain(defaults)
    }

    fn json_columns(&self) -> Vec<&JsonColumn> {
        self.json_table.as_ref().map_or_else(Vec::new, |t| t.root.all_columns())
    }

    /// Typy wymienione wprost: lista kolumn za aliasem i kolumny `JSON_TABLE`.
    pub fn types(&self) -> impl Iterator<Item = &TypeName> {
        let columns = self.json_columns().into_iter().filter_map(|c| c.value.as_ref()?.returning.as_ref());
        self.all_fields().map(|d| &d.ty).chain(columns)
    }

    pub fn all_fields(&self) -> impl Iterator<Item = &FieldDef> {
        self.fields.iter().chain(self.others.iter().flat_map(|f| &f.fields))
    }
}

/// Przecinek i CROSS JOIN to `Inner` bez warunku.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JoinOn {
    Nothing,
    On(Expr),
    Using(Vec<Name>),
    /// `NATURAL JOIN`: wspólne kolumny obu stron wyznaczane w planerze (0.6.0). Miejsce słowa `NATURAL` i koniec prawej strony, potrzebne
    /// do zapisania widoku z `USING`.
    Natural { start: usize, end: usize },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Insert {
    pub table: TableRef,
    pub columns: Option<Vec<Name>>,
    /// Część każdej z `columns` (`INSERT INTO t (p.x, a[1])`); puste, gdy wszystkie kolumny podano w całości.
    pub paths: Vec<Vec<Subscript>>,
    /// `None` w wierszu = `DEFAULT`. Jeden pusty wiersz = `DEFAULT VALUES`.
    pub rows: Vec<Vec<Option<Expr>>>,
    /// `INSERT ... SELECT` (wtedy `rows` jest puste).
    pub select: Option<Box<Select>>,
    /// `OVERRIDING SYSTEM VALUE`
    pub overriding: bool,
    pub on_conflict: Option<OnConflict>,
    pub returning: Returning,
}

/// Lista RETURNING (pusta = brak klauzuli).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Returning {
    pub items: Vec<SelectItem>,
    /// `RETURNING WITH (OLD AS o, NEW AS n)`; `None` = zwykłe nazwy `old` i `new`.
    pub old: Option<Name>,
    pub new: Option<Name>,
}

impl std::ops::Deref for Returning {
    type Target = Vec<SelectItem>;

    fn deref(&self) -> &Vec<SelectItem> {
        &self.items
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OnConflict {
    pub target: Option<ConflictTarget>,
    pub action: ConflictAction,
    pub pos: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConflictTarget {
    /// `ON CONFLICT (col [COLLATE ...], (expr), ...) [WHERE pred]`
    Columns { parts: Vec<IndexPart>, collations: Vec<Option<ObjectName>>, predicate: Option<Expr> },
    /// `ON CONFLICT ON CONSTRAINT name`
    Constraint(Name),
}

/// Pojedyncze przypisanie w `SET`: kolumna, opcjonalne indeksy tablicy i wartość (`None` = `DEFAULT`).
pub type Assignment = (Name, Vec<Subscript>, Option<Expr>);

#[derive(Debug, Clone, PartialEq)]
pub enum ConflictAction {
    Nothing,
    Update {
        set: Vec<Assignment>,
        filter: Option<Expr>,
    },
    /// `DO SELECT [FOR UPDATE...] [WHERE ...]`: istniejący wiersz trafia do `RETURNING`.
    Select {
        lock: Option<LockStrength>,
        filter: Option<Expr>,
    },
}

/// `DECLARE ... CURSOR FOR ...`
#[derive(Debug, Clone, PartialEq)]
pub struct Declare {
    pub name: String,
    pub binary: bool,
    /// `SCROLL` albo `NO SCROLL`.
    pub scroll: Option<bool>,
    pub hold: bool,
    /// Zawsze `Statement::Select`.
    pub query: Statement,
    /// Cały tekst instrukcji.
    pub source: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fetch {
    pub cursor: String,
    pub dir: Direction,
    /// `ALL` = `i64::MAX`.
    pub count: i64,
    /// `MOVE`: bez wierszy, sama liczba.
    pub moving: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Direction {
    Forward,
    Backward,
    Absolute,
    Relative,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub table: TableRef,
    /// Kolumna, indeksy (`SET a[2] = ...`) i wartość; `None` = `DEFAULT`.
    pub set: Vec<Assignment>,
    /// `UPDATE ... FROM` – dodatkowe źródła złączone z celem (każdy wiersz celu zmienia się co najwyżej raz).
    pub from: Option<From>,
    pub filter: Option<Expr>,
    pub returning: Returning,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Merge {
    pub table: TableRef,
    pub source: From,
    pub on: Expr,
    pub clauses: Vec<MergeClause>,
    pub returning: Returning,
}

impl Merge {
    /// Czy któraś klauzula działa na wierszach celu bez wiersza źródła?
    pub fn may_lack_source(&self) -> bool {
        self.clauses.iter().any(|c| c.kind == MergeWhen::NotMatchedBySource)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MergeClause {
    pub kind: MergeWhen,
    pub condition: Option<Expr>,
    pub action: MergeAction,
    pub pos: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeWhen {
    Matched,
    NotMatchedByTarget,
    NotMatchedBySource,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MergeAction {
    DoNothing,
    Delete,
    Update(Vec<Assignment>),
    Insert {
        columns: Option<Vec<Name>>,
        /// Jak [`Insert::paths`].
        paths: Vec<Vec<Subscript>>,
        overriding: bool,
        /// `None` = `DEFAULT VALUES`; `Some(exprs)` = `VALUES (...)`.
        values: Option<Vec<Option<Expr>>>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectItem {
    /// `*`, `t.*` albo `s.t.*`
    All { schema: Option<Name>, table: Option<Name>, pos: usize },
    /// `end` = koniec wyrażenia w tekście (widok może tam dopisać alias, gdy zmienia się nazwa kolumny).
    Expr { expr: Expr, alias: Option<String>, end: usize },
}

impl Expr {
    /// Odwiedza odwołania do kolumn: (tabela, kolumna). Nie wchodzi do podzapytań
    /// (używane dla CHECK, gdzie ich nie ma).
    pub fn visit_columns(&self, f: &mut dyn FnMut(Option<&Name>, &Name)) {
        match self {
            Expr::String(_) | Expr::Number(_) | Expr::Boolean(_) | Expr::Null | Expr::Param(_) | Expr::WholeRow { .. } | Expr::RowKeys | Expr::CurrentOf(_) => {}
            Expr::Column { table, name, .. } => f(table.as_ref(), name),
            Expr::Window { call, over, .. } => {
                call.visit_columns(f);
                over.partition.iter().chain(over.order.iter().map(|o| &o.expr)).for_each(|e| e.visit_columns(f));
            }
            Expr::And(l) | Expr::Or(l) | Expr::Array(l, _) | Expr::Row(l, _) => l.iter().for_each(|e| e.visit_columns(f)),
            Expr::Call { args, agg, .. } => {
                args.iter().for_each(|e| e.visit_columns(f));
                if let Some(spec) = agg {
                    spec.order.iter().for_each(|o| o.expr.visit_columns(f));
                    spec.filter.iter().for_each(|e| e.visit_columns(f));
                }
            }
            Expr::Not(e) | Expr::Neg(e, _) | Expr::Plus(e, _) => e.visit_columns(f),
            Expr::IsNull { expr, .. }
            | Expr::IsBool { expr, .. }
            | Expr::IsUnknown { expr, .. }
            | Expr::Cast { expr, .. }
            | Expr::Collate { expr, .. }
            | Expr::Field { expr, .. }
            | Expr::FieldAt { expr, .. }
            | Expr::Expand(expr)
            | Expr::Named(_, expr) => {
                expr.visit_columns(f);
            }
            Expr::Binary { left, right, .. } | Expr::Distinct { left, right, .. } => {
                left.visit_columns(f);
                right.visit_columns(f);
            }
            Expr::Operator { left, right, .. } => left.iter().chain([right]).for_each(|e| e.visit_columns(f)),
            Expr::Like { expr, pattern, escape, .. } => {
                expr.visit_columns(f);
                pattern.visit_columns(f);
                if let Some(e) = escape {
                    e.visit_columns(f);
                }
            }
            Expr::SimilarTo { expr, pattern, escape, .. } => {
                expr.visit_columns(f);
                pattern.visit_columns(f);
                if let Some(e) = escape {
                    e.visit_columns(f);
                }
            }
            Expr::In { expr, list, .. } => {
                expr.visit_columns(f);
                list.iter().for_each(|e| e.visit_columns(f));
            }
            Expr::Case { operand, whens, otherwise, .. } => {
                operand.iter().chain(otherwise).for_each(|e| e.visit_columns(f));
                for (when, then) in whens {
                    when.visit_columns(f);
                    then.visit_columns(f);
                }
            }
            Expr::Scalar(..) | Expr::Exists(_) | Expr::ArraySelect(..) | Expr::SetColumn { .. } => {}
            Expr::Quantified { expr, .. } => expr.visit_columns(f),
            Expr::QuantifiedArray { expr, array, .. } => {
                expr.visit_columns(f);
                array.visit_columns(f);
            }
            Expr::Subscript { expr, subs, .. } => {
                expr.visit_columns(f);
                for s in subs {
                    match s {
                        Subscript::Index(e) => e.visit_columns(f),
                        Subscript::Slice(l, u) => l.iter().chain(u).for_each(|e| e.visit_columns(f)),
                        Subscript::Field(_) => {}
                    }
                }
            }
            Expr::Between { expr, low, high, .. } => [expr, low, high].iter().for_each(|e| e.visit_columns(f)),
            Expr::Json(j) => j.exprs().for_each(|e| e.visit_columns(f)),
        }
    }
}

/// Wyrażenie ze składnią SQL/JSON (0.11.0, 23f): `JSON_VALUE(...)`, `x IS JSON`, `JSON_OBJECT(...)`...
#[derive(Debug, Clone, PartialEq)]
pub struct JsonExpr {
    pub op: JsonSyntax,
    /// Odpytywanie: dokument, ścieżka i wartości `PASSING`. Budowanie: argumenty po kolei.
    pub args: Vec<Expr>,
    /// Nazwy wartości `PASSING`.
    pub names: Vec<Name>,
    pub returning: Option<TypeName>,
    pub on_empty: Option<OnJson>,
    pub on_error: Option<OnJson>,
    pub pos: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JsonSyntax {
    Is { what: JsonWhat, unique: bool },
    Exists,
    Value,
    Query { wrapper: Wrapper, omit_quotes: bool },
    /// `absent` = `ABSENT ON NULL`, `unique` = `WITH UNIQUE KEYS`.
    Object { absent: bool, unique: bool },
    Array { absent: bool },
    /// `JSON_ARRAY(SELECT ...)`; argumentem jest tablica z wyników.
    ArrayOf,
    /// `JSON(tekst)`
    Parse { unique: bool },
    Scalar,
    Serialize,
    /// `JSON_ARRAYAGG` i `JSON_OBJECTAGG`; argumentem jest zwykły agregat, a tu zostaje nazwa.
    Aggregate(&'static str),
    /// Składnia SQL/XML (0.13.0, 25e). Nazwy elementów i atrybutów są w [`JsonExpr::names`].
    Xml(XmlSyntax),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum XmlSyntax {
    Parse { document: bool },
    Serialize { document: bool, indent: bool },
    /// Pierwsze argumenty to wartości atrybutów, reszta to zawartość; pierwsza nazwa to nazwa elementu.
    Element { attributes: usize },
    Forest,
    Concat,
    Pi,
    Root(Standalone),
    IsDocument,
    /// Kolumna `XMLTABLE`; w argumentach ścieżka i wartość domyślna, o ile są.
    Column { path: bool, default: bool, not_null: bool },
}

/// `STANDALONE` w `XMLROOT`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Standalone {
    Kept,
    Yes,
    No,
    None,
}

impl JsonSyntax {
    /// Nazwa kolumny wyniku.
    pub fn name(self) -> &'static str {
        match self {
            JsonSyntax::Is { .. } => "?column?",
            JsonSyntax::Exists => "json_exists",
            JsonSyntax::Value => "json_value",
            JsonSyntax::Query { .. } => "json_query",
            JsonSyntax::Object { .. } => "json_object",
            JsonSyntax::Array { .. } | JsonSyntax::ArrayOf => "json_array",
            JsonSyntax::Parse { .. } => "json",
            JsonSyntax::Scalar => "json_scalar",
            JsonSyntax::Serialize => "json_serialize",
            JsonSyntax::Aggregate(name) => name,
            JsonSyntax::Xml(x) => match x {
                XmlSyntax::Parse { .. } => "xmlparse",
                XmlSyntax::Serialize { .. } => "xmlserialize",
                XmlSyntax::Element { .. } => "xmlelement",
                XmlSyntax::Forest => "xmlforest",
                XmlSyntax::Concat => "xmlconcat",
                XmlSyntax::Pi => "xmlpi",
                XmlSyntax::Root(_) => "xmlroot",
                XmlSyntax::IsDocument | XmlSyntax::Column { .. } => "?column?",
            },
        }
    }
}

/// Czego wymaga `IS JSON`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JsonWhat {
    Any,
    Scalar,
    Array,
    Object,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Wrapper {
    Without,
    Conditional,
    Unconditional,
}

/// `... ON EMPTY`, `... ON ERROR`.
#[derive(Debug, Clone, PartialEq)]
pub enum OnJson {
    Error,
    Null,
    True,
    False,
    Unknown,
    EmptyArray,
    EmptyObject,
    Default(Box<Expr>),
}

impl JsonExpr {
    pub fn exprs(&self) -> impl Iterator<Item = &Expr> {
        self.args.iter().chain([&self.on_empty, &self.on_error].into_iter().flatten().filter_map(OnJson::default))
    }
}

impl OnJson {
    pub fn default(&self) -> Option<&Expr> {
        if let OnJson::Default(e) = self { Some(e) } else { None }
    }
}

/// `JSON_TABLE(...)`; dokument i wartości `PASSING` są w [`FuncRef::args`].
#[derive(Debug, Clone, PartialEq)]
pub struct JsonTable {
    /// `XMLTABLE`: nazwy to przedrostki przestrzeni nazw, a wszystkie kolumny są w `root`.
    pub xml: bool,
    pub names: Vec<Name>,
    pub root: JsonLevel,
    pub on_error: Option<OnJson>,
    pub pos: usize,
}

/// Ścieżka i kolumny, które daje każdy znaleziony przez nią element.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonLevel {
    pub path: String,
    pub name: Option<Name>,
    pub columns: Vec<JsonColumn>,
    pub nested: Vec<JsonLevel>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonColumn {
    pub name: Name,
    /// `None` = `FOR ORDINALITY`; w środku typ kolumny, `args` są puste.
    pub value: Option<JsonExpr>,
    pub path: Option<String>,
}

impl JsonLevel {
    /// Wszystkie kolumny razem z zagnieżdżonymi.
    pub fn all_columns(&self) -> Vec<&JsonColumn> {
        self.columns.iter().chain(self.nested.iter().flat_map(JsonLevel::all_columns)).collect()
    }
}

/// Pole z listy `AS x(a int, b text)` za funkcją zwracającą `record`.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldDef {
    pub name: Name,
    pub ty: TypeName,
    pub collation: Option<ObjectName>,
}

/// Pozycja ORDER BY (w GROUP BY kierunek jest bez znaczenia).
#[derive(Debug, Clone, PartialEq)]
pub struct OrderItem {
    pub expr: Expr,
    pub desc: bool,
    pub nulls_first: bool,
    pub pos: usize,
}

/// `OVER nazwa` albo `OVER (PARTITION BY ... ORDER BY ... ramka)`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Over {
    pub name: Option<Name>,
    /// `OVER (nazwa ORDER BY ...)`: okno, z którego brany jest podział i porządek.
    pub base: Option<Name>,
    pub partition: Vec<Expr>,
    pub order: Vec<OrderItem>,
    pub frame: Option<OverFrame>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OverFrame {
    pub mode: FrameMode,
    pub start: FrameEdge,
    pub end: FrameEdge,
    pub exclude: Exclude,
}

/// Wiersze ramki, które mimo wszystko się nie liczą.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Exclude {
    #[default]
    Nothing,
    CurrentRow,
    /// Bieżący wiersz i wszystkie równe mu według ORDER BY.
    Group,
    /// Tylko te równe, bez bieżącego.
    Ties,
}

/// Jednostka ramki okna: ROWS (wiersze), RANGE (wartości ORDER BY), GROUPS (grupy równe).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FrameMode {
    Rows,
    Range,
    Groups,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FrameEdge {
    First,
    Before(Expr),
    Current,
    After(Expr),
    Last,
}

/// Zapytanie z listy WITH.
#[derive(Debug, Clone, PartialEq)]
pub struct With {
    pub name: Name,
    pub columns: Vec<Name>,
    pub select: Box<Select>,
    /// CTE modyfikujący (`INSERT`/`UPDATE`/`DELETE`/`MERGE ... RETURNING`); wtedy `select` jest puste.
    pub dml: Option<Box<Statement>>,
    /// Czytane w jednym miejscu (albo `NOT MATERIALIZED`): można je wstawić jak podzapytanie.
    pub inline: bool,
    /// Główna zmiana danych z niego nie czyta, więc wykonuje się przed nim (tak samo robi PostgreSQL).
    pub after: bool,
    /// Wysokość zapytania, do limitu zagnieżdżenia.
    pub height: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SetKind {
    Union,
    Intersect,
    Except,
}

/// Kilka zapytań połączonych tym samym operatorem.
#[derive(Debug, Clone, PartialEq)]
pub struct SetOp {
    pub kind: SetKind,
    pub all: bool,
    pub inputs: Vec<Select>,
    /// Nazwa do komunikatów (`VALUES` to UNION ALL wierszy).
    pub what: &'static str,
}

impl SetOp {
    /// Czy porównuje wiersze (wszystko poza UNION ALL)?
    pub fn distinct(&self) -> bool {
        !(self.all && self.kind == SetKind::Union)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Select {
    pub with: Vec<With>,
    pub recursive: bool,
    /// Wtedy z pozostałych pól używane są tylko `order`, `limit` i `offset`.
    pub set: Option<Box<SetOp>>,
    pub distinct: bool,
    /// `DISTINCT ON (...)`; wtedy `distinct` też jest prawdą.
    pub distinct_on: Vec<OrderItem>,
    pub items: Vec<SelectItem>,
    pub from: Option<From>,
    pub filter: Option<Expr>,
    /// Wszystkie wyrażenia z GROUP BY, także te z `ROLLUP`, `CUBE` i `GROUPING SETS`.
    pub group: Vec<OrderItem>,
    /// `None` = zwykła lista wyrażeń (albo brak GROUP BY).
    pub grouping: Option<Box<Grouping>>,
    pub having: Option<Expr>,
    /// Klauzula WINDOW.
    pub windows: Vec<(Name, Over)>,
    pub order: Vec<OrderItem>,
    pub limit: Option<Expr>,
    /// `FETCH FIRST n ROWS WITH TIES`: także wiersze równe ostatniemu według ORDER BY.
    pub ties: bool,
    pub offset: Option<Expr>,
    /// `FOR UPDATE` i pokrewne (może być kilka klauzul).
    pub locks: Vec<Lock>,
}

impl Select {
    pub fn is_grouped(&self) -> bool {
        !self.group.is_empty() || self.grouping.is_some()
    }
}

/// GROUP BY inne niż zwykła lista wyrażeń (0.11.0).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Grouping {
    /// `GROUP BY DISTINCT`: bez powtórzonych zestawów.
    pub distinct: bool,
    pub items: Vec<GroupItem>,
}

/// Element GROUP BY; liczby to numery wyrażeń w `Select::group`.
#[derive(Debug, Clone, PartialEq)]
pub enum GroupItem {
    /// Wyrażenie, krotka `(a, b)` albo puste `()`.
    One(Vec<usize>),
    Rollup(Vec<Vec<usize>>),
    Cube(Vec<Vec<usize>>),
    Sets(Vec<GroupItem>),
}

/// Klauzula blokady wierszy: `FOR UPDATE [OF t, ...] [NOWAIT | SKIP LOCKED]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Lock {
    pub strength: LockStrength,
    /// Puste = wszystkie tabele z FROM.
    pub of: Vec<Name>,
    pub wait: LockWait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockStrength {
    Update,
    NoKeyUpdate,
    Share,
    KeyShare,
}

impl LockStrength {
    /// Nazwa do komunikatów, jak w PostgreSQL.
    pub fn clause(self) -> &'static str {
        match self {
            LockStrength::Update => "FOR UPDATE",
            LockStrength::NoKeyUpdate => "FOR NO KEY UPDATE",
            LockStrength::Share => "FOR SHARE",
            LockStrength::KeyShare => "FOR KEY SHARE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockWait {
    Block,
    NoWait,
    SkipLocked,
}

/// Typ wyniku funkcji w `CREATE FUNCTION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineKind {
    Function,
    Procedure,
    Aggregate,
    Any,
}

/// Typ wyniku z parsera (przed rozwiązaniem typów użytkownika i wierszy tabel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AstReturnType {
    Value(TypeName),
    Void,
    Trigger,
    Procedure,
    Record,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReturnType {
    Value(DataType),
    Void,
    Trigger,
    Procedure,
    /// Wiersz z kilku kolumn: parametry `OUT`, `RETURNS TABLE (...)` albo wiersz tabeli.
    Record,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgMode {
    In,
    Out,
    InOut,
    Variadic,
    /// Kolumna z `RETURNS TABLE (...)`.
    Table,
}

impl ArgMode {
    pub fn is_input(self) -> bool {
        matches!(self, ArgMode::In | ArgMode::InOut | ArgMode::Variadic)
    }

    pub fn is_output(self) -> bool {
        matches!(self, ArgMode::Out | ArgMode::InOut | ArgMode::Table)
    }
}

/// Parametr w definicji funkcji.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionArg {
    pub name: Option<Name>,
    pub ty: TypeName,
    pub mode: ArgMode,
    /// Tekst wartości domyślnej.
    pub default: Option<String>,
}

/// `CREATE [OR REPLACE] FUNCTION` (0.9.0).
#[derive(Debug, Clone, PartialEq)]
pub struct CreateFunction {
    pub name: ObjectName,
    pub or_replace: bool,
    pub args: Vec<FunctionArg>,
    /// `None`: wynik wyznaczają parametry `OUT` i kolumny `TABLE`.
    pub returns: Option<AstReturnType>,
    /// `RETURNS [SETOF] tabela`: wiersz tej tabeli albo widoku.
    pub row_of: Option<ObjectName>,
    /// `SETOF` albo `TABLE (...)`: wynik ma wiele wierszy.
    pub set: bool,
    pub language: Language,
    pub volatility: Volatility,
    pub strict: bool,
    /// `SECURITY DEFINER`: funkcja działa z prawami właściciela.
    pub definer: bool,
    pub body: String,
    /// Treść z `RETURN` albo `BEGIN ATOMIC`: sprawdzana zawsze, także przy `check_function_bodies = off`.
    pub inline: bool,
}

/// Cechy funkcji, które da się zmienić przez `ALTER FUNCTION`; `None` = nie podano.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RoutineOptions {
    pub volatility: Option<Volatility>,
    pub strict: Option<bool>,
    pub definer: Option<bool>,
    /// Podano `ROWS`, które ma sens tylko dla funkcji zwracającej wiersze.
    pub rows: bool,
}

/// `CREATE [OR REPLACE] AGGREGATE` (0.12.0).
#[derive(Debug, Clone, PartialEq)]
pub struct CreateAggregate {
    pub name: ObjectName,
    pub or_replace: bool,
    pub args: Vec<FunctionArg>,
    pub sfunc: ObjectName,
    pub stype: TypeName,
    pub finalfunc: Option<ObjectName>,
    /// `FINALFUNC_EXTRA`: funkcja końcowa dostaje jeszcze NULL-e typów argumentów (wybierają jej wariant).
    pub final_extra: bool,
    pub init: Option<String>,
}

/// `CREATE OPERATOR` (0.14.0). `None` przy typie = nie podano go.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateOperator {
    pub name: ObjectName,
    pub left: Option<TypeName>,
    pub right: Option<TypeName>,
    pub function: Option<ObjectName>,
    pub options: OperatorOptions,
}

/// Cechy operatora, które da się też zmienić przez `ALTER OPERATOR`; `None` = nie podano.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OperatorOptions {
    pub commutator: Option<ObjectName>,
    pub negator: Option<ObjectName>,
    /// Wewnętrzne `None` = `NONE`.
    pub restrict: Option<Option<ObjectName>>,
    pub join: Option<Option<ObjectName>>,
    pub hashes: Option<bool>,
    pub merges: Option<bool>,
}

/// Moment wywołania wyzwalacza.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerTiming {
    Before,
    After,
    /// Tylko na widoku, zamiast zapisu.
    InsteadOf,
}

/// Poziom wywołania wyzwalacza.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerLevel {
    Row,
    Statement,
}

pub const TRIG_INSERT: u8 = 1;
pub const TRIG_UPDATE: u8 = 2;
pub const TRIG_DELETE: u8 = 4;
pub const TRIG_TRUNCATE: u8 = 8;

/// `CREATE [OR REPLACE] [CONSTRAINT] TRIGGER` (0.9.0, 21e, 21h3).
#[derive(Debug, Clone, PartialEq)]
pub struct CreateTrigger {
    pub name: Name,
    pub or_replace: bool,
    pub timing: TriggerTiming,
    pub level: TriggerLevel,
    pub events: u8,
    pub columns: Vec<Name>,
    pub table: ObjectName,
    /// `CONSTRAINT TRIGGER`; tylko on może być odkładany.
    pub constraint: bool,
    pub defer: Deferral,
    /// `REFERENCING OLD TABLE AS ...` i `NEW TABLE AS ...`.
    pub old_table: Option<Name>,
    pub new_table: Option<Name>,
    pub when: Option<(Expr, String)>,
    pub function: ObjectName,
    pub args: Vec<String>,
}

/// Język treści funkcji.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Sql,
    PlPgSql,
    /// Bez treści: agregat.
    Internal,
    /// Funkcja rozszerzenia, napisana w Ruście ([`super::extension`]).
    Native,
}

/// Obietnica autora funkcji, kiedy jej wynik może się zmienić.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Volatility {
    /// Zawsze ten sam wynik dla tych samych argumentów.
    Immutable,
    /// Ten sam wynik w obrębie jednej instrukcji.
    Stable,
    Volatile,
}

/// Funkcja wskazana w `DROP FUNCTION`; bez listy typów nazwa musi być jednoznaczna.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionRef {
    pub name: ObjectName,
    pub args: Option<Vec<TypeName>>,
}

/// `CREATE POLICY` (0.13.0, 25a4). Wyrażenia zostają tekstem, bo tak trafiają do katalogu.
#[derive(Debug, Clone, PartialEq)]
pub struct CreatePolicy {
    pub name: Name,
    pub table: ObjectName,
    pub permissive: bool,
    pub command: PolicyCommand,
    /// `None` na liście = `PUBLIC`.
    pub roles: Vec<Option<RoleSpec>>,
    pub using: Option<String>,
    pub check: Option<String>,
}

/// `ALTER POLICY`: `None` = bez zmian.
#[derive(Debug, Clone, PartialEq)]
pub struct AlterPolicy {
    pub name: Name,
    pub table: ObjectName,
    pub roles: Option<Vec<Option<RoleSpec>>>,
    pub using: Option<String>,
    pub check: Option<String>,
}
