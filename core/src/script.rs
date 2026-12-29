//! Wczytywanie skryptów SQL (0.11.0, 23g3): plik z `pg_dump` albo zwykły zestaw instrukcji, w jednej transakcji.
//!
//! Dane przychodzą kawałkami ([`Loader::feed`]), bo plik może czytać silnik (`RUNSCRIPT`) albo sterownik w Javie, a potem przesyłać
//! go do serwera. [`Loader`] sam znajduje końce instrukcji, więc kawałek może się urwać w dowolnym miejscu. Dane zapisane pod
//! `COPY ... FROM stdin` idą do tabeli porcjami, więc rozmiar pliku nie ma znaczenia dla pamięci.
//!
//! Błąd wycofuje całość i podaje numer linii. Z [`ImportOptions::continue_on_error`] błędna instrukcja jest pomijana i trafia do raportu.

use std::collections::HashSet;
use std::io::Read;

use crate::error::sql_err;
use crate::session::ScopeMark;
use crate::sql::{self, Prepared, copy_piece};
use crate::{Db, Error, Result, Session, Transaction, Value, interrupt};

/// Tyle danych `COPY` wstawia jedna instrukcja.
const PIECE: usize = 16 << 20;
/// Tyle bajtów pliku czytamy naraz.
const CHUNK: usize = 1 << 20;
/// Co tyle instrukcji (albo bajtów ich tekstu) powstaje savepoint, gdy błędy mają być pomijane. Savepoint przy każdej zapisywałby
/// zmienione strony do WAL po każdym wierszu.
const BATCH: usize = 256;
const BATCH_BYTES: usize = 1 << 20;
/// Tyle pominiętych instrukcji opisuje raport; reszta jest tylko policzona.
const LISTED: usize = 1000;
/// Tyle znaków instrukcji pokazuje raport.
const SHOWN: usize = 200;
/// Tyle różnych ostrzeżeń przekazuje skrypt; te same powtarzają się przy każdej tabeli.
const WARNINGS: usize = 100;
/// Savepoint wczytywania. Skrypt nie może mieć własnych, więc nazwa nie przeszkadza nikomu.
const SAVEPOINT: &str = "jadeite script";

/// Options for importing a SQL dump or script ([`Session::import_dump`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ImportOptions {
    /// Skips failing statements instead of aborting the import. Ignored/failed statements are reported in [`Imported::skipped`].
    pub continue_on_error: bool,
}

impl ImportOptions {
    /// Creates default import options.
    pub fn new() -> ImportOptions {
        ImportOptions::default()
    }

    /// Sets whether failing statements are skipped instead of aborting the transaction.
    #[must_use]
    pub fn continue_on_error(mut self, on: bool) -> ImportOptions {
        self.continue_on_error = on;
        self
    }
}

/// Summary returned after importing a SQL script.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Imported {
    /// Number of statements executed.
    pub statements: u64,
    /// Total number of rows inserted, updated, or deleted.
    pub rows: u64,
    /// Total number of statements skipped (always includes privileges/replication; includes errors only when `continue_on_error` is enabled).
    pub skipped_count: u64,
    /// Up to the first 1000 skipped statements.
    pub skipped: Vec<Skipped>,
}

/// A statement skipped while importing a SQL script.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Skipped {
    /// 1-based line number where the statement begins (or the failing `COPY` data line).
    pub line: u64,
    /// Leading excerpt of the statement text.
    pub statement: String,
    /// SQLSTATE error code, or `00000` for intentionally ignored statements.
    pub code: String,
    /// Explanation of why the statement was skipped.
    pub reason: String,
}

impl Db {
    /// Imports a SQL script in a temporary session. See [`Session::import_dump`].
    pub fn import_dump(&self, script: impl Read, options: ImportOptions) -> Result<Imported> {
        self.session().import_dump(script, options)
    }
}

impl Session<'_> {
    /// Imports a plain-text SQL script (such as a `pg_dump` dump) inside a single transaction.
    ///
    /// Handles `COPY ... FROM stdin;` blocks and `\restrict` lines emitted by `pg_dump`.
    /// Unsupported privilege/replication statements are skipped and recorded in the report.
    /// Session settings changed by the script are restored when the import finishes.
    ///
    /// ```no_run
    /// # let db = jadeite::Db::open("app.jdt")?;
    /// let file = std::fs::File::open("dump.sql")?;
    /// let report = db.import_dump(file, jadeite::ImportOptions::default())?;
    /// println!("{} rows, {} statements skipped", report.rows, report.skipped_count);
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub fn import_dump(&self, script: impl Read, options: ImportOptions) -> Result<Imported> {
        let mut tx = self.begin()?;
        let report = tx.import_dump(script, options)?;
        tx.commit()?;
        Ok(report)
    }
}

