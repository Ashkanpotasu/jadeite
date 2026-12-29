//! Warstwa SQL (dialekt PostgreSQL) nad B+drzewami.
//!
//! Droga zapytania: tekst → `lexer` (tokeny) → `parser` (AST) → `expr`/`exec` (nazwy, typy,
//! wybór zakresu klucza) → wiersze. Opis tabel trzyma `catalog`, zapis wierszy – `codec`.

mod access;
mod aggregate;
mod array;
mod arrayfn;
pub(crate) mod ast;
mod catalog;
mod codec;
mod collation;
mod comment;
mod composite;
pub(crate) mod cursor;
mod datetime;
pub(crate) use datetime::timestamp_text;
mod ddl;
pub(crate) mod domain;
mod encode;
pub(crate) mod enum_type;
mod exec;
mod expand;
mod explain;
mod expr;
mod extension;
mod foreign;
mod func;
mod format;
mod regex;
mod jsonpath;
mod geo;
mod geofn;
pub(crate) mod gin;
mod gist;
mod hnsw;
mod hstore;
mod ltree;
pub(crate) mod recover;
mod inherit;
mod bits;
mod builtin;
mod vecfn;
mod vector;
mod interval;
mod ispell;
mod json;
mod jsonfn;
mod spatial;
mod sqljson;
mod srf;
mod labels;
mod lexer;
mod like;
mod matview;
mod md5;
mod mac;
mod money;
mod named;
mod names;
mod net;
mod numeric;
mod oid;
mod operator;
mod order;
mod orderedset;
mod parser;
mod partition;
mod pg;
mod plan;
mod plpgsql;
mod policy;
mod privileges;
mod range;
mod range_type;
mod base_type;
mod rangefn;
mod record;
mod routine;
mod roles;
pub(crate) use roles::{Logins, RoleSource, change::in_script, wrong_login};
pub(crate) use encode::plain_base64 as decode_base64;
mod rowcmp;
mod run;
mod prepared;
mod sample;
mod seqmem;
mod sets;
mod settings;
mod spill;
mod stats;
mod system;
mod temp;
mod trigger;
mod trigram;
mod tsearch;
mod tsconfig;
mod tsdict;
mod tsfn;
mod tsheadline;
mod tsmatch;
mod tsobject;
mod tsparse;
mod tsset;
mod types;
mod view;
mod window;
mod xml;
mod xmlfn;
mod xmlmap;
mod xpath;
mod zone;

use std::cell::OnceCell;
use crate::sync::Mutex;
use std::collections::HashMap;
use std::ops::Bound;
use crate::sync::atomic::{AtomicU32, Ordering::Relaxed};
use crate::sync::{Arc, RwLock};

pub(crate) use catalog::keep_sequences;
use routine::InUse;
pub use exec::{ColumnInfo, Description, Open, Row, Rows, Settled};
pub use catalog::KeyOpt;
pub use interval::{Interval, IntervalFields};
pub use json::{Json, Jsonb};
pub use datetime::TimeTz;
pub use money::Money;
pub use geo::{Circle, GeoKind, Geometry, Line, Point, Rect};
pub use mac::Mac;
pub use net::Inet;
pub use xml::Xml;
pub use numeric::Numeric;
pub use oid::{Reg, RegKind};
pub use record::Record;
pub use bits::BitString;
pub use range::{Multirange, Range, RangeKind};
pub use base_type::BaseKind;
pub use enum_type::EnumLabel;
pub use hstore::Hstore;
pub use ltree::{Lquery, Ltree, Ltxtquery};
pub use settings::{Mailbox, SessionHandle, SettingsMark};
pub(crate) use settings::Marked;
pub(crate) use ast::Statement;
pub(crate) use seqmem::current_session;
pub use system::catalog_scope;
pub(crate) use prepared::{discard_in_transaction, lock_outside_transaction};
pub use routine::{Notice, collect_notices};
pub(crate) use exec::copy_piece;
pub(crate) use routine::{emit_notice, forget_notices, notice_count, warn};
pub use zone::{RowsZone, value_offset};
pub use enum_type::RowsEnums;
pub fn parse_jsonpath(text: &str) -> Result<String> {
    jsonpath::parse(text).map(|p| jsonpath::to_string(&p))
}
pub(crate) use foreign::Deferred;
pub(crate) use ddl::concurrent::PreparedCreate;
pub(crate) use settings::Settings;
pub(crate) use temp::orphans;
pub use tsearch::{TsQuery, TsVector};
pub use vector::{HalfVec, SparseVec, Vector};
pub use array::{Array, Dimension};
pub use types::{ArrayType, DataType, Value};

use crate::btree::{BTree, Checker, Iter, Root, Source, TreeStats};
use crate::error::{Error, Result, sql_err};
use crate::cache::Padded;
use crate::SyncMode;
use crate::pager::{PageRead, READER_SHARDS, WriteView, reader_shard};

/// Ile sparsowanych zapytań pamiętamy.
const STATEMENTS: usize = 256;

/// Ile z nich ma własną kopię w jednej części wątków.
const HOT_STATEMENTS: usize = 64;

/// Co które użycie wspólnej kopii daje części wątków własną. Parsowanie i plan rozkładają się więc na tyle wykonań, nawet
/// gdy częstych zapytań jest więcej niż miejsc i kopie ciągle się wymieniają.
const HOT_AFTER: u32 = 100;

/// Pamięć z kluczem w postaci tekstu SQL.
type Statements<T> = RwLock<HashMap<String, T>>;

/// Pamięć wspólna dla wszystkich transakcji jednej bazy.
#[derive(Default)]
pub(crate) struct Shared {
    objects: catalog::Objects,
    /// Tekst SQL → sparsowana instrukcja (aplikacje wysyłają w kółko te same teksty) i licznik użyć.
    statements: Statements<(Arc<parser::Parsed>, AtomicU32)>,
    /// Często używane instrukcje osobno dla każdej części wątków ([`reader_shard`]), razem z planami: wspólne liczniki
    /// odwołań i blokady, zmieniane przy każdym zapytaniu, dławiły odczyty z wielu wątków.
    hot: [Padded<Statements<Arc<parser::Parsed>>>; READER_SHARDS],
    /// Schematy tymczasowe zakończonych sesji, do usunięcia przez najbliższego wolnego pisarza.
    pub(crate) graves: Arc<temp::Graves>,
    /// Katalog z listami słów (`tsearch_data` obok pliku bazy); puste = baza w pamięci.
    pub(crate) text_directory: Option<std::path::PathBuf>,
}

impl Shared {
    pub(crate) fn text_directory(&self) -> Option<&std::path::Path> {
        self.text_directory.as_deref()
    }

    /// Ustawia go otwarcie bazy z pliku.
    pub(crate) fn lies_at(&mut self, database: &std::path::Path) {
        let full = std::path::absolute(database).unwrap_or_else(|_| database.into());
        self.text_directory = full.parent().map(|d| d.join(tsobject::DIRECTORY));
    }
}

/// Wpisuje instrukcję do pamięci; pełna pamięć jest najpierw czyszczona.
fn remember<T>(map: &mut HashMap<String, T>, max: usize, sql: &str, entry: T) {
    if map.len() >= max {
        map.clear();
    }
    map.insert(sql.to_string(), entry);
}

/// Instrukcja savepointu (jak w PostgreSQL); nazwa po zamianie na małe litery, jak każdy identyfikator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavepointCommand {
    /// `SAVEPOINT nazwa`
    Create(String),
    /// `ROLLBACK TO [SAVEPOINT] nazwa`
    RollbackTo(String),
    /// `RELEASE [SAVEPOINT] nazwa`
    Release(String),
}

