//! `COPY` (0.11.0, 23g1): wczytywanie i zapisywanie wierszy jako tekst, CSV albo JSON, zgodnie z PostgreSQL.
//!
//! `FROM` czyta źródło strumieniowo: linia → pola → wiersz → zapis, więc rozmiar pliku nie ma znaczenia dla pamięci. Wiersz przechodzi
//! tę samą drogę co w `INSERT` (wyzwalacze, kolumny generowane, ograniczenia, indeksy, klucze obce). Dane ze `STDIN` są parametrem `$1`.
//!
//! `TO` to zwykłe zapytanie, którego wiersze zamienia na tekst [`Output`]. `STDOUT` oddaje ten tekst jako wynik: kawałki bajtów
//! i liczba wierszy w każdym, więc sterownik JDBC i serwer czytają go tak samo jak wynik `SELECT`.

use std::cell::Cell;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::*;
use crate::backup;
use crate::sql::ast::Copy;
use crate::sql::array::element_text;
use crate::sql::parser;
use crate::sql::record::{self, Shape};
use crate::sql::routine::{Notice, emit_notice};
use crate::sql::sqljson::{self, Target as Domain};
use crate::sql::types::cast;

/// Rozmiar kawałka danych `COPY ... TO`.
const CHUNK: usize = 64 * 1024;
/// Tyle znaków danych pokazuje kontekst błędu.
const SHOWN: usize = 100;

fn bad(message: impl Into<String>) -> Error {
    sql_err("22P04", message)
}

fn sequence(bytes: &[u8]) -> Error {
    let hex: Vec<String> = bytes.iter().map(|b| format!("0x{b:02x}")).collect();
    sql_err("22021", format!("invalid byte sequence for encoding \"UTF8\": {}", hex.join(" ")))
}

/// Bajty jako tekst; `\0` nie może wystąpić w żadnym tekście, jak w PostgreSQL.
fn utf8(bytes: &[u8]) -> Result<&str> {
    let s = std::str::from_utf8(bytes).map_err(|e| {
        let from = e.valid_up_to();
        let len = e.error_len().unwrap_or(bytes.len() - from).max(1);
        sequence(&bytes[from..from + len])
    })?;
    if s.contains('\0') { Err(sequence(&[0])) } else { Ok(s) }
}

// ---------------------------------------------------------------- pliki

fn file_error(path: &Path, what: &str, e: &io::Error) -> Error {
    let code = match e.kind() {
        io::ErrorKind::NotFound => "58P01",
        io::ErrorKind::PermissionDenied => "42501",
        io::ErrorKind::AlreadyExists => "58P02",
        io::ErrorKind::IsADirectory => "42809",
        _ => "58030",
    };
    sql_err(code, format!("could not {what} file \"{}\": {e}", path.display()))
}

/// Ścieżka z instrukcji; na serwerze musi leżeć w jego katalogu, tak jak w `BACKUP TO`.
fn target_path(params: &[Value], directory: Option<&Path>, file: &Expr) -> Result<PathBuf> {
    let path = match file {
        Expr::String(s) => s.as_str(),
        Expr::Param(n) => match params.get(*n) {
            None | Some(Value::Null) => return Err(sql_err("22004", "the file name cannot be null")),
            Some(v) => v.as_str().ok_or_else(|| sql_err("42804", "the file name must be of type text"))?,
        },
        _ => return Err(sql_err("42601", "the file name must be a string")),
    };
    if path.is_empty() {
        return Err(sql_err("22023", "the file name cannot be empty"));
    }
    match directory {
        Some(root) => backup::confine(root, Path::new(path)),
        None => Ok(path.into()),
    }
}

/// Plik z `RUNSCRIPT`: te same ograniczenia co w `COPY FROM`.
pub(crate) fn open_script(params: &[Value], directory: Option<&Path>, file: &Expr) -> Result<File> {
    open(&target_path(params, directory, file)?)
}

/// Część danych jednego `COPY`: skrypt z dużą tabelą przychodzi porcjami, żeby nie trzymać jej całej w pamięci.
#[derive(Clone, Copy, Default)]
pub(crate) struct Piece {
    /// Ile linii było w poprzednich porcjach.
    before: u64,
    /// Będą następne porcje.
    more: bool,
    /// Tej tabeli nie wolno wczytywać porcjami; nic nie wstawiono.
    pub refused: bool,
    /// Linia danych z błędem, licząc od początku tabeli; 0 = błąd nie dotyczy linii.
    pub failed: u64,
}

thread_local! {
    static PIECE: Cell<Piece> = const { Cell::new(Piece { before: 0, more: false, refused: false, failed: 0 }) };
}

/// Wykonuje `f` (jedno `COPY ... FROM STDIN`) jako porcję danych, po której wcześniej było `before` linii.
pub(crate) fn copy_piece<T>(before: u64, more: bool, f: impl FnOnce() -> T) -> (T, Piece) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            PIECE.take();
        }
    }
    let _reset = Reset;
    PIECE.set(Piece { before, more, ..Piece::default() });
    let result = f();
    (result, PIECE.get())
}