impl Transaction<'_> {
    /// Imports a SQL script inside this transaction. See [`Session::import_dump`].
    /// Scripts that change session settings require a transaction opened from a [`Session`].
    /// On error (unless `continue_on_error` is enabled), the transaction is aborted.
    pub fn import_dump(&mut self, script: impl Read, options: ImportOptions) -> Result<Imported> {
        self.load(script, options).inspect_err(|_| self.fail())
    }

    fn load(&mut self, mut script: impl Read, options: ImportOptions) -> Result<Imported> {
        let mut loader = Loader::new(options);
        let mut chunk = vec![0; CHUNK];
        loop {
            match script.read(&mut chunk) {
                Ok(0) => return loader.finish(self),
                Ok(n) => loader.feed(self, &chunk[..n])?,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(sql_err("58030", format!("could not read the script: {e}"))),
            }
        }
    }

    /// Przerywa transakcję tak jak błąd instrukcji (sterownik JDBC: skrypt, którego nie dało się doczytać).
    #[doc(hidden)]
    pub fn abort(&mut self) {
        self.fail();
    }

    /// `RUNSCRIPT FROM 'plik'`: liczba zmienionych wierszy, a pominięte instrukcje jako ostrzeżenia.
    pub(crate) fn run_script(&mut self, p: &Prepared, params: &[Value]) -> Result<u64> {
        let db = self.db;
        let settings = self.scope.current();
        self.sql(|view, _, _| {
            let private = view.schema_changed();
            db.sql.check_file(view, private, &settings, "run a script from a file")
        })?;
        let directory = settings.directory;
        let (file, continue_on_error) = p.open_script(params, directory.as_deref()).inspect_err(|_| self.fail())?;
        let report = self.import_dump(file, ImportOptions { continue_on_error })?;
        for s in &report.skipped {
            sql::warn(format!("script line {}: skipped {}: {}", s.line, s.statement, s.reason));
        }
        let more = report.skipped_count - report.skipped.len() as u64;
        if more > 0 {
            sql::warn(format!("{more} more statements were skipped"));
        }
        Ok(report.rows)
    }
}

/// Czy ostatnim elementem był `E'...'`? Napis w następnej linii jest wtedy jego dalszym ciągiem, więc też zna `\`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AfterEscaped {
    No,
    SameLine,
    NextLine,
}

impl AfterEscaped {
    fn new_line(&mut self) {
        if *self == AfterEscaped::SameLine {
            *self = AfterEscaped::NextLine;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Normal,
    /// Napis; `true` = `\` chroni następny znak (`E'...'`).
    Quote(bool),
    /// Nazwa w cudzysłowie.
    Ident,
    /// Napis między znacznikami `$...$`.
    Dollar,
    LineComment,
    Block(u32),
}

/// Dane pod `COPY ... FROM stdin;`.
struct CopyIn {
    sql: String,
    line: u64,
    /// Linia skryptu z pierwszą linią danych.
    first: u64,
    /// `false` = jeszcze nie skończyła się linia z samą instrukcją.
    started: bool,
    data: Vec<u8>,
    /// Linie danych, które są już w tabeli, i te z `data`.
    done: u64,
    lines: u64,
    rows: u64,
    /// Tabela nie pozwala dzielić danych na porcje.
    whole: bool,
    failed: bool,
}

/// Incremental SQL script loader feeding chunks via [`Loader::feed`].
#[doc(hidden)]
pub struct Loader {
    options: ImportOptions,
    report: Imported,
    /// Ustawienia sprzed skryptu; `None` = nic jeszcze nie przyszło.
    settings: Option<ScopeMark>,
    buf: Vec<u8>,
    /// Początek jeszcze niewykonanego tekstu w `buf` i miejsce, do którego jest już przejrzany.
    head: usize,
    pos: usize,
    /// Numer linii w miejscu `counted`.
    line: u64,
    counted: usize,
    state: State,
    after_escaped: AfterEscaped,
    /// Znacznik napisu `$...$`.
    tag: Vec<u8>,
    /// Pierwszy znak instrukcji i jego linia.
    begun: Option<(usize, u64)>,
    parens: u32,
    /// Pierwsze słowa instrukcji: `CREATE FUNCTION` może mieć w treści `BEGIN ATOMIC ... END` ze średnikami.
    words: Vec<String>,
    blocks: u32,
    copy: Option<CopyIn>,
    /// Instrukcje od ostatniego savepointu: linia, tekst i liczba wierszy.
    batch: Vec<(u64, String, u64)>,
    batch_bytes: usize,
    saved: bool,
    warned: HashSet<String>,
}

impl std::fmt::Debug for Loader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loader").field("options", &self.options).finish_non_exhaustive()
    }
}