/// Summary of a parsed SQL statement returned by [`Db::describe`](crate::Db::describe).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementInfo {
    /// Number of `$n` parameter placeholders.
    pub params: usize,
    /// Whether the statement returns rows (`SELECT`, `EXPLAIN`, or DML with `RETURNING`).
    pub returns_rows: bool,
    /// Whether the statement requires a write transaction (DML/DDL, or `SELECT` with `nextval` or `FOR UPDATE`).
    pub writes: bool,
    /// SELECT z blokadą wierszy (`FOR UPDATE`, `FOR SHARE`...).
    pub(crate) lock: Option<RowLock>,
    /// `SET`, `RESET` albo `SHOW`: ustawienia sesji ([`Db::session`](crate::Db::session)), bez transakcji.
    pub(crate) session: bool,
    /// `SET CONSTRAINTS`: działa do końca transakcji piszącej, a bez niej nic nie zmienia.
    pub(crate) constraints: bool,
    /// `BACKUP TO`: kopia całej bazy ([`Db::backup_to`](crate::Db::backup_to)), tylko poza transakcją; nie potrzebuje pisarza.
    pub(crate) backup: bool,
    /// `CALL`: zwraca jeden wiersz, gdy procedura ma parametry `OUT` (wiadomo to dopiero po wykonaniu).
    pub(crate) call: bool,
    /// `SAVEPOINT`, `ROLLBACK TO SAVEPOINT`, `RELEASE SAVEPOINT` – tylko w transakcji ([`Transaction::savepoint`](crate::Transaction::savepoint)).
    pub(crate) savepoint: Option<SavepointCommand>,
    /// `SET ROLE` albo `SET SESSION AUTHORIZATION`: w trwającej transakcji piszącej wykonaj je w niej, bo może używać roli, którą utworzyła.
    /// To samo dotyczy `PREPARE`: może czytać tabelę, którą utworzyła ta transakcja.
    pub(crate) role: bool,
    /// `EXECUTE` instrukcji z `PREPARE`. Co ona robi, wie dopiero sesja, więc reszta opisu jest wtedy tylko przypuszczeniem.
    pub(crate) executes: bool,
}

impl StatementInfo {
    #[doc(hidden)]
    pub fn lock(&self) -> Option<RowLock> {
        self.lock
    }

    #[doc(hidden)]
    pub fn session(&self) -> bool {
        self.session
    }

    #[doc(hidden)]
    pub fn constraints(&self) -> bool {
        self.constraints
    }

    #[doc(hidden)]
    pub fn backup(&self) -> bool {
        self.backup
    }

    #[doc(hidden)]
    pub fn call(&self) -> bool {
        self.call
    }

    #[doc(hidden)]
    pub fn savepoint(&self) -> Option<&SavepointCommand> {
        self.savepoint.as_ref()
    }

    #[doc(hidden)]
    pub fn role(&self) -> bool {
        self.role
    }

    #[doc(hidden)]
    pub fn executes(&self) -> bool {
        self.executes
    }
}

/// Metadata for an index returned by [`Db::indexes`](crate::Db::indexes).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IndexInfo {
    /// Schema containing the indexed table.
    pub schema: String,
    /// Table name.
    pub table: String,
    /// Index name.
    pub name: String,
    /// Whether the index enforces uniqueness.
    pub unique: bool,
    /// Whether the index is the table's primary key (stored inline with the table rows).
    pub primary: bool,
    /// Key columns or expressions in index order.
    pub parts: Vec<IndexPart>,
    /// Sort direction and NULL ordering for each key part.
    pub options: Vec<catalog::KeyOpt>,
    /// Partial-index predicate SQL text, if any.
    pub predicate: Option<String>,
    /// Index access method (`USING ...`).
    pub method: IndexMethod,
}

/// Index access method (`USING btree`, `gin`, `hnsw`, or `gist`).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IndexMethod {
    /// B+-tree (default; also used for primary keys and `UNIQUE` constraints).
    BTree,
    /// Inverted GIN index with comma-separated operator class names (e.g. `tsvector_ops`, `jsonb_ops`, `jsonb_path_ops`).
    Gin { opclass: String },
    /// HNSW vector index with its operator class name (e.g. `vector_l2_ops`, `vector_cosine_ops`).
    Hnsw { opclass: String },
    /// GiST index (ranges, geometry, `ltree`, `tsvector`, and `EXCLUDE` constraints).
    Gist,
}

/// One key element of an index.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IndexPart {
    Column(String),
    Expression(String),
}

/// Indeksy wszystkich tabel: najpierw klucz główny, potem indeksy w kolejności z opisu tabeli. Bez tabel tymczasowych innych sesji.
fn indexes(p: &mut dyn PageRead, settings: &Settings) -> Result<Vec<IndexInfo>> {
    let mut out = Vec::new();
    for t in catalog::load_all(p)?.into_iter().filter(|t| temp::visible(&t.schema, settings.search_path())) {
        let column = |i: &usize| match t.columns.get(*i) {
            Some(c) => Ok(IndexPart::Column(c.name.clone())),
            None => Err(Error::Corruption(format!("index of table \"{}\" points to a missing column", t.name))),
        };
        if !t.primary_key.is_empty() {
            let parts = t.primary_key.iter().map(column).collect::<Result<Vec<IndexPart>>>()?;
            let options = vec![catalog::KeyOpt::ASC; parts.len()];
            out.push(IndexInfo { schema: t.schema.clone(), table: t.name.clone(), name: t.pk_name.clone(), unique: true, primary: true, parts, options, predicate: None, method: IndexMethod::BTree });
        }
        for ix in &t.indexes {
            let parts = ix
                .parts
                .iter()
                .map(|part| match part {
                    catalog::Part::Column(i) => column(i),
                    catalog::Part::Expr(e) => Ok(IndexPart::Expression(e.text.clone())),
                })
                .collect::<Result<_>>()?;
            let predicate = ix.predicate.as_ref().map(|e| e.text.clone());
            let classes = || ix.gin.iter().enumerate().map(|(i, ops)| ops.name(ix.part_type(&t, i))).collect::<Vec<_>>().join(", ");
            let method = match ix.hnsw {
                _ if !ix.gin.is_empty() => IndexMethod::Gin { opclass: classes() },
                Some(spec) => IndexMethod::Hnsw { opclass: spec.ops.name().into() },
                _ if ix.gist => IndexMethod::Gist,
                _ => IndexMethod::BTree,
            };
            out.push(IndexInfo { schema: t.schema.clone(), table: t.name.clone(), name: ix.name.clone(), unique: ix.is_unique() || ix.period, primary: ix.primary, parts, options: ix.options.clone(), predicate, method });
        }
    }
    Ok(out)
}

/// Blokada wierszy w SELECT. Naraz pisze jedna transakcja, więc blokadą jest sama transakcja pisząca:
/// SELECT ... FOR UPDATE ją bierze (czekając do `busy_timeout`, z `NOWAIT` – wcale) i trzyma do końca.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowLock {
    /// Pierwsza klauzula w instrukcji, np. `FOR UPDATE` (do komunikatów).
    pub clause: &'static str,
    /// Któraś klauzula ma `NOWAIT`: zamiast czekać na innego pisarza – błąd 55P03.
    pub nowait: bool,
}

impl RowLock {
    /// Komunikat 55P03, gdy pisze ktoś inny: mógł zmienić właśnie ten wiersz albo tę tabelę, więc `NOWAIT` nie czeka także na niego.
    pub fn unavailable(&self) -> &'static str {
        match self.clause {
            "LOCK TABLE" => "could not obtain lock on relation: another transaction is writing",
            _ => "could not obtain lock on row: another transaction is writing",
        }
    }
}

/// Instrukcja gotowa do wykonania (sparsowana, z właściwą liczbą parametrów).
#[derive(Clone)]
pub struct Prepared(Arc<parser::Parsed>);

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prepared").finish_non_exhaustive()
    }
}

impl Prepared {
    /// Sprawdza liczbę i poprawność parametrów (tak samo jak [`Shared::prepare`]).
    pub fn validate_params(&self, params: &[Value]) -> Result<()> {
        if params.is_empty() && matches!(&self.0.stmt, ast::Statement::Copy(c) if c.from && c.file.is_none()) {
            return Err(sql_err("0A000", "COPY FROM STDIN needs the data to load")
                .with_hint("In Java use JadeiteConnection.copyIn; in Rust pass the data as the only parameter."));
        }
        if params.len() != self.0.params {
            return Err(sql_err(
                "08P01",
                format!("{} parameters were supplied, but the statement requires {}", params.len(), self.0.params),
            ));
        }
        params.iter().try_for_each(Value::validate)
    }

    /// Instrukcja, która naprawdę się wykona: sama albo ta spod `EXPLAIN ANALYZE`.
    fn executed(&self) -> &ast::Statement {
        executed(&self.0.stmt)
    }

    /// Czy instrukcja tylko czyta i zwraca wiersze (SELECT, EXPLAIN, SHOW).
    pub fn is_select(&self) -> bool {
        matches!(self.executed(), ast::Statement::Select(_) | ast::Statement::Explain(..) | ast::Statement::Show { .. } | ast::Statement::Fetch(ast::Fetch { moving: false, .. }))
    }

    /// `EXPLAIN`, także `ANALYZE` ze zmianą danych.
    pub fn is_explain(&self) -> bool {
        matches!(self.0.stmt, ast::Statement::Explain(..))
    }

