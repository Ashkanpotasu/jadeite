use std::fmt;
use std::io;

/// Błędy zwracane przez bazę.
#[derive(Debug)]
pub enum Error {
    /// Błąd systemu plików.
    Io(io::Error),
    /// Plik jest uszkodzony (zła suma kontrolna, niepoprawna struktura) albo nie jest bazą Jadeite.
    Corruption(String),
    /// Klucz przekracza [`crate::MAX_KEY_SIZE`].
    KeyTooLarge { len: usize, max: usize },
    /// Wartość przekracza [`crate::MAX_VALUE_SIZE`].
    ValueTooLarge { len: usize, max: usize },
    /// Plik jest już otwarty przez inny proces lub inną instancję `Db`.
    Locked,
    /// Transakcja została wycofana po błędzie zapisu lub uszkodzeniu danych;
    /// trzeba rozpocząć nową.
    TransactionAborted,
    /// Inna transakcja pisze dłużej niż `busy_timeout` – nie udało się rozpocząć zapisu.
    Busy,
    /// Baza jest zaszyfrowana, a nie podano hasła (albo nowe hasło jest puste).
    PasswordRequired,
    WrongPassword,
    /// Podano hasło, ale baza nie jest zaszyfrowana. Szyfrowanie wybiera się przy tworzeniu bazy.
    NotEncrypted,
    /// Błąd SQL: składnia, nieznana tabela, naruszone ograniczenie itd.
    Sql(Box<SqlError>),
}

/// Szczegóły błędu SQL – kod, treść, opis, podpowiedź i pozycja takie, jakie podałby PostgreSQL.
///
/// `#[non_exhaustive]`: mogą dojść nowe pola (jak `hint` w 0.2.0); poza biblioteką błąd tworzy [`SqlError::new`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SqlError {
    /// Pięcioznakowy kod SQLState, np. `23505` (naruszenie unikalności).
    pub code: &'static str,
    pub message: String,
    /// Dodatkowy opis, np. która wartość klucza się powtórzyła.
    pub detail: Option<String>,
    /// Podpowiedź, co z tym zrobić (`HINT` w PostgreSQL), np. `Use DROP ... CASCADE to drop the dependent objects too.`
    pub hint: Option<String>,
    /// Miejsce błędu w treści funkcji, procedury albo wyzwalacza (`CONTEXT` w PostgreSQL).
    pub context: Option<String>,
    /// Miejsce błędu w tekście SQL: numer znaku od 1.
    pub position: Option<usize>,
}

impl SqlError {
    /// Błąd z kodem i treścią, bez opisu, podpowiedzi, kontekstu i pozycji.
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

impl Error {
    /// Kod SQLState (dla JDBC). Każdy błąd ma jakiś kod, nie tylko błędy SQL.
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
            Error::Sql(e) => {
                write!(f, "{} (SQLSTATE {})", e.message, e.code)?;
                e.detail.as_ref().map_or(Ok(()), |d| write!(f, ": {d}"))
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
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
        "anyelement", "anyenum", "anymultirange", "anynonarray", "anyrange", "internal", "macaddr", "macaddr8", "money", "xml",
    ];
    let text = &name.name.text;
    if name.schema_str().is_none_or(|s| s == "pg_catalog") && MISSING.contains(&text.as_str()) {
        return sql_err_at("0A000", format!("type \"{text}\" is not supported yet"), name.pos());
    }
    sql_err_at("42704", format!("type \"{text}\" does not exist"), name.pos())
}