impl Loader {
    pub fn new(options: ImportOptions) -> Loader {
        Loader {
            options,
            report: Imported::default(),
            settings: None,
            buf: Vec::new(),
            head: 0,
            pos: 0,
            line: 1,
            counted: 0,
            state: State::Normal,
            after_escaped: AfterEscaped::No,
            tag: Vec::new(),
            begun: None,
            parens: 0,
            words: Vec::new(),
            blocks: 0,
            copy: None,
            batch: Vec::new(),
            batch_bytes: 0,
            saved: false,
            warned: HashSet::new(),
        }
    }

    /// Kolejny kawałek skryptu: wykonuje wszystko, co jest już kompletne.
    pub fn feed(&mut self, tx: &mut Transaction<'_>, chunk: &[u8]) -> Result<()> {
        self.buf.extend_from_slice(chunk);
        if self.settings.is_none() && self.buf.len() < 8 {
            return Ok(()); // za mało, żeby poznać rodzaj pliku
        }
        self.advance(tx, false)
    }

    /// Koniec skryptu: wykonuje resztę i przywraca ustawienia. Transakcję zatwierdza wołający.
    pub fn finish(&mut self, tx: &mut Transaction<'_>) -> Result<Imported> {
        self.advance(tx, true)?;
        if self.saved {
            tx.release(SAVEPOINT)?;
        }
        if let Some(mark) = &self.settings {
            tx.scope.restore(mark);
        }
        Ok(std::mem::take(&mut self.report))
    }

    fn advance(&mut self, tx: &mut Transaction<'_>, end: bool) -> Result<()> {
        let _script = sql::in_script();
        if self.settings.is_none() {
            self.settings = Some(tx.scope.mark());
            self.check_kind()?;
        }
        loop {
            let more = match self.copy {
                Some(_) => self.copy_data(tx, end)?,
                None => self.statement(tx, end)?,
            };
            if !more {
                break;
            }
        }
        // zostaje tylko niedokończona instrukcja; jej początek mógł już zostać policzony
        self.count_to(self.head.max(self.counted));
        self.buf.drain(..self.head);
        self.pos -= self.head;
        self.counted -= self.head;
        if let Some((at, _)) = &mut self.begun {
            *at -= self.head;
        }
        self.head = 0;
        Ok(())
    }

    /// Rozpoznaje pliki, które nie są tekstem SQL, zanim zrobi to parser niezrozumiałym błędem.
    fn check_kind(&mut self) -> Result<()> {
        let b = &self.buf;
        let refused = |what: &str, hint: &str| Err(sql_err("22P04", format!("the file is {what}, not a SQL script")).with_hint(hint));
        if b.starts_with(b"PGDMP") {
            return refused("a pg_dump archive", "Convert it to SQL first: pg_restore -f dump.sql archive");
        }
        if b.starts_with(&[0x1f, 0x8b]) {
            return refused("compressed with gzip", "Decompress it first.");
        }
        if b.starts_with(&[0xff, 0xfe]) || b.starts_with(&[0xfe, 0xff]) {
            return refused("in UTF-16", "Convert it to UTF-8.");
        }
        if b.starts_with(&[0xef, 0xbb, 0xbf]) {
            (self.head, self.pos, self.counted) = (3, 3, 3);
        }
        Ok(())
    }

    /// Przesuwa licznik linii do miejsca `at`.
    fn count_to(&mut self, at: usize) -> u64 {
        self.line += newlines(&self.buf[self.counted..at]);
        self.counted = at;
        self.line
    }

    // ------------------------------------------------------------ podział na instrukcje

    /// Wykonuje następną instrukcję; `false` = nie ma już całej.
    fn statement(&mut self, tx: &mut Transaction<'_>, end: bool) -> Result<bool> {
        let Some(stop) = self.scan(end)? else {
            if !end {
                return Ok(false);
            }
            let Some((at, line)) = self.begun else {
                return match self.state {
                    State::Block(_) => Err(unterminated(self.count_to(self.buf.len()))),
                    _ => Ok(self.skip_to(self.buf.len())),
                };
            };
            if !matches!(self.state, State::Normal | State::LineComment) || self.parens > 0 || self.blocks > 0 {
                return Err(unterminated(line));
            }
            let sql = self.take(at, self.buf.len())?;
            self.skip_to(self.buf.len());
            self.execute(tx, sql, line)?;
            return Ok(false);
        };
        if self.buf[stop] == b'\\' {
            return self.meta(stop, end);
        }
        if let Some((at, line)) = self.begun {
            let sql = self.take(at, stop)?;
            self.skip_to(stop + 1);
            self.execute(tx, sql, line)?;
        } else {
            self.skip_to(stop + 1);
        }
        Ok(true)
    }