    /// `SET`, `RESET` albo `SHOW`: zmienia lub czyta ustawienia sesji, bez dotykania bazy.
    pub fn is_session_command(&self) -> bool {
        matches!(self.0.stmt, ast::Statement::Set { .. } | ast::Statement::Reset { .. } | ast::Statement::Show { .. } | ast::Statement::SetRole { .. })
            || self.is_notification()
            || self.is_forgetting()
            || self.is_prepare()
            || self.uses_cursor()
    }

    /// `FETCH`, `MOVE` i `CLOSE`: kursor ma już swoje wiersze, więc wystarcza sesja. `DECLARE` jest zwykłym zapytaniem.
    fn uses_cursor(&self) -> bool {
        matches!(self.0.stmt, ast::Statement::Fetch(_) | ast::Statement::CloseCursor(_))
    }

    fn is_notification(&self) -> bool {
        matches!(self.0.stmt, ast::Statement::Listen(_) | ast::Statement::Unlisten(_) | ast::Statement::Notify { .. })
    }

    /// `DEALLOCATE` i `DISCARD`; ten z `TEMP` usuwa tabele, więc jest zwykłą zmianą schematu.
    fn is_forgetting(&self) -> bool {
        matches!(&self.0.stmt, ast::Statement::Deallocate(_) | ast::Statement::Discard(ast::Discard::All | ast::Discard::Plans | ast::Discard::Sequences))
    }

    /// Czy zapytanie woła wprost `pg_notify`?
    pub(crate) fn notifies(&self) -> bool {
        self.0.notifies
    }

    /// `SET ROLE` albo `SET SESSION AUTHORIZATION`? W transakcji piszącej musi widzieć role utworzone przed chwilą.
    pub fn sets_role(&self) -> bool {
        matches!(self.0.stmt, ast::Statement::SetRole { .. })
    }

    /// Wykonuje `SET`/`RESET`/`SHOW` – patrz [`settings::command`].
    pub(crate) fn session_command(
        &self,
        session: Option<&mut Settings>,
        local: Option<&mut Option<Settings>>,
        sync: SyncMode,
        known: Option<RoleSource>,
    ) -> Result<Option<Rows<'static>>> {
        if self.is_notification() {
            return Err(crate::notify::no_session("LISTEN/NOTIFY"));
        }
        if self.is_forgetting() || self.is_prepare() {
            return Err(prepared::no_session());
        }
        if self.uses_cursor() {
            return Err(cursor::no_session());
        }
        settings::command(&self.0.stmt, session, local, sync, known)
    }

    /// `SET`/`RESET`/`SHOW` w sesji o uchwycie `handle`: liczba wierszy (dla `MOVE`) i wynik.
    pub(crate) fn session_command_in(&self, handle: &SessionHandle, sync: SyncMode, known: RoleSource) -> Result<(u64, Option<Rows<'static>>)> {
        if self.uses_cursor() {
            let settings = handle.current();
            let temp = settings.temp().ok_or_else(cursor::no_session)?;
            return cursor::run(&temp.cursors, &self.0.stmt, &settings.zone);
        }
        if self.is_notification() {
            return handle.notify(&self.0.stmt).map(|()| (0, None));
        }
        if self.is_forgetting() {
            return handle.forget(&self.0.stmt, sync, known).map(|()| (0, None));
        }
        handle.command(&self.0.stmt, sync, known).map(|rows| (0, rows))
    }

    /// Czy instrukcja zwraca wiersze (SELECT albo zmiana z RETURNING).
    pub fn returns_rows(&self) -> bool {
        let stmt = match &self.0.stmt {
            ast::Statement::With { body, .. } => body,
            s => s,
        };
        match stmt {
            ast::Statement::Select(_) | ast::Statement::Explain(..) | ast::Statement::Show { .. } => true,
            ast::Statement::Fetch(f) => !f.moving,
            ast::Statement::Insert(i) => !i.returning.is_empty(),
            ast::Statement::Update(u) => !u.returning.is_empty(),
            ast::Statement::Delete { returning, .. } => !returning.is_empty(),
            ast::Statement::Merge(m) => !m.returning.is_empty(),
            ast::Statement::Copy(c) => !c.from && c.file.is_none(),
            _ => false,
        }
    }

    /// `COPY ... TO 'plik'`: wykonuje się jak zapytanie, ale wynikiem jest liczba wierszy.
    pub fn copies_to_file(&self) -> bool {
        matches!(&self.0.stmt, ast::Statement::Copy(c) if !c.from && c.file.is_some())
    }

    /// Instrukcja, która może zadowolić się snapshotem, a jej wynikiem jest liczba wierszy.
    pub(crate) fn counts_only(&self) -> bool {
        self.copies_to_file() || matches!(self.0.stmt, ast::Statement::Declare(_))
    }

    /// `DECLARE` albo `COPY ... TO` z zapytania, które samo niczego nie zmienia.
    fn is_reading_copy(&self) -> bool {
        match &self.0.stmt {
            ast::Statement::Copy(c) if !c.from => match &c.what {
                ast::CopyWhat::Table { .. } => true,
                ast::CopyWhat::Query(q) => matches!(&**q, ast::Statement::Select(s) if s.with.iter().all(|c| c.dml.is_none())),
            },
            ast::Statement::Declare(d) => matches!(&d.query, ast::Statement::Select(s) if s.with.iter().all(|c| c.dml.is_none())),
            _ => false,
        }
    }

    /// Czy instrukcja wymaga transakcji piszącej (także SELECT z `nextval` albo `FOR UPDATE`).
    pub fn writes(&self) -> bool {
        if matches!(self.executed(), ast::Statement::Explain(..)) {
            return false; // sam opis niczego nie wykonuje
        }
        !self.is_select() && !self.is_session_command() && self.savepoint().is_none() && !self.is_backup() && !self.is_reading_copy() || self.0.sequences || self.0.lock.is_some() || self.has_modifying_cte()
    }

    /// Czy instrukcja zmienia coś poza wierszami tabel (sekwencje, punkty przywracania)?
    pub fn changes_state(&self) -> bool {
        self.0.sequences
    }

    /// SELECT z CTE modyfikującym (`WITH d AS (INSERT/UPDATE/DELETE ...)`) – zapisuje dane (18c).
    pub fn has_modifying_cte(&self) -> bool {
        match self.executed() {
            ast::Statement::Select(s) => s.with.iter().any(|c| c.dml.is_some()),
            _ => false,
        }
    }

    /// `SAVEPOINT`, `ROLLBACK TO`, `RELEASE` – wykonuje je transakcja, nie executor.
    pub fn savepoint(&self) -> Option<&SavepointCommand> {
        match &self.0.stmt {
            ast::Statement::Savepoint(c) => Some(c),
            _ => None,
        }
    }

    /// `VACUUM` – nie może działać w jawnym bloku transakcji, a po zakończeniu woła checkpoint, żeby oddać miejsce systemowi.
    pub fn is_vacuum(&self) -> bool {
        matches!(self.0.stmt, ast::Statement::Vacuum(_))
    }

    /// `CREATE/DROP INDEX CONCURRENTLY` – nie może działać w jawnym bloku transakcji.
    pub fn is_concurrent_index(&self) -> bool {
        matches!(self.executed(), ast::Statement::CreateIndex { concurrently: true, .. } | ast::Statement::DropIndex { concurrently: true, .. })
    }

    /// Błąd `25001`, gdy `CREATE/DROP INDEX CONCURRENTLY` próbuje działać w jawnym bloku transakcji.
    pub(crate) fn concurrent_index_in_transaction(&self) -> Option<Error> {
        match self.executed() {
            ast::Statement::CreateIndex { concurrently: true, .. } => {
                Some(sql_err("25001", "CREATE INDEX CONCURRENTLY cannot run inside a transaction block"))
            }
            ast::Statement::DropIndex { concurrently: true, .. } => {
                Some(sql_err("25001", "DROP INDEX CONCURRENTLY cannot run inside a transaction block"))
            }
            _ => None,
        }
    }

    /// Czy instrukcja to `CALL` albo `DO` (może wykonać `COMMIT`/`ROLLBACK`, więc nie powtarzamy jej przy blokadzie).
    pub fn may_commit(&self) -> bool {
        matches!(self.0.stmt, ast::Statement::Call { .. } | ast::Statement::Do { .. })
    }

    /// `CALL`: czy da wiersz, wiadomo dopiero po wykonaniu.
    pub fn is_call(&self) -> bool {
        matches!(self.0.stmt, ast::Statement::Call { .. })
    }

    /// `BACKUP TO` – wykonuje je `Db` na snapshocie, nie executor.
    pub fn is_backup(&self) -> bool {
        matches!(self.0.stmt, ast::Statement::Backup(_))
    }

    /// Instrukcja, którą wykonuje sama transakcja, a nie executor.
    pub fn drives_transaction(&self) -> bool {
        matches!(self.0.stmt, ast::Statement::Savepoint(_) | ast::Statement::RunScript { .. }) || self.runs_prepared()
    }

    /// `RUNSCRIPT` – wykonuje je transakcja, instrukcja po instrukcji.
    pub fn is_script(&self) -> bool {
        matches!(self.0.stmt, ast::Statement::RunScript { .. })
    }

    /// Otwarty plik z `RUNSCRIPT` i to, czy pomijać błędne instrukcje.
    pub(crate) fn open_script(&self, params: &[Value], directory: Option<&std::path::Path>) -> Result<(std::fs::File, bool)> {
        let ast::Statement::RunScript { file, continue_on_error } = &self.0.stmt else { return Err(sql_err("XX000", "not a script")) };
        Ok((exec::open_script(params, directory, file)?, *continue_on_error))
    }

    /// Plik z `BACKUP TO` (inna instrukcja: `None`).
    pub fn backup_target(&self, params: &[Value]) -> Result<Option<String>> {
        let path = match &self.0.stmt {
            ast::Statement::Backup(ast::Expr::String(s)) => s.as_str(),
            ast::Statement::Backup(ast::Expr::Param(n)) => match &params[*n] {
                Value::Null => return Err(sql_err("22004", "the backup file name cannot be null")),
                v => v.as_str().ok_or_else(|| sql_err("42804", "the backup file name must be of type text"))?,
            },
            _ => return Ok(None),
        };
        if path.is_empty() {
            return Err(sql_err("22023", "the backup file name cannot be empty"));
        }
        Ok(Some(path.to_string()))
    }

    /// Blokada wierszy; `EXPLAIN` niczego nie blokuje (jak w PostgreSQL bez `ANALYZE`).
    pub fn lock(&self) -> Option<RowLock> {
        match (&self.0.stmt, self.0.lock) {
            (ast::Statement::Select(_), Some((strength, nowait))) => Some(RowLock { clause: strength.clause(), nowait }),
            (ast::Statement::LockTable(l), _) if l.nowait => Some(RowLock { clause: "LOCK TABLE", nowait: true }),
            _ => None,
        }
    }
}

