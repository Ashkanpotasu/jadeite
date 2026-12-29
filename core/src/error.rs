use std::fmt;
use std::io;

/// Errors returned by the database.
#[non_exhaustive]
#[derive(Debug)]
pub enum Error {
    /// Filesystem I/O error.
    Io(io::Error),
    /// File corruption (bad checksum, invalid structure) or unrecognized file format.
    Corruption(String),
    /// Key exceeds [`crate::MAX_KEY_SIZE`].
    KeyTooLarge { len: usize, max: usize },
    /// Value exceeds [`crate::MAX_VALUE_SIZE`].
    ValueTooLarge { len: usize, max: usize },
    /// Database file is already locked by another process or `Db` instance.
    Locked,
    /// Transaction was aborted after a write error or corruption; start a new one.
    TransactionAborted,
    /// Another transaction held the writer lock longer than `busy_timeout`.
    Busy,
    /// Database is encrypted and no password was provided (or the new password is empty).
    PasswordRequired,
    /// Provided password is incorrect.
    WrongPassword,
    /// Password was provided, but the database file is not encrypted.
    NotEncrypted,
    /// SQL error (syntax, missing table, constraint violation, etc.).
    Sql(Box<SqlError>),
}

/// Details of a SQL error matching PostgreSQL fields (code, message, detail, hint, context, and position).
///
/// Marked `#[non_exhaustive]`; construct outside the crate via [`SqlError::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SqlError {
    /// Five-character SQLSTATE code (for example `23505` for unique violation).
    pub code: &'static str,
    /// Primary human-readable error message.
    pub message: String,
    /// Additional context, such as the conflicting key value.
    pub detail: Option<String>,
    /// Suggested remediation (`HINT` in PostgreSQL).
    pub hint: Option<String>,
    /// Call stack or location inside a function, procedure, or trigger (`CONTEXT` in PostgreSQL).
    pub context: Option<String>,
    /// 1-based character position in the SQL text, if available.
    pub position: Option<usize>,
}

impl SqlError {
    /// Creates a new `SqlError` with a SQLSTATE code and message.
    pub fn new(code: &'static str, message: impl Into<String>) -> SqlError {
        SqlError { code, message: message.into(), detail: None, hint: None, context: None, position: None }
    }
}

pub(crate) fn sql_err(code: &'static str, message: impl Into<String>) -> Error {
    Error::Sql(Box::new(SqlError::new(code, message)))
}

/// Błąd z pozycją. Wewnątrz modułu `sql` pozycja to offset w bajtach; na numer znaku
/// zamienia ją [`Error::with_char_position`] przy wyjściu do użytkownika.
pub(crate) fn sql_err_at(code: &'static str, message: impl Into<String>, pos: usize) -> Error {
    sql_err(code, message).or_at(pos)
}

/// 42883 jak w PostgreSQL: nie ma funkcji ani operatora dla tych typów argumentów – z podpowiedzią o rzutowaniu.
pub(crate) fn no_match(message: impl Into<String>) -> Error {
    let message = message.into();
    let what = if message.starts_with("operator") { "operator" } else { "function" };
    let hint = format!("No {what} matches the given name and argument types. You might need to add explicit type casts.");
    sql_err("42883", message).with_hint(hint)
}

impl fmt::Display for SqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (SQLSTATE {})", self.message, self.code)?;
        self.detail.as_ref().map_or(Ok(()), |d| write!(f, ": {d}"))
    }
}

impl std::error::Error for SqlError {}

impl Error {
    /// Returns the five-character SQLSTATE code corresponding to this error.
    pub fn sqlstate(&self) -> &'static str {
        match self {
            Error::Sql(e) => e.code,
            Error::Io(_) => "58030",
            Error::Corruption(_) => "XX001",
            Error::KeyTooLarge { .. } | Error::ValueTooLarge { .. } => "54000",
            Error::Locked => "55006",
            Error::TransactionAborted => "25P02",
            Error::Busy => "55P03",
            Error::PasswordRequired | Error::WrongPassword => "28P01",
            Error::NotEncrypted => "55000",
        }
    }

    /// Ustawia podpowiedź błędu SQL.
    pub(crate) fn with_hint(mut self, hint: impl Into<String>) -> Error {
        if let Error::Sql(e) = &mut self {
            e.hint = Some(hint.into());
        }
        self
    }

    /// Ustawia szczegóły błędu SQL.
    pub(crate) fn with_detail(mut self, detail: impl Into<String>) -> Error {
        if let Error::Sql(e) = &mut self {
            e.detail = Some(detail.into());
        }
        self
    }

    /// Dopisuje linię kontekstu (`CONTEXT` w PostgreSQL) do błędu SQL.
    pub(crate) fn add_context(mut self, line: impl AsRef<str>) -> Error {
        if let Error::Sql(e) = &mut self {
            match &mut e.context {
                Some(existing) => {
                    existing.push('\n');
                    existing.push_str(line.as_ref());
                }
                None => e.context = Some(line.as_ref().to_string()),
            }
        }
        self
    }

    /// Dodaje pozycję, jeśli błąd SQL jeszcze jej nie ma.
    pub(crate) fn or_at(mut self, pos: usize) -> Error {
        if let Error::Sql(e) = &mut self {
            e.position.get_or_insert(pos);
        }
        self
    }

    /// Zamienia offset w bajtach na numer znaku (od 1), jak w PostgreSQL.
    pub(crate) fn with_char_position(mut self, sql: &str) -> Error {
        if let Error::Sql(e) = &mut self {
            e.position = e.position.map(|b| sql.char_indices().take_while(|(i, _)| *i < b).count() + 1);
        }
        self
    }
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Corruption(msg) => write!(f, "database corruption: {msg}"),
            Error::KeyTooLarge { len, max } => write!(f, "key too large: {len} bytes (max {max})"),
            Error::ValueTooLarge { len, max } => {
                write!(f, "value too large: {len} bytes (max {max})")
            }
            Error::Locked => write!(f, "database file is locked by another instance"),
            Error::TransactionAborted => write!(f, "transaction was aborted after an earlier error"),
            Error::Busy => write!(f, "database is busy: another write transaction did not finish in time"),
            Error::PasswordRequired => write!(f, "database encryption requires a non-empty password"),
            Error::WrongPassword => write!(f, "wrong database password"),
            Error::NotEncrypted => write!(f, "a password was given, but the database is not encrypted"),
            Error::Sql(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            Error::Sql(e) => Some(e.as_ref()),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

/// Brak typu o tej nazwie; typ, który zna PostgreSQL, a my nie, daje `0A000` zamiast mylącego „nie istnieje”.
#[cold]
pub(crate) fn unknown_type(name: &crate::sql::ast::ObjectName) -> Error {
    const MISSING: &[&str] = &[
        "any", "anyarray", "anycompatible", "anycompatiblearray", "anycompatiblemultirange", "anycompatiblenonarray", "anycompatiblerange",
        "anyelement", "anyenum", "anymultirange", "anynonarray", "anyrange", "internal",
    ];
    let text = &name.name.text;
    if name.schema_str().is_none_or(|s| s == "pg_catalog") && MISSING.contains(&text.as_str()) {
        return sql_err_at("0A000", format!("type \"{text}\" is not supported yet"), name.pos());
    }
    sql_err_at("42704", format!("type \"{text}\" does not exist"), name.pos())
}