    /// Zaczyna szukanie nowej instrukcji od `at`.
    fn skip_to(&mut self, at: usize) -> bool {
        (self.head, self.pos) = (at, at);
        self.state = State::Normal;
        self.after_escaped = AfterEscaped::No;
        self.begun = None;
        (self.parens, self.blocks) = (0, 0);
        self.words.clear();
        false
    }

    fn take(&mut self, from: usize, to: usize) -> Result<String> {
        match std::str::from_utf8(&self.buf[from..to]) {
            Ok(s) => Ok(s.to_string()),
            Err(e) => {
                let line = self.count_to(from) + newlines(&self.buf[from..from + e.valid_up_to()]);
                let e = sql_err("22021", "the script is not valid UTF-8").with_hint("Create the dump with pg_dump --encoding=UTF8.");
                Err(at_line(e, line))
            }
        }
    }

    /// Szuka końca instrukcji: miejsce średnika albo `\` na początku polecenia psql. `None` = trzeba więcej danych.
    fn scan(&mut self, end: bool) -> Result<Option<usize>> {
        let len = self.buf.len();
        let mut i = self.pos;
        let found = loop {
            if i >= len {
                break None;
            }
            // czy znak zależy od następnego, którego jeszcze nie ma
            let last = i + 1 == len && !end;
            let c = self.buf[i];
            match self.state {
                State::LineComment => match find(&self.buf[i..], b'\n') {
                    Some(n) => {
                        (i, self.state) = (i + n + 1, State::Normal);
                        self.after_escaped.new_line();
                    }
                    None => i = len,
                },
                State::Block(depth) => match (c, self.buf.get(i + 1)) {
                    (b'*' | b'/', _) if last => break None,
                    (b'*', Some(b'/')) => (i, self.state) = (i + 2, if depth == 1 { State::Normal } else { State::Block(depth - 1) }),
                    (b'/', Some(b'*')) => (i, self.state) = (i + 2, State::Block(depth + 1)),
                    _ => i += 1,
                },
                State::Quote(escapes) => match c {
                    b'\'' | b'\\' if last => break None,
                    b'\'' if self.buf.get(i + 1) == Some(&b'\'') => i += 2,
                    b'\'' => {
                        (i, self.state) = (i + 1, State::Normal);
                        self.after_escaped = if escapes { AfterEscaped::SameLine } else { AfterEscaped::No };
                    }
                    b'\\' if escapes => i += 2,
                    _ => i += 1 + self.buf[i + 1..].iter().position(|b| matches!(b, b'\'' | b'\\')).unwrap_or(len - i - 1),
                },
                State::Ident => match find(&self.buf[i..], b'"') {
                    Some(n) => (i, self.state) = (i + n + 1, State::Normal),
                    None => i = len,
                },
                State::Dollar => match find(&self.buf[i..], b'$') {
                    None => i = len,
                    Some(n) => {
                        i += n;
                        if self.buf[i..].starts_with(&self.tag) {
                            (i, self.state) = (i + self.tag.len(), State::Normal);
                        } else if len - i < self.tag.len() && !end {
                            break None;
                        } else {
                            i += 1;
                        }
                    }
                },
                State::Normal => {
                    let next = self.buf.get(i + 1).copied();
                    match c {
                        b'-' | b'/' if last => break None,
                        b'-' if next == Some(b'-') => (i, self.state) = (i + 2, State::LineComment),
                        b'/' if next == Some(b'*') => {
                            (i, self.state) = (i + 2, State::Block(1));
                            self.after_escaped = AfterEscaped::No;
                        }
                        b';' if self.parens == 0 && self.blocks == 0 => break Some(i),
                        b'\\' if self.begun.is_none() => break Some(i),
                        b'\r' | b'\n' => {
                            self.after_escaped.new_line();
                            i += 1;
                        }
                        b' ' | b'\t' | 0x0b | 0x0c => i += 1,
                        _ => {
                            let from = i;
                            if !self.token(&mut i, c, end) {
                                break None;
                            }
                            self.after_escaped = AfterEscaped::No;
                            if self.begun.is_none() {
                                self.begun = Some((from, self.count_to(from)));
                            }
                        }
                    }
                }
            }
        };
        self.pos = found.unwrap_or(i).min(len);
        Ok(found)
    }