/// Patrz [`Prepared::executed`].
fn executed(stmt: &ast::Statement) -> &ast::Statement {
    match stmt {
        ast::Statement::Explain(o, inner) if o.analyze => inner,
        s => s,
    }
}

impl Shared {
    /// Role bazy dla `SET ROLE` i `SHOW`.
    pub(crate) fn role_source<'a>(&'a self, pager: &'a mut dyn PageRead) -> RoleSource<'a> {
        RoleSource { objects: &self.objects, pager }
    }

    /// Loguje rolę: sprawdza hasło i nadaje sesji jej ustawienia.
    pub(crate) fn log_in(&self, p: &mut dyn PageRead, logins: &Arc<roles::Logins>, session: &SessionHandle, name: &str, password: &str) -> Result<()> {
        let all = self.objects.roles(p, false)?;
        let access = self.objects.access(p, false)?;
        let _types = self.role_source(p).types()?;
        let (role, seat) = roles::log_in(&all, &access, logins, name, password, now())?;
        session.log_in(role, seat);
        Ok(())
    }

    pub(crate) fn has_role(&self, p: &mut dyn PageRead, name: &str) -> Result<bool> {
        Ok(self.objects.roles(p, false)?.by_name(name).is_some())
    }

    /// Instrukcje, które sięgają do plików i nie przechodzą przez executor (`BACKUP TO`, `RUNSCRIPT`): tylko administrator.
    pub(crate) fn check_file(&self, p: &mut dyn PageRead, private: bool, settings: &Settings, what: &str) -> Result<()> {
        let _acting = roles::enter(settings.identity());
        privileges::ddl::check_file(&*self.objects.roles(p, private)?, what)
    }

    /// Pierwsza rola z `OWNER TO`, `GRANT ... ON` albo `SET SESSION AUTHORIZATION`, której nie ma w tej bazie (dla skryptów). `OWNER TO` w bazie
    /// bez ról i tak jest tylko ostrzeżeniem.
    pub(crate) fn missing_role(&self, p: &mut dyn PageRead, private: bool, sql: &str) -> Result<Option<String>> {
        use ast::{Alter, RoleSpec, Statement};
        let prepared = self.parse(sql)?;
        let roles = self.objects.roles(p, private)?;
        let unused = roles.list.len() == 1;
        let name = |r: &RoleSpec| if let RoleSpec::Name(n) = r { Some(n.text.clone()) } else { None };
        let names: Vec<String> = match &prepared.stmt {
            Statement::Privileges(g) => g.roles.iter().flatten().chain(&g.by).filter_map(name).collect(),
            Statement::DefaultPrivileges(d) => d.owners.iter().chain(d.roles.iter().flatten()).filter_map(name).collect(),
            Statement::ReassignOwned { roles, to } => roles.iter().chain([to]).filter_map(name).collect(),
            Statement::DropOwned { roles, .. } => roles.iter().filter_map(name).collect(),
            Statement::Owner { to, .. } if !unused => name(to).into_iter().collect(),
            Statement::AlterTable { actions, .. } if !unused => actions.iter().filter_map(|a| if let Alter::Owner(r) = a { name(r) } else { None }).collect(),
            Statement::CreatePolicy(c) => c.roles.iter().flatten().filter_map(name).collect(),
            Statement::AlterPolicy(c) => c.roles.iter().flatten().flatten().filter_map(name).collect(),
            // gotowych ról PostgreSQL (`pg_read_all_data`) tu nie ma; brak innej roli jest błędem skryptu
            Statement::GrantRole { roles, .. } => roles.iter().filter_map(name).filter(|n| n.starts_with("pg_")).collect(),
            Statement::SetRole { role: Some(r), .. } => vec![r.text.clone()],
            _ => Vec::new(),
        };
        Ok(names.into_iter().find(|n| roles.by_name(n).is_none()))
    }

    /// Czy `SELECT` (także przez widoki lub inne funkcje) może wywołać funkcję, która zmienia dane lub sekwencje?
    pub fn calls_writer(&self, p: &mut dyn PageRead, private: bool, prepared: &Prepared) -> Result<bool> {
        self.stmt_calls_writer(p, private, &prepared.0.stmt)
    }

    pub(crate) fn stmt_calls_writer(&self, p: &mut dyn PageRead, private: bool, stmt: &ast::Statement) -> Result<bool> {
        let stmt = match executed(stmt) {
            ast::Statement::Copy(c) if let ast::CopyWhat::Query(q) = &c.what => q,
            ast::Statement::Declare(d) => &d.query,
            s => s,
        };
        if !matches!(stmt, ast::Statement::Select(_)) || !self.objects.has_writing_objects(p, private)? {
            return Ok(false);
        }
        let writing = self.objects.writing_objects(p, private)?;
        if writing.0.is_empty() {
            return Ok(false);
        }
        let (mut calls, mut tables) = (Vec::new(), Vec::new());
        parser::collect_calls(stmt, &mut calls, &mut tables);
        Ok(calls.iter().any(|c| writing.0.contains(c)) || tables.iter().any(|t| writing.1.contains(t)))
    }

    /// Opis instrukcji z uwzględnieniem funkcji zapisujących (dla `Db::describe` i sterownika JDBC).
    pub fn describe_with(&self, p: &mut dyn PageRead, sql: &str) -> Result<StatementInfo> {
        let prepared = Prepared(self.parse(sql)?);
        let session = prepared.is_session_command();
        let savepoint = prepared.savepoint().cloned();
        let constraints = matches!(prepared.0.stmt, ast::Statement::SetConstraints { .. });
        let mut writes = prepared.writes();
        if !writes {
            writes = self.calls_writer(p, false, &prepared)?;
        }
        Ok(StatementInfo { params: prepared.0.params, returns_rows: prepared.returns_rows(), writes, lock: prepared.lock(), session, constraints, backup: prepared.is_backup(), call: prepared.is_call(), savepoint, role: prepared.sets_role() || prepared.is_prepare(), executes: prepared.runs_prepared() })
    }

    pub fn prepare(&self, sql: &str, params: &[Value]) -> Result<Prepared> {
        let parsed = self.parse(sql)?;
        let prepared = Prepared(parsed);
        prepared.validate_params(params)?;
        Ok(prepared)
    }