/// Czy wynik nie zależy od podziału danych: wyzwalacze i klucz obcy do tej samej tabeli czekają na koniec instrukcji.
fn can_split(t: &Table, o: &CopyOptions) -> bool {
    let own = |f: &catalog::ForeignKey| f.table == t.name && f.schema == t.schema;
    o.format == CopyFormat::Text && matches!(o.header, CopyHeader::Lines(0)) && o.on_error == CopyOnError::Stop && t.triggers.is_empty() && !t.foreign.iter().any(own)
}

/// Otwiera plik do czytania. Plików samej bazy nie czytamy jako danych.
fn open(path: &Path) -> Result<File> {
    let failed = |e: io::Error| file_error(path, "open", &e);
    if path.is_dir() {
        // przed otwarciem: Windows katalogu w ogóle nie otworzy i zgłosiłby brak uprawnień
        return Err(sql_err("42809", format!("\"{}\" is a directory", path.display())));
    }
    let mut f = File::open(path).map_err(failed)?;
    let meta = f.metadata().map_err(failed)?;
    if meta.is_file() {
        if is_database(&mut f).map_err(failed)? {
            return Err(sql_err("42809", format!("\"{}\" is a Jadeite database file", path.display())));
        }
        f.seek(SeekFrom::Start(0)).map_err(failed)?;
    }
    Ok(f)
}

fn is_database(f: &mut File) -> io::Result<bool> {
    let mut head = Vec::new();
    f.take(16).read_to_end(&mut head)?;
    Ok(head.get(8..16) == Some(b"JADEITE\0") || head.starts_with(b"JDTWAL\0\0") || head.starts_with(b"JDTARCH\0"))
}

/// Plik wyniku. Jak w PostgreSQL istniejący jest zastępowany, ale nigdy plik bazy, a na serwerze żaden: klient z sieci mógłby inaczej
/// zniszczyć cudzą bazę albo klucz TLS.
fn create(env: Env, path: &Path) -> Result<File> {
    let failed = |e: io::Error| file_error(path, "open", &e);
    if path.to_string_lossy().ends_with("-wal") {
        return Err(sql_err("42501", format!("\"{}\" is a name reserved for a write-ahead log", path.display())));
    }
    if env.settings.directory.is_some() {
        return File::create_new(path).map_err(failed);
    }
    if path.is_file() || path.is_dir() {
        open(path)?;
    }
    File::create(path).map_err(failed)
}

// ---------------------------------------------------------------- linie

#[derive(Clone, Copy, PartialEq)]
enum Eol {
    Unknown,
    Lf,
    Cr,
    CrLf,
}

/// Linie danych. Koniec linii wyznacza pierwsza z nich, a znak końca linii w środku danych musi być zapisany z `\` albo w cudzysłowie.
struct Lines<'d> {
    src: Box<dyn BufRead + 'd>,
    eol: Eol,
    csv: bool,
    quote: u8,
    escape: Option<u8>,
    line: Vec<u8>,
    number: u64,
    done: bool,
}

impl Lines<'_> {
    fn peek(&mut self) -> Result<Option<u8>> {
        Ok(self.src.fill_buf().map_err(read_failed)?.first().copied())
    }

    /// Czyta następną linię do `line`; `false` = koniec danych.
    fn next(&mut self) -> Result<bool> {
        self.line.clear();
        self.number += 1;
        if self.done {
            return Ok(false);
        }
        let (mut quoted, mut escaped) = (false, false);
        loop {
            let special = |b: &u8| match b {
                b'\n' | b'\r' => true,
                b'\\' if !self.csv => true,
                b => self.csv && (*b == self.quote || Some(*b) == self.escape),
            };
            let buf = self.src.fill_buf().map_err(read_failed)?;
            if buf.is_empty() {
                self.done = true;
                return Ok(!self.line.is_empty());
            }
            let plain = buf.iter().position(special);
            let n = plain.unwrap_or(buf.len());
            self.line.extend_from_slice(&buf[..n]);
            escaped &= n == 0;
            let Some(&b) = buf.get(n) else {
                self.src.consume(n);
                continue;
            };
            self.src.consume(n + 1);
            match b {
                b'\n' | b'\r' if !quoted => {
                    self.line_end(b)?;
                    return Ok(true);
                }
                b'\n' | b'\r' => {
                    self.number += u64::from(b == if self.eol == Eol::Lf { b'\n' } else { b'\r' });
                    self.line.push(b);
                    escaped = false;
                }
                b'\\' if !self.csv => {
                    if self.marker()? {
                        return Ok(false);
                    }
                }
                b => {
                    if quoted && Some(b) == self.escape {
                        escaped = !escaped;
                    }
                    if b == self.quote && !escaped {
                        quoted = !quoted;
                    }
                    if Some(b) != self.escape {
                        escaped = false;
                    }
                    self.line.push(b);
                }
            }
        }
    }

    fn line_end(&mut self, b: u8) -> Result<()> {
        let csv = self.csv;
        let refused = |what: &str, code: &str| {
            Err(match csv {
                true => bad(format!("unquoted {what} found in data")).with_hint(format!("Use quoted CSV field to represent {what}.")),
                false => bad(format!("literal {what} found in data")).with_hint(format!("Use \"{code}\" to represent {what}.")),
            })
        };
        if b == b'\n' {
            if matches!(self.eol, Eol::Cr | Eol::CrLf) {
                return refused("newline", "\\n");
            }
            self.eol = Eol::Lf;
            return Ok(());
        }
        if self.eol == Eol::Lf {
            return refused("carriage return", "\\r");
        }
        if self.eol != Eol::Cr && self.peek()? == Some(b'\n') {
            self.src.consume(1);
            self.eol = Eol::CrLf;
        } else if self.eol == Eol::CrLf {
            return refused("carriage return", "\\r");
        } else {
            self.eol = Eol::Cr;
        }
        Ok(())
    }

    /// Bajt za `\` w formacie tekstowym; `true` = to `\.`, czyli koniec danych.
    fn marker(&mut self) -> Result<bool> {
        let next = self.peek()?;
        if next != Some(b'.') {
            self.line.push(b'\\');
            if let Some(b) = next {
                self.src.consume(1);
                self.line.push(b);
            }
            return Ok(false);
        }
        self.src.consume(1);
        if !self.line.is_empty() || !matches!(self.peek()?, None | Some(b'\n' | b'\r')) {
            return Err(bad("end-of-copy marker is not alone on its line"));
        }
        self.done = true;
        Ok(true)
    }
}