    /// Jeden element instrukcji w miejscu `i`; `false` = może ciągnąć się dalej, niż sięgają dane.
    fn token(&mut self, i: &mut usize, c: u8, end: bool) -> bool {
        let is_word = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | 0x80..);
        match c {
            b'\'' => self.state = State::Quote(self.after_escaped == AfterEscaped::NextLine),
            b'"' => self.state = State::Ident,
            b'(' => self.parens += 1,
            b')' => self.parens = self.parens.saturating_sub(1),
            b'$' => {
                // `$1` to parametr, a znacznik nie zaczyna się od cyfry
                let rest = &self.buf[*i + 1..];
                let n = rest.iter().position(|b| !is_word(b) || *b == b'$').unwrap_or(rest.len());
                if n == rest.len() && !end {
                    return false;
                }
                if rest.get(n) == Some(&b'$') && !rest[0].is_ascii_digit() {
                    self.tag = self.buf[*i..*i + n + 2].to_vec();
                    self.state = State::Dollar;
                    *i += n + 2;
                    return true;
                }
            }
            c if is_word(&c) => {
                let rest = &self.buf[*i..];
                let n = rest.iter().position(|b| !is_word(b)).unwrap_or(rest.len());
                if n == rest.len() && !end {
                    return false;
                }
                let escapes = n == 1 && matches!(c, b'e' | b'E') && rest.get(1) == Some(&b'\'');
                if !c.is_ascii_digit() {
                    self.word(*i, n);
                }
                *i += n;
                if escapes {
                    self.state = State::Quote(true);
                    *i += 1;
                }
                return true;
            }
            _ => {}
        }
        *i += 1;
        true
    }

    /// Słowo poza napisem: liczy bloki `BEGIN ... END` w treści funkcji, jak psql.
    fn word(&mut self, at: usize, len: usize) {
        if self.words.len() < 4 {
            self.words.push(String::from_utf8_lossy(&self.buf[at..at + len]).to_lowercase());
        }
        if self.parens > 0 || self.words[0] != "create" || len > 5 {
            return;
        }
        let word = |s: &str| self.buf[at..at + len].eq_ignore_ascii_case(s.as_bytes());
        let kind = if self.words.get(1).is_some_and(|w| w == "or") { 3 } else { 1 };
        if !self.words.get(kind).is_some_and(|w| w == "function" || w == "procedure") {
            return;
        }
        if word("begin") || word("case") && self.blocks > 0 {
            self.blocks += 1;
        } else if word("end") {
            self.blocks = self.blocks.saturating_sub(1);
        }
    }

    /// Polecenie psql, zawsze w osobnej linii.
    fn meta(&mut self, at: usize, end: bool) -> Result<bool> {
        let stop = match find(&self.buf[at..], b'\n') {
            Some(n) => at + n,
            None if end => self.buf.len(),
            None => return Ok(false),
        };
        let line = self.count_to(at);
        let text = String::from_utf8_lossy(&self.buf[at..stop]).trim_end().to_string();
        self.skip_to(stop);
        let name = text.split_ascii_whitespace().next().unwrap_or_default();
        if !matches!(name, "\\restrict" | "\\unrestrict") {
            let mut e = sql_err("0A000", format!("the psql command {name} is not supported in a script"));
            if matches!(name, "\\connect" | "\\c") {
                e = e.with_hint(ONE_DATABASE);
            }
            self.refused(e, &text, line)?;
        }
        Ok(true)
    }

    // ------------------------------------------------------------ wykonanie

    fn execute(&mut self, tx: &mut Transaction<'_>, sql: String, line: u64) -> Result<()> {
        interrupt::check()?;
        match kind(&sql) {
            Kind::Ordinary => {}
            Kind::Nothing => return Ok(()),
            Kind::Skip(reason) => {
                self.skipped(line, &sql, "00000", reason.to_string());
                return Ok(());
            }
            Kind::Refused(e) => return self.refused(e, &sql, line),
            Kind::Roles => {
                if let Some(reason) = tx.unusable_roles(&sql)? {
                    self.skipped(line, &sql, "00000", reason);
                    return Ok(());
                }
            }
            Kind::Copy => {
                self.save(tx, true)?;
                self.copy = Some(CopyIn {
                    sql,
                    line,
                    first: 0,
                    started: false,
                    data: Vec::new(),
                    done: 0,
                    lines: 0,
                    rows: 0,
                    whole: false,
                    failed: false,
                });
                return Ok(());
            }
        }
        self.save(tx, false)?;
        match self.run(tx, &sql, &[]) {
            Ok(rows) => {
                self.done(rows);
                if self.options.continue_on_error {
                    self.batch_bytes += sql.len();
                    self.batch.push((line, sql, rows));
                }
                Ok(())
            }
            Err(e) => self.failed(tx, e, sql, line),
        }
    }

    fn done(&mut self, rows: u64) {
        self.report.statements += 1;
        self.report.rows += rows;
    }

    /// Jedna instrukcja, a jej ostrzeżenia bez powtórek.
    fn run(&mut self, tx: &mut Transaction<'_>, sql: &str, params: &[Value]) -> Result<u64> {
        let (result, notices) = sql::collect_notices(|| tx.script_statement(sql, params));
        for n in notices {
            if self.warned.len() < WARNINGS && self.warned.insert(n.message.clone()) {
                sql::emit_notice(n);
            }
        }
        result
    }

    /// Savepoint, do którego da się wrócić po błędzie; `now` = nowy, a nie dopiero po całej serii instrukcji.
    fn save(&mut self, tx: &mut Transaction<'_>, now: bool) -> Result<()> {
        if !self.options.continue_on_error || self.saved && !now && self.batch.len() < BATCH && self.batch_bytes < BATCH_BYTES {
            return Ok(());
        }
        if self.saved {
            tx.release(SAVEPOINT)?;
        }
        tx.savepoint(SAVEPOINT)?;
        self.saved = true;
        self.batch.clear();
        self.batch_bytes = 0;
        Ok(())
    }

    /// Instrukcja odrzucona, zanim cokolwiek zrobiła.
    fn refused(&mut self, e: Error, sql: &str, line: u64) -> Result<()> {
        if !self.options.continue_on_error {
            return Err(at_line(e, line));
        }
        self.report_error(line, sql, &e);
        Ok(())
    }

    /// Instrukcja, która się nie udała: koniec wczytywania albo powrót do stanu sprzed niej.
    fn failed(&mut self, tx: &mut Transaction<'_>, e: Error, sql: String, line: u64) -> Result<()> {
        let (e, line) = locate(e, &sql, line);
        if !self.options.continue_on_error || !can_skip(&e) {
            return Err(at_line(e, line));
        }
        self.report_error(line, &sql, &e);
        self.replay(tx)
    }

    /// Wraca do savepointu i powtarza udane instrukcje, które były po nim.
    fn replay(&mut self, tx: &mut Transaction<'_>) -> Result<()> {
        let mut batch = std::mem::take(&mut self.batch);
        'again: loop {
            tx.rollback_to(SAVEPOINT)?;
            for i in 0..batch.len() {
                interrupt::check()?;
                let (line, sql, rows) = &batch[i];
                let Err(e) = self.run(tx, sql, &[]) else { continue };
                // udała się, a teraz nie: np. zależała od chwili albo numeru z sekwencji
                let (e, line) = locate(e, sql, *line);
                if !can_skip(&e) {
                    return Err(at_line(e, line));
                }
                self.report.statements -= 1;
                self.report.rows -= rows;
                self.report_error(line, sql, &e);
                batch.remove(i);
                continue 'again;
            }
            // następna błędna instrukcja nie powtarza już tych samych
            return self.save(tx, true);
        }
    }

    fn report_error(&mut self, line: u64, sql: &str, e: &Error) {
        let mut reason = match e {
            Error::Sql(e) => e.message.clone(),
            e => e.to_string(),
        };
        if let Error::Sql(e) = e
            && let Some(d) = &e.detail
        {
            reason.push_str(&format!(" ({d})"));
        }
        self.skipped(line, sql, e.sqlstate(), reason);
    }

    fn skipped(&mut self, line: u64, sql: &str, code: &str, reason: String) {
        self.report.skipped_count += 1;
        if self.report.skipped.len() < LISTED {
            self.report.skipped.push(Skipped { line, statement: shorten(sql), code: code.to_string(), reason });
        }
    }

    // ------------------------------------------------------------ dane COPY

    /// Zbiera linie danych; `true` = dane się skończyły, dalej są instrukcje.
    fn copy_data(&mut self, tx: &mut Transaction<'_>, end: bool) -> Result<bool> {
        let Some(mut c) = self.copy.take() else { return Ok(true) };
        if !c.started {
            let stop = match find(&self.buf[self.head..], b'\n') {
                Some(n) => self.head + n,
                None if end => return Err(incomplete(&c)),
                None => {
                    self.copy = Some(c);
                    return Ok(false);
                }
            };
            c.first = self.count_to(stop) + 1;
            if !self.buf[self.head..stop].trim_ascii().is_empty() {
                let e = sql_err("42601", "unexpected text after COPY ... FROM stdin;").with_hint("The data starts in the next line.");
                return Err(at_line(e, c.first - 1));
            }
            self.skip_to(stop + 1);
            c.started = true;
        }
        let mut from = self.head;
        let mut at = from;
        let finished = loop {
            let Some(n) = find(&self.buf[at..], b'\n') else {
                let rest = &self.buf[at..];
                break end && rest.trim_ascii_end() == b"\\.";
            };
            let line = &self.buf[at..at + n];
            if line == b"\\." || line == b"\\.\r" {
                break true;
            }
            at += n + 1;
            c.lines += 1;
            if !c.whole && !c.failed && c.data.len() + at - from >= PIECE && !ends_with_escape(line) {
                c.data.extend_from_slice(&self.buf[from..at]);
                from = at;
                self.copy_piece(tx, &mut c, true)?;
            }
        };
        if !c.failed {
            c.data.extend_from_slice(&self.buf[from..at]);
        }
        if !finished {
            if end {
                return Err(incomplete(&c));
            }
            self.skip_to(at);
            self.copy = Some(c);
            return Ok(false);
        }
        let stop = find(&self.buf[at..], b'\n').map_or(self.buf.len(), |n| at + n);
        self.skip_to(stop);
        if !c.failed {
            self.copy_piece(tx, &mut c, false)?;
        }
        if !c.failed {
            self.done(c.rows);
            self.save(tx, true)?;
        }
        Ok(true)
    }

    /// Wstawia zebrane linie; `more` = to nie są jeszcze wszystkie.
    fn copy_piece(&mut self, tx: &mut Transaction<'_>, c: &mut CopyIn, more: bool) -> Result<()> {
        interrupt::check()?;
        let params = [Value::Bytea(std::mem::take(&mut c.data))];
        let (result, piece) = copy_piece(c.done, more, || self.run(tx, &c.sql, &params));
        let [Value::Bytea(mut data)] = params else { return Ok(()) };
        match result {
            Ok(_) if piece.refused => {
                c.whole = true;
                c.data = data;
            }
            Ok(rows) => {
                data.clear();
                c.data = data;
                c.done += std::mem::take(&mut c.lines);
                c.rows += rows;
            }
            Err(e) => {
                let line = if piece.failed > 0 { c.first + piece.failed - 1 } else { c.line };
                c.failed = true;
                self.failed(tx, e, c.sql.clone(), line)?;
            }
        }
        Ok(())
    }
}