    /// Sparsowana instrukcja, z pamięci albo parsowana teraz.
    fn parse(&self, sql: &str) -> Result<Arc<parser::Parsed>> {
        let hot = &self.hot[reader_shard()];
        if let Some(p) = hot.read().unwrap_or_else(|e| e.into_inner()).get(sql) {
            return Ok(p.clone());
        }
        let known = self.statements.read().unwrap_or_else(|e| e.into_inner()).get(sql).map(|(p, uses)| (p.clone(), uses.fetch_add(1, Relaxed)));
        if let Some((p, uses)) = &known
            && uses % HOT_AFTER != HOT_AFTER - 1
        {
            return Ok(p.clone());
        }
        let p = Arc::new(parser::parse(sql).map_err(|e| e.with_char_position(sql))?);
        if matches!(p.stmt, ast::Statement::CreateRole { .. } | ast::Statement::AlterRole { .. }) {
            return Ok(p); // tekst z hasłem nie zostaje w pamięci
        }
        if known.is_some() {
            remember(&mut hot.write().unwrap_or_else(|e| e.into_inner()), HOT_STATEMENTS, sql, p.clone());
        } else {
            let new = (p.clone(), AtomicU32::new(0));
            remember(&mut self.statements.write().unwrap_or_else(|e| e.into_inner()), STATEMENTS, sql, new);
        }
        Ok(p)
    }