fn read_failed(e: io::Error) -> Error {
    sql_err("58030", format!("could not read COPY data: {e}"))
}

// ---------------------------------------------------------------- pola

#[derive(Debug, PartialEq)]
enum Field {
    Null,
    Default,
    Text(String),
}

/// Dzieli linię na pola. Z NULL-em i `DEFAULT` porównuje się zapis z pliku, zanim znikną z niego znaki `\` i cudzysłowy.
fn split(line: &str, o: &CopyOptions, out: &mut Vec<(Field, bool)>) -> Result<()> {
    out.clear();
    let b = line.as_bytes();
    let mut at = 0;
    loop {
        let start = at;
        let (text, quoted) = if o.format == CopyFormat::Csv { csv_field(b, &mut at, o)? } else { (text_field(b, &mut at, o.delimiter)?, false) };
        let raw = &line[start..at];
        out.push((
            if !quoted && raw == o.null {
                Field::Null
            } else if o.default.as_deref() == Some(raw) {
                Field::Default
            } else {
                Field::Text(match text {
                    None => raw.to_string(),
                    Some(t) => match String::from_utf8(t) {
                        Ok(t) if !t.contains('\0') => t,
                        Ok(_) => return Err(sequence(&[0])),
                        Err(e) => return Err(utf8(e.as_bytes()).err().unwrap_or_else(|| sequence(&[]))),
                    },
                })
            },
            quoted,
        ));
        if at == b.len() {
            return Ok(());
        }
        at += 1; // separator
    }
}

/// Pole formatu tekstowego; `None` = tekst jest taki sam jak zapis.
fn text_field(b: &[u8], at: &mut usize, delimiter: u8) -> Result<Option<Vec<u8>>> {
    let start = *at;
    let Some(n) = b[start..].iter().position(|c| *c == delimiter || *c == b'\\') else {
        *at = b.len();
        return Ok(None);
    };
    *at += n;
    if b[*at] == delimiter {
        return Ok(None);
    }
    let mut out = b[start..*at].to_vec();
    while let Some(&c) = b.get(*at)
        && c != delimiter
    {
        *at += 1;
        if c != b'\\' {
            out.push(c);
            continue;
        }
        let Some(&c) = b.get(*at) else { break };
        *at += 1;
        let mut digits = |most: usize, radix: u32| {
            let mut v = None;
            for _ in 0..most {
                let Some(d) = b.get(*at).and_then(|c| char::from(*c).to_digit(radix)) else { break };
                v = Some(v.unwrap_or(0) * radix + d);
                *at += 1;
            }
            v
        };
        out.push(match c {
            b'0'..=b'7' => {
                let first = u32::from(c - b'0');
                let start = *at;
                let mut v = first;
                while *at < start + 2
                    && let Some(d) = b.get(*at).and_then(|c| char::from(*c).to_digit(8))
                {
                    v = v * 8 + d;
                    *at += 1;
                }
                v as u8 // jak w PostgreSQL: tylko 8 bitów
            }
            b'x' => digits(2, 16).map_or(b'x', |v| v as u8),
            b'b' => 8,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 11,
            c => c,
        });
    }
    Ok(Some(out))
}

/// Pole CSV i to, czy miało cudzysłów.
fn csv_field(b: &[u8], at: &mut usize, o: &CopyOptions) -> Result<(Option<Vec<u8>>, bool)> {
    let start = *at;
    let n = b[start..].iter().position(|c| *c == o.delimiter || *c == o.quote).unwrap_or(b.len() - start);
    *at += n;
    if b.get(*at) != Some(&o.quote) {
        return Ok((None, false));
    }
    let mut out = b[start..*at].to_vec();
    let mut inside = false;
    while let Some(&c) = b.get(*at) {
        if !inside && c == o.delimiter {
            break;
        }
        *at += 1;
        if inside
            && c == o.escape
            && let Some(&next) = b.get(*at)
            && (next == o.escape || next == o.quote)
        {
            out.push(next);
            *at += 1;
        } else if c == o.quote {
            inside = !inside;
        } else {
            out.push(c);
        }
    }
    if inside {
        return Err(bad("unterminated CSV quoted field"));
    }
    Ok((Some(out), true))
}

// ---------------------------------------------------------------- COPY FROM