fn find(b: &[u8], what: u8) -> Option<usize> {
    b.iter().position(|c| *c == what)
}

fn newlines(b: &[u8]) -> u64 {
    b.iter().filter(|c| **c == b'\n').count() as u64
}

/// Czy linia danych kończy się na `\`, który chroni koniec linii (wtedy wartość ciągnie się dalej).
fn ends_with_escape(line: &[u8]) -> bool {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    line.iter().rev().take_while(|c| **c == b'\\').count() % 2 == 1
}

fn unterminated(line: u64) -> Error {
    at_line(sql_err("42601", "the script ends in the middle of a statement").with_hint("The file may be incomplete."), line)
}

fn incomplete(c: &CopyIn) -> Error {
    at_line(sql_err("22P04", "the script ends in the middle of COPY data").with_hint("The file may be incomplete."), c.line)
}

fn at_line(e: Error, line: u64) -> Error {
    match e {
        Error::Sql(_) => e.add_context(format!("script line {line}")),
        e @ (Error::KeyTooLarge { .. } | Error::ValueTooLarge { .. }) => sql_err(e.sqlstate(), e.to_string()).add_context(format!("script line {line}")),
        e => e,
    }
}

/// Pozycja błędu w instrukcji zamienia się w numer linii skryptu.
fn locate(mut e: Error, sql: &str, line: u64) -> (Error, u64) {
    let mut at = line;
    if let Error::Sql(e) = &mut e
        && let Some(p) = e.position.take()
    {
        at += sql.chars().take(p.saturating_sub(1)).filter(|c| *c == '\n').count() as u64;
    }
    (e, at)
}