    /// SELECT bez zmian w bazie (na snapshocie).
    pub fn query<'a>(
        &'a self,
        mut source: Source<'a>,
        p: &Prepared,
        sql: &str,
        params: &[Value],
        started: Option<i64>,
        settings: &Settings,
    ) -> Result<Rows<'a>> {
        let clock = started.map_or_else(OnceCell::new, OnceCell::from);
        routine::enter();
        let _zone = (settings.zone.is_some() || !zone::is_default()).then(|| zone::enter(&settings.zone));
        let _acting = roles::enter(settings.identity());
        let _seen = seqmem::enter(settings);
        let _clock = p.0.clock.then(|| datetime::words::at(*clock.get_or_init(now)));
        let (enums, domains) = self.objects.type_maps(&mut source, false)?;
        let (_enums, _domains) = (enum_type::enter(enums), domain::enter(domains));
        let _texts = tsobject::in_path(settings.search_path());
        struct ForgetPath;
        impl Drop for ForgetPath {
            fn drop(&mut self) {
                operator::forget_path();
            }
        }
        let _forget_path = ForgetPath;
        composite::check_params(params)?;
        let env = exec::Env { shared: self, params, now: &clock, private: false, settings, ctes: None, changes: None, deferred: None, vars: None, tx_control: false, read_only_fn: false, in_use: None };
        if let (ast::Statement::Select(_), Some((strength, _))) = (p.executed(), &p.0.lock) {
            let msg = format!("cannot execute SELECT {} in a read-only transaction", strength.clause());
            return Err(sql_err("25006", msg));
        }
        temp::check_foreign(&mut source, &p.0, settings).map_err(|e| e.with_char_position(sql))?;
        if let ast::Statement::Copy(c) = p.executed()
            && c.file.is_some()
        {
            self.check_file(&mut source, false, settings, privileges::ddl::copy_file(c))?;
        }
        let rows = match p.executed() {
            ast::Statement::Select(s) if s.with.iter().any(|c| c.dml.is_some()) => {
                Err(sql_err("25006", "cannot change data in a read-only transaction"))
            }
            ast::Statement::Select(s) => match &p.0.stmt {
                ast::Statement::Explain(options, _) => exec::explain_select(source, self, env, &p.0, s, *options),
                _ => exec::select(source, self, env, &p.0, s, false).map(|r| r.0),
            },
            ast::Statement::Explain(options, stmt) => exec::explain(source, env, stmt, *options),
            ast::Statement::Copy(c) if !c.from => exec::copy_to(source, self, env, &p.0, c),
            ast::Statement::Declare(d) if let ast::Statement::Select(s) = &d.query => {
                if let Some((strength, _)) = &p.0.lock {
                    return Err(sql_err("25006", format!("cannot execute SELECT {} in a read-only transaction", strength.clause())));
                }
                let encrypted = source.is_encrypted();
                cursor::declare(env, d, encrypted, || exec::select(source, self, env, &p.0, s, false)?.0.into_ready()).map(|()| counted(0))
            }
            _ => Err(sql_err("25006", "cannot change data in a read-only transaction")),
        };
        rows.map_err(|e| e.with_char_position(sql))
    }

    /// Indeksy widoczne dla sesji. Wyrażenia w opisach tabel mogą używać typów użytkownika, więc najpierw są wczytywane typy.
    pub fn indexes<P: PageRead>(&self, p: &mut P, private: bool, settings: &Settings) -> Result<Vec<IndexInfo>> {
        routine::enter();
        let (enums, domains) = self.objects.type_maps(p, private)?;
        let (_enums, _domains) = (enum_type::enter(enums), domain::enter(domains));
        let _texts = tsobject::in_path(settings.search_path());
        indexes(p, settings)
    }

    /// Typy parametrów i kolumny wyniku bez wykonania instrukcji. `private`: transakcja zmieniła schemat.
    pub fn describe_in<P: PageRead>(&self, p: &mut P, private: bool, sql: &str, params: &[Value], settings: &Settings) -> Result<Description> {
        let prepared = self.prepare(sql, params)?;
        let types: Vec<_> = params.iter().map(Value::data_type).collect();
        self.describe_typed(p, private, &prepared, sql, params, &types, settings)
    }

    /// Jak [`describe_in`](Self::describe_in), z typami parametrów znanymi mimo braku wartości.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn describe_typed<P: PageRead>(&self, p: &mut P, private: bool, prepared: &Prepared, sql: &str, params: &[Value], types: &[Option<DataType>], settings: &Settings) -> Result<Description> {
        let clock = OnceCell::new();
        routine::enter();
        let _zone = (settings.zone.is_some() || !zone::is_default()).then(|| zone::enter(&settings.zone));
        let _acting = roles::enter(settings.identity());
        let (enums, domains) = self.objects.type_maps(p, private)?;
        let (_enums, _domains) = (enum_type::enter(enums), domain::enter(domains));
        let _texts = tsobject::in_path(settings.search_path());
        struct ForgetPath;
        impl Drop for ForgetPath {
            fn drop(&mut self) {
                operator::forget_path();
            }
        }
        let _forget_path = ForgetPath;
        composite::check_params(params)?;
        let env = exec::Env { shared: self, params, now: &clock, private, settings, ctes: None, changes: None, deferred: None, vars: None, tx_control: false, read_only_fn: false, in_use: None };
        exec::describe(p, env, &prepared.0.stmt, prepared.returns_rows(), types).map_err(|e| e.with_char_position(sql))
    }

    /// Wstawia do `params` (na razie NULL-e) wartości `open`, których typ wyznacza instrukcja – patrz [`Open`].
    #[allow(clippy::too_many_arguments)]
    pub fn settle_in<P: PageRead>(
        &self,
        p: &mut P,
        private: bool,
        sql: &str,
        params: &mut [Value],
        open: Vec<(usize, Open)>,
        settings: &Settings,
        settled: &mut Settled,
    ) -> Result<()> {
        let schema = (!private).then(|| p.header().schema_version);
        let types = settled.types(sql, params, schema, settings.search_path(), || self.describe_in(p, private, sql, params, settings));
        let _zone = zone::enter(&settings.zone);
        let (enums, domains) = self.objects.type_maps(p, private)?;
        let (_enums, _domains) = (enum_type::enter(enums), domain::enter(domains));
        let _texts = tsobject::in_path(settings.search_path());
        for (i, value) in open {
            params[i] = value.settle(types.get(i).copied().unwrap_or(DataType::Text), settings.search_path())?;
        }
        settled.cast(sql)
    }

    /// Dowolna instrukcja w transakcji piszącej, rozpoczętej w chwili `started`
    /// (`None` = teraz). `deferred` = sprawdzenia odłożone do jej końca (`None` = autocommit). Zwraca liczbę
    /// zmienionych wierszy i wiersze (RETURNING, SELECT).
    #[allow(clippy::too_many_arguments)]
    pub fn run(
        &self,
        w: &mut WriteView,
        p: &Prepared,
        sql: &str,
        params: &[Value],
        started: Option<i64>,
        settings: &Settings,
        deferred: Option<&Mutex<Deferred>>,
        tx_control: bool,
    ) -> Result<(u64, Option<Rows<'static>>)> {
        let clock = started.map_or_else(OnceCell::new, OnceCell::from);
        routine::enter();
        let _zone = (settings.zone.is_some() || !zone::is_default()).then(|| zone::enter(&settings.zone));
        let _acting = roles::enter(settings.identity());
        let _seen = seqmem::enter(settings);
        let _clock = p.0.clock.then(|| datetime::words::at(*clock.get_or_init(now)));
        let changed = w.schema_changed();
        let (enums, domains) = self.objects.type_maps(&mut *w, changed)?;
        let (_enums, _domains) = (enum_type::enter(enums), domain::enter(domains));
        let _texts = tsobject::in_path(settings.search_path());
        struct ForgetPath;
        impl Drop for ForgetPath {
            fn drop(&mut self) {
                operator::forget_path();
            }
        }
        let _forget_path = ForgetPath;
        composite::check_params(params)?;
        let in_use = InUse::statement(p.executed(), None);
        // autocommit: instrukcja jest całą transakcją, więc odłożone sprawdzenia i wyzwalacze wykonują się po niej
        let own = OnceCell::new();
        let cell = deferred.unwrap_or_else(|| own.get_or_init(Mutex::default));
        let env = exec::Env {
            shared: self,
            params,
            now: &clock,
            private: w.schema_changed(),
            settings,
            ctes: None,
            changes: None,
            deferred: Some(cell),
            vars: None,
            tx_control,
            read_only_fn: false,
            in_use: Some(&in_use),
        };
        temp::check_foreign(w, &p.0, settings).map_err(|e| e.with_char_position(sql))?;
        let out = exec::execute(w, env, &p.0).map_err(|e| e.with_char_position(sql))?;
        if deferred.is_none() && !crate::cache::lock(cell).is_empty() {
            let env = exec::Env { private: w.schema_changed(), params: &[], tx_control: false, in_use: None, ..env };
            foreign::check_deferred(w, env, cell, true)?;
        }
        if deferred.is_none() {
            temp::finish(w, exec::Env { private: w.schema_changed(), params: &[], tx_control: false, in_use: None, ..env })?;
        }
        Ok((out.count, out.rows.map(|r| r.in_zone(&settings.zone))))
    }

    /// Tuż przed zatwierdzeniem transakcji: sprawdzenia odłożone do jej końca (`DEFERRABLE`), a potem `ON COMMIT` tabel tymczasowych.
    pub fn before_commit(&self, w: &mut WriteView, settings: &Settings, deferred: &Mutex<Deferred>, started: i64) -> Result<()> {
        self.alone(w, settings, OnceCell::from(started), |w, env| {
            if !crate::cache::lock(deferred).is_empty() {
                foreign::check_deferred(w, env, deferred, true)?;
            }
            // własnych tabel tymczasowych nikt inny nie ma w brudnopisie
            w.privately(|w| temp::finish(w, exec::Env { private: w.schema_changed(), ..env }))
        })
    }

    pub fn advisory(&self) -> &crate::advisory::Advisory {
        &self.objects.advisory
    }

    /// Uruchamia fazę `CREATE/DROP INDEX CONCURRENTLY` na `WriteView` albo na snapshocie z pełnym kontekstem TLS.
    pub(crate) fn with_env_write<R>(
        &self,
        w: &mut WriteView,
        sql: &str,
        params: &[Value],
        settings: &Settings,
        f: impl FnOnce(&mut WriteView, exec::Env) -> Result<R>,
    ) -> Result<R> {
        let clock = OnceCell::new();
        routine::enter();
        let _zone = (settings.zone.is_some() || !zone::is_default()).then(|| zone::enter(&settings.zone));
        let _acting = roles::enter(settings.identity());
        let _seen = seqmem::enter(settings);
        let changed = w.schema_changed();
        let (enums, domains) = self.objects.type_maps(&mut *w, changed)?;
        let (_enums, _domains) = (enum_type::enter(enums), domain::enter(domains));
        let _texts = tsobject::in_path(settings.search_path());
        struct ForgetPath;
        impl Drop for ForgetPath {
            fn drop(&mut self) {
                operator::forget_path();
            }
        }
        let _forget_path = ForgetPath;
        composite::check_params(params)?;
        let env = exec::Env {
            shared: self,
            params,
            now: &clock,
            private: changed,
            settings,
            ctes: None,
            changes: None,
            deferred: None,
            vars: None,
            tx_control: false,
            read_only_fn: false,
            in_use: None,
        };
        f(w, env).map_err(|e| e.with_char_position(sql))
    }

    pub(crate) fn with_env_read<R>(
        &self,
        p: &mut dyn PageRead,
        sql: &str,
        params: &[Value],
        settings: &Settings,
        f: impl FnOnce(&mut dyn PageRead, exec::Env) -> Result<R>,
    ) -> Result<R> {
        let clock = OnceCell::new();
        routine::enter();
        let _zone = (settings.zone.is_some() || !zone::is_default()).then(|| zone::enter(&settings.zone));
        let _acting = roles::enter(settings.identity());
        let _seen = seqmem::enter(settings);
        let (enums, domains) = self.objects.type_maps(&mut *p, false)?;
        let (_enums, _domains) = (enum_type::enter(enums), domain::enter(domains));
        let _texts = tsobject::in_path(settings.search_path());
        struct ForgetPath;
        impl Drop for ForgetPath {
            fn drop(&mut self) {
                operator::forget_path();
            }
        }
        let _forget_path = ForgetPath;
        composite::check_params(params)?;
        let env = exec::Env {
            shared: self,
            params,
            now: &clock,
            private: false,
            settings,
            ctes: None,
            changes: None,
            deferred: None,
            vars: None,
            tx_control: false,
            read_only_fn: false,
            in_use: None,
        };
        f(p, env).map_err(|e| e.with_char_position(sql))
    }

    pub(crate) fn concurrent_prepare_create(
        &self,
        w: &mut WriteView,
        p: &Prepared,
        sql: &str,
        params: &[Value],
        settings: &Settings,
    ) -> Result<ddl::concurrent::PreparedCreate> {
        temp::check_foreign(&mut *w, &p.0, settings).map_err(|e| e.with_char_position(sql))?;
        self.with_env_write(w, sql, params, settings, |w, env| ddl::concurrent::prepare_create(w, env, p.executed()))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn concurrent_build(
        &self,
        view: &mut dyn PageRead,
        sql: &str,
        params: &[Value],
        settings: &Settings,
        table: &catalog::Table,
        ix: &catalog::Index,
        encrypted: bool,
    ) -> Result<ddl::concurrent::BuiltIndex> {
        self.with_env_read(view, sql, params, settings, |view, env| ddl::concurrent::build_off_lock(view, env, table, ix, encrypted))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn concurrent_finish_create(
        &self,
        w: &mut WriteView,
        p: &Prepared,
        sql: &str,
        params: &[Value],
        settings: &Settings,
        orig_table: &catalog::Table,
        ix: catalog::Index,
        built: ddl::concurrent::BuiltIndex,
        dirty_keys: std::collections::HashSet<Vec<u8>>,
        rescan: bool,
    ) -> Result<()> {
        self.with_env_write(w, sql, params, settings, |w, env| {
            temp::check_foreign(&mut *w, &p.0, settings)?;
            ddl::concurrent::finish_create(w, env, p.executed(), orig_table, ix, built, dirty_keys, rescan)
        })
    }

    pub(crate) fn concurrent_precheck_drop(
        &self,
        view: &mut dyn PageRead,
        p: &Prepared,
        sql: &str,
        params: &[Value],
        settings: &Settings,
    ) -> Result<Option<bool>> {
        let Statement::DropIndex { names, if_exists, concurrently: true } = p.executed() else {
            return Ok(None);
        };
        let Some(name) = names.first() else { return Ok(None) };
        self.with_env_read(view, sql, params, settings, |view, env| {
            temp::check_foreign(&mut *view, &p.0, settings)?;
            ddl::concurrent::precheck_drop(view, env, name, *if_exists)
        })
        .map(Some)
    }

    pub(crate) fn concurrent_finish_drop(
        &self,
        w: &mut WriteView,
        p: &Prepared,
        sql: &str,
        params: &[Value],
        settings: &Settings,
    ) -> Result<()> {
        let Statement::DropIndex { names, if_exists, concurrently: true } = p.executed() else {
            return Ok(());
        };
        let Some(name) = names.first() else { return Ok(()) };
        self.with_env_write(w, sql, params, settings, |w, env| {
            temp::check_foreign(&mut *w, &p.0, settings)?;
            ddl::concurrent::finish_drop(w, env, p.executed(), name, *if_exists)
        })
    }

    /// Tuż przed zatwierdzeniem transakcji, która była brudnopisem – patrz [`catalog::flush_sequences`].
    pub fn flush_sequences(&self, w: &mut WriteView) -> Result<()> {
        catalog::flush_sequences(w, &self.objects)
    }

    /// Usuwa schematy tymczasowe zakończonych sesji.
    pub fn bury(&self, w: &mut WriteView, names: &[String]) -> Result<()> {
        self.alone(w, &Settings::default(), OnceCell::new(), |w, env| temp::bury(w, env, names))
    }

    /// Wykonuje `op` w transakcji piszącej, ale poza instrukcją SQL.
    fn alone<T>(&self, w: &mut WriteView, settings: &Settings, clock: OnceCell<i64>, op: impl FnOnce(&mut WriteView, exec::Env) -> Result<T>) -> Result<T> {
        routine::enter();
        let _zone = (settings.zone.is_some() || !zone::is_default()).then(|| zone::enter(&settings.zone));
        let _acting = roles::enter(settings.identity());
        let _seen = seqmem::enter(settings);
        let changed = w.schema_changed();
        let (enums, domains) = self.objects.type_maps(&mut *w, changed)?;
        let (_enums, _domains) = (enum_type::enter(enums), domain::enter(domains));
        let _texts = tsobject::in_path(settings.search_path());
        op(w, exec::Env { shared: self, params: &[], now: &clock, private: changed, settings, ctes: None, changes: None, deferred: None, vars: None, tx_control: false, read_only_fn: false, in_use: None })
    }
}

/// Bieżący czas w mikrosekundach od 1970-01-01 UTC.
pub(crate) fn now() -> i64 {
    match std::time::SystemTime::now().into() {
        Value::Timestamptz(t) => t,
        _ => 0,
    }
}

/// Savepoint poza transakcją (`Db::execute`, sesja bez `begin`) – jak w PostgreSQL 25P01.
pub(crate) fn outside_transaction(c: &SavepointCommand) -> Error {
    let what = match c {
        SavepointCommand::Create(_) => "SAVEPOINT",
        SavepointCommand::RollbackTo(_) => "ROLLBACK TO SAVEPOINT",
        SavepointCommand::Release(_) => "RELEASE SAVEPOINT",
    };
    sql_err("25P01", format!("{what} can only be used in transaction blocks"))
}

/// Nieznana nazwa w `ROLLBACK TO` / `RELEASE` (3B001, jak w PostgreSQL).
pub(crate) fn no_savepoint(name: &str) -> Error {
    sql_err("3B001", format!("savepoint \"{name}\" does not exist"))
}

pub(crate) fn no_rows() -> Error {
    sql_err("02000", "no results were returned by the query; use execute()")
}

/// Liczba wierszy z `COPY ... TO 'plik'` wykonanego na snapshocie.
/// Liczba jako wynik zapytania – patrz [`only_count`].
fn counted<'a>(n: i64) -> Rows<'a> {
    Rows::ready([ColumnInfo { name: "count".into(), data_type: DataType::BigInt }].into(), vec![vec![Value::BigInt(n)]])
}

pub(crate) fn only_count(mut rows: Rows) -> Result<u64> {
    let row = rows.next().transpose()?;
    Ok(row.and_then(|r| r[0].as_i64()).unwrap_or(0) as u64)
}

pub(crate) fn unexpected_rows() -> Error {
    sql_err("0100E", "a result was returned when none was expected; use query()")
}

pub(crate) fn vacuum_in_transaction() -> Error {
    sql_err("25001", "VACUUM cannot run inside a transaction block")
}

/// Słowa instrukcji bez cudzysłowów, małymi literami; reszta jest pomijana. Dla skryptów.
pub(crate) fn words(sql: &str) -> Result<Vec<String>> {
    let words = lexer::tokenize(sql)?.into_iter().filter_map(|t| match t.tok {
        lexer::Tok::Word(w) => Some(w),
        _ => None,
    });
    Ok(words.collect())
}

pub(crate) fn backup_in_transaction() -> Error {
    sql_err("25001", "BACKUP cannot run inside a transaction block")
}

/// Zapisane wiersze tabeli: (klucz, wartość).
type RawRows = Vec<(Vec<u8>, Vec<u8>)>;

/// Następna porcja zapisanych wierszy tabeli; `after` = ostatni klucz poprzedniej.
fn next_rows(pager: &mut dyn PageRead, t: &catalog::Table, after: &mut Option<Vec<u8>>) -> Result<Option<RawRows>> {
    let start = after.as_deref().map_or(Bound::Unbounded, Bound::Excluded);
    let batch = Iter::new(Source::Borrowed(pager), t.tree(), start, Bound::Unbounded).take(256).collect::<Result<Vec<_>>>()?;
    let last = batch.last().map(|(k, _)| k.clone());
    // w uszkodzonym drzewie klucze mogą się cofać; bez tego sprawdzenia porcje powtarzałyby się bez końca
    if last.is_some() && last <= *after {
        return Err(Error::Corruption(format!("keys of table \"{}\" are out of order", t.name)));
    }
    *after = last;
    Ok((!batch.is_empty()).then_some(batch))
}

/// Sprawdza cały plik: drzewo klucz–wartość, katalog, drzewo i każdy wiersz każdej tabeli,
/// listę wolnych stron.
pub(crate) fn check_database<P: PageRead>(mut pager: P, shared: &Shared) -> Result<TreeStats> {
    routine::enter();
    let mut c = Checker::default();
    BTree::new(&mut pager, Root::Kv).check(&mut c)?;
    BTree::new(&mut pager, Root::Catalog).check(&mut c)?;
    let schemas = catalog::load_schemas(&mut pager)?;
    let schema_set: std::collections::HashSet<&str> = schemas.iter().map(String::as_str).collect();
    let types = catalog::load_all_types(&mut pager)?;
    let catalog::Types { enums, domains, composites, ranges, bases, .. } = &types;
    let enum_map = (!enums.is_empty()).then(|| Arc::new(enums.iter().cloned().map(|d| (d.id, Arc::new(d))).collect::<enum_type::EnumMap>()));
    let domain_map = types.clone().domain_map()?;
    let _enums = enum_type::enter(enum_map);
    let _domains = domain::enter(domain_map.clone());
    // opisy tabel czytają wartości typów użytkownika (granice partycji), więc dopiero po ustawieniu typów
    let all_roles = roles::load(&mut pager)?;
    all_roles.check()?;
    privileges::load(&mut pager)?.check(&mut pager, &all_roles)?;
    privileges::defaults::check(&mut pager, &all_roles)?;
    for e in enums {
        if !schema_set.contains(e.schema.as_str()) {
            return Err(Error::Corruption(format!("type \"{}\" belongs to missing schema \"{}\"", e.name, e.schema)));
        }
    }
    for d in domains {
        if !schema_set.contains(d.schema.as_str()) {
            return Err(Error::Corruption(format!("domain \"{}\" belongs to missing schema \"{}\"", d.name, d.schema)));
        }
        types.check_reference(d.base_type, &|what| format!("domain \"{}\" references {what}", d.name))?;
        if let Some(def_sql) = &d.default {
            parser::parse_expr(def_sql).map_err(|_| Error::Corruption(format!("domain \"{}\" has invalid default expression", d.name)))?;
        }
        if domain_map.is_some() {
            let lookup = catalog::CatalogCollations::with_schema(&mut pager, &d.schema);
            for chk in &d.checks {
                domain::bind_check_expr(Some(&lookup), d, &chk.expr, zone::Literals::Utc)
                    .map_err(|e| Error::Corruption(format!("domain \"{}\" check \"{}\" is invalid: {e}", d.name, chk.name)))?;
            }
        }
    }
    for c in composites {
        if !schema_set.contains(c.schema.as_str()) {
            return Err(Error::Corruption(format!("type \"{}\" belongs to missing schema \"{}\"", c.name, c.schema)));
        }
        for a in &c.attributes {
            types.check_reference(a.ty, &|what| format!("type \"{}\" references {what}", c.name))?;
        }
    }
    for r in ranges {
        if !schema_set.contains(r.schema.as_str()) || !schema_set.contains(r.multi_schema.as_str()) {
            return Err(Error::Corruption(format!("type \"{}\" belongs to a missing schema", r.name)));
        }
        types.check_reference(r.subtype, &|what| format!("type \"{}\" references {what}", r.name))?;
    }
    catalog::check_ranges(&mut pager, ranges)?;
    let type_ids = catalog::load_all_type_ids(&mut pager)?;
    for b in bases {
        if !schema_set.contains(b.schema.as_str()) {
            return Err(Error::Corruption(format!("type \"{}\" belongs to a missing schema", b.kind.name())));
        }
    }
    // typy z rozszerzeń nie mają numerów
    let numbered = types.len() - bases.len();
    if type_ids.len() != numbered {
        return Err(Error::Corruption(format!(
            "user type index mismatch: {} id entries vs {} type entries",
            type_ids.len(),
            numbered
        )));
    }
    for (id, s, n) in &type_ids {
        let found = enums.iter().any(|e| e.id == *id && e.schema == *s && e.name == *n)
            || domains.iter().any(|d| d.id == *id && d.schema == *s && d.name == *n)
            || composites.iter().any(|d| d.id == *id && d.schema == *s && d.name == *n)
            || ranges.iter().any(|d| d.id == *id && d.schema == *s && d.name == *n);
        if !found {
            return Err(Error::Corruption(format!("user type id {id} points to missing type \"{s}.{n}\"")));
        }
    }
    for c in catalog::load_all_collations(&mut pager)? {
        if !schema_set.contains(c.schema.as_str()) {
            return Err(Error::Corruption(format!("collation \"{}\" belongs to missing schema \"{}\"", c.name, c.schema)));
        }
    }
    let mut tables = catalog::load_all(&mut pager)?;
    catalog::check_oids(&mut pager, &mut tables, types.clone())?;
    for t in tables.iter_mut().filter(|t| t.is_partitioned() || t.parent.is_some()) {
        catalog::join_family(&mut pager, t)?;
        partition::check_family(t).map_err(Error::Corruption)?;
    }
    let by_name: HashMap<_, _> = tables.iter().map(|t| ((t.schema.as_str(), t.name.as_str()), t)).collect();
    tables.iter().filter(|t| t.inherits()).try_for_each(|t| inherit::check(t, &|s, n| by_name.get(&(s, n)).copied())).map_err(Error::Corruption)?;
    for t in &tables {
        if !schema_set.contains(t.schema.as_str()) {
            return Err(Error::Corruption(format!("table \"{}\" belongs to missing schema \"{}\"", t.name, t.schema)));
        }
        for col in &t.columns {
            types.check_reference(col.ty, &|what| format!("column \"{}.{}\" references {what}", t.name, col.name))?;
        }
    }
    for v in catalog::load_all_views(&mut pager)? {
        for col in &v.columns {
            types.check_reference(col.data_type, &|what| format!("view column \"{}.{}\" references {what}", v.name, col.name))?;
        }
    }
    for (s, ix_name, owner_table) in catalog::load_all_index_owners(&mut pager)? {
        if !schema_set.contains(s.as_str()) {
            return Err(Error::Corruption(format!("index \"{ix_name}\" belongs to missing schema \"{s}\"")));
        }
        let ok = tables.iter().any(|t| {
            t.schema == s
                && t.name == owner_table
                && ((!t.primary_key.is_empty() && t.pk_name == ix_name) || t.indexes.iter().any(|ix| ix.name == ix_name))
        });
        if !ok {
            return Err(Error::Corruption(format!("index \"{s}.{ix_name}\" points to missing index on \"{s}.{owner_table}\"")));
        }
    }
    view::check(&mut pager)?;
    routine::check(&mut pager)?;
    operator::check(&mut pager)?;
    extension::check(&mut pager)?;
    tsobject::check(&mut pager, &|s| schema_set.contains(s))?;
    trigger::check(&mut pager, &tables)?;
    for t in tables.iter().filter(|t| !t.is_partitioned()) {
        BTree::new(&mut pager, t.tree()).check(&mut c)?;
        for ix in t.indexes.iter().filter(|ix| ix.hnsw.is_none()) {
            BTree::new(&mut pager, Root::Fixed(ix.root)).check(&mut c)?;
        }
        let (mut entries, mut foreign_keys) = (vec![Vec::new(); t.indexes.len()], Vec::new());
        let mut unique = std::collections::HashSet::new(); // UNIQUE DEFERRABLE: drzewo samo nie pilnuje powtórzeń
        let calls = t.indexes.iter().any(|ix| ix.calls) || partition::calls(t);
        let mut after = None;
        // porcjami: funkcja z indeksu czyta tę samą bazę, po której idzie iterator
        while let Some(batch) = next_rows(&mut pager, t, &mut after)? {
            let cx = calls.then(|| {
                let host = routine::Host { read_only_fn: true, ..routine::Host::new(shared, false, None, None) };
                run::Cx::new(Source::Borrowed(&mut pager)).with_host(host)
            });
            for (k, v) in batch {
                let row = codec::decode_row(t, &k, &v)?;
                if t.columns.iter().zip(&row).any(|(c, v)| c.is_virtual && !v.is_null()) {
                    return Err(Error::Corruption(format!("a row of table \"{}\" stores a value of a virtual column", t.name)));
                }
                if !t.above.is_empty() && !partition::fits(t, &row, cx.as_ref().map(|c| c as _)).map_err(|e| Error::Corruption(format!("partition key cannot be computed for a row of \"{}\": {e}", t.name)))? {
                    return Err(Error::Corruption(format!("a row does not belong to partition \"{}\"", t.name)));
                }
                foreign_keys.extend(t.foreign.iter().filter(|f| !f.not_valid).filter_map(|f| Some((f, foreign::key_of(&row, &f.columns)?))));
                for (ix, list) in t.indexes.iter().zip(&mut entries) {
                    let broken = |_| Error::Corruption(format!("index \"{}\" cannot be computed for a row of \"{}\"", ix.name, t.name));
                    list.extend(codec::index_entries(t, ix, &row, &k, cx.as_ref().map(|c| c as _)).map_err(broken)?);
                }
                for ix in t.indexes.iter().filter(|ix| ix.defer != ast::Deferral::Never && ix.exclude.is_empty()) {
                    if let Some(key) = foreign::key_of(&row, &ix.columns)
                        && !unique.insert((&ix.name, codec::index_prefix(ix, &key)))
                    {
                        return Err(Error::Corruption(format!("unique constraint \"{}\" of table \"{}\" is broken", ix.name, t.name)));
                    }
                }
            }
        }
        for (ix, list) in t.indexes.iter().zip(&mut entries).filter(|(ix, _)| ix.hnsw.is_some()) {
            hnsw::check(&mut pager, ix, &mut c, std::mem::take(list))?;
        }
        catalog::check_indexes(&mut pager, t, entries)?;
        t.indexes.iter().filter(|ix| !ix.exclude.is_empty()).try_for_each(|ix| gist::check(t, ix, &mut pager))?;
        for (f, key) in foreign_keys {
            let broken = || Error::Corruption(format!("foreign key \"{}\" of table \"{}\" is broken", f.name, t.name));
            let parent = tables.iter().find(|p| p.schema == f.schema && p.name == f.table).ok_or_else(broken)?;
            // pusty okres mógł powstać przez zmianę wiersza: jak w PostgreSQL skracanie okresu niczego nie sprawdza
            if f.period && key.last().is_some_and(|v| range::list(v).is_empty()) {
                continue;
            }
            if !foreign::parent_exists(&mut pager, parent, f, &key)? {
                return Err(broken());
            }
        }
    }
    c.finish(pager)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Częsta instrukcja dostaje kopię w części wątku, a żadna z pamięci nie rośnie ponad swój rozmiar.
    #[test]
    fn hot_statements_get_their_own_copy() {
        let shared = &Shared::default();
        let hot = || shared.hot[reader_shard()].read().unwrap().len();
        let first = shared.parse("SELECT 1").unwrap();
        for _ in 1..HOT_AFTER {
            assert!(Arc::ptr_eq(&shared.parse("SELECT 1").unwrap(), &first));
        }
        assert_eq!(hot(), 0);
        let copy = shared.parse("SELECT 1").unwrap();
        assert!(!Arc::ptr_eq(&copy, &first));
        assert!(Arc::ptr_eq(&shared.parse("SELECT 1").unwrap(), &copy));
        assert_eq!(hot(), 1);
        for n in 0..3 * HOT_STATEMENTS {
            for _ in 0..=HOT_AFTER {
                shared.parse(&format!("SELECT {n}")).unwrap();
            }
            assert!(hot() <= HOT_STATEMENTS);
        }
        assert!(hot() > 1);
        for n in 0..3 * STATEMENTS {
            shared.parse(&format!("SELECT 'cold {n}'")).unwrap();
            assert!(shared.statements.read().unwrap().len() <= STATEMENTS);
        }
    }
}