/// Kolumna, do której trafia pole.
struct Column {
    at: usize,
    ty: DataType,
    /// Domena sprawdzana od razu, zanim wartość zobaczy wyzwalacz `BEFORE`.
    domain: Option<Domain>,
    default: Option<Bound>,
    not_null: bool,
    null: bool,
}

/// Kolumny z `FORCE_...` jako znaczniki przy `names`; `t` = tabela, z której te nazwy pochodzą.
fn forced(force: Option<&CopyForce>, what: &str, names: &[&str], t: Option<&Table>) -> Result<Vec<bool>> {
    let mut out = vec![matches!(force, Some(CopyForce::All)); names.len()];
    if let Some(CopyForce::Columns(list)) = force {
        for n in list {
            let Some(i) = names.iter().position(|x| *x == n.text) else {
                return Err(match t.is_some_and(|t| t.columns.iter().any(|c| c.name == n.text)) {
                    true => sql_err_at("42P10", format!("{what} column \"{}\" not referenced by COPY", n.text), n.pos),
                    false => sql_err_at("42703", format!("column \"{}\" does not exist", n.text), n.pos),
                });
            };
            out[i] = true;
        }
    }
    Ok(out)
}

/// Kolumny tabeli z listy (bez niej: wszystkie poza generowanymi).
fn table_columns(t: &Table, names: Option<&[Name]>) -> Result<Vec<usize>> {
    let Some(names) = names else { return Ok((0..t.columns.len()).filter(|&c| !t.columns[c].generated).collect()) };
    let list = insert_targets(t, Some(names), &[])?;
    if let Some((n, _)) = names.iter().zip(&list).find(|(_, c)| t.columns[**c].generated) {
        let e = sql_err_at("42P10", format!("column \"{}\" is a generated column", n.text), n.pos);
        return Err(e.with_detail("Generated columns cannot be used in COPY."));
    }
    Ok(list)
}

/// Obcina dane pokazywane w kontekście błędu.
fn shorten(s: &str) -> String {
    match s.char_indices().nth(SHOWN) {
        Some((end, _)) => format!("{}...", &s[..end]),
        None => s.to_string(),
    }
}

/// Miejsce w danych, przy którym powstał błąd.
struct At<'l> {
    table: &'l str,
    line: u64,
}

impl At<'_> {
    fn column(&self, name: &str, value: Option<&str>) -> String {
        match value {
            Some(v) => format!("COPY {}, line {}, column {name}: \"{}\"", self.table, self.line, shorten(v)),
            None => format!("COPY {}, line {}, column {name}: null input", self.table, self.line),
        }
    }

    fn line(&self, text: &[u8]) -> String {
        format!("COPY {}, line {}: \"{}\"", self.table, self.line, shorten(&String::from_utf8_lossy(text)))
    }
}

/// Otwarte źródło danych `COPY FROM`.
fn input<'d>(env: Env<'d>, c: &Copy) -> Result<Box<dyn BufRead + 'd>> {
    if let Some(f) = &c.file {
        return Ok(Box::new(BufReader::with_capacity(CHUNK, open(&target_path(env.params, env.settings.directory.as_deref(), f)?)?)));
    }
    match env.params.first() {
        Some(Value::Bytea(b)) => Ok(Box::new(&b[..])),
        Some(Value::Text(s)) => Ok(Box::new(s.as_bytes())),
        _ => Err(sql_err("42804", "the data of COPY FROM STDIN must be of type bytea or text")),
    }
}

/// `COPY tabela FROM ...`: liczba wstawionych wierszy.
#[inline(never)]
pub(super) fn copy_from(w: &mut WriteView, env: Env, c: &Copy) -> Result<u64> {
    let mut line = 0;
    let result = load(w, env, c, &mut line);
    if result.is_err() {
        PIECE.set(Piece { failed: line, ..PIECE.get() });
    }
    let CopyWhat::Table { name, .. } = &c.what else { return result };
    result.map_err(|e| conceal(w, env, name, e))
}

