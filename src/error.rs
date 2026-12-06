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
