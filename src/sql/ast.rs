//! Drzewo składni (AST) – wynik parsera. Jeszcze bez wiedzy o tabelach i typach;
//! nazwy rozwiązuje `bind`.

use super::types::DataType;

/// Nazwa z pozycją w tekście SQL (do komunikatów o błędach).
#[derive(Debug, Clone, PartialEq)]
pub struct Name {
    pub text: String,
    pub pos: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Literał `'...'` – typ wynika z kontekstu (jak w PostgreSQL).
    String(String),
    /// Liczba tak, jak zapisano (ze znakiem).
    Number(String),
    Boolean(bool),
    Null,
    /// `$1` → 0
    Param(usize),
    Column { table: Option<Name>, name: Name },
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    Neg(Box<Expr>, usize),
    Plus(Box<Expr>, usize),
    Binary { op: BinOp, left: Box<Expr>, right: Box<Expr>, pos: usize },
    Distinct { left: Box<Expr>, right: Box<Expr>, not: bool, pos: usize },
    IsNull { expr: Box<Expr>, not: bool },
    /// `IS [NOT] TRUE/FALSE`
    IsBool { expr: Box<Expr>, value: bool, not: bool },
    /// `IS [NOT] UNKNOWN`
    IsUnknown { expr: Box<Expr>, not: bool },
    Like { expr: Box<Expr>, pattern: Box<Expr>, escape: Option<Box<Expr>>, not: bool, ci: bool, pos: usize },
    In { expr: Box<Expr>, list: Vec<Expr>, not: bool, pos: usize },
    Between { expr: Box<Expr>, low: Box<Expr>, high: Box<Expr>, not: bool, pos: usize },
    Cast { expr: Box<Expr>, to: DataType, pos: usize },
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
    Concat,
}

impl BinOp {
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
            BinOp::Concat => "||",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    /// Pusty tekst albo sam komentarz.
    Empty,
    CreateTable(CreateTable),
    DropTable { names: Vec<Name>, if_exists: bool },
    Insert(Insert),
    Select(Select),
    Update(Update),
    Delete { table: TableRef, filter: Option<Expr> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateTable {
    pub name: Name,
    pub if_not_exists: bool,
    pub columns: Vec<ColumnSpec>,
    /// Nazwa ograniczenia (jeśli podano) i kolumny klucza.
    pub primary_key: Option<(Option<Name>, Vec<Name>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColumnSpec {
    pub name: Name,
    pub ty: DataType,
    pub not_null: bool,
    /// Wyrażenie i jego tekst źródłowy (tekst trafia do katalogu).
    pub default: Option<(Expr, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableRef {
    pub name: Name,
    pub alias: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Insert {
    pub table: TableRef,
    pub columns: Option<Vec<Name>>,
    /// `None` w wierszu = `DEFAULT`. Jeden pusty wiersz = `DEFAULT VALUES`.
    pub rows: Vec<Vec<Option<Expr>>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub table: TableRef,
    /// `None` = `DEFAULT`
    pub set: Vec<(Name, Option<Expr>)>,
    pub filter: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectItem {
    /// `*` albo `t.*`
    All { table: Option<Name>, pos: usize },
    Expr { expr: Expr, alias: Option<String> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderItem {
    pub expr: Expr,
    pub desc: bool,
    pub nulls_first: bool,
    pub pos: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Select {
    pub items: Vec<SelectItem>,
    pub from: Option<TableRef>,
    pub filter: Option<Expr>,
    pub order: Vec<OrderItem>,
    pub limit: Option<Expr>,
    pub offset: Option<Expr>,
}