/// `reading`: numer linii danych, przy której trwa praca (0 = poza danymi).
#[inline(never)]
fn load(w: &mut WriteView, env: Env, c: &Copy, reading: &mut u64) -> Result<u64> {
    let CopyWhat::Table { name, columns } = &c.what else { return Err(sql_err("XX000", "COPY FROM without a table")) };
    let o = &c.options;
    let t = match env.relation(w, name)? {
        Relation::Table(t) => t,
        Relation::View(v) => {
            let e = sql_err_at("42809", format!("cannot copy to view \"{}\"", v.name), name.pos());
            return Err(e.with_hint("Copy into the underlying table, or use INSERT."));
        }
    };
    let targets = table_columns(&t, columns.as_deref())?;
    let names: Vec<&str> = targets.iter().map(|&c| t.columns[c].name.as_str()).collect();
    let not_null = forced(o.force_not_null.as_ref(), "FORCE_NOT_NULL", &names, Some(&t))?;
    let null = forced(o.force_null.as_ref(), "FORCE_NULL", &names, Some(&t))?;
    let session = Session::new(w, &env.shared.objects, env.private, true).with_search_path(env.search_path());
    let b = env.binder(&session);
    let target = Target::new(Relation::Table(t.clone()), &b, view::Op::Insert)?;
    target.may_insert(&targets)?;
    if target.rules().is_some() {
        return Err(sql_err("0A000", "COPY FROM not supported with row-level security").with_hint("Use INSERT statements instead."));
    }
    let has_default = |c: usize| {
        let col = &t.columns[c];
        col.sequence.is_some() || col.default.is_some() || matches!(col.ty, DataType::Domain(_))
    };
    let mut list = Vec::with_capacity(targets.len());
    for (i, &c) in targets.iter().enumerate() {
        let ty = t.columns[c].ty;
        list.push(Column {
            at: c,
            ty: ty.storage_type(),
            domain: ty.has_domain().then(|| Domain::new(&b, ty)).transpose()?,
            default: (o.default.is_some() && has_default(c)).then(|| default_expr(&b, &t, c)).transpose()?,
            not_null: not_null[i],
            null: null[i],
        });
    }
    let omitted: Vec<(usize, Bound)> = (0..t.columns.len()).filter(|c| !targets.contains(c)).map(|c| Ok((c, default_expr(&b, &t, c)?))).collect::<Result<_>>()?;
    let tables = scope(&t.name, target.shape());
    let filter = c.filter.as_ref().map(|f| Binder { tables: &tables, ..env.binder(&session) }.boolean(f, "WHERE")).transpose()?;
    if let Some(f) = &filter {
        let mut read = Vec::new();
        f.columns(&mut read);
        if read.iter().any(|&c| t.columns[c].generated) {
            return Err(sql_err("42P10", "generated columns are not supported in COPY FROM WHERE conditions"));
        }
    }
    let used = session.into_used();

    let piece = PIECE.get();
    if piece.more && !can_split(&t, o) {
        PIECE.set(Piece { refused: true, ..piece });
        return Ok(0);
    }
    let mut lines = Lines {
        src: input(env, c)?,
        eol: Eol::Unknown,
        csv: o.format == CopyFormat::Csv,
        quote: o.quote,
        escape: (o.escape != o.quote).then_some(o.escape),
        line: Vec::new(),
        number: piece.before,
        done: false,
    };
    let mut writer = Writer::new(w, env, &t, &omitted)?;
    let mut fields = Vec::with_capacity(list.len());
    let mut count = 0;
    let mut skipped = 0;
    match o.header {
        CopyHeader::Lines(n) => {
            for _ in 0..n {
                if !lines.next()? {
                    break;
                }
            }
        }
        CopyHeader::Match => {
            if lines.next()? {
                check_header(&lines.line, o, &names, &mut fields).map_err(|e| e.add_context(At { table: &t.name, line: lines.number }.line(&lines.line)))?;
            }
        }
    }
    let calls_filter = filter.as_ref().is_some_and(routine::is_used);
    let calls_marker = list.iter().filter_map(|c| c.default.as_ref()).any(routine::is_used);
    loop {
        interrupt::check()?;
        let more = lines.next();
        *reading = lines.number;
        let at = At { table: &t.name, line: lines.number };
        if !more.map_err(|e| e.add_context(at.line(&lines.line)))? {
            break;
        }
        let here = |e: Error| e.add_context(at.line(&lines.line));
        let line = utf8(&lines.line).map_err(here)?;
        split(line, o, &mut fields).map_err(here)?;
        if fields.len() > list.len() {
            return Err(here(bad("extra data after last expected column")));
        }
        let mut row = vec![Value::Null; t.columns.len()];
        let (mut wrong, mut replaced) = (false, false);
        for (i, col) in list.iter().enumerate() {
            let Some((field, quoted)) = fields.get_mut(i) else {
                return Err(here(bad(format!("missing data for column \"{}\"", names[i]))));
            };
            let text = match std::mem::replace(field, Field::Null) {
                Field::Null if col.not_null => Some(o.null.clone()),
                Field::Text(s) if col.null && *quoted && s == o.null => None,
                Field::Null => None,
                Field::Default => {
                    let Some(d) = &col.default else {
                        let e = bad("unexpected default marker in COPY data").with_detail(format!("Column \"{}\" has no default value.", names[i]));
                        return Err(here(e));
                    };
                    let cx = calls_marker.then(|| env.cx(Source::Borrowed(w)));
                    row[col.at] = eval(d, &[], cx.as_ref().map(|c| c as _)).map_err(here)?.into_owned();
                    continue;
                }
                Field::Text(s) => Some(s),
            };
            let text = match text {
                // domena może nie przyjmować NULL-a
                None if col.domain.is_none() => continue,
                Some(s) if col.ty == DataType::Text && col.domain.is_none() => {
                    row[col.at] = Value::Text(s);
                    continue;
                }
                text => text,
            };
            let value = text.as_ref().map_or(Ok(Value::Null), |s| cast(Value::Text(s.clone()), col.ty, false)).and_then(|v| match &col.domain {
                Some(d) => d.finish(v, Some(&env.cx_read_only(Source::Borrowed(w)))),
                None => Ok(v),
            });
            match value {
                Ok(v) => row[col.at] = v,
                Err(e) if o.on_error == CopyOnError::Stop || !sqljson::is_soft(&e) => return Err(e.add_context(at.column(names[i], text.as_deref()))),
                Err(_) => {
                    let ignore = o.on_error == CopyOnError::Ignore;
                    if o.verbosity > 0 {
                        let what = if ignore { "skipping row" } else { "setting to null" };
                        let shown = text.as_ref().map_or("null input".into(), |s| format!("\"{}\"", shorten(s)));
                        notice(format!("{what} due to data type incompatibility at line {} for column \"{}\": {shown}", at.line, names[i]));
                    }
                    if ignore {
                        wrong = true;
                        break;
                    }
                    replaced = true;
                }
            }
        }
        if wrong {
            skipped += 1;
            if o.reject_limit.is_some_and(|l| skipped > l) {
                let l = o.reject_limit.unwrap_or(0);
                return Err(here(sql_err("22P02", format!("skipped more than REJECT_LIMIT ({l}) rows due to data type incompatibility"))));
            }
            continue;
        }
        skipped += u64::from(replaced);
        writer.defaults(w, env, &mut row).map_err(here)?;
        if let Some(f) = &filter {
            let cx = calls_filter.then(|| env.cx(Source::Borrowed(w)));
            if eval_bool(f, &row, cx.as_ref().map(|c| c as _)).map_err(here)? != Some(true) {
                continue;
            }
        }
        count += u64::from(writer.write(w, env, row).map_err(here)?);
    }
    if skipped > 0 && o.verbosity >= 0 {
        let rows = if skipped == 1 { "row was" } else { "rows were" };
        notice(match o.on_error {
            CopyOnError::SetNull => format!("invalid values in {skipped} {rows} replaced with null due to data type incompatibility"),
            _ => format!("{skipped} {rows} skipped due to data type incompatibility"),
        });
    }
    *reading = 0;
    writer.finish(w, env)?;
    used.iter().try_for_each(|s| catalog::save_sequence(w, s))?;
    Ok(count)
}