/// Czy po tym błędzie można wczytywać dalej: przerwanie, blokady i kłopoty z dyskiem nie są winą instrukcji.
fn can_skip(e: &Error) -> bool {
    match e {
        Error::Sql(s) => !matches!(s.code, "57014" | "40P01" | "55P03" | "XX001") && !s.code.starts_with("53") && !s.code.starts_with("58"),
        Error::KeyTooLarge { .. } | Error::ValueTooLarge { .. } => true,
        _ => false,
    }
}

fn shorten(sql: &str) -> String {
    let mut out = String::new();
    for word in sql.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if let Some((cut, _)) = out.char_indices().nth(SHOWN) {
            out.truncate(cut);
            out.push_str("...");
            break;
        }
    }
    out
}

const ONE_DATABASE: &str = "Create the dump with pg_dump, without --create.";

/// Co zrobić z instrukcją skryptu.
enum Kind {
    Ordinary,
    /// `COPY ... FROM STDIN`: dane są w następnych liniach.
    Copy,
    /// Nic nie robi (`BEGIN`, `COMMIT`): całość i tak jest jedną transakcją.
    Nothing,
    /// Nie ma w Jadeite odpowiednika, a nie zmienia danych.
    Skip(&'static str),
    /// Właściciel albo uprawnienia: pomijane, gdy roli nie ma w tej bazie.
    Roles,
    Refused(Error),
}

const LABELS: &str = "Jadeite does not support security labels";
const REPLICATION: &str = "Jadeite has no logical replication";
const STATISTICS: &str = "Jadeite keeps no planner statistics";

fn kind(sql: &str) -> Kind {
    // większość skryptu to INSERT-y: im nie trzeba się przyglądać
    let first = first_word(sql);
    const WATCHED: &[&str] = &[
        "abort", "alter", "analyze", "begin", "comment", "commit", "copy", "create", "drop", "end", "grant", "release", "revoke", "rollback",
        "runscript", "savepoint", "security", "select", "set", "start", "vacuum",
    ];
    if !WATCHED.iter().any(|w| first.eq_ignore_ascii_case(w)) {
        return Kind::Ordinary;
    }
    let Ok(words) = sql::words(sql) else { return Kind::Ordinary }; // ten sam błąd zgłosi parser
    let word = |i: usize| words.get(i).map_or("", String::as_str);
    let is = |list: &[&str]| list.iter().enumerate().all(|(i, w)| word(i) == *w);
    let rest = |n: usize| words[n.min(words.len())..].iter().all(|w| w == "work" || w == "transaction");
    match (word(0), word(1)) {
        ("copy", _) if words.windows(2).any(|w| w[0] == "from" && w[1] == "stdin") => Kind::Copy,
        ("begin" | "commit" | "end", _) if rest(1) => Kind::Nothing,
        ("start", "transaction") if words.len() == 2 => Kind::Nothing,
        ("rollback" | "abort" | "savepoint" | "release" | "runscript", _) => {
            let what = word(0).to_uppercase();
            Kind::Refused(sql_err("0A000", format!("{what} is not supported in a script, which is loaded in one transaction")))
        }
        ("grant" | "revoke", _) => Kind::Roles,
        ("alter", _) if words.windows(2).any(|w| w[0] == "owner" && w[1] == "to") => Kind::Roles,
        ("set", "session") if word(2) == "authorization" => Kind::Roles,
        ("security", "label") => Kind::Skip(LABELS),
        ("alter", "default") if is(&["alter", "default", "privileges"]) => Kind::Roles,
        ("reassign" | "drop", "owned") => Kind::Roles,
        ("alter" | "create", "policy") => Kind::Roles,
        ("alter" | "create" | "drop", "publication" | "subscription") => Kind::Skip(REPLICATION),
        ("comment", "on") if matches!(word(2), "publication" | "subscription") => Kind::Skip(REPLICATION),
        ("analyze" | "vacuum", _) | ("create" | "alter" | "drop", "statistics") => Kind::Skip(STATISTICS),
        ("comment", "on") if word(2) == "statistics" => Kind::Skip(STATISTICS),
        ("select", _) if words.iter().take(8).any(|w| w.starts_with("pg_restore_") && w.ends_with("_stats")) => Kind::Skip(STATISTICS),
        ("create" | "alter" | "drop", "database") => {
            Kind::Refused(sql_err("0A000", format!("{} DATABASE is not supported in a script", word(0).to_uppercase())).with_hint(ONE_DATABASE))
        }
        _ => Kind::Ordinary,
    }
}

/// Pierwsze słowo instrukcji; tekst zaczyna się od niego, bo komentarze przed nią są pomijane.
fn first_word(sql: &str) -> &str {
    &sql[..sql.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(sql.len())]
}