fn notice(message: String) {
    emit_notice(Notice { code: "00000", message, detail: None, hint: None });
}

fn check_header(line: &[u8], o: &CopyOptions, names: &[&str], fields: &mut Vec<(Field, bool)>) -> Result<()> {
    split(utf8(line)?, o, fields)?;
    if fields.len() != names.len() {
        return Err(bad(format!("wrong number of fields in header line: got {}, expected {}", fields.len(), names.len())));
    }
    for (i, ((f, _), name)) in fields.iter().zip(names).enumerate() {
        match f {
            Field::Text(s) if s == name => {}
            Field::Text(s) => return Err(bad(format!("column name mismatch in header line field {}: got \"{s}\", expected \"{name}\"", i + 1))),
            _ => return Err(bad(format!("column name mismatch in header line field {}: got null value (\"{}\"), expected \"{name}\"", i + 1, o.null))),
        }
    }
    Ok(())
}

/// Zapis kolejnych wierszy jednej instrukcji: to, co [`insert`] robi z wierszem po policzeniu jego wartości.
struct Writer<'t> {
    t: &'t Arc<Table>,
    omitted: &'t [(usize, Bound)],
    calls_default: bool,
    checks: Checks,
    generated: Generated,
    before: Option<RowRunner>,
    after: bool,
    next_id: u64,
    encoded: Vec<u8>,
    /// Wiersze dla kluczy obcych i wyzwalaczy `AFTER`; puste, gdy tabela ich nie ma.
    written: Vec<Vec<Value>>,
}

impl<'t> Writer<'t> {
    fn new(w: &mut WriteView, env: Env, t: &'t Arc<Table>, omitted: &'t [(usize, Bound)]) -> Result<Writer<'t>> {
        let checks = bind_checks(w, t, env)?;
        let generated = bind_generated(w, t, env)?;
        trigger::fire_before_statement(w, env, t, Event::Insert, &[])?;
        Ok(Writer {
            t,
            omitted,
            calls_default: omitted.iter().any(|o| routine::is_used(&o.1)),
            checks,
            generated,
            before: RowRunner::prepare(w, env, t, TriggerTiming::Before, Event::Insert, &[])?,
            after: trigger::has_after_row(t, Event::Insert, &[]),
            next_id: if t.primary_key.is_empty() { next_row_id(&mut BTree::new(&mut *w, t.tree()))? } else { 0 },
            encoded: Vec::new(),
            written: Vec::new(),
        })
    }

    /// Wartości domyślne kolumn, których nie ma w danych.
    fn defaults(&self, w: &mut WriteView, env: Env, row: &mut [Value]) -> Result<()> {
        let cx = self.calls_default.then(|| env.cx(Source::Borrowed(w)));
        for (c, e) in self.omitted {
            row[*c] = eval(e, &[], cx.as_ref().map(|c| c as _))?.into_owned();
        }
        Ok(())
    }

    /// `false` = wiersz pominął wyzwalacz.
    fn write(&mut self, w: &mut WriteView, env: Env, mut row: Vec<Value>) -> Result<bool> {
        let t = self.t;
        if let Some(b) = &self.before {
            let Some(new) = b.fire(w, env, t, None, Some(row))? else { return Ok(false) };
            row = new;
        }
        self.generated.fill(w, env, &mut row, None)?;
        check_row(w, env, t, &self.checks, &row)?;
        let key = if t.primary_key.is_empty() {
            // wyzwalacz albo funkcja mogły same wstawić wiersz do tej tabeli
            if self.before.is_some() || self.calls_default || self.checks.calls || self.generated.calls {
                self.next_id = next_row_id(&mut BTree::new(&mut *w, t.tree()))?.max(self.next_id);
            }
            self.next_id += 1;
            (self.next_id - 1).to_be_bytes().to_vec()
        } else {
            checked_key(t, &row)?
        };
        self.encoded.clear();
        encode_row_into(&mut self.encoded, t, &row);
        if !BTree::new(&mut *w, t.tree()).insert_new(&key, &self.encoded)? {
            return Err(duplicate(t, &t.pk_name, &t.primary_key, &row));
        }
        t.indexes.iter().try_for_each(|ix| add_index_entry(w, env, t, ix, &key, &row))?;
        env.touch(t, &key);
        if self.after || t.checks_writes() {
            self.written.push(row);
        }
        Ok(true)
    }

    fn finish(self, w: &mut WriteView, env: Env) -> Result<()> {
        let t = self.t;
        let mut effects = Effects::default();
        if t.checks_writes() && !self.written.is_empty() {
            effects.written(t, self.written.iter().map(|new| (None, new.as_slice())));
        }
        if self.after {
            let none = Arc::default();
            self.written.into_iter().for_each(|new| effects.push_after_row(t.clone(), Event::Insert, &none, None, Some(new)));
        }
        effects.end_statement(t, Event::Insert, &[]);
        if effects.is_empty() { Ok(()) } else { env.settle(w, effects) }
    }
}

// ---------------------------------------------------------------- COPY TO

/// Kolumny wyniku `COPY ... TO STDOUT`.
pub(super) fn columns() -> Vec<ColumnInfo> {
    [("data", DataType::Bytea), ("rows", DataType::BigInt)].map(|(name, data_type)| ColumnInfo { name: name.into(), data_type }).into()
}

/// Zamienia wiersze na tekst.
pub(super) struct Output {
    o: CopyOptions,
    quoted: Vec<bool>,
    /// JSON: pola obiektu.
    shape: Option<Arc<Shape>>,
    /// Linia z nazwami kolumn, jeszcze niezapisana.
    header: Option<Vec<String>>,
    rows: u64,
    ended: bool,
}

impl Output {
    fn new(o: &CopyOptions, columns: &[ColumnInfo]) -> Result<Output> {
        let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
        let shape = (o.format == CopyFormat::Json).then(|| Shape::of(&columns.iter().map(|c| (c.name.clone(), c.data_type)).collect::<Vec<_>>()));
        Ok(Output {
            quoted: forced(o.force_quote.as_ref(), "FORCE_QUOTE", &names, None)?,
            shape,
            header: matches!(o.header, CopyHeader::Lines(1..)).then(|| names.iter().map(|n| n.to_string()).collect()),
            o: o.clone(),
            rows: 0,
            ended: false,
        })
    }

    fn start(&mut self, out: &mut Vec<u8>) {
        if self.o.force_array && self.rows == 0 {
            out.extend_from_slice(b"[\n");
        }
        if let Some(names) = self.header.take() {
            for (i, n) in names.iter().enumerate() {
                self.value(i, names.len(), n, false, out);
            }
            out.push(b'\n');
        }
    }

    fn row(&mut self, row: Vec<Value>, out: &mut Vec<u8>) -> Result<()> {
        if let Some(shape) = &self.shape {
            if self.o.force_array {
                out.push(if self.rows == 0 { b' ' } else { b',' });
            }
            let mut text = String::new();
            crate::sql::json::write_value(&record::from_row(shape, row)?, &mut text)?;
            out.extend_from_slice(text.as_bytes());
        } else {
            for (i, v) in row.iter().enumerate() {
                if v.is_null() {
                    if i > 0 {
                        out.push(self.o.delimiter);
                    }
                    out.extend_from_slice(self.o.null.as_bytes());
                } else {
                    self.value(i, row.len(), &element_text(v), self.quoted[i], out);
                }
            }
        }
        out.push(b'\n');
        self.rows += 1;
        Ok(())
    }

    /// Wartość kolumny `i` z separatorem przed nią.
    fn value(&self, i: usize, width: usize, s: &str, force: bool, out: &mut Vec<u8>) {
        let o = &self.o;
        if i > 0 {
            out.push(o.delimiter);
        }
        let b = s.as_bytes();
        if o.format == CopyFormat::Csv {
            let special = |c: &u8| *c == o.delimiter || *c == o.quote || matches!(c, b'\n' | b'\r');
            if !force && s != o.null && !(width == 1 && s == "\\.") && !b.iter().any(special) {
                return out.extend_from_slice(b);
            }
            out.push(o.quote);
            for &c in b {
                if c == o.quote || c == o.escape {
                    out.push(o.escape);
                }
                out.push(c);
            }
            return out.push(o.quote);
        }
        let mut from = 0;
        for (i, &c) in b.iter().enumerate() {
            let escaped = match c {
                8 => b'b',
                12 => b'f',
                b'\n' => b'n',
                b'\r' => b'r',
                b'\t' => b't',
                11 => b'v',
                b'\\' => b'\\',
                c if c == o.delimiter => c,
                _ => continue,
            };
            out.extend_from_slice(&b[from..i]);
            out.extend_from_slice(&[b'\\', escaped]);
            from = i + 1;
        }
        out.extend_from_slice(&b[from..]);
    }

    /// Następny kawałek danych z wierszy, które daje `next`: bajty i liczba wierszy. `None` = koniec.
    pub fn chunk(&mut self, mut next: impl FnMut() -> Result<Option<Vec<Value>>>) -> Result<Option<Vec<Value>>> {
        if self.ended {
            return Ok(None);
        }
        let mut out = Vec::new();
        let before = self.rows;
        self.start(&mut out);
        while out.len() < CHUNK {
            interrupt::check()?;
            match next()? {
                Some(row) => self.row(row, &mut out)?,
                None => {
                    self.ended = true;
                    if self.o.force_array {
                        out.extend_from_slice(b"]\n");
                    }
                    break;
                }
            }
        }
        Ok((!out.is_empty()).then(|| vec![Value::Bytea(out), Value::BigInt((self.rows - before) as i64)]))
    }
}

/// Zapytanie, którego wiersze zapisuje `COPY ... TO`.
fn source<P: PageRead>(p: &mut P, env: Env, c: &Copy) -> Result<Statement> {
    let (name, columns) = match &c.what {
        CopyWhat::Query(q) => return Ok((**q).clone()),
        CopyWhat::Table { name, columns } => (name, columns),
    };
    let t = match env.shared.objects.resolve_table(p, env.private, env.search_path(), name)? {
        Some(t) => t,
        None => match env.relation(p, name)? {
            Relation::Table(t) => t,
            Relation::View(v) => {
                let e = sql_err_at("42809", format!("cannot copy from view \"{}\"", v.name), name.pos());
                return Err(e.with_hint("Try the COPY (SELECT ...) TO variant."));
            }
        },
    };
    let list = table_columns(&t, columns.as_deref())?;
    let plain: Vec<&str> = list.iter().map(|&c| t.columns[c].name.as_str()).collect();
    forced(c.options.force_quote.as_ref(), "FORCE_QUOTE", &plain, Some(&t))?;
    let names: Vec<String> = list.iter().map(|&c| parser::quote_ident(&t.columns[c].name)).collect();
    let sql = format!("SELECT {} FROM {}.{}", names.join(", "), parser::quote_ident(&t.schema), parser::quote_ident(&t.name));
    Ok(parser::parse(&sql)?.stmt)
}

/// Kolumny zapytania z `COPY ... TO` (dla opisu instrukcji; przy okazji nadaje typy parametrom).
pub(super) fn describe_source<P: PageRead>(p: &mut P, env: Env, c: &Copy) -> Result<()> {
    let q = source(p, env, c)?;
    super::describe::statement(p, env, &q).map(|_| ())
}

fn no_result() -> Error {
    sql_err("0A000", "COPY query must have a RETURNING clause")
}

/// `COPY ... TO` na snapshocie: kawałki danych albo, przy zapisie do pliku, jeden wiersz z liczbą wierszy.
#[inline(never)]
pub(crate) fn copy_to<'a>(mut from: Source<'a>, shared: &'a Shared, env: Env, p: &Parsed, c: &Copy) -> Result<Rows<'a>> {
    let q = source(&mut from, env, c)?;
    let Statement::Select(s) = &q else { return Err(sql_err("25006", "cannot change data in a read-only transaction")) };
    let mut rows = select(from, shared, env, p, s, false)?.0;
    let output = Output::new(&c.options, &rows.columns)?;
    rows.state = match std::mem::replace(&mut rows.state, State::Done) {
        State::Running(r) => State::Copy(r, Box::new(output)),
        s => s,
    };
    rows.columns = columns().into();
    match &c.file {
        None => Ok(rows),
        Some(f) => save(rows, env, f).map(|n| Rows::ready([ColumnInfo { name: "rows".into(), data_type: DataType::BigInt }].into(), vec![vec![Value::BigInt(n as i64)]])),
    }
}

/// `COPY ... TO` w transakcji piszącej: wiersze są już policzone.
#[inline(never)]
pub(super) fn copy_to_ready(w: &mut WriteView, env: Env, p: &Parsed, c: &Copy) -> Result<Outcome> {
    let q = source(w, env, c)?;
    let rows = execute_stmt(w, env, p, &q)?.rows.ok_or_else(no_result)?;
    let mut output = Output::new(&c.options, &rows.columns)?;
    let mut rows = rows.map(|r| r.map(Row::into_values));
    let mut chunks = Vec::new();
    while let Some(chunk) = output.chunk(|| rows.next().transpose())? {
        chunks.push(chunk);
    }
    let ready = Rows::ready(columns().into(), chunks);
    match &c.file {
        None => Ok(Outcome { rows: Some(ready), ..Outcome::default() }),
        Some(f) => Ok(Outcome { count: save(ready, env, f)?, ..Outcome::default() }),
    }
}

fn save(rows: Rows, env: Env, file: &Expr) -> Result<u64> {
    let path = target_path(env.params, env.settings.directory.as_deref(), file)?;
    let mut f = create(env, &path)?;
    let failed = |e: io::Error| file_error(&path, "write to", &e);
    let mut count = 0;
    for r in rows {
        let r = r?;
        f.write_all(r[0].as_bytes().unwrap_or_default()).map_err(failed)?;
        count += r[1].as_i64().unwrap_or(0) as u64;
    }
    Ok(count)
}
