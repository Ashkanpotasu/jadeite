//! Parser SQL pisany ręcznie (recursive descent). Instrukcje czyta metoda na każdą regułę
//! gramatyki, a wyrażenia – algorytm Pratta: każdy operator ma priorytet („siłę wiązania”),
//! więc `1 + 2 * 3` samo układa się w `1 + (2 * 3)`.
//!
//! Składnia, którą PostgreSQL zna, a my jeszcze nie, daje błąd `0A000` (feature not
//! supported), a nie ciche pominięcie.

use std::collections::HashSet;
use std::ops::Range;
use crate::sync::{Arc, RwLock};

use super::oid::RegKind;
use super::ast::*;
use super::catalog::Table;
use super::codec::Columns;
use super::exec::ColumnInfo;
use super::expr::Bound;
use super::gist;
use super::named;
use super::lexer::{Tok, Token, tokenize};
use super::plan::SelectPlan;
use super::range::RangeKind;
use super::interval::IntervalFields;
use super::types::{DataType, Value};
use super::zone::SessionZone;
use super::SavepointCommand;
use crate::error::{Error, Result, sql_err, sql_err_at};

/// Największe zagnieżdżenie wyrażenia. Chroni stos: głębokie wyrażenie to głęboka rekurencja.
/// Długie `a AND b AND c ...` i `a OR b OR ...` są płaskie, więc się nie liczą.
/// 100 poziomów mieści się w 512 KiB stosu (domyślny wątek w Javie ma 1 MiB).
const MAX_NESTING: usize = 100;
/// Podzapytanie zużywa tyle stosu, co kilka poziomów zwykłego wyrażenia.
const SUBQUERY_HEIGHT: usize = 8;

/// Słowa zastrzeżone PostgreSQL: bez cudzysłowów nie mogą być nazwą tabeli ani kolumny.
const RESERVED: &[&str] = &[
    "all", "analyse", "analyze", "and", "any", "array", "as", "asc", "asymmetric", "authorization", "binary", "both",
    "case", "cast", "check", "collate", "collation", "column", "concurrently", "constraint", "create", "cross",
    "current_catalog", "current_date", "current_role", "current_schema", "current_time", "current_timestamp",
    "current_user", "default", "deferrable", "desc", "distinct", "do", "else", "end", "except", "false", "fetch",
    "for", "foreign", "freeze", "from", "full", "grant", "group", "having", "ilike", "in", "initially", "inner",
    "intersect", "into", "is", "isnull", "join", "lateral", "leading", "left", "like", "limit", "localtime",
    "localtimestamp", "natural", "not", "notnull", "null", "offset", "on", "only", "or", "order", "outer",
    "overlaps", "placing", "primary", "references", "returning", "right", "select", "session_user", "similar",
    "some", "symmetric", "system_user", "table", "tablesample", "then", "to", "trailing", "true", "union", "unique",
    "user", "using", "variadic", "verbose", "when", "where", "window", "with",
];

/// Słowa kluczowe, które mogą być nazwą kolumny, ale PostgreSQL i tak bierze je w cudzysłów (`quote_ident`, `format('%I')`).
const QUOTED_WORDS: &[&str] = &[
    "between", "bigint", "bit", "boolean", "char", "character", "coalesce", "dec", "decimal", "exists", "extract", "float", "greatest",
    "grouping", "inout", "int", "integer", "interval", "json", "json_array", "json_arrayagg", "json_exists", "json_object",
    "json_objectagg", "json_query", "json_scalar", "json_serialize", "json_table", "json_value", "least", "merge_action", "national",
    "nchar", "none", "normalize", "nullif", "numeric", "out", "overlay", "position", "precision", "real", "row", "setof", "smallint",
    "substring", "time", "timestamp", "treat", "trim", "values", "varchar", "xmlattributes", "xmlconcat", "xmlelement", "xmlexists",
    "xmlforest", "xmlnamespaces", "xmlparse", "xmlpi", "xmlroot", "xmlserialize", "xmltable",
];

/// Słowa, które nie mogą być aliasem bez `AS`, choć nie są zastrzeżone.
const NOT_BARE_ALIAS: &[&str] = &[
    "between", "day", "filter", "hour", "minute", "month", "over", "precision", "second", "set", "varying",
    "within", "without", "year",
];

/// Typy PostgreSQL, których jeszcze nie ma.
const FUTURE_TYPES: &[&str] = &[
    "nchar", "national",
];

/// Zastrzeżone, ale wolno nimi nazwać funkcję albo typ.
const FUNCTION_WORDS: &[&str] = &[
    "authorization", "binary", "collation", "concurrently", "cross", "current_schema", "freeze", "full", "ilike", "inner", "is", "isnull", "join", "left",
    "like", "natural", "notnull", "outer", "overlaps", "right", "similar", "tablesample", "verbose",
];

/// Słowa kluczowe z rodzajem jak w `pg_get_keywords` (`R`, `T`, `C`, `U`); zwykłych słów nie zbieramy, więc `U` to tylko część listy.
pub fn keywords() -> Vec<(&'static str, char)> {
    let mut out: Vec<_> = RESERVED.iter().map(|w| (*w, if FUNCTION_WORDS.contains(w) { 'T' } else { 'R' })).collect();
    out.extend(QUOTED_WORDS.iter().map(|w| (*w, 'C')));
    out.extend(NOT_BARE_ALIAS.iter().filter(|w| !QUOTED_WORDS.contains(w)).map(|w| (*w, 'U')));
    out.sort_unstable();
    out
}

/// Dlaczego klauzula nic nie robi – druga część ostrzeżenia ([`Parser::ignore`]).
const ONE_FILE: &str = "the whole database is one file";
const OWN_STORAGE: &str = "Jadeite chooses how data is stored itself";
const OWN_ESTIMATES: &str = "the planner reads estimates straight from the data";
const ALWAYS_LOGGED: &str = "every table survives a crash";

/// Parametry `WITH (...)` tabel i indeksów PostgreSQL (`autovacuum_` = wszystkie z tym przedrostkiem).
const TABLE_PARAMETERS: &[&str] = &[
    "autovacuum_", "fillfactor", "log_autovacuum_min_duration", "log_autoanalyze_min_duration", "parallel_workers", "toast_tuple_target",
    "user_catalog_table", "vacuum_index_cleanup", "vacuum_max_eager_freeze_failure_rate", "vacuum_truncate",
];
const INDEX_PARAMETERS: &[&str] = &["autosummarize", "buffering", "deduplicate_items", "fastupdate", "fillfactor", "gin_pending_list_limit", "pages_per_range"];

/// Początki instrukcji, które PostgreSQL zna, a my nie (jeszcze).
const FUTURE_STATEMENTS: &[&str] = &[
    "begin", "checkpoint", "cluster", "commit", "end", "release", "rollback", "savepoint", "start",
];

pub struct Parsed {
    pub stmt: Statement,
    /// Liczba parametrów (największe `$n`).
    pub params: usize,
    /// Używa `nextval`/`setval`, więc nawet SELECT musi działać w transakcji piszącej.
    pub sequences: bool,
    /// Woła `pg_notify`.
    pub notifies: bool,
    /// Pierwsza klauzula `FOR UPDATE`/`FOR SHARE`... w instrukcji (gdziekolwiek, także w podzapytaniu)
    /// i czy któraś ma `NOWAIT`. Taki SELECT też potrzebuje pisarza.
    pub lock: Option<(LockStrength, bool)>,
    /// Plan zależy tylko od schematu i typów parametrów, więc może służyć wielu wykonaniom.
    pub reusable: bool,
    /// Czy to `SELECT [NOT] EXISTS (SELECT ...)` bez podzapytań w środku i słów z `NOT_REUSABLE` (21i, cache w PL/pgSQL).
    pub reusable_exists: bool,
    /// Wykonanie może czytać `'now'`, `'today'`... ([`words`](super::datetime::words)), więc musi znać początek transakcji.
    pub clock: bool,
    pub plan: RwLock<Option<Arc<SharedPlan>>>,
    /// To samo dla prostego UPDATE i DELETE (jedna instrukcja ma najwyżej jeden z tych planów).
    pub change: RwLock<Option<Arc<SharedChange>>>,
    /// Wymienione wprost schematy tymczasowe (`pg_temp_3.t`) i ich miejsca w tekście ([`super::temp::check_foreign`]).
    pub temps: Vec<(String, usize)>,
    /// Klauzule przyjęte bez skutku (`OWNER TO`, `fillfactor`): ostrzeżenia zgłaszane przy wykonaniu.
    pub ignored: Vec<String>,
}

/// Warunki, w których zapamiętany plan jest ważny: jedna wersja schematu, strefa, ścieżka schematów i typy parametrów.
pub struct PlanKey {
    pub schema_version: u64,
    /// Strefa sesji: literały są już zamienione na chwile.
    pub zone: Option<Arc<SessionZone>>,
    /// Ścieżka wyszukiwania schematów (`search_path`).
    pub search_path: Arc<[String]>,
    /// Bieżąca rola: uprawnienia są sprawdzane przy budowie planu.
    pub role: u32,
    pub rows_off: bool,
    /// `None` = NULL.
    pub types: Vec<Option<DataType>>,
}

impl PlanKey {
    pub fn new(schema_version: u64, zone: &Option<Arc<SessionZone>>, search_path: &Arc<[String]>, params: &[Value]) -> PlanKey {
        let super::roles::Identity { current: role, rows_off, .. } = super::roles::acting();
        PlanKey { schema_version, zone: zone.clone(), search_path: search_path.clone(), role, rows_off, types: params.iter().map(Value::data_type).collect() }
    }

    pub fn fits(&self, schema_version: u64, zone: &Option<Arc<SessionZone>>, search_path: &[String], params: &[Value]) -> bool {
        let who = super::roles::acting();
        self.schema_version == schema_version
            && (self.role, self.rows_off) == (who.current, who.rows_off)
            && self.zone == *zone
            && (std::ptr::eq(&*self.search_path, search_path) || *self.search_path == *search_path)
            && self.types.iter().copied().eq(params.iter().map(Value::data_type))
    }
}

pub struct SharedPlan {
    pub key: PlanKey,
    pub plan: Arc<SelectPlan>,
    pub columns: Arc<[ColumnInfo]>,
    /// Plan woła funkcję użytkownika, więc `now()` transakcji trzeba ustalić przed wykonaniem (może być `true` na wyrost).
    pub clock: bool,
}

/// Związany prosty `INSERT`, `UPDATE` albo `DELETE` na jednej tabeli.
pub struct SharedChange {
    pub key: PlanKey,
    pub kind: ChangeKind,
    /// Plan woła funkcję użytkownika, więc `now()` transakcji trzeba ustalić przed wykonaniem (może być `true` na wyrost).
    pub clock: bool,
}

pub enum ChangeKind {
    Modify {
        table: Arc<Table>,
        generated: super::exec::Generated,
        filter: Option<Bound>,
        /// UPDATE: zmieniane kolumny i ich nowe wartości; DELETE: `None`.
        set: Option<(Vec<usize>, Vec<Bound>)>,
        /// Czy po zmianie wiersza potrzebne są jeszcze jego stare wartości (indeksy, klucze obce).
        keeps_old: bool,
        /// UPDATE, który może podmienić kolumny w zapisanym wierszu bez rozpakowywania reszty: kolumny czytane przez WHERE i SET.
        patch: Option<Columns>,
        /// Wartości równości dla każdej kolumny klucza głównego (w kolejności `table.primary_key`), dla szybkiego punktu w `patch_rows`.
        pk_eq: Option<Vec<Bound>>,
        /// Brak funkcji użytkownika i podzapytań – można liczyć przez lekkie `ParamsOnly` bez tworzenia `Cx`.
        pure: bool,
    },
    Insert(super::exec::InsertPlan),
}

/// Plan z podzapytaniem lub WITH przechowuje jego wynik, `now()` jest w planie stałą, a tabele systemowe
/// są w nim gotowymi wierszami – takich planów nie wolno użyć drugi raz.
const NOT_REUSABLE: &[&str] = &[
    "now", "transaction_timestamp", "statement_timestamp", "current_timestamp", "localtimestamp", "localtime", "current_time", "current_date", "nextval", "setval", "currval", "lastval", "tablesample", "pg_create_restore_point", "information_schema", "with",
];

pub fn parse(sql: &str) -> Result<Parsed> {
    parse_within(sql, 0)
}

/// Parsuje zero albo więcej instrukcji rozdzielonych średnikiem (treść funkcji SQL).
pub fn parse_many(sql: &str) -> Result<Vec<Parsed>> {
    let mut p = Parser::new(sql)?;
    let mut out = Vec::new();
    loop {
        while p.eat_op(";") {}
        if p.peek() == &Tok::Eof {
            break;
        }
        let params_before = p.params;
        let seq_before = p.sequences;
        let lock_before = p.lock;
        let stmt = p.statement()?;
        let ignored = std::mem::take(&mut p.ignored);
        let params = p.params;
        let sequences = p.sequences;
        let lock = p.lock;
        p.params = params_before;
        p.sequences = seq_before;
        p.lock = lock_before;
        let end = p.eat_op(";");
        out.push(Parsed {
            stmt,
            params,
            sequences,
            notifies: p.notifies,
            lock,
            reusable: false,
            reusable_exists: false,
            clock: true,
            plan: RwLock::default(),
            change: RwLock::default(),
            temps: Vec::new(),
            ignored,
        });
        if !end {
            while p.eat_op(";") {}
            if p.peek() != &Tok::Eof {
                return Err(p.unexpected());
            }
            break;
        }
    }
    Ok(out)
}

/// Zbiera nazwy funkcji wywoływanych w wyrażeniu (np. do wykrywania `STABLE` w indeksie).
pub fn expr_calls(e: &Expr, calls: &mut Vec<String>) {
    let mut tables = Vec::new();
    collect_calls_expr(e, calls, &mut tables);
}

fn collect_calls_expr(e: &Expr, calls: &mut Vec<String>, tables: &mut Vec<String>) {
    fn push_unique(list: &mut Vec<String>, name: &str) {
        if !list.iter().any(|x| x == name) {
            list.push(name.to_string());
        }
    }
    match e {
        Expr::String(_) | Expr::Number(_) | Expr::Boolean(_) | Expr::Null | Expr::Param(_) | Expr::Column { .. } | Expr::WholeRow { .. } | Expr::RowKeys | Expr::CurrentOf(_) => {}
        Expr::And(l) | Expr::Or(l) | Expr::Array(l, _) | Expr::Row(l, _) => l.iter().for_each(|x| collect_calls_expr(x, calls, tables)),
        Expr::Json(j) => j.exprs().for_each(|x| collect_calls_expr(x, calls, tables)),
        Expr::Not(x)
        | Expr::Neg(x, _)
        | Expr::Plus(x, _)
        | Expr::IsNull { expr: x, .. }
        | Expr::IsBool { expr: x, .. }
        | Expr::IsUnknown { expr: x, .. }
        | Expr::Cast { expr: x, .. }
        | Expr::Collate { expr: x, .. }
        | Expr::Field { expr: x, .. }
        | Expr::FieldAt { expr: x, .. }
        | Expr::Expand(x)
        | Expr::Named(_, x) => collect_calls_expr(x, calls, tables),
        Expr::Operator { name, left, right, .. } => {
            push_unique(calls, &name.name.text);
            left.iter().chain([right]).for_each(|x| collect_calls_expr(x, calls, tables));
        }
        Expr::Binary { left, right, .. } | Expr::Distinct { left, right, .. } => {
            match e {
                Expr::Binary { op, .. } => push_unique(calls, op.symbol()),
                _ => push_unique(calls, "="),
            }
            collect_calls_expr(left, calls, tables);
            collect_calls_expr(right, calls, tables);
        }
        Expr::SimilarTo { expr, pattern, escape, .. } | Expr::Like { expr, pattern, escape, .. } => {
            collect_calls_expr(expr, calls, tables);
            collect_calls_expr(pattern, calls, tables);
            if let Some(esc) = escape {
                collect_calls_expr(esc, calls, tables);
            }
        }
        Expr::In { expr, list, .. } => {
            collect_calls_expr(expr, calls, tables);
            list.iter().for_each(|x| collect_calls_expr(x, calls, tables));
        }
        Expr::Between { expr, low, high, .. } => {
            collect_calls_expr(expr, calls, tables);
            collect_calls_expr(low, calls, tables);
            collect_calls_expr(high, calls, tables);
        }
        Expr::Subscript { expr, subs, .. } => {
            collect_calls_expr(expr, calls, tables);
            for s in subs {
                match s {
                    Subscript::Index(x) => collect_calls_expr(x, calls, tables),
                    Subscript::Slice(l, u) => {
                        if let Some(x) = l {
                            collect_calls_expr(x, calls, tables);
                        }
                        if let Some(x) = u {
                            collect_calls_expr(x, calls, tables);
                        }
                    }
                    Subscript::Field(_) => {}
                }
            }
        }
        Expr::Case { operand, whens, otherwise, .. } => {
            if let Some(x) = operand {
                collect_calls_expr(x, calls, tables);
            }
            for (w, t) in whens {
                collect_calls_expr(w, calls, tables);
                collect_calls_expr(t, calls, tables);
            }
            if let Some(x) = otherwise {
                collect_calls_expr(x, calls, tables);
            }
        }
        Expr::Scalar(s, _) | Expr::ArraySelect(s, _) | Expr::Exists(s) => {
            collect_calls(&Statement::Select(s.clone()), calls, tables);
        }
        Expr::SetColumn { select, .. } => {
            if let Some(s) = select {
                collect_calls(&Statement::Select(s.clone()), calls, tables);
            }
        }
        Expr::Quantified { expr, select, .. } => {
            collect_calls_expr(expr, calls, tables);
            collect_calls(&Statement::Select(select.clone()), calls, tables);
        }
        Expr::QuantifiedArray { expr, array, .. } => {
            collect_calls_expr(expr, calls, tables);
            collect_calls_expr(array, calls, tables);
        }
        Expr::Window { call, over, .. } => {
            collect_calls_expr(call, calls, tables);
            over.partition.iter().for_each(|x| collect_calls_expr(x, calls, tables));
            over.order.iter().for_each(|o| collect_calls_expr(&o.expr, calls, tables));
            if let Some(frame) = &over.frame {
                for edge in [&frame.start, &frame.end] {
                    if let FrameEdge::Before(e) | FrameEdge::After(e) = edge {
                        collect_calls_expr(e, calls, tables);
                    }
                }
            }
        }
        Expr::Call { name, args, agg, .. } => {
            push_unique(calls, name);
            args.iter().for_each(|x| collect_calls_expr(x, calls, tables));
            if let Some(a) = agg {
                a.order.iter().for_each(|o| collect_calls_expr(&o.expr, calls, tables));
                if let Some(f) = &a.filter {
                    collect_calls_expr(f, calls, tables);
                }
            }
        }
    }
}

/// Zbiera nazwy wywoływanych funkcji oraz czytanych i zmienianych relacji: wykrywa `SELECT`, który zapisuje, i tabele w użyciu.
pub fn collect_calls(stmt: &Statement, calls: &mut Vec<String>, tables: &mut Vec<String>) {
    fn push_unique(list: &mut Vec<String>, name: &str) {
        if !list.iter().any(|x| x == name) {
            list.push(name.to_string());
        }
    }
    fn walk_expr(e: &Expr, calls: &mut Vec<String>, tables: &mut Vec<String>) {
        match e {
            Expr::String(_) | Expr::Number(_) | Expr::Boolean(_) | Expr::Null | Expr::Param(_) | Expr::Column { .. } | Expr::WholeRow { .. } | Expr::RowKeys | Expr::CurrentOf(_) => {}
            Expr::And(l) | Expr::Or(l) | Expr::Array(l, _) | Expr::Row(l, _) => l.iter().for_each(|x| walk_expr(x, calls, tables)),
            Expr::Json(j) => j.exprs().for_each(|x| walk_expr(x, calls, tables)),
            Expr::Not(x)
            | Expr::Neg(x, _)
            | Expr::Plus(x, _)
            | Expr::IsNull { expr: x, .. }
            | Expr::IsBool { expr: x, .. }
            | Expr::IsUnknown { expr: x, .. }
            | Expr::Cast { expr: x, .. }
            | Expr::Collate { expr: x, .. }
            | Expr::Field { expr: x, .. }
            | Expr::FieldAt { expr: x, .. }
            | Expr::Expand(x)
            | Expr::Named(_, x) => walk_expr(x, calls, tables),
            Expr::Operator { name, left, right, .. } => {
                push_unique(calls, &name.name.text);
                left.iter().chain([right]).for_each(|x| walk_expr(x, calls, tables));
            }
            Expr::Binary { left, right, .. } | Expr::Distinct { left, right, .. } => {
                match e {
                    Expr::Binary { op, .. } => push_unique(calls, op.symbol()),
                    _ => push_unique(calls, "="),
                }
                walk_expr(left, calls, tables);
                walk_expr(right, calls, tables);
            }
            Expr::SimilarTo { expr, pattern, escape, .. } | Expr::Like { expr, pattern, escape, .. } => {
                walk_expr(expr, calls, tables);
                walk_expr(pattern, calls, tables);
                if let Some(esc) = escape {
                    walk_expr(esc, calls, tables);
                }
            }
            Expr::In { expr, list, .. } => {
                walk_expr(expr, calls, tables);
                list.iter().for_each(|x| walk_expr(x, calls, tables));
            }
            Expr::Between { expr, low, high, .. } => {
                walk_expr(expr, calls, tables);
                walk_expr(low, calls, tables);
                walk_expr(high, calls, tables);
            }
            Expr::Subscript { expr, subs, .. } => {
                walk_expr(expr, calls, tables);
                for s in subs {
                    match s {
                        Subscript::Index(x) => walk_expr(x, calls, tables),
                        Subscript::Slice(l, u) => {
                            if let Some(x) = l {
                                walk_expr(x, calls, tables);
                            }
                            if let Some(x) = u {
                                walk_expr(x, calls, tables);
                            }
                        }
                        Subscript::Field(_) => {}
                    }
                }
            }
            Expr::Case { operand, whens, otherwise, .. } => {
                if let Some(x) = operand {
                    walk_expr(x, calls, tables);
                }
                for (w, t) in whens {
                    walk_expr(w, calls, tables);
                    walk_expr(t, calls, tables);
                }
                if let Some(x) = otherwise {
                    walk_expr(x, calls, tables);
                }
            }
            Expr::Scalar(s, _) | Expr::ArraySelect(s, _) | Expr::Exists(s) => walk_select(s, calls, tables),
            Expr::SetColumn { select, .. } => select.iter().for_each(|s| walk_select(s, calls, tables)),
            Expr::Quantified { expr, select, .. } => {
                walk_expr(expr, calls, tables);
                walk_select(select, calls, tables);
            }
            Expr::QuantifiedArray { expr, array, .. } => {
                walk_expr(expr, calls, tables);
                walk_expr(array, calls, tables);
            }
            Expr::Window { call, over, .. } => {
                walk_expr(call, calls, tables);
                over.partition.iter().for_each(|x| walk_expr(x, calls, tables));
                over.order.iter().for_each(|o| walk_expr(&o.expr, calls, tables));
                if let Some(frame) = &over.frame {
                    for edge in [&frame.start, &frame.end] {
                        if let FrameEdge::Before(e) | FrameEdge::After(e) = edge {
                            walk_expr(e, calls, tables);
                        }
                    }
                }
            }
            Expr::Call { name, args, agg, .. } => {
                push_unique(calls, name);
                args.iter().for_each(|x| walk_expr(x, calls, tables));
                if let Some(a) = agg {
                    a.order.iter().for_each(|o| walk_expr(&o.expr, calls, tables));
                    if let Some(f) = &a.filter {
                        walk_expr(f, calls, tables);
                    }
                }
            }
        }
    }
    fn walk_from(f: &From, calls: &mut Vec<String>, tables: &mut Vec<String>) {
        match f {
            From::Table(t) => {
                push_unique(tables, &t.name.name.text);
                if let Some(s) = &t.sample {
                    s.args.iter().chain(&s.seed).for_each(|x| walk_expr(x, calls, tables));
                }
            }
            From::Select { select, .. } => walk_select(select, calls, tables),
            From::Join { left, right, on, .. } => {
                walk_from(left, calls, tables);
                walk_from(right, calls, tables);
                if let JoinOn::On(e) = on {
                    walk_expr(e, calls, tables);
                }
            }
            From::Function(func) => {
                std::iter::once(&**func).chain(&func.others).for_each(|f| push_unique(calls, &f.name.name.text));
                func.all_args().for_each(|x| walk_expr(x, calls, tables));
            }
        }
    }
    fn walk_items(items: &[SelectItem], calls: &mut Vec<String>, tables: &mut Vec<String>) {
        for it in items {
            if let SelectItem::Expr { expr, .. } = it {
                walk_expr(expr, calls, tables);
            }
        }
    }
    fn walk_select(s: &Select, calls: &mut Vec<String>, tables: &mut Vec<String>) {
        for w in &s.with {
            if let Some(dml) = &w.dml {
                collect_calls(dml, calls, tables);
            } else {
                walk_select(&w.select, calls, tables);
            }
        }
        if let Some(set) = &s.set {
            set.inputs.iter().for_each(|i| walk_select(i, calls, tables));
        }
        walk_items(&s.items, calls, tables);
        if let Some(f) = &s.from {
            walk_from(f, calls, tables);
        }
        if let Some(e) = &s.filter {
            walk_expr(e, calls, tables);
        }
        s.group.iter().chain(&s.order).chain(&s.distinct_on).for_each(|o| walk_expr(&o.expr, calls, tables));
        if let Some(e) = &s.having {
            walk_expr(e, calls, tables);
        }
        if let Some(e) = &s.limit {
            walk_expr(e, calls, tables);
        }
        if let Some(e) = &s.offset {
            walk_expr(e, calls, tables);
        }
        for (_, o) in &s.windows {
            o.partition.iter().for_each(|x| walk_expr(x, calls, tables));
            o.order.iter().for_each(|o| walk_expr(&o.expr, calls, tables));
            if let Some(frame) = &o.frame {
                for edge in [&frame.start, &frame.end] {
                    if let FrameEdge::Before(e) | FrameEdge::After(e) = edge {
                        walk_expr(e, calls, tables);
                    }
                }
            }
        }
    }
    match stmt {
        Statement::Select(s) => walk_select(s, calls, tables),
        Statement::With { list, body } => {
            walk_select(list, calls, tables);
            collect_calls(body, calls, tables);
        }
        Statement::Insert(i) => {
            push_unique(tables, &i.table.name.name.text);
            for row in &i.rows {
                for e in row.iter().flatten() {
                    walk_expr(e, calls, tables);
                }
            }
            if let Some(s) = &i.select {
                walk_select(s, calls, tables);
            }
            if let Some(oc) = &i.on_conflict {
                if let Some(ConflictTarget::Columns { parts, predicate, .. }) = &oc.target {
                    for p in parts {
                        if let IndexPart::Expr { expr, .. } = p {
                            walk_expr(expr, calls, tables);
                        }
                    }
                    if let Some(pred) = predicate {
                        walk_expr(pred, calls, tables);
                    }
                }
                if let ConflictAction::Update { set, filter } = &oc.action {
                    for (_, subs, e) in set {
                        for sub in subs {
                            if let Subscript::Index(x) = sub {
                                walk_expr(x, calls, tables);
                            } else if let Subscript::Slice(a, b) = sub {
                                a.iter().chain(b).for_each(|x| walk_expr(x, calls, tables));
                            }
                        }
                        if let Some(x) = e {
                            walk_expr(x, calls, tables);
                        }
                    }
                    if let Some(f) = filter {
                        walk_expr(f, calls, tables);
                    }
                }
                if let ConflictAction::Select { filter: Some(f), .. } = &oc.action {
                    walk_expr(f, calls, tables);
                }
            }
            walk_items(&i.returning, calls, tables);
        }
        Statement::Update(u) => {
            push_unique(tables, &u.table.name.name.text);
            for (_, subs, e) in &u.set {
                for sub in subs {
                    if let Subscript::Index(x) = sub {
                        walk_expr(x, calls, tables);
                    } else if let Subscript::Slice(a, b) = sub {
                        a.iter().chain(b).for_each(|x| walk_expr(x, calls, tables));
                    }
                }
                if let Some(x) = e {
                    walk_expr(x, calls, tables);
                }
            }
            if let Some(f) = &u.from {
                walk_from(f, calls, tables);
            }
            if let Some(f) = &u.filter {
                walk_expr(f, calls, tables);
            }
            walk_items(&u.returning, calls, tables);
        }
        Statement::Delete { table, using, filter, returning } => {
            push_unique(tables, &table.name.name.text);
            if let Some(f) = using {
                walk_from(f, calls, tables);
            }
            if let Some(f) = filter {
                walk_expr(f, calls, tables);
            }
            walk_items(returning, calls, tables);
        }
        Statement::Merge(m) => {
            push_unique(tables, &m.table.name.name.text);
            walk_from(&m.source, calls, tables);
            walk_expr(&m.on, calls, tables);
            for cl in &m.clauses {
                if let Some(c) = &cl.condition {
                    walk_expr(c, calls, tables);
                }
                match &cl.action {
                    MergeAction::Update(set) => {
                        for (_, subs, e) in set {
                            for sub in subs {
                                if let Subscript::Index(x) = sub {
                                    walk_expr(x, calls, tables);
                                } else if let Subscript::Slice(a, b) = sub {
                                    a.iter().chain(b).for_each(|x| walk_expr(x, calls, tables));
                                }
                            }
                            if let Some(x) = e {
                                walk_expr(x, calls, tables);
                            }
                        }
                    }
                    MergeAction::Insert { values: Some(vals), .. } => {
                        for e in vals.iter().flatten() {
                            walk_expr(e, calls, tables);
                        }
                    }
                    _ => {}
                }
            }
            walk_items(&m.returning, calls, tables);
        }
        Statement::Declare(d) => collect_calls(&d.query, calls, tables),
        Statement::Copy(c) => {
            match &c.what {
                CopyWhat::Table { name, .. } => push_unique(tables, &name.name.text),
                CopyWhat::Query(q) => collect_calls(q, calls, tables),
            }
            if let Some(f) = &c.filter {
                walk_expr(f, calls, tables);
            }
        }
        Statement::Call { name, args, .. } => {
            push_unique(calls, &name.name.text);
            args.iter().for_each(|a| walk_expr(a, calls, tables));
        }
        _ => {}
    }
}

/// Jak [`parse`] dla zapytania w treści PL/pgSQL: `outer` = ile instrukcji je otacza. Liczą się do wspólnego limitu
/// zagnieżdżenia, bo jedne i drugie zajmują ten sam stos.
fn parse_within(sql: &str, outer: usize) -> Result<Parsed> {
    let mut p = Parser::new(sql)?;
    p.outer = outer;
    while p.eat_op(";") {}
    if p.peek() == &Tok::Eof {
        return Ok(Parsed { stmt: Statement::Empty, params: 0, sequences: false, notifies: false, lock: None, reusable: false, reusable_exists: false, clock: false, plan: RwLock::default(), change: RwLock::default(), temps: Vec::new(), ignored: Vec::new() });
    }
    let stmt = p.statement()?;
    let more = p.eat_op(";");
    while p.eat_op(";") {}
    if p.peek() != &Tok::Eof {
        return Err(if more {
            sql_err("42601", "cannot insert multiple commands into a prepared statement")
        } else {
            p.unexpected()
        });
    }
    let words = || p.toks.iter().filter_map(|t| if let Tok::Word(w) | Tok::Quoted(w) = &t.tok { Some(w.as_str()) } else { None });
    let selects = words().filter(|w| matches!(*w, "select" | "table")).count();
    let values = words().filter(|w| *w == "values").count();
    let reusable = match stmt {
        Statement::Select(_) => selects == 1 && values == 0,
        // wartość domyślna kolumny może zależeć od chwili albo brać numer z sekwencji
        Statement::Insert(_) => selects == 0 && values <= 1 && !words().any(|w| w == "default"),
        Statement::Update(_) | Statement::Delete { .. } => selects == 0 && values == 0 && !words().any(|w| w == "default"),
        _ => false,
    };
    // `'today'` jest zamieniane na datę już przy wiązaniu
    let clock = p.toks.iter().any(|t| matches!(&t.tok, Tok::String(s) if super::datetime::words::mentions_clock(s)));
    let stable_words = !clock && !words().any(|w| NOT_REUSABLE.contains(&w))
        // age(x) liczy od dzisiejszej daty; samo słowo `age` bywa nazwą kolumny, więc tylko wywołanie
        && !p.toks.windows(2).any(|t| matches!((&t[0].tok, &t[1].tok), (Tok::Word(w) | Tok::Quoted(w), Tok::Op("(")) if w == "age"))
        && !matches!(&stmt, Statement::Update(Update { filter: Some(Expr::CurrentOf(_)), .. }) | Statement::Delete { filter: Some(Expr::CurrentOf(_)), .. });
    let reusable = reusable && stable_words;
    let reusable_exists = selects == 2 && values == 0 && stable_words && matches!(&stmt, Statement::Select(s) if is_plain_exists(s));
    let temps = p.toks.windows(2).filter_map(|t| match (&t[0].tok, &t[1].tok) {
        (Tok::Word(w) | Tok::Quoted(w), Tok::Op(".")) if super::temp::is_temp_schema(w) => Some((w.clone(), t[0].pos)),
        _ => None,
    });
    let temps = temps.collect();
    // dane COPY też mogą mieć takie słowa
    let clock = clock || matches!(stmt, Statement::Copy(_));
    Ok(Parsed { stmt, params: p.params, sequences: p.sequences, notifies: p.notifies, lock: p.lock, reusable, reusable_exists, clock, plan: RwLock::default(), change: RwLock::default(), temps, ignored: p.ignored })
}

fn is_plain_exists(s: &Select) -> bool {
    let plain = s.with.is_empty()
        && s.set.is_none()
        && !s.distinct
        && s.from.is_none()
        && s.filter.is_none()
        && !s.is_grouped()
        && s.having.is_none()
        && s.order.is_empty()
        && s.limit.is_none()
        && s.offset.is_none();
    if !plain {
        return false;
    }
    match s.items.as_slice() {
        [SelectItem::Expr { expr: Expr::Exists(sub), .. }] => sub.set.is_none(),
        [SelectItem::Expr { expr: Expr::Not(inner), .. }] => matches!(inner.as_ref(), Expr::Exists(sub) if sub.set.is_none()),
        _ => false,
    }
}

/// Instrukcje zmieniające dane, które mogą stać w WITH i za nim.
const DATA_CHANGES: [&str; 4] = ["insert", "update", "delete", "merge"];

/// Przeczytana lista WITH, zanim wiadomo, co z niej czyta reszta instrukcji.
#[derive(Default)]
struct WithList {
    with: Vec<With>,
    recursive: bool,
    /// `[NOT] MATERIALIZED` każdego zapytania.
    materialized: Vec<Option<bool>>,
    /// Które z `Parser::tables` czyta każde zapytanie.
    tables: Vec<Range<usize>>,
    /// Od którego miejsca w `Parser::tables` liczyć użycia.
    first_table: usize,
}

/// Samo wyrażenie (wartość domyślna kolumny zapisana w katalogu).
pub fn parse_expr(sql: &str) -> Result<Expr> {
    let mut p = Parser::new(sql)?;
    let e = p.expr()?;
    if p.peek() != &Tok::Eof {
        return Err(p.unexpected());
    }
    Ok(e)
}

/// Budowa instrukcji bez miejsc w tekście i bez schematów operatorów: `a + b` i `a OPERATOR(lib.+) b` dają to samo, jeśli tylko argumenty są te same.
pub fn shape(sql: &str) -> Result<String> {
    let mut p = Parser::new(sql)?;
    p.neutral = true;
    let shown = format!("{:?}", p.statement()?);
    let mut quoted = false;
    let mut escaped = false;
    Ok(shown
        .chars()
        .filter(|c| {
            if escaped {
                escaped = false;
            } else {
                escaped = *c == '\\';
                quoted ^= *c == '"';
            }
            quoted || !c.is_ascii_digit()
        })
        .collect())
}

/// Cały tekst jako jedna rzecz: nazwa, typ albo funkcja z argumentami (dla `has_*_privilege`). Błąd nie ma miejsca w zapytaniu.
fn parse_whole<T>(text: &str, part: impl FnOnce(&mut Parser) -> Result<T>) -> Result<T> {
    let whole = || {
        let mut p = Parser::new(text)?;
        let out = part(&mut p)?;
        if p.peek() == &Tok::Eof { Ok(out) } else { Err(p.unexpected()) }
    };
    whole().map_err(|mut e| {
        if let Error::Sql(s) = &mut e {
            s.position = None;
        }
        e
    })
}

pub fn parse_name(text: &str) -> Result<ObjectName> {
    parse_whole(text, |p| p.stored_name()).map_err(|e| if e.sqlstate() == "42601" { sql_err("42602", "invalid name syntax") } else { e })
}

pub fn parse_type(text: &str) -> Result<TypeName> {
    parse_whole(text, |p| p.type_name())
}

/// `nazwa(typ, ...)`.
pub fn parse_signature(text: &str) -> Result<FunctionRef> {
    if !text.contains('(') {
        return Err(sql_err("22P02", "expected a left parenthesis"));
    }
    parse_whole(text, |p| {
        let name = p.stored_name()?;
        let args = p.drop_args()?.into_iter().filter(|a| a.mode.is_input()).map(|a| a.ty).collect();
        Ok(FunctionRef { name, args: Some(args) })
    })
}

/// Nazwa w postaci, w jakiej można ją wpisać do tekstu SQL (w cudzysłowie, gdy trzeba).
pub fn quote_ident(name: &str) -> String {
    let simple = !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && !RESERVED.contains(&name);
    if simple { name.to_string() } else { format!("\"{}\"", name.replace('"', "\"\"")) }
}

/// Nazwa w cudzysłowie wtedy, gdy daje go PostgreSQL w `format('%I', ...)`.
pub fn quote_ident_strict(name: &str) -> String {
    if QUOTED_WORDS.contains(&name) { format!("\"{name}\"") } else { quote_ident(name) }
}

/// Zmienia w tekście wyrażenia nazwę kolumny (`table` = nazwę tabeli przed kropką).
pub fn rename_in_expr(text: &str, old: &str, new: &str, table: bool) -> Result<String> {
    let mut hits = Vec::new();
    parse_expr(text)?.visit_columns(&mut |t, c| {
        hits.extend(if table { t } else { Some(c) }.filter(|n| n.text == old).map(|n| n.pos));
    });
    let new = quote_ident(new);
    let mut out = text.to_string();
    for t in tokenize(text)?.iter().rev().filter(|t| hits.contains(&t.pos)) {
        out.replace_range(t.pos..t.end, &new);
    }
    Ok(out)
}

mod copy;
mod cursor;
mod extension;
mod json;
mod operator;
mod tsearch;
mod roles;
mod xml;
pub mod plpgsql;

struct Parser<'a> {
    /// Patrz [`TableRef::oid`].
    oid: bool,
    sql: &'a str,
    toks: Vec<Token>,
    i: usize,
    depth: usize,
    /// Poziomy zajęte, zanim zaczął się ten tekst (`parse_within`).
    outer: usize,
    params: usize,
    sequences: bool,
    notifies: bool,
    /// Ile razy wywołano dotąd funkcję zwracającą wiersze (poza FROM).
    srfs: usize,
    lock: Option<(LockStrength, bool)>,
    /// Największa wysokość wyrażenia w bieżącym SELECT.
    tallest: usize,
    /// Miejsce, w którym podzapytania są niedozwolone (np. "check constraint").
    no_subquery: Option<&'static str>,
    /// Nazwy tabel użyte dotąd w FROM (ile razy czytane jest zapytanie z WITH).
    tables: Vec<String>,
    /// Klauzule bez skutku ([`Parsed::ignored`]).
    ignored: Vec<String>,
    /// `SEQUENCE NAME` z opcji ostatnio czytanej sekwencji kolumny IDENTITY.
    sequence_name: Option<ObjectName>,
    /// Każdy operator jako [`Expr::Operator`] bez schematu ([`shape`]).
    neutral: bool,
}

/// Siły wiązania, od najsłabszej (kolejność z dokumentacji PostgreSQL).
mod bp {
    pub const OR: u8 = 1;
    pub const AND: u8 = 2;
    pub const NOT: u8 = 3;
    pub const IS: u8 = 4;
    pub const CMP: u8 = 5;
    /// BETWEEN, IN, LIKE
    pub const RANGE: u8 = 6;
    pub const OTHER: u8 = 7;
    pub const ADD: u8 = 8;
    pub const MUL: u8 = 9;
    /// `^` (łączy od lewej, słabszy niż minus jednoargumentowy: `-2 ^ 2` = 4)
    pub const EXP: u8 = 10;
    pub const NEG: u8 = 11;
}

/// Wyrażenie z wysokością drzewa (do limitu zagnieżdżenia).
type Tall = (Expr, usize);

fn bx(e: Expr) -> Box<Expr> {
    Box::new(e)
}

/// O ile poziomów porównanie `<` albo BETWEEN z tą krotką zagnieżdża warunki: po dwa na kolumnę (`rowcmp::compare`).
fn nested_by(e: &Expr) -> usize {
    if let Expr::Row(items, _) = e { 2 * items.len() } else { 0 }
}

/// Wywołanie funkcji wbudowanej, w które parser zamienia operator albo składnię specjalną.
fn function(name: &str, args: Vec<Expr>, pos: usize) -> Expr {
    Expr::Call { schema: None, name: name.into(), args, star: false, distinct: false, variadic: false, agg: None, pos }
}

impl<'a> Parser<'a> {
    fn new(sql: &'a str) -> Result<Parser<'a>> {
        let toks = tokenize(sql)?;
        let oid = toks.iter().any(|t| matches!(&t.tok, Tok::Word(s) | Tok::Quoted(s) if s == "tableoid"));
        Ok(Parser { sql, toks, oid, i: 0, depth: 0, outer: 0, params: 0, sequences: false, notifies: false, srfs: 0, lock: None, tallest: 0, no_subquery: None, tables: Vec::new(), ignored: Vec::new(), sequence_name: None, neutral: false })
    }

    // ------------------------------------------------------------ tokeny

    fn peek_at(&self, n: usize) -> &Tok {
        &self.toks[(self.i + n).min(self.toks.len() - 1)].tok
    }

    fn peek(&self) -> &Tok {
        self.peek_at(0)
    }

    fn pos(&self) -> usize {
        self.toks[self.i].pos
    }

    fn advance(&mut self) {
        self.i = (self.i + 1).min(self.toks.len() - 1);
    }

    fn unexpected(&self) -> Error {
        let t = &self.toks[self.i];
        match t.tok {
            Tok::Eof => sql_err_at("42601", "syntax error at end of input", t.pos),
            _ => sql_err_at("42601", format!("syntax error at or near \"{}\"", &self.sql[t.pos..t.end]), t.pos),
        }
    }

    /// Klauzula, która w Jadeite nic nie znaczy, bo nie zmienia danych ani wyników: zostanie po niej ostrzeżenie.
    fn ignore(&mut self, what: &str, why: &str) {
        self.ignored.push(format!("{what} is ignored: {why}"));
    }

    fn unsupported(&self, what: &str) -> Error {
        sql_err_at("0A000", format!("{what} is not supported yet"), self.pos())
    }

    fn is_op(&self, op: &str) -> bool {
        matches!(self.peek(), Tok::Op(o) if *o == op)
    }

    fn eat_op(&mut self, op: &str) -> bool {
        let hit = self.is_op(op);
        if hit {
            self.advance();
        }
        hit
    }

    fn expect_op(&mut self, op: &str) -> Result<()> {
        if self.eat_op(op) { Ok(()) } else { Err(self.unexpected()) }
    }

    fn is_kw_at(&self, n: usize, kw: &str) -> bool {
        matches!(self.peek_at(n), Tok::Word(w) if w == kw)
    }

    fn is_kw(&self, kw: &str) -> bool {
        self.is_kw_at(0, kw)
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        let hit = self.is_kw(kw);
        if hit {
            self.advance();
        }
        hit
    }

    fn expect_kw(&mut self, kw: &str) -> Result<()> {
        if self.eat_kw(kw) { Ok(()) } else { Err(self.unexpected()) }
    }

    /// Całe wyrażenie złożone ze słów, np. `if not exists` – albo nic.
    fn eat_kws(&mut self, kws: &[&str]) -> bool {
        let hit = kws.iter().enumerate().all(|(n, kw)| self.is_kw_at(n, kw));
        if hit {
            self.i += kws.len();
        }
        hit
    }

    /// Składnia znana PostgreSQL, ale jeszcze nie nam.
    fn reject(&self, kws: &[&str]) -> Result<()> {
        match kws.iter().find(|kw| self.is_kw(kw)) {
            Some(kw) => Err(self.unsupported(&kw.to_uppercase())),
            None => Ok(()),
        }
    }

    // ------------------------------------------------------------ nazwy

    fn name(&mut self) -> Result<Name> {
        let text = match self.peek() {
            Tok::Word(w) if !RESERVED.contains(&w.as_str()) => w.clone(),
            Tok::Quoted(q) => q.clone(),
            _ => return Err(self.unexpected()),
        };
        let pos = self.pos();
        self.advance();
        Ok(Name { text, pos })
    }

    /// Nazwa obiektu podana jako dana (`'left(text,int)'::regprocedure`): słowa kluczowe są tu zwykłymi nazwami.
    fn stored_name(&mut self) -> Result<ObjectName> {
        for i in [self.i, self.i + 2] {
            if let Some(t) = self.toks.get_mut(i)
                && let Tok::Word(w) = &t.tok
                && RESERVED.contains(&w.as_str())
            {
                t.tok = Tok::Quoted(w.clone());
            }
            if self.toks.get(self.i + 1).is_none_or(|t| t.tok != Tok::Op(".")) {
                break;
            }
        }
        self.object_name()
    }

    /// Nazwa obiektu SQL: `nazwa` albo `schemat.nazwa` (bez sprawdzania istnienia schematu – zrobi to binder/DDL).
    fn object_name(&mut self) -> Result<ObjectName> {
        let first = self.name()?;
        if !self.eat_op(".") {
            return Ok(ObjectName::unqualified(first));
        }
        let name = self.name()?;
        Ok(ObjectName::qualified(first, name))
    }

    /// Nazwa sortowania: `[schemat.]nazwa` albo (poza CREATE/DROP) słowo `default`.
    fn collation_name(&mut self, create_or_drop: bool) -> Result<ObjectName> {
        let part = |p: &mut Self| -> Result<Name> {
            if !create_or_drop && matches!(p.peek(), Tok::Word(w) if w == "default") {
                let p_pos = p.pos();
                p.advance();
                return Ok(Name { text: "default".into(), pos: p_pos });
            }
            p.name()
        };
        let first = part(self)?;
        if !self.eat_op(".") {
            return Ok(ObjectName::unqualified(first));
        }
        let name = part(self)?;
        Ok(ObjectName::qualified(first, name))
    }

    fn names(&mut self) -> Result<Vec<Name>> {
        self.expect_op("(")?;
        let list = self.comma_list(Self::name)?;
        self.expect_op(")")?;
        Ok(list)
    }

    /// Kolumny klucza głównego albo UNIQUE; `true` = ostatnia jest okresem (`WITHOUT OVERLAPS`).
    fn key_names(&mut self) -> Result<(Vec<Name>, bool)> {
        self.expect_op("(")?;
        let list = self.comma_list(Self::name)?;
        let period = self.eat_kws(&["without", "overlaps"]);
        self.expect_op(")")?;
        Ok((list, period))
    }

    /// Kolumny jednej strony klucza obcego; `true` = ostatnia jest okresem (`PERIOD`).
    fn reference_names(&mut self) -> Result<(Vec<Name>, bool)> {
        self.expect_op("(")?;
        let mut list = vec![self.name()?];
        let mut period = false;
        while !period && self.eat_op(",") {
            // `period` może też być zwykłą nazwą kolumny
            period = self.is_kw("period") && matches!(self.peek_at(1), Tok::Word(_) | Tok::Quoted(_));
            if period {
                self.advance();
            }
            list.push(self.name()?);
        }
        self.expect_op(")")?;
        Ok((list, period))
    }

    fn comma_list<T>(&mut self, mut item: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let mut out = vec![item(self)?];
        while self.eat_op(",") {
            out.push(item(self)?);
        }
        Ok(out)
    }

    /// `AS nazwa` albo sama nazwa.
    fn alias(&mut self, stop: &[&str]) -> Result<Option<String>> {
        if self.eat_kw("as") {
            return match self.peek().clone() {
                // po AS etykieta może być dowolnym słowem, także zastrzeżonym
                Tok::Word(w) | Tok::Quoted(w) => {
                    self.advance();
                    Ok(Some(w))
                }
                _ => Err(self.unexpected()),
            };
        }
        match self.peek() {
            Tok::Word(w) if RESERVED.contains(&w.as_str()) || stop.contains(&w.as_str()) => Ok(None),
            Tok::Word(_) | Tok::Quoted(_) => self.name().map(|n| Some(n.text)),
            _ => Ok(None),
        }
    }

    /// `[ONLY] nazwa [*]` albo `ONLY (nazwa)`; `*` znaczy to samo co brak ONLY.
    fn only_table(&mut self) -> Result<(ObjectName, bool)> {
        if !self.eat_kw("only") {
            let name = self.object_name()?;
            self.eat_op("*");
            return Ok((name, false));
        }
        let parens = self.eat_op("(");
        let name = self.object_name()?;
        if parens {
            self.expect_op(")")?;
        }
        Ok((name, true))
    }

    fn table_ref(&mut self) -> Result<TableRef> {
        self.reject(&["lateral"])?;
        let (name, only) = self.only_table()?;
        let alias = match self.eat_kw("as") {
            true => Some(self.name()?.text),
            false => self.alias(&["set", "values", "overriding", "default"])?,
        };
        Ok(TableRef { name, alias, columns: Vec::new(), only, oid: self.oid, sample: None })
    }

    /// Typ kolumny albo rzutowania; `typ[]`, `typ[n][]`, `typ ARRAY`, `typ ARRAY[n]` to tablica (rozmiary
    /// i liczba wymiarów nic nie zmieniają – jak w PostgreSQL).
    fn type_name(&mut self) -> Result<TypeName> {
        let ty = self.base_type()?;
        let mut array = false;
        if self.eat_kw("array") {
            array = true;
            if self.eat_op("[") {
                self.array_size()?;
            }
        } else {
            while self.eat_op("[") {
                array = true;
                self.array_size()?;
            }
        }
        Ok(if array { ty.array_of() } else { ty })
    }

    /// `n]` albo `]` w typie tablicy.
    fn array_size(&mut self) -> Result<()> {
        if let Tok::Number(_) = self.peek() {
            self.advance();
        }
        self.expect_op("]")
    }

    fn base_type(&mut self) -> Result<TypeName> {
        let pos = self.pos();
        let tok = self.peek().clone();
        let (Tok::Word(word) | Tok::Quoted(word)) = tok else { return Err(self.unexpected()) };
        let quoted = matches!(self.peek(), Tok::Quoted(_));
        if !quoted && RESERVED.contains(&word.as_str()) {
            return Err(self.unexpected());
        }
        let char = self.is_char_type();
        self.advance();
        if char && !self.is_op(".") {
            return Ok(TypeName::Builtin(DataType::Varchar(Some(1))));
        }
        if self.eat_op(".") {
            let schema_name = Name { text: word, pos };
            let extension = matches!(self.peek(), Tok::Word(w) if matches!(w.as_str(), "vector" | "halfvec" | "sparsevec"));
            // typy pgvector są u nas wbudowane, a w PostgreSQL leżą tam, gdzie rozszerzenie, więc `pg_dump` pisze `public.vector(3)`
            if schema_name.text == "pg_catalog" || (extension && schema_name.text == "public") {
                let bpos = self.pos();
                let (Tok::Word(bword) | Tok::Quoted(bword)) = self.peek().clone() else { return Err(self.unexpected()) };
                let char = self.is_char_type();
                self.advance();
                if char {
                    return Ok(TypeName::Builtin(DataType::Varchar(Some(1))));
                }
                if let Some(ty) = self.builtin_type(&bword, bpos)? {
                    return Ok(TypeName::Builtin(ty));
                }
                return Ok(TypeName::Custom { name: ObjectName::qualified(schema_name, Name { text: bword, pos: bpos }), array: false });
            }
            let type_name = self.name()?;
            return Ok(TypeName::Custom { name: ObjectName::qualified(schema_name, type_name), array: false });
        }
        // co znaczy `point` bez schematu, wiadomo dopiero przy wiązaniu (`TypeName::geometric`)
        if super::geo::GeoKind::from_name(&word).is_none()
            && let Some(ty) = self.builtin_type(&word, pos)?
        {
            return Ok(TypeName::Builtin(ty));
        }
        Ok(TypeName::Custom { name: ObjectName::unqualified(Name { text: word, pos }), array: false })
    }

    /// `"char"` w cudzysłowie: jednoznakowy typ z katalogu PostgreSQL, a nie `char(1)`.
    fn is_char_type(&self) -> bool {
        matches!(self.peek(), Tok::Quoted(w) if w == "char")
    }

    fn builtin_type(&mut self, word: &str, pos: usize) -> Result<Option<DataType>> {
        let ty = match word {
            "boolean" | "bool" => DataType::Boolean,
            "smallint" | "int2" => DataType::SmallInt,
            "integer" | "int" | "int4" => DataType::Integer,
            "bigint" | "int8" => DataType::BigInt,
            "float8" => DataType::Double,
            "real" | "float4" => DataType::Real,
            "double" => {
                self.expect_kw("precision")?;
                DataType::Double
            }
            "float" => match self.type_length()? {
                Some((1..=24, _)) => DataType::Real,
                None | Some((25..=53, _)) => DataType::Double,
                Some((0, p)) => return Err(sql_err_at("22023", "precision for type float must be at least 1 bit", p)),
                Some((_, p)) => {
                    return Err(sql_err_at("22023", "precision for type float must be less than 54 bits", p));
                }
            },
            "text" => DataType::Text,
            "uuid" => DataType::Uuid,
            "oid" => DataType::Oid,
            // w PostgreSQL osobny typ katalogu, u nas tekst o tej samej długości
            "name" => DataType::Varchar(Some(63)),
            "inet" => DataType::Inet,
            "cidr" => DataType::Cidr,
            "macaddr" => DataType::MacAddr,
            "macaddr8" => DataType::MacAddr8,
            "money" => DataType::Money,
            "xml" => DataType::Xml,
            _ if let Some(kind) = super::geo::GeoKind::from_name(word) => DataType::Geo(kind),
            "json" => DataType::Json,
            "jsonb" => DataType::Jsonb,
            "jsonpath" => DataType::Jsonpath,
            "record" => DataType::Record,
            "tsvector" => DataType::TsVector,
            "tsquery" => DataType::TsQuery,
            "refcursor" => DataType::RefCursor,
            "vector" | "halfvec" | "sparsevec" => {
                let n = self.type_length()?;
                let max = if word == "sparsevec" { super::vector::SPARSE_MAX_DIM } else { super::vector::MAX_DIM };
                let n = match n {
                    None => None,
                    Some((0, p)) => {
                        return Err(sql_err_at("22023", format!("dimensions for type {word} must be at least 1"), p));
                    }
                    Some((n, p)) if n as usize > max => {
                        return Err(sql_err_at("22023", format!("dimensions for type {word} cannot exceed {max}"), p));
                    }
                    Some((n, _)) => Some(n),
                };
                match word {
                    "vector" => DataType::Vector(n),
                    "halfvec" => DataType::HalfVec(n),
                    _ => DataType::SparseVec(n),
                }
            }
            // `bit` bez długości to `bit(1)`, `bit varying`/`varbit` – bez limitu (jak w PostgreSQL)
            "bit" if self.eat_kw("varying") => DataType::VarBit(self.bit_length("varbit")?),
            "varbit" => DataType::VarBit(self.bit_length("varbit")?),
            "bit" => DataType::Bit(Some(self.bit_length("bit")?.unwrap_or(1))),
            "date" => DataType::Date,
            "interval" => {
                let p = if self.is_op("(") { Some(self.precision()?) } else { None };
                self.interval_fields(p)?
            }
            "numeric" | "decimal" | "dec" => self.numeric()?,
            "timestamptz" => DataType::Timestamptz(self.precision()?),
            "timetz" => DataType::TimeTz(self.precision()?),
            "time" | "timestamp" => {
                let p = self.precision()?;
                let zone = self.eat_kws(&["with", "time", "zone"]);
                if !zone {
                    self.eat_kws(&["without", "time", "zone"]);
                }
                match (word, zone) {
                    ("time", false) => DataType::Time(p),
                    ("time", true) => DataType::TimeTz(p),
                    (_, false) => DataType::Timestamp(p),
                    (_, true) => DataType::Timestamptz(p),
                }
            }
            "bytea" => DataType::Bytea,
            "varchar" => self.varchar()?,
            "character" | "char" if self.eat_kw("varying") => self.varchar()?,
            // `char` bez długości to `char(1)`, `bpchar` bez długości – bez limitu (jak w PostgreSQL)
            "character" | "char" | "nchar" => self.char_type(Some(1))?,
            "bpchar" => self.char_type(None)?,
            w if let Some((kind, multi)) = RangeKind::by_name(w) => {
                if multi { DataType::Multirange(kind) } else { DataType::Range(kind) }
            }
            w if let Some(k) = RegKind::named(w) => DataType::Reg(k),
            w if FUTURE_TYPES.contains(&w) => {
                return Err(sql_err_at("0A000", format!("type \"{w}\" is not supported yet"), pos));
            }
            _ => return Ok(None),
        };
        Ok(Some(ty))
    }

    /// Długość `bit(n)` / `varbit(n)`.
    fn bit_length(&mut self, name: &str) -> Result<Option<u32>> {
        match self.type_length()? {
            None => Ok(None),
            Some((0, p)) => Err(sql_err_at("22023", format!("length for type {name} must be at least 1"), p)),
            Some((n, p)) if n as usize > super::bits::MAX_BITS => {
                let msg = format!("length for type {name} cannot exceed {}", super::bits::MAX_BITS);
                Err(sql_err_at("22023", msg, p))
            }
            Some((n, _)) => Ok(Some(n)),
        }
    }

    /// Liczba w nawiasie po nazwie typu, np. `(100)`.
    fn type_length(&mut self) -> Result<Option<(u32, usize)>> {
        if !self.eat_op("(") {
            return Ok(None);
        }
        let pos = self.pos();
        let Tok::Number(n) = self.peek() else { return Err(self.unexpected()) };
        let n = n.parse().map_err(|_| self.unexpected())?;
        self.advance();
        self.expect_op(")")?;
        Ok(Some((n, pos)))
    }

    /// Pola po `INTERVAL` (`YEAR TO MONTH`, `DAY TO SECOND(3)`...); `precision` = już podana `INTERVAL(p)`.
    fn interval_fields(&mut self, precision: Option<u8>) -> Result<DataType> {
        const UNITS: [&str; 6] = ["year", "month", "day", "hour", "minute", "second"];
        let Some(first) = UNITS.into_iter().find(|u| self.is_kw(u)) else {
            return Ok(DataType::Interval(IntervalFields::All, precision));
        };
        if precision.is_some() {
            return Err(self.unexpected());
        }
        self.advance();
        let mut last = first;
        let mut second = None;
        if first != "second" && self.eat_kw("to") {
            let pos = self.i;
            last = UNITS.into_iter().find(|u| self.is_kw(u)).ok_or_else(|| self.unexpected())?;
            self.advance();
            second = Some(pos);
        }
        let precision = if last == "second" && self.is_op("(") { Some(self.precision()?) } else { None };
        let fields = IntervalFields::from_names(first, second.map(|_| last));
        match fields {
            Some(f) => Ok(DataType::Interval(f, precision)),
            None => {
                self.i = second.unwrap_or(self.i);
                Err(self.unexpected())
            }
        }
    }

    fn precision(&mut self) -> Result<u8> {
        match self.type_length()? {
            None => Ok(6),
            Some((n @ 0..=6, _)) => Ok(n as u8),
            Some((n, p)) => Err(sql_err_at("22023", format!("fractional second precision {n} must be between 0 and 6"), p)),
        }
    }

    fn numeric(&mut self) -> Result<DataType> {
        if !self.is_op("(") {
            return Ok(DataType::Numeric(None));
        }
        self.advance();
        let pos = self.pos();
        let list = self.comma_list(Self::signed_integer)?;
        self.expect_op(")")?;
        match list[..] {
            [p, ref s @ ..] if s.len() <= 1 => {
                let s = s.first().copied().unwrap_or(0);
                if !(1..=1000).contains(&p) {
                    let msg = format!("NUMERIC precision {p} must be between 1 and 1000");
                    return Err(sql_err_at("22023", msg, pos));
                }
                if !(0..=p).contains(&s) {
                    let msg = format!("NUMERIC scale {s} outside 0..precision is not supported");
                    return Err(sql_err_at("0A000", msg, pos));
                }
                Ok(DataType::Numeric(Some((p as u16, s as u16))))
            }
            _ => Err(sql_err_at("22023", "invalid NUMERIC type modifier", pos)),
        }
    }

    fn signed_integer(&mut self) -> Result<i64> {
        let neg = self.eat_op("-");
        if !neg {
            self.eat_op("+");
        }
        let Tok::Number(n) = self.peek() else { return Err(self.unexpected()) };
        let n = format!("{}{n}", if neg { "-" } else { "" }).parse().map_err(|_| self.unexpected())?;
        self.advance();
        Ok(n)
    }

    fn char_type(&mut self, default: Option<u32>) -> Result<DataType> {
        match self.type_length()? {
            None => Ok(DataType::Char(default)),
            Some((0, p)) => Err(sql_err_at("22023", "length for type char must be at least 1", p)),
            Some((n @ 1..=10_485_760, _)) => Ok(DataType::Char(Some(n))),
            Some((_, p)) => Err(sql_err_at("22023", "length for type char cannot exceed 10485760", p)),
        }
    }

    fn varchar(&mut self) -> Result<DataType> {
        match self.type_length()? {
            None => Ok(DataType::Varchar(None)),
            Some((0, p)) => Err(sql_err_at("22023", "length for type varchar must be at least 1", p)),
            Some((n @ 1..=10_485_760, _)) => Ok(DataType::Varchar(Some(n))),
            Some((_, p)) => Err(sql_err_at("22023", "length for type varchar cannot exceed 10485760", p)),
        }
    }

    // ------------------------------------------------------------ instrukcje

    fn statement(&mut self) -> Result<Statement> {
        if self.is_op("(") && self.parenthesized_query() {
            return Ok(Statement::Select(Box::new(self.select()?)));
        }
        let Tok::Word(word) = self.peek().clone() else { return Err(self.unexpected()) };
        match word.as_str() {
            "select" | "values" | "table" => Ok(Statement::Select(Box::new(self.select()?))),
            "with" => self.with_statement(),
            "explain" => {
                self.advance();
                let options = self.explain_options()?;
                if self.is_kw("declare") {
                    // kursor nie powstaje, opisywane jest samo zapytanie
                    let Statement::Declare(mut d) = self.declare()? else { return Err(self.unexpected()) };
                    super::cursor::without_keys(&mut d.query);
                    return Ok(Statement::Explain(options, Box::new(d.query)));
                }
                if !self.starts_query() && !self.starts_data_change() && !self.is_kw("execute") {
                    return Err(self.unexpected());
                }
                Ok(Statement::Explain(options, Box::new(self.statement()?)))
            }
            "insert" | "update" | "delete" | "merge" => self.data_change(),
            "truncate" => self.truncate(),
            "create" if self.is_kw_at(1, "unlogged") && (self.is_kw_at(2, "table") || self.is_kw_at(2, "sequence")) => {
                self.toks.remove(self.i + 1);
                self.ignore("UNLOGGED", ALWAYS_LOGGED);
                self.statement()
            }
            "create" if self.is_kw_at(1, "statistics") => self.create_statistics(),
            "drop" if self.is_kw_at(1, "statistics") => {
                self.i += 2;
                self.eat_kws(&["if", "exists"]);
                self.comma_list(Self::object_name)?;
                self.cascade();
                self.ignore("DROP STATISTICS", OWN_ESTIMATES);
                Ok(Statement::NoEffect { on: None, if_exists: false })
            }
            "create" if self.is_kw_at(1, "schema") => self.create_schema(),
            "drop" if self.is_kw_at(1, "schema") => self.drop_schema(),
            "alter" if self.is_kw_at(1, "schema") => self.alter_schema(),
            "create" if self.is_kw_at(1, "type") => self.create_type(),
            "alter" if self.is_kw_at(1, "type") => self.alter_type(),
            "drop" if self.is_kw_at(1, "type") => self.drop_type(),
            "create" if self.is_kw_at(1, "domain") => self.create_domain(),
            "alter" if self.is_kw_at(1, "domain") => self.alter_domain(),
            "drop" if self.is_kw_at(1, "domain") => self.drop_domain(),
            "alter" if self.is_kw_at(1, "collation") => self.alter_collation(),
            "alter" if self.is_kw_at(1, "aggregate") || self.is_kw_at(1, "function") || self.is_kw_at(1, "procedure") || self.is_kw_at(1, "routine") => self.alter_routine(),
            "create" if self.is_kw_at(1 + self.temp_words(1), "table") => self.create_table(),
            "drop" if self.is_kw_at(1, "table") => self.drop_table(),
            "create" if self.is_kw_at(1, "materialized") && self.is_kw_at(2, "view") => self.create_matview(),
            "drop" if self.is_kw_at(1, "materialized") && self.is_kw_at(2, "view") => {
                self.i += 3;
                self.drop_view(true)
            }
            "alter" if self.is_kw_at(1, "materialized") && self.is_kw_at(2, "view") => {
                self.advance();
                self.alter_view(true)
            }
            "refresh" => self.refresh_matview(),
            "comment" => self.comment_on(),
            "reindex" => self.reindex(),
            "vacuum" => self.vacuum(),
            "analyze" | "analyse" => self.analyze(),
            "prepare" => self.prepare(),
            "execute" => self.execute(),
            "deallocate" => {
                self.advance();
                if self.is_kw("prepare") && !matches!(self.peek_at(1), Tok::Eof | Tok::Op(";")) {
                    self.advance();
                }
                Ok(Statement::Deallocate(if self.eat_kw("all") { None } else { Some(self.name()?.text) }))
            }
            "discard" => {
                self.advance();
                let kinds = [("all", Discard::All), ("plans", Discard::Plans), ("sequences", Discard::Sequences), ("temporary", Discard::Temp), ("temp", Discard::Temp)];
                let found = kinds.iter().find(|(w, _)| self.eat_kw(w)).map(|k| k.1);
                found.map(Statement::Discard).ok_or_else(|| self.unexpected())
            }
            "lock" => self.lock_table(),
            "declare" => self.declare(),
            "fetch" | "move" => self.fetch_cursor(word == "move"),
            "close" => self.close(),
            "backup" => self.backup(),
            "copy" => self.copy(),
            "runscript" => self.run_script(),
            "create" if self.is_kw_at(1, "function") || (self.is_kw_at(1, "or") && self.is_kw_at(3, "function")) => self.create_function(false),
            "create" if self.is_kw_at(1, "procedure") || (self.is_kw_at(1, "or") && self.is_kw_at(3, "procedure")) => self.create_function(true),
            "create" if self.is_kw_at(1, "aggregate") || (self.is_kw_at(1, "or") && self.is_kw_at(3, "aggregate")) => self.create_aggregate(),
            "drop" if self.is_kw_at(1, "aggregate") => {
                self.i += 2;
                let if_exists = self.eat_kws(&["if", "exists"]);
                let list = self.comma_list(Self::aggregate_ref)?;
                let cascade = self.cascade();
                Ok(Statement::DropFunction { list, if_exists, cascade, kind: RoutineKind::Aggregate })
            }
            "create" if self.is_kw_at(1, "operator") => self.create_operator(),
            "alter" if self.is_kw_at(1, "operator") => self.alter_operator(),
            "drop" if self.is_kw_at(1, "operator") => self.drop_operator(),
            "create" if self.is_kw_at(1, "text") => self.create_text_object(),
            "alter" if self.is_kw_at(1, "text") => self.alter_text_object(),
            "drop" if self.is_kw_at(1, "text") => self.drop_text_object(),
            "do" => self.do_block(),
            "call" => self.call_stmt(),
            "create"
                if self.is_kw_at(1, "trigger")
                    || (self.is_kw_at(1, "constraint") && self.is_kw_at(2, "trigger"))
                    || (self.is_kw_at(1, "or")
                        && (self.is_kw_at(3, "trigger")
                            || (self.is_kw_at(3, "constraint") && self.is_kw_at(4, "trigger")))) =>
            {
                self.create_trigger()
            }
            "drop" if self.is_kw_at(1, "trigger") => self.drop_trigger(),
            "create" if self.is_kw_at(1, "policy") => self.create_policy(),
            "alter" if self.is_kw_at(1, "policy") => self.alter_policy(),
            "drop" if self.is_kw_at(1, "policy") => self.drop_policy(),
            "alter" if self.is_kw_at(1, "trigger") => self.alter_trigger(),
            "drop" if self.is_kw_at(1, "function") || self.is_kw_at(1, "procedure") || self.is_kw_at(1, "routine") => {
                let kind = match self.peek_at(1) {
                    Tok::Word(w) if w == "procedure" => RoutineKind::Procedure,
                    Tok::Word(w) if w == "routine" => RoutineKind::Any,
                    _ => RoutineKind::Function,
                };
                self.i += 2;
                let if_exists = self.eat_kws(&["if", "exists"]);
                let list = self.comma_list(|p| {
                    let name = p.object_name()?;
                    let args = match p.is_op("(") {
                        true => Some(p.drop_args()?.into_iter().filter(|a| a.mode.is_input()).map(|a| a.ty).collect()),
                        false => None,
                    };
                    Ok(FunctionRef { name, args })
                })?;
                let cascade = self.cascade();
                Ok(Statement::DropFunction { list, if_exists, cascade, kind })
            }
            "create"
                if self.is_kw_at(1, "view")
                    || self.is_kw_at(1, "or")
                    || (self.temp_words(1) > 0 && ["view", "recursive"].iter().any(|w| self.is_kw_at(1 + self.temp_words(1), w)))
                    || (self.is_kw_at(1, "recursive") && self.is_kw_at(2, "view")) =>
            {
                self.create_view()
            }
            "drop" if self.is_kw_at(1, "view") => {
                self.i += 2;
                self.drop_view(false)
            }
            "alter" if self.is_kw_at(1, "view") => self.alter_view(false),
            "alter" if self.is_kw_at(1, "table") => self.alter_table(),
            "alter" if self.is_kw_at(1, "index") => self.alter_index(),
            "alter" if self.is_kw_at(1, "sequence") => self.alter_sequence(),
            "create" if self.is_kw_at(1 + self.temp_words(1), "sequence") => {
                let temporary = self.temp_words(1) > 0;
                self.i += 2 + self.temp_words(1);
                let if_not_exists = self.eat_kws(&["if", "not", "exists"]);
                let name = self.object_name()?;
                let options = self.sequence_options(DataType::BigInt, true)?;
                let owned_by = if self.eat_kws(&["owned", "by"]) { self.owned_by()? } else { None };
                Ok(Statement::CreateSequence { name, if_not_exists, temporary, options, owned_by })
            }
            "create" if self.is_kw_at(1, "extension") => self.create_extension(),
            "alter" if self.is_kw_at(1, "extension") => self.alter_extension(),
            "drop" if self.is_kw_at(1, "extension") => self.drop_extension(),
            "create" if self.is_kw_at(1, "collation") => self.create_collation(),
            "drop" if self.is_kw_at(1, "collation") => {
                self.i += 2;
                let if_exists = self.eat_kws(&["if", "exists"]);
                let names = self.comma_list(|p| p.collation_name(true))?;
                let cascade = self.cascade();
                Ok(Statement::DropCollation { names, if_exists, cascade })
            }
            "create" if self.is_kw_at(1, "index") || (self.is_kw_at(1, "unique") && self.is_kw_at(2, "index")) => {
                self.create_index()
            }
            "drop" if self.is_kw_at(1, "sequence") || self.is_kw_at(1, "index") => {
                let sequence = self.is_kw_at(1, "sequence");
                self.i += 2;
                let concurrently = if sequence {
                    self.reject(&["concurrently"])?;
                    false
                } else {
                    self.eat_kw("concurrently")
                };
                let if_exists = self.eat_kws(&["if", "exists"]);
                let names = self.comma_list(Self::object_name)?;
                if sequence {
                    let cascade = self.cascade();
                    return Ok(Statement::DropSequence { names, if_exists, cascade });
                }
                if concurrently && names.len() > 1 {
                    return Err(sql_err_at("0A000", "DROP INDEX CONCURRENTLY does not support dropping multiple objects", names[1].pos()));
                }
                self.reject(&["cascade"])?;
                self.eat_kw("restrict");
                Ok(Statement::DropIndex { names, if_exists, concurrently })
            }
            "create" | "drop" | "alter" if ["role", "user", "group"].iter().any(|w| self.is_kw_at(1, w)) && !self.is_kw_at(2, "mapping") => self.role_statement(&word),
            "grant" | "revoke" => self.grant_or_revoke(word == "grant"),
            "alter" if self.is_kw_at(1, "default") && self.is_kw_at(2, "privileges") => self.default_privileges(),
            "reassign" if self.is_kw_at(1, "owned") => self.reassign_owned(),
            "drop" if self.is_kw_at(1, "owned") => self.drop_owned(),
            "create" | "drop" | "alter" => {
                let Tok::Word(what) = self.peek_at(1).clone() else {
                    self.advance();
                    return Err(self.unexpected());
                };
                Err(self.unsupported(&format!("{} {}", word.to_uppercase(), what.to_uppercase())))
            }
            "set" | "reset" | "show" => self.session_command(),
            "listen" | "unlisten" | "notify" => self.notification(&word),
            "savepoint" => {
                self.advance();
                Ok(Statement::Savepoint(SavepointCommand::Create(self.name()?.text)))
            }
            "release" => {
                self.advance();
                self.eat_kw("savepoint");
                Ok(Statement::Savepoint(SavepointCommand::Release(self.name()?.text)))
            }
            "rollback"
                if self.is_kw_at(1, "to") || (["work", "transaction"].iter().any(|w| self.is_kw_at(1, w)) && self.is_kw_at(2, "to")) =>
            {
                self.advance();
                if !self.eat_kw("work") {
                    self.eat_kw("transaction");
                }
                self.expect_kw("to")?;
                self.eat_kw("savepoint");
                Ok(Statement::Savepoint(SavepointCommand::RollbackTo(self.name()?.text)))
            }
            "begin" | "start" | "commit" | "end" | "rollback" => Err(sql_err_at(
                "0A000",
                format!("{} is not supported as SQL; use Db::begin and Transaction::commit", word.to_uppercase()),
                self.pos(),
            )),
            w if FUTURE_STATEMENTS.contains(&w) => Err(self.unsupported(&word.to_uppercase())),
            _ => Err(self.unexpected()),
        }
    }

    /// INSERT, UPDATE, DELETE albo MERGE (słowo kluczowe jeszcze nieprzeczytane).
    fn data_change(&mut self) -> Result<Statement> {
        match self.peek() {
            Tok::Word(w) if w == "insert" => self.insert().map(Statement::Insert),
            Tok::Word(w) if w == "update" => self.update().map(Statement::Update),
            Tok::Word(w) if w == "delete" => self.delete(),
            Tok::Word(w) if w == "merge" => self.merge().map(|m| Statement::Merge(Box::new(m))),
            _ => Err(self.unexpected()),
        }
    }

    /// `EXPLAIN [ANALYZE]` albo `EXPLAIN (opcja [wartość], ...)`.
    fn explain_options(&mut self) -> Result<ExplainOptions> {
        let mut out = ExplainOptions { analyze: false, costs: true, timing: false, summary: false };
        let (mut timing, mut summary) = (None, None);
        if self.is_op("(") && !self.parenthesized_query() {
            self.advance();
            loop {
                let (name, pos) = (self.peek().clone(), self.pos());
                let (Tok::Word(name) | Tok::Quoted(name)) = name else { return Err(self.unexpected()) };
                match name.as_str() {
                    "verbose" | "settings" | "generic_plan" | "buffers" | "serialize" | "wal" | "memory" | "io" => {
                        return Err(self.unsupported(&format!("EXPLAIN option {}", name.to_uppercase())));
                    }
                    "format" => {
                        self.advance();
                        let value = self.peek().clone();
                        self.advance();
                        match value {
                            Tok::Word(f) | Tok::Quoted(f) | Tok::String(f) if f.eq_ignore_ascii_case("text") => {}
                            Tok::Word(f) | Tok::Quoted(f) | Tok::String(f) if ["xml", "json", "yaml"].contains(&&*f.to_lowercase()) => {
                                return Err(sql_err_at("0A000", format!("EXPLAIN format {} is not supported yet", f.to_uppercase()), pos));
                            }
                            Tok::Word(f) | Tok::Quoted(f) | Tok::String(f) => {
                                return Err(sql_err_at("22023", format!("unrecognized value for EXPLAIN option \"format\": \"{f}\""), pos));
                            }
                            _ => return Err(self.unexpected()),
                        }
                    }
                    "analyze" | "analyse" | "costs" | "timing" | "summary" => {
                        self.advance();
                        let on = self.explain_flag(&name)?;
                        match name.as_str() {
                            "costs" => out.costs = on,
                            "timing" => timing = Some(on),
                            "summary" => summary = Some(on),
                            _ => out.analyze = on,
                        }
                    }
                    _ => return Err(sql_err_at("42601", format!("unrecognized EXPLAIN option \"{name}\""), pos)),
                }
                if !self.eat_op(",") {
                    break;
                }
            }
            self.expect_op(")")?;
        } else {
            out.analyze = self.eat_kw("analyze") || self.eat_kw("analyse");
            self.reject(&["verbose"])?;
        }
        if timing == Some(true) && !out.analyze {
            return Err(sql_err("22023", "EXPLAIN option TIMING requires ANALYZE"));
        }
        out.timing = timing.unwrap_or(out.analyze);
        out.summary = summary.unwrap_or(out.analyze);
        Ok(out)
    }

    /// Wartość opcji włącz/wyłącz; bez wartości znaczy „włącz”.
    fn explain_flag(&mut self, option: &str) -> Result<bool> {
        let (value, pos) = match self.peek() {
            Tok::Op("," | ")") => return Ok(true),
            Tok::Word(v) | Tok::Quoted(v) | Tok::String(v) | Tok::Number(v) => (v.to_lowercase(), self.pos()),
            _ => return Err(self.unexpected()),
        };
        self.advance();
        match value.as_str() {
            "true" | "on" | "1" => Ok(true),
            "false" | "off" | "0" => Ok(false),
            _ => Err(sql_err_at("42601", format!("{option} requires a Boolean value"), pos)),
        }
    }

    fn starts_data_change(&self) -> bool {
        DATA_CHANGES.iter().any(|w| self.is_kw(w))
    }

    /// Instrukcja zaczynająca się od WITH: zapytanie albo zmiana danych.
    fn with_statement(&mut self) -> Result<Statement> {
        let mut list = self.with_list()?;
        if !self.starts_data_change() {
            return Ok(Statement::Select(Box::new(self.select_after(list)?)));
        }
        let main = self.tables.len();
        let body = Box::new(self.data_change()?);
        self.mark_inline(&mut list);
        // Od końca: potrzebne jest to, co czyta główna zmiana albo inne potrzebne zapytanie (stojące dalej).
        let mut read: HashSet<&String> = self.tables[main..].iter().collect();
        for (c, tables) in list.with.iter_mut().zip(&list.tables).rev() {
            c.after = !read.contains(&c.name.text);
            if !c.after {
                read.extend(&self.tables[tables.clone()]);
            }
        }
        let list = Box::new(Select { with: list.with, recursive: list.recursive, ..Select::default() });
        Ok(Statement::With { list, body })
    }

    /// `LISTEN kanał`, `UNLISTEN kanał | *`, `NOTIFY kanał [, 'treść']`.
    fn notification(&mut self, word: &str) -> Result<Statement> {
        self.advance();
        if word == "unlisten" && self.eat_op("*") {
            return Ok(Statement::Unlisten(None));
        }
        let channel = self.name()?.text;
        Ok(match word {
            "listen" => Statement::Listen(channel),
            "unlisten" => Statement::Unlisten(Some(channel)),
            _ => {
                let mut payload = String::new();
                if self.eat_op(",") {
                    let Tok::String(s) = self.peek().clone() else { return Err(self.unexpected()) };
                    self.advance();
                    payload = s;
                }
                Statement::Notify { channel, payload }
            }
        })
    }

    /// `SET`, `RESET`, `SHOW` – ustawienia sesji (wykonuje je [`Session`](crate::Session), nie executor).
    fn session_command(&mut self) -> Result<Statement> {
        if self.eat_kw("show") {
            if self.eat_kws(&["time", "zone"]) {
                return Ok(Statement::Show { name: Name { text: "TimeZone".into(), pos: self.pos() } });
            }
            if self.is_kw("all") {
                let pos = self.pos();
                self.advance();
                return Ok(Statement::Show { name: Name { text: "all".into(), pos } });
            }
            return Ok(Statement::Show { name: self.parameter_name()? });
        }
        if self.eat_kw("reset") {
            if self.eat_kws(&["time", "zone"]) {
                return Ok(Statement::Reset { name: Some(Name { text: "TimeZone".into(), pos: self.pos() }) });
            }
            if self.eat_kw("all") {
                return Ok(Statement::Reset { name: None });
            }
            if self.eat_kw("role") {
                return Ok(Statement::SetRole { session: false, role: None, local: false });
            }
            if self.eat_kws(&["session", "authorization"]) || self.eat_kw("session_authorization") {
                return Ok(Statement::SetRole { session: true, role: None, local: false });
            }
            return Ok(Statement::Reset { name: Some(self.parameter_name()?) });
        }
        self.expect_kw("set")?;
        if self.eat_kw("constraints") {
            return self.set_constraints();
        }
        let local = self.eat_kw("local");
        if !local && self.is_kw("session") && !self.is_kw_at(1, "authorization") && !self.is_kw_at(1, "characteristics") {
            self.advance();
        }
        if self.eat_kws(&["time", "zone"]) {
            let values = self.zone_value()?.into_iter().map(SetArg::String).collect();
            return Ok(Statement::Set { name: Name { text: "TimeZone".into(), pos: self.pos() }, values, local });
        }
        if self.eat_kw("schema") {
            let pos = self.pos();
            let Tok::String(s) = self.peek().clone() else { return Err(self.unexpected()) };
            self.advance();
            return Ok(Statement::Set { name: Name { text: "search_path".into(), pos }, values: vec![SetArg::String(s)], local });
        }
        for special in [&["transaction"][..], &["session", "characteristics"], &["names"]] {
            if special.iter().enumerate().all(|(n, kw)| self.is_kw_at(n, kw)) {
                return Err(self.unsupported(&format!("SET {}", special.join(" ").to_uppercase())));
            }
        }
        let authorization = self.eat_kws(&["session", "authorization"]);
        if authorization || self.is_kw("role") || self.is_kw("session_authorization") {
            return self.set_role(authorization, local);
        }
        let name = self.parameter_name()?;
        if !self.eat_kw("to") {
            self.expect_op("=")?;
        }
        if self.eat_kw("default") {
            return Ok(Statement::Set { name, values: Vec::new(), local });
        }
        let values = self.comma_list(Self::set_arg)?;
        Ok(Statement::Set { name, values, local })
    }

    fn set_arg(&mut self) -> Result<SetArg> {
        let negative = self.eat_op("-");
        let v = match self.peek().clone() {
            Tok::Number(n) => SetArg::String(if negative { format!("-{n}") } else { n }),
            Tok::String(s) if !negative => SetArg::String(s),
            Tok::Word(s) | Tok::Quoted(s) if !negative => SetArg::Ident(s),
            _ => return Err(self.unexpected()),
        };
        self.advance();
        Ok(v)
    }

    /// Wartość `SET TIME ZONE`: nazwa, liczba godzin, `INTERVAL '...' [HOUR TO MINUTE]`; `LOCAL` i `DEFAULT` = pusta lista.
    fn zone_value(&mut self) -> Result<Vec<String>> {
        if self.eat_kw("local") || self.eat_kw("default") {
            return Ok(Vec::new());
        }
        if !self.eat_kw("interval") {
            return Ok(vec![self.option_value()?]);
        }
        let precision = if self.is_op("(") { Some(self.precision()?) } else { None };
        let pos = self.pos();
        let Tok::String(s) = self.peek().clone() else { return Err(self.unexpected()) };
        self.advance();
        let to = self.interval_fields(precision)?;
        if !matches!(to, DataType::Interval(IntervalFields::All | IntervalFields::Hour | IntervalFields::HourToMinute, _)) {
            return Err(sql_err_at("42601", "time zone interval must be HOUR or HOUR TO MINUTE", pos));
        }
        let v = super::types::parse_text(&s, to).map_err(|e| e.or_at(pos))?;
        Ok(vec![format!("INTERVAL '{v}'")])
    }

    /// Wartość ustawienia albo parametru `WITH`: liczba (także ujemna), napis albo słowo.
    fn option_value(&mut self) -> Result<String> {
        let negative = self.eat_op("-");
        let v = match self.peek().clone() {
            Tok::Number(n) => n,
            Tok::String(s) | Tok::Word(s) | Tok::Quoted(s) if !negative => s,
            _ => return Err(self.unexpected()),
        };
        self.advance();
        Ok(if negative { format!("-{v}") } else { v })
    }

    /// Nazwa parametru: słowa (także kluczowe) połączone kropką, np. `hnsw.ef_search`.
    fn parameter_name(&mut self) -> Result<Name> {
        let pos = self.pos();
        let mut text = String::new();
        loop {
            match self.peek().clone() {
                Tok::Word(w) | Tok::Quoted(w) => text.push_str(&w),
                _ => return Err(self.unexpected()),
            }
            self.advance();
            if !self.eat_op(".") {
                return Ok(Name { text, pos });
            }
            text.push('.');
        }
    }

    /// `complete`: w samodzielnej instrukcji dozwolone jest też `AS typ`.
    fn sequence_options(&mut self, mut ty: DataType, complete: bool) -> Result<SequenceOptions> {
        let pos = self.pos();
        let (mut increment, mut start, mut min, mut max, mut cycle) = (1, None, None, None, false);
        loop {
            if complete && self.eat_kw("as") {
                ty = match self.type_name()? {
                    TypeName::Builtin(t) if t.is_int() => t,
                    _ => return Err(sql_err_at("22023", "sequence type must be smallint, integer, or bigint", pos)),
                };
            } else if self.eat_kw("start") {
                self.eat_kw("with");
                start = Some(self.signed_integer()?);
            } else if self.eat_kw("increment") {
                self.eat_kw("by");
                increment = self.signed_integer()?;
            } else if self.eat_kw("minvalue") {
                min = Some(self.signed_integer()?);
            } else if self.eat_kw("maxvalue") {
                max = Some(self.signed_integer()?);
            } else if self.eat_kw("cycle") {
                cycle = true;
            } else if self.eat_kws(&["no", "cycle"]) {
                cycle = false;
            } else if self.eat_kws(&["no", "minvalue"]) {
                min = None;
            } else if self.eat_kws(&["no", "maxvalue"]) {
                max = None;
            } else if self.eat_kw("cache") {
                // stan sekwencji i tak jest w pamięci, więc CACHE niczego nie zmienia
                if self.signed_integer()? < 1 {
                    return Err(sql_err_at("22023", "CACHE must be greater than zero", pos));
                }
            } else if !complete && self.eat_kws(&["sequence", "name"]) {
                self.sequence_name = Some(self.object_name()?);
            } else if !complete && (self.eat_kw("logged") || self.eat_kw("unlogged")) {
                // każda sekwencja przechodzi przez WAL
            } else {
                break;
            }
        }
        let invalid = |msg: String| Err(sql_err_at("22023", msg, pos));
        if increment == 0 {
            return invalid("INCREMENT must not be zero".into());
        }
        let (low, high) = match ty {
            DataType::SmallInt => (i16::MIN.into(), i16::MAX.into()),
            DataType::Integer => (i32::MIN.into(), i32::MAX.into()),
            _ => (i64::MIN, i64::MAX),
        };
        let (min, max) = match increment > 0 {
            true => (min.unwrap_or(1), max.unwrap_or(high)),
            false => (min.unwrap_or(low), max.unwrap_or(-1)),
        };
        let start = start.unwrap_or(if increment > 0 { min } else { max });
        if min < low || max > high {
            return invalid(format!("sequence bounds are out of range for type {ty}"));
        }
        if min >= max {
            return invalid(format!("MINVALUE ({min}) must be less than MAXVALUE ({max})"));
        }
        if !(min..=max).contains(&start) {
            return invalid(format!("START value ({start}) must be between MINVALUE ({min}) and MAXVALUE ({max})"));
        }
        Ok(SequenceOptions { increment, min, max, start, cycle })
    }

    fn create_schema(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_not_exists = self.eat_kws(&["if", "not", "exists"]);
        // bez nazwy schemat nazywa się jak jego właściciel
        let name = if self.is_kw("authorization") { None } else { Some(self.name()?) };
        let owner = if self.eat_kw("authorization") { Some(self.role_spec()?) } else { None };
        if self.peek() != &Tok::Eof && !self.is_op(";") {
            return Err(self.unsupported("CREATE SCHEMA with embedded statements"));
        }
        Ok(Statement::CreateSchema { name, if_not_exists, owner })
    }

    fn drop_schema(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let names = self.comma_list(Self::name)?;
        let cascade = self.cascade();
        Ok(Statement::DropSchema { names, if_exists, cascade })
    }

    fn alter_schema(&mut self) -> Result<Statement> {
        self.i += 2;
        let name = self.name()?;
        if self.eat_kws(&["rename", "to"]) {
            let new_name = self.name()?;
            return Ok(Statement::AlterSchemaRename { name, new_name });
        }
        if let Some(to) = self.owner_to()? {
            return Ok(Statement::Owner { on: CommentOn::Schema(name), if_exists: false, to });
        }
        Err(self.unsupported("this form of ALTER SCHEMA"))
    }

    /// `OWNER TO rola`
    fn owner_to(&mut self) -> Result<Option<RoleSpec>> {
        if self.eat_kws(&["owner", "to"]) { self.role_spec().map(Some) } else { Ok(None) }
    }

    /// `(nazwa [= wartość], ...)` przy tabeli, indeksie albo kolumnie: podpowiedzi dla sposobu zapisu w PostgreSQL. `known` = nazwy, które
    /// tam istnieją; `values` = czy mogą mieć wartości (`SET`, a nie `RESET`).
    fn storage_parameters(&mut self, known: &[&str], values: bool) -> Result<()> {
        self.expect_op("(")?;
        let names = self.comma_list(|p| {
            let mut n = p.name()?;
            if p.eat_op(".") {
                n = Name { text: format!("{}.{}", n.text, p.name()?.text), pos: n.pos };
            }
            let value = if values && p.eat_op("=") { Some(p.option_value()?) } else { None };
            let base = n.text.strip_prefix("toast.").unwrap_or(&n.text);
            if base == "oids" {
                return match value.as_deref() {
                    Some("false" | "off" | "0") => Ok(n.text),
                    _ => Err(sql_err_at("0A000", "tables declared WITH OIDS are not supported", n.pos)),
                };
            }
            if !known.contains(&base) && !(base.starts_with("autovacuum_") && known.contains(&"autovacuum_")) {
                return Err(sql_err_at("22023", format!("unrecognized parameter \"{}\"", n.text), n.pos));
            }
            Ok(n.text)
        })?;
        self.expect_op(")")?;
        self.ignore(&format!("storage parameter {}", names.join(", ")), OWN_STORAGE);
        Ok(())
    }

    /// `USING heap`, `WITH (...)`, `WITHOUT OIDS` za definicją tabeli.
    fn table_storage(&mut self) -> Result<()> {
        if self.is_kw("using") && self.is_kw_at(1, "heap") {
            self.i += 2;
        }
        self.reject(&["using"])?;
        if self.is_kw("with") && matches!(self.peek_at(1), Tok::Op("(")) {
            self.advance();
            self.storage_parameters(TABLE_PARAMETERS, true)?;
        }
        self.eat_kws(&["without", "oids"]);
        self.reject(&["with", "without"])
    }

    fn tablespace(&mut self) -> Result<bool> {
        if !self.eat_kw("tablespace") {
            return Ok(false);
        }
        self.name()?;
        self.ignore("TABLESPACE", ONE_FILE);
        Ok(true)
    }

    fn included(&mut self) -> Result<Vec<Name>> {
        if self.eat_kw("include") { self.names() } else { Ok(Vec::new()) }
    }

    /// `PRIMARY KEY USING INDEX nazwa` i `UNIQUE USING INDEX nazwa`; `false` = stoi tu coś innego.
    fn existing_index(&mut self, t: &mut CreateTable, name: &Option<Name>, primary: bool) -> Result<bool> {
        if !self.eat_kws(&["using", "index"]) {
            return Ok(false);
        }
        let index = self.name()?;
        t.from_index = Some(FromIndex { name: name.clone(), index, primary, defer: self.deferral()? });
        Ok(true)
    }

    /// `WITH (...)` i `USING INDEX TABLESPACE` za kluczem głównym albo UNIQUE.
    fn key_storage(&mut self) -> Result<()> {
        if self.is_kw("with") && matches!(self.peek_at(1), Tok::Op("(")) {
            self.advance();
            self.storage_parameters(INDEX_PARAMETERS, true)?;
        }
        if self.is_kw_at(1, "index") && self.is_kw_at(2, "tablespace") && self.eat_kws(&["using", "index"]) {
            self.tablespace()?;
        }
        self.reject(&["using"])
    }

    /// `[schemat.]tabela.kolumna`
    fn column_path(&mut self) -> Result<(Option<ObjectName>, Name)> {
        let mut path = vec![self.name()?];
        while self.eat_op(".") {
            path.push(self.name()?);
        }
        let column = path.pop().expect("at least one name");
        match (path.pop(), path.pop()) {
            (None, _) => Ok((None, column)),
            (Some(table), None) => Ok((Some(ObjectName::unqualified(table)), column)),
            (Some(table), Some(schema)) if path.is_empty() => Ok((Some(ObjectName::qualified(schema, table)), column)),
            _ => Err(self.unsupported("a column name with a database name")),
        }
    }

    /// Reszta `OWNED BY`: `NONE` albo kolumna.
    fn owned_by(&mut self) -> Result<OwnedBy> {
        let pos = self.pos();
        match self.column_path()? {
            (None, n) if n.text == "none" => Ok(None),
            (None, _) => Err(sql_err_at("42601", "invalid OWNED BY option", pos).with_hint("Specify OWNED BY table.column or OWNED BY NONE.")),
            (Some(table), column) => Ok(Some((table, column))),
        }
    }

    /// `CREATE STATISTICS [IF NOT EXISTS] [nazwa] [(rodzaje)] ON wyrażenia FROM tabela`: planer liczy szacunki z drzew, bez statystyk.
    fn create_statistics(&mut self) -> Result<Statement> {
        self.i += 2;
        self.eat_kws(&["if", "not", "exists"]);
        if !self.is_op("(") && !self.is_kw("on") {
            self.object_name()?;
        }
        if self.is_op("(") {
            self.names()?;
        }
        self.expect_kw("on")?;
        self.comma_list(Self::expr)?;
        self.expect_kw("from")?;
        let table = self.object_name()?;
        self.ignore("CREATE STATISTICS", OWN_ESTIMATES);
        Ok(Statement::NoEffect { on: Some(CommentOn::Table(table)), if_exists: false })
    }

    /// `COMMENT ON obiekt IS 'tekst' | NULL`.
    fn comment_on(&mut self) -> Result<Statement> {
        self.advance();
        self.expect_kw("on")?;
        let (pos, Tok::Word(kind)) = (self.pos(), self.peek().clone()) else { return Err(self.unexpected()) };
        self.advance();
        let on = match kind.as_str() {
            "table" => CommentOn::Table(self.object_name()?),
            "view" => CommentOn::View(self.object_name()?),
            "materialized" if self.eat_kw("view") => CommentOn::MatView(self.object_name()?),
            "index" => CommentOn::Index(self.object_name()?),
            "sequence" => CommentOn::Sequence(self.object_name()?),
            "schema" => CommentOn::Schema(self.name()?),
            "type" => CommentOn::Type(self.object_name()?),
            "domain" => CommentOn::Domain(self.object_name()?),
            "collation" => CommentOn::Collation(self.collation_name(false)?),
            "column" => {
                match self.column_path()? {
                    (None, column) => return Err(sql_err_at("42601", "column name must be qualified", column.pos)),
                    (Some(table), column) => CommentOn::Column(table, column),
                }
            }
            "constraint" => {
                let name = self.name()?;
                self.expect_kw("on")?;
                // tabela może się nazywać `domain`
                match self.is_kw("domain") && !self.is_kw_at(1, "is") {
                    true => {
                        self.advance();
                        CommentOn::DomainConstraint(name, self.object_name()?)
                    }
                    false => CommentOn::Constraint(name, self.object_name()?),
                }
            }
            "trigger" => {
                let name = self.name()?;
                self.expect_kw("on")?;
                CommentOn::Trigger(name, self.object_name()?)
            }
            "function" | "procedure" | "routine" => {
                let kind = match kind.as_str() {
                    "function" => RoutineKind::Function,
                    "procedure" => RoutineKind::Procedure,
                    _ => RoutineKind::Any,
                };
                let name = self.object_name()?;
                let args = match self.is_op("(") {
                    true => Some(self.drop_args()?.into_iter().filter(|a| a.mode.is_input()).map(|a| a.ty).collect()),
                    false => None,
                };
                CommentOn::Routine(FunctionRef { name, args }, kind)
            }
            "extension" => {
                let name = self.name()?;
                if super::extension::is_built_in(&name.text) {
                    self.expect_kw("is")?;
                    if !self.eat_kw("null") {
                        self.string_lit()?;
                    }
                    self.ignore("COMMENT ON EXTENSION", "a built-in extension has no stored description");
                    return Ok(Statement::NoEffect { on: None, if_exists: false });
                }
                CommentOn::Extension(name)
            }
            "aggregate" => CommentOn::Routine(self.aggregate_ref()?, RoutineKind::Aggregate),
            "operator" if !self.is_kw("class") && !self.is_kw("family") => CommentOn::Operator(self.operator_ref()?),
            "text" => {
                let what = self.text_object("COMMENT ON")?;
                CommentOn::Text(what, self.object_name()?)
            }
            "role" => CommentOn::Role(self.role_spec()?),
            "policy" => {
                let name = self.name()?;
                self.expect_kw("on")?;
                CommentOn::Policy(name, self.object_name()?)
            }
            "access" | "cast" | "conversion" | "database" | "event" | "foreign" | "language" | "large" | "operator"
            | "procedural" | "property" | "publication" | "rule" | "server" | "statistics" | "subscription" | "tablespace" | "transform" => {
                return Err(sql_err_at("0A000", format!("COMMENT ON {} is not supported", kind.to_uppercase()), pos));
            }
            _ => {
                self.i -= 1;
                return Err(self.unexpected());
            }
        };
        self.expect_kw("is")?;
        let text = match self.eat_kw("null") {
            true => None,
            false => Some(self.string_lit()?).filter(|t| !t.is_empty()),
        };
        Ok(Statement::Comment { on, text })
    }

    fn string_lit(&mut self) -> Result<String> {
        let Tok::String(s) = self.peek().clone() else { return Err(self.unexpected()) };
        self.advance();
        Ok(s)
    }

    fn create_type(&mut self) -> Result<Statement> {
        self.i += 2;
        let name = self.object_name()?;
        let defined = self.eat_kw("as");
        if defined && self.eat_op("(") {
            let attributes = if self.is_op(")") { Vec::new() } else { self.comma_list(Self::attribute)? };
            self.expect_op(")")?;
            return Ok(Statement::CreateComposite { name, attributes });
        }
        if defined && self.eat_kw("range") {
            return self.create_range(name);
        }
        if !defined || !self.eat_kw("enum") {
            return Err(self.unsupported("this form of CREATE TYPE (only ENUM, composite and range types are supported)"));
        }
        self.expect_op("(")?;
        let labels = if self.eat_op(")") {
            Vec::new()
        } else {
            let list = self.comma_list(Self::string_lit)?;
            self.expect_op(")")?;
            list
        };
        Ok(Statement::CreateType { name, labels })
    }

    fn create_range(&mut self, name: ObjectName) -> Result<Statement> {
        let mut subtype = None;
        let [mut opclass, mut collation, mut canonical, mut diff, mut multirange] = [const { None }; 5];
        self.expect_op("(")?;
        loop {
            // `collation` jest słowem zastrzeżonym
            let pos = self.pos();
            let key = if self.eat_kw("collation") { Name { text: "collation".into(), pos } } else { self.name()? };
            self.expect_op("=")?;
            let slot = match key.text.as_str() {
                "subtype" if subtype.is_none() => {
                    subtype = Some(self.type_name()?);
                    None
                }
                "subtype" => return Err(sql_err_at("42601", "conflicting or redundant options", key.pos)),
                "subtype_opclass" => Some(&mut opclass),
                "collation" => Some(&mut collation),
                "canonical" => Some(&mut canonical),
                "subtype_diff" => Some(&mut diff),
                "multirange_type_name" => Some(&mut multirange),
                other => return Err(sql_err_at("42601", format!("type attribute \"{other}\" not recognized"), key.pos)),
            };
            if let Some(slot) = slot {
                if slot.is_some() {
                    return Err(sql_err_at("42601", "conflicting or redundant options", key.pos));
                }
                *slot = Some(self.step_name()?);
            }
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op(")")?;
        let subtype = subtype.ok_or_else(|| sql_err_at("42601", "type attribute \"subtype\" is required", name.pos()))?;
        Ok(Statement::CreateRange(Box::new(CreateRange { name, subtype, opclass, collation, canonical, diff, multirange })))
    }

    /// Nawias z listą kolumn, a nie z zapytaniem.
    fn eat_insert_columns(&mut self) -> bool {
        !self.parenthesized_query() && self.eat_op("(")
    }

    fn attribute(&mut self) -> Result<AttributeSpec> {
        let name = self.name()?;
        let ty = self.type_name()?;
        let collation = if self.eat_kw("collate") { Some(self.collation_name(true)?) } else { None };
        Ok(AttributeSpec { name, ty, collation })
    }

    fn attribute_action(&mut self) -> Result<AttributeAction> {
        let action = if self.eat_kws(&["add", "attribute"]) {
            AttributeAction::Add(self.attribute()?)
        } else if self.eat_kws(&["drop", "attribute"]) {
            let if_exists = self.eat_kws(&["if", "exists"]);
            let name = self.name()?;
            return Ok(AttributeAction::Drop { name, if_exists, cascade: self.cascade() });
        } else if self.eat_kws(&["alter", "attribute"]) {
            let name = self.name()?;
            self.eat_kws(&["set", "data"]);
            self.expect_kw("type")?;
            let ty = self.type_name()?;
            let collation = if self.eat_kw("collate") { Some(self.collation_name(true)?) } else { None };
            AttributeAction::Alter(AttributeSpec { name, ty, collation })
        } else {
            return Err(self.unexpected());
        };
        self.cascade();
        Ok(action)
    }

    fn alter_type(&mut self) -> Result<Statement> {
        self.i += 2;
        let name = self.object_name()?;
        if matches!(self.peek(), Tok::Word(w) if matches!(w.as_str(), "add" | "drop" | "alter")) && self.is_kw_at(1, "attribute") {
            let actions = self.comma_list(Self::attribute_action)?;
            return Ok(Statement::AlterType { name, action: AlterTypeAction::Attributes(actions) });
        }
        if self.eat_kws(&["rename", "attribute"]) {
            let old = self.name()?;
            self.expect_kw("to")?;
            let new = self.name()?;
            self.cascade();
            return Ok(Statement::AlterType { name, action: AlterTypeAction::RenameAttribute { old, new } });
        }
        if self.eat_kws(&["add", "value"]) {
            let if_not_exists = self.eat_kws(&["if", "not", "exists"]);
            let label = self.string_lit()?;
            let position = if self.eat_kw("before") {
                Some((true, self.string_lit()?))
            } else if self.eat_kw("after") {
                Some((false, self.string_lit()?))
            } else {
                None
            };
            Ok(Statement::AlterType { name, action: AlterTypeAction::AddValue { label, if_not_exists, position } })
        } else if self.eat_kws(&["rename", "value"]) {
            let old = self.string_lit()?;
            self.expect_kw("to")?;
            let new = self.string_lit()?;
            Ok(Statement::AlterType { name, action: AlterTypeAction::RenameValue { old, new } })
        } else if self.eat_kws(&["rename", "to"]) {
            let new_name = self.name()?;
            Ok(Statement::AlterType { name, action: AlterTypeAction::RenameTo(new_name) })
        } else if self.eat_kws(&["set", "schema"]) {
            let schema = self.name()?;
            Ok(Statement::SetSchema { kind: SchemaObjKind::Type, name, args: None, if_exists: false, schema })
        } else if let Some(to) = self.owner_to()? {
            Ok(Statement::Owner { on: CommentOn::Type(name), if_exists: false, to })
        } else {
            Err(self.unsupported("this form of ALTER TYPE"))
        }
    }

    fn drop_type(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let names = self.comma_list(Self::object_name)?;
        let cascade = self.cascade();
        Ok(Statement::DropType { names, if_exists, cascade })
    }

    fn create_domain(&mut self) -> Result<Statement> {
        self.i += 2;
        let name = self.object_name()?;
        self.eat_kw("as");
        let ty = self.type_name()?;
        let mut collation = None;
        let mut default = None;
        let mut not_null = false;
        let mut nullable = false;
        let mut checks = Vec::new();
        let conflict = |pos| sql_err_at("42601", "conflicting NULL/NOT NULL declarations", pos);
        while self.peek() != &Tok::Eof && !self.is_op(";") {
            let pos = self.pos();
            if self.eat_kw("collate") {
                if collation.replace(self.collation_name(true)?).is_some() {
                    return Err(sql_err_at("42601", "multiple COLLATE clauses specified for domain", pos));
                }
                continue;
            }
            if self.eat_kw("default") {
                let start = self.pos();
                let (e, _) = self.without_subqueries("domain DEFAULT expression", |p| p.expr_bp(bp::RANGE))?;
                let end = self.toks[self.i - 1].end;
                if default.replace((e, self.sql[start..end].to_string())).is_some() {
                    return Err(sql_err_at("42601", "multiple default values specified for domain", pos));
                }
                continue;
            }
            let cname = self.eat_kw("constraint").then(|| self.name()).transpose()?;
            if self.eat_kws(&["not", "null"]) {
                if nullable {
                    return Err(conflict(pos));
                }
                not_null = true;
            } else if self.eat_kw("null") {
                if not_null {
                    return Err(conflict(pos));
                }
                nullable = true;
            } else if self.eat_kw("check") {
                self.expect_op("(")?;
                let start = self.pos();
                let e = self.without_subqueries("domain check constraint", Self::expr)?;
                let text = self.sql[start..self.toks[self.i - 1].end].to_string();
                self.expect_op(")")?;
                if self.is_kw("no") {
                    return Err(self.unsupported("NO INHERIT"));
                }
                checks.push((cname, e, text));
            } else {
                return Err(self.unexpected());
            }
            if self.is_kw("deferrable") || (self.is_kw("not") && self.is_kw_at(1, "deferrable")) {
                return Err(self.unsupported("DEFERRABLE"));
            }
        }
        Ok(Statement::CreateDomain { name, ty, collation, default, not_null, checks })
    }

    fn alter_domain(&mut self) -> Result<Statement> {
        self.i += 2;
        let name = self.object_name()?;
        let action = if self.eat_kws(&["set", "default"]) {
            let start = self.pos();
            let e = self.without_subqueries("domain DEFAULT expression", Self::expr)?;
            let text = self.sql[start..self.toks[self.i - 1].end].to_string();
            AlterDomainAction::SetDefault(e, text)
        } else if self.eat_kws(&["drop", "default"]) {
            AlterDomainAction::DropDefault
        } else if self.eat_kws(&["set", "not", "null"]) {
            AlterDomainAction::SetNotNull
        } else if self.eat_kws(&["drop", "not", "null"]) {
            AlterDomainAction::DropNotNull
        } else if self.eat_kws(&["set", "schema"]) {
            let schema = self.name()?;
            return Ok(Statement::SetSchema { kind: SchemaObjKind::Domain, name, args: None, if_exists: false, schema });
        } else if self.eat_kws(&["rename", "constraint"]) {
            let old = self.name()?;
            self.expect_kw("to")?;
            let new = self.name()?;
            AlterDomainAction::RenameConstraint { old, new }
        } else if self.eat_kws(&["rename", "to"]) {
            AlterDomainAction::RenameTo(self.name()?)
        } else if self.eat_kws(&["validate", "constraint"]) {
            AlterDomainAction::ValidateConstraint(self.name()?)
        } else if self.eat_kws(&["drop", "constraint"]) {
            let if_exists = self.eat_kws(&["if", "exists"]);
            let cname = self.name()?;
            let cascade = self.cascade();
            AlterDomainAction::DropConstraint { name: cname, if_exists, cascade }
        } else if self.eat_kw("add") {
            let cname = self.eat_kw("constraint").then(|| self.name()).transpose()?;
            let kind = if self.eat_kws(&["not", "null"]) {
                DomainConstraintKind::NotNull
            } else if self.eat_kw("null") {
                DomainConstraintKind::Null
            } else if self.eat_kw("check") {
                self.expect_op("(")?;
                let start = self.pos();
                let e = self.without_subqueries("domain check constraint", Self::expr)?;
                let text = self.sql[start..self.toks[self.i - 1].end].to_string();
                self.expect_op(")")?;
                if self.is_kw("no") {
                    return Err(self.unsupported("NO INHERIT"));
                }
                DomainConstraintKind::Check(e, text)
            } else {
                return Err(self.unexpected());
            };
            let not_valid = self.eat_kws(&["not", "valid"]);
            AlterDomainAction::AddConstraint { constraint: DomainConstraint { name: cname, kind }, not_valid }
        } else if let Some(to) = self.owner_to()? {
            return Ok(Statement::Owner { on: CommentOn::Domain(name), if_exists: false, to });
        } else {
            return Err(self.unsupported("this form of ALTER DOMAIN"));
        };
        Ok(Statement::AlterDomain { name, action })
    }

    fn drop_domain(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let names = self.comma_list(Self::object_name)?;
        let cascade = self.cascade();
        Ok(Statement::DropDomain { names, if_exists, cascade })
    }

    fn alter_collation(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let name = self.collation_name(true)?;
        if self.eat_kws(&["set", "schema"]) {
            let schema = self.name()?;
            return Ok(Statement::SetSchema { kind: SchemaObjKind::Collation, name, args: None, if_exists, schema });
        }
        if let Some(to) = self.owner_to()? {
            return Ok(Statement::Owner { on: CommentOn::Collation(name), if_exists, to });
        }
        Err(self.unsupported("this form of ALTER COLLATION"))
    }

    fn alter_routine(&mut self) -> Result<Statement> {
        let kind = match self.peek_at(1) {
            Tok::Word(w) if w == "procedure" => SchemaObjKind::Procedure,
            Tok::Word(w) if w == "aggregate" => SchemaObjKind::Aggregate,
            Tok::Word(w) if w == "routine" => SchemaObjKind::Routine,
            _ => SchemaObjKind::Function,
        };
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let (name, args) = if kind == SchemaObjKind::Aggregate {
            let target = self.aggregate_ref()?;
            (target.name, target.args)
        } else {
            let name = self.object_name()?;
            let args = match self.is_op("(") {
                true => Some(self.drop_args()?.into_iter().filter(|a| a.mode.is_input()).map(|a| a.ty).collect()),
                false => None,
            };
            (name, args)
        };
        if self.eat_kws(&["set", "schema"]) {
            let schema = self.name()?;
            return Ok(Statement::SetSchema { kind, name, args, if_exists, schema });
        }
        let kind = match kind {
            SchemaObjKind::Procedure => RoutineKind::Procedure,
            SchemaObjKind::Aggregate => RoutineKind::Aggregate,
            SchemaObjKind::Routine => RoutineKind::Any,
            _ => RoutineKind::Function,
        };
        let target = FunctionRef { name, args };
        if !if_exists && self.eat_kws(&["rename", "to"]) {
            return Ok(Statement::RenameRoutine { target, kind, to: self.name()? });
        }
        if let Some(to) = self.owner_to()? {
            return Ok(Statement::Owner { on: CommentOn::Routine(target, kind), if_exists, to });
        }
        let mut options = RoutineOptions::default();
        let first = self.i;
        while kind != RoutineKind::Aggregate && self.routine_option(kind == RoutineKind::Procedure, None, &mut options)? {}
        if self.i == first {
            return Err(self.unsupported("this form of ALTER FUNCTION/PROCEDURE"));
        }
        self.eat_kw("restrict");
        Ok(Statement::AlterRoutine { target, kind, if_exists, options })
    }

    fn create_collation(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_not_exists = self.eat_kws(&["if", "not", "exists"]);
        let name = self.collation_name(true)?;
        let (from, options) = if self.eat_kw("from") {
            (Some(self.collation_name(false)?), Vec::new())
        } else {
            self.expect_op("(")?;
            let opts = if self.eat_op(")") {
                Vec::new()
            } else {
                let list = self.comma_list(|p| {
                    let key = p.name()?;
                    let val = if p.eat_op("=") { p.option_value()? } else { "true".into() };
                    Ok((key, val))
                })?;
                self.expect_op(")")?;
                list
            };
            (None, opts)
        };
        Ok(Statement::CreateCollation { name, if_not_exists, from, options })
    }

    fn create_index(&mut self) -> Result<Statement> {
        self.advance();
        let unique = self.eat_kw("unique");
        self.advance();
        let concurrently = self.eat_kw("concurrently");
        let if_not_exists = self.eat_kws(&["if", "not", "exists"]);
        let name = if self.is_kw("on") { None } else { Some(self.name()?) };
        self.expect_kw("on")?;
        let (table, only) = self.only_table()?;
        let mut method = AccessMethod::BTree;
        let mut hash = None;
        if self.eat_kw("using") {
            let m = self.name()?;
            match m.text.as_str() {
                "btree" => {}
                "gin" => method = AccessMethod::Gin,
                "hnsw" => method = AccessMethod::Hnsw,
                "hash" => hash = Some(m.pos),
                "gist" => method = AccessMethod::Gist,
                "spgist" | "brin" | "ivfflat" => {
                    return Err(sql_err_at("0A000", format!("index method \"{}\" is not supported yet", m.text), m.pos));
                }
                _ => return Err(sql_err_at("42704", format!("access method \"{}\" does not exist", m.text), m.pos)),
            }
        }
        self.expect_op("(")?;
        let IndexKeys { parts, opclasses, collations, options } = self.index_keys(None)?;
        self.expect_op(")")?;
        let include = self.included()?;
        let nulls_equal = self.nulls_equal()?;
        if let Some(pos) = hash {
            // to samo wolno, co w PostgreSQL, a szuka tego samego B+drzewo
            let limit = match () {
                _ if unique => Some("unique indexes"),
                _ if !include.is_empty() => Some("included columns"),
                _ if parts.len() > 1 => Some("multicolumn indexes"),
                _ if options[0].0 => Some("ASC/DESC options"),
                _ if options[0].1 => Some("NULLS FIRST/LAST options"),
                _ => None,
            };
            if let Some(limit) = limit {
                return Err(sql_err_at("0A000", format!("access method \"hash\" does not support {limit}"), pos));
            }
            self.ignore("USING hash", "the index is built as a B-tree, which finds the same rows");
        }
        let mut with = Vec::new();
        if method == AccessMethod::Hnsw && self.eat_kw("with") {
            self.expect_op("(")?;
            with = self.comma_list(|p| {
                let n = p.name()?;
                let v = if p.eat_op("=") { Some(p.option_value()?) } else { None };
                Ok((n, v))
            })?;
            self.expect_op(")")?;
        }
        if method != AccessMethod::Hnsw && self.eat_kw("with") {
            self.storage_parameters(INDEX_PARAMETERS, true)?;
        }
        self.tablespace()?;
        let predicate = match self.eat_kw("where") {
            true => {
                let start = self.pos();
                let e = self.without_subqueries("index predicate", Self::expr)?;
                Some((e, self.sql[start..self.toks[self.i - 1].end].to_string()))
            }
            false => None,
        };
        Ok(Statement::CreateIndex { name, if_not_exists, concurrently, unique, table, only, method, parts, options, include, nulls_equal, opclasses, collations, with, predicate })
    }

    /// Części klucza indeksu; przy `EXCLUDE` każda ma za sobą `WITH operator`.
    fn index_keys(&mut self, mut operators: Option<&mut Vec<(gist::Op, usize)>>) -> Result<IndexKeys> {
        let mut keys = IndexKeys::default();
        keys.parts = self.comma_list(|p| {
            let part = p.index_part()?;
            keys.collations.push(if p.eat_kw("collate") { Some(p.collation_name(false)?) } else { None });
            // klasa operatorów: nazwa, która nie jest ASC/DESC/NULLS
            let named = match p.peek() {
                Tok::Word(w) => !["asc", "desc", "nulls"].contains(&w.as_str()) && !RESERVED.contains(&w.as_str()),
                Tok::Quoted(_) => true,
                _ => false,
            };
            keys.opclasses.push(if named { Some(p.operator_class()?) } else { None });
            match keys.opclasses.last() {
                Some(Some(n)) if matches!(n.text.as_str(), "gist_trgm_ops" | "gist_hstore_ops" | "gist_ltree_ops" | "gist__ltree_ops") && p.is_op("(") => p.signature_length()?,
                _ if p.is_op("(") => return Err(p.unsupported("operator class parameters")),
                _ => {}
            }
            let asc = p.eat_kw("asc");
            let desc = !asc && p.eat_kw("desc");
            let nulls_first = if p.eat_kw("nulls") {
                if p.eat_kw("first") {
                    true
                } else {
                    p.expect_kw("last")?;
                    false
                }
            } else {
                desc // jak w PostgreSQL: NULL jest „największy”
            };
            keys.options.push((desc, nulls_first));
            if let Some(list) = &mut operators {
                p.expect_kw("with")?;
                list.push(p.exclusion_operator()?);
            }
            Ok(part)
        })?;
        Ok(keys)
    }

    /// `(siglen = 32)`: rozmiar podpisu w prawdziwym indeksie GiST. Sprawdzamy go, ale nasz indeks nie ma podpisów.
    fn signature_length(&mut self) -> Result<()> {
        self.expect_op("(")?;
        let n = self.name()?;
        if n.text != "siglen" {
            return Err(sql_err_at("22023", format!("unrecognized parameter \"{}\"", n.text), n.pos));
        }
        self.expect_op("=")?;
        let text = self.option_value()?;
        let value = super::settings::parse_int(&text).ok_or_else(|| sql_err_at("22023", format!("invalid value for integer option \"siglen\": {text}"), n.pos))?;
        if !(1..=2024).contains(&value) {
            let e = sql_err_at("22023", format!("value {text} out of bounds for option \"siglen\""), n.pos);
            return Err(e.with_detail("Valid values are between \"1\" and \"2024\"."));
        }
        self.expect_op(")")
    }

    /// Operator za `WITH` w `EXCLUDE`: symetryczny, bo konflikt działa w obie strony.
    fn exclusion_operator(&mut self) -> Result<(gist::Op, usize)> {
        let pos = self.pos();
        let long = self.is_kw("operator") && matches!(self.peek_at(1), Tok::Op("("));
        if long {
            self.advance();
            self.advance();
            if matches!(self.peek_at(1), Tok::Op(".")) {
                self.name()?;
                self.advance();
            }
        }
        let op = match self.peek() {
            Tok::Op("=") => gist::Op::Equal,
            Tok::Op("<>" | "!=") => gist::Op::NotEqual,
            Tok::Op("&&") => gist::Op::Overlaps,
            Tok::Op("-|-") => gist::Op::Adjacent,
            Tok::Symbol(o) if o == "~=" => gist::Op::Same,
            Tok::Symbol(o) if matches!(o.as_str(), "<<|" | "|>>" | "&<|" | "|&>" | "<^" | ">^") => {
                return Err(sql_err_at("42809", format!("operator {o} is not commutative"), pos)
                    .with_detail("Only commutative operators can be used in exclusion constraints."));
            }
            Tok::Op(o @ ("<" | ">" | "<=" | ">=" | "@>" | "<@" | "<<" | ">>" | "<<=" | ">>=" | "&<" | "&>")) => {
                return Err(sql_err_at("42809", format!("operator {o} is not commutative"), pos)
                    .with_detail("Only commutative operators can be used in exclusion constraints."));
            }
            Tok::Op(o) => return Err(sql_err_at("0A000", format!("operator {o} is not supported in exclusion constraints"), pos)),
            Tok::Symbol(o) => return Err(sql_err_at("0A000", format!("operator {o} is not supported in exclusion constraints"), pos)),
            _ => return Err(self.unexpected()),
        };
        self.advance();
        if long {
            self.expect_op(")")?;
        }
        Ok((op, pos))
    }

    /// `EXCLUDE ...`; słowo `EXCLUDE` jest już zjedzone.
    fn exclude(&mut self, name: Option<Name>) -> Result<Exclusion> {
        let mut method = AccessMethod::BTree;
        if self.eat_kw("using") {
            let m = self.name()?;
            match m.text.as_str() {
                "btree" | "hash" => {}
                "gist" => method = AccessMethod::Gist,
                "spgist" => return Err(sql_err_at("0A000", "index method \"spgist\" is not supported yet", m.pos)),
                "gin" | "brin" | "hnsw" | "ivfflat" => {
                    return Err(sql_err_at("0A000", format!("access method \"{}\" does not support exclusion constraints", m.text), m.pos));
                }
                _ => return Err(sql_err_at("42704", format!("access method \"{}\" does not exist", m.text), m.pos)),
            }
        }
        self.expect_op("(")?;
        let mut operators = Vec::new();
        let keys = self.index_keys(Some(&mut operators))?;
        self.expect_op(")")?;
        self.reject(&["include"])?;
        self.key_storage()?;
        let mut predicate = None;
        if self.eat_kw("where") {
            self.expect_op("(")?;
            let start = self.pos();
            let e = self.without_subqueries("index predicate", Self::expr)?;
            predicate = Some((e, self.sql[start..self.toks[self.i - 1].end].to_string()));
            self.expect_op(")")?;
        }
        Ok(Exclusion { name, method, keys, operators, predicate, defer: self.deferral()? })
    }

    /// `[NULLS [NOT] DISTINCT]`: czy NULL-e są równe
    fn nulls_equal(&mut self) -> Result<bool> {
        if !self.eat_kw("nulls") {
            return Ok(false);
        }
        let equal = self.eat_kw("not");
        self.expect_kw("distinct")?;
        Ok(equal)
    }

    /// Kolumna, `(wyrażenie)` albo wywołanie funkcji (także `schemat.funkcja(...)`).
    fn index_part(&mut self) -> Result<IndexPart> {
        let pos = self.pos();
        let parens = self.eat_op("(");
        let call = |i| matches!(self.peek_at(i), Tok::Op("("));
        if !parens && !call(1) && !(matches!(self.peek_at(1), Tok::Op(".")) && call(3)) {
            return Ok(IndexPart::Column(self.name()?));
        }
        let start = self.pos();
        let expr = self.without_subqueries("index expression", Self::expr)?;
        let text = self.sql[start..self.toks[self.i - 1].end].to_string();
        if parens {
            self.expect_op(")")?;
        }
        Ok(match expr {
            // `(kolumna)` to zwykła kolumna
            Expr::Column { schema: None, table: None, name } => IndexPart::Column(name),
            expr => IndexPart::Expr { expr, text, pos },
        })
    }

    /// Klasa operatorów, także ze schematem (`public.vector_l2_ops`, jak pisze `pg_dump`). Nazwy klas się nie powtarzają, więc schemat niczego nie wybiera.
    fn operator_class(&mut self) -> Result<Name> {
        let n = self.name()?;
        if !self.eat_op(".") {
            return Ok(n);
        }
        let class = self.name()?;
        match n.text.as_str() {
            "public" | "pg_catalog" => Ok(class),
            // leży tam, gdzie rozszerzenie `pg_trgm`, `hstore` albo `ltree`
            _ if matches!(class.text.as_str(), "gin_trgm_ops" | "gist_trgm_ops" | "gin_hstore_ops" | "gist_hstore_ops" | "btree_hstore_ops" | "ltree_ops" | "gist_ltree_ops" | "gist__ltree_ops") => Ok(class),
            _ => Err(sql_err_at("42704", format!("operator class \"{}.{}\" does not exist", n.text, class.text), n.pos)),
        }
    }

    /// Ile słów od pozycji `i` mówi, że obiekt jest tymczasowy: `[GLOBAL | LOCAL] TEMP | TEMPORARY` (przedrostek nic nie zmienia).
    fn temp_words(&self, i: usize) -> usize {
        let scope = usize::from(self.is_kw_at(i, "local") || self.is_kw_at(i, "global"));
        match self.is_kw_at(i + scope, "temp") || self.is_kw_at(i + scope, "temporary") {
            true => scope + 1,
            false => 0,
        }
    }

    /// Same nazwy w nawiasie (`(a, b)`): lista kolumn `CREATE TABLE ... AS`, bo zwykła definicja ma za nazwą typ.
    fn bare_names(&self) -> bool {
        let mut n = 1;
        while matches!(self.peek_at(n), Tok::Word(_) | Tok::Quoted(_)) {
            match self.peek_at(n + 1) {
                Tok::Op(",") => n += 2,
                Tok::Op(")") => return true,
                _ => break,
            }
        }
        false
    }

    /// `ON COMMIT { PRESERVE ROWS | DELETE ROWS | DROP }`
    fn on_commit(&mut self) -> Result<Option<OnCommit>> {
        if !self.eat_kws(&["on", "commit"]) {
            return Ok(None);
        }
        Ok(Some(if self.eat_kw("drop") {
            OnCommit::Drop
        } else if self.eat_kws(&["delete", "rows"]) {
            OnCommit::DeleteRows
        } else if self.eat_kws(&["preserve", "rows"]) {
            OnCommit::PreserveRows
        } else {
            return Err(self.unexpected());
        }))
    }

    /// Reszta `CREATE TABLE nazwa ... AS`, od listy kolumn.
    fn create_table_as(&mut self, name: ObjectName, if_not_exists: bool, temporary: bool) -> Result<Statement> {
        let columns = if self.is_op("(") { self.names()? } else { Vec::new() };
        self.table_storage()?;
        let on_commit = self.on_commit()?;
        self.tablespace()?;
        self.expect_kw("as")?;
        let query = if self.is_kw("execute") {
            self.execute()?
        } else if self.starts_query() {
            Statement::Select(Box::new(self.select()?))
        } else {
            return Err(self.unexpected());
        };
        if matches!(&query, Statement::Select(s) if s.with.iter().any(|c| c.dml.is_some())) {
            return Err(sql_err("0A000", "CREATE TABLE AS with a data-modifying statement in WITH is not supported yet"));
        }
        let data = self.with_data()?;
        Ok(Statement::CreateTableAs(Box::new(CreateTableAs { name, if_not_exists, temporary, on_commit, columns, query, data })))
    }

    fn create_table(&mut self) -> Result<Statement> {
        let temporary = self.temp_words(1) > 0;
        self.i += 2 + self.temp_words(1);
        let if_not_exists = self.eat_kws(&["if", "not", "exists"]);
        let name = self.object_name()?;
        self.reject(&["of"])?;
        let parent = if self.eat_kws(&["partition", "of"]) { Some(self.object_name()?) } else { None };
        if parent.is_none() && (!self.is_op("(") || self.bare_names()) {
            return self.create_table_as(name, if_not_exists, temporary);
        }
        let mut t = CreateTable { if_not_exists, temporary, ..CreateTable::new(name) };
        if let Some(parent) = parent {
            if self.eat_op("(") {
                self.comma_list(|p| p.partition_element(&mut t))?;
                self.expect_op(")")?;
            }
            let (bounds, pos) = self.partition_bounds()?;
            t.partition_of = Some(PartitionOf { parent, bounds, pos });
            t.partition_by = self.partition_by()?;
            self.table_storage()?;
            t.on_commit = self.on_commit()?;
            self.tablespace()?;
            return Ok(Statement::CreateTable(t));
        }
        self.expect_op("(")?;
        if !self.is_op(")") {
            self.comma_list(|p| match p.eat_kw("like") {
                true => p.like(&mut t),
                // tabela jest pusta, więc NOT VALID nie ma czego odkładać
                false => p.element(&mut t).map(drop),
            })?;
        }
        self.expect_op(")")?;
        if self.eat_kw("inherits") {
            self.expect_op("(")?;
            t.inherits = self.comma_list(Self::object_name)?;
            self.expect_op(")")?;
        }
        t.partition_by = self.partition_by()?;
        self.table_storage()?;
        t.on_commit = self.on_commit()?;
        self.tablespace()?;
        Ok(Statement::CreateTable(t))
    }

    /// `PARTITION BY { RANGE | LIST | HASH } (część, ...)`
    fn partition_by(&mut self) -> Result<Option<PartitionBy>> {
        let pos = self.pos();
        if !self.eat_kws(&["partition", "by"]) {
            return Ok(None);
        }
        let kind = self.name()?;
        let strategy = match kind.text.as_str() {
            "range" => Strategy::Range,
            "list" => Strategy::List,
            "hash" => Strategy::Hash,
            other => return Err(sql_err_at("22023", format!("unrecognized partitioning strategy \"{other}\""), kind.pos)),
        };
        self.expect_op("(")?;
        let start = self.pos();
        let keys = self.index_keys(None)?;
        if keys.options.iter().any(|o| *o != (false, false)) {
            return Err(sql_err_at("42601", "syntax error: ASC, DESC and NULLS are not allowed in a partition key", start));
        }
        self.expect_op(")")?;
        Ok(Some(PartitionBy { strategy, keys, pos }))
    }

    /// `FOR VALUES ...` albo `DEFAULT` i miejsce w tekście.
    fn partition_bounds(&mut self) -> Result<(BoundSpec, usize)> {
        let start = self.pos();
        if self.eat_kw("default") {
            return Ok((BoundSpec::Default, start));
        }
        self.expect_kw("for")?;
        self.expect_kw("values")?;
        let pos = self.pos();
        if self.eat_kw("in") {
            self.expect_op("(")?;
            let list = self.comma_list(|p| p.without_subqueries("partition bound", Self::expr))?;
            self.expect_op(")")?;
            return Ok((BoundSpec::In(list), pos));
        }
        if self.eat_kw("from") {
            let from = self.range_limits()?;
            self.expect_kw("to")?;
            return Ok((BoundSpec::Range(from, self.range_limits()?), pos));
        }
        self.expect_kw("with")?;
        self.expect_op("(")?;
        let (mut modulus, mut remainder) = (None, None);
        self.comma_list(|p| {
            let n = p.name()?;
            let place = match n.text.as_str() {
                "modulus" => &mut modulus,
                "remainder" => &mut remainder,
                other => return Err(sql_err_at("42601", format!("unrecognized hash partition bound specification \"{other}\""), n.pos)),
            };
            let Tok::Number(v) = p.peek().clone() else { return Err(p.unexpected()) };
            let v = v.parse().map_err(|_| p.unexpected())?;
            p.advance();
            match place.replace(v) {
                Some(_) => Err(sql_err_at("42701", format!("{} for hash partition provided more than once", n.text), n.pos)),
                None => Ok(()),
            }
        })?;
        self.expect_op(")")?;
        match (modulus, remainder) {
            (Some(modulus), Some(remainder)) => Ok((BoundSpec::Hash { modulus, remainder }, pos)),
            (None, _) => Err(sql_err("42601", "modulus for hash partition must be specified")),
            _ => Err(sql_err("42601", "remainder for hash partition must be specified")),
        }
    }

    fn range_limits(&mut self) -> Result<Vec<RangeLimit>> {
        self.expect_op("(")?;
        let list = self.comma_list(|p| {
            // same słowa, bez dalszego ciągu wyrażenia
            let alone = matches!(p.peek_at(1), Tok::Op("," | ")"));
            Ok(if alone && p.eat_kw("minvalue") {
                RangeLimit::Min
            } else if alone && p.eat_kw("maxvalue") {
                RangeLimit::Max
            } else {
                RangeLimit::Value(p.without_subqueries("partition bound", Self::expr)?)
            })
        })?;
        self.expect_op(")")?;
        Ok(list)
    }

    /// W `PARTITION OF tabela (...)`: ograniczenie tabeli albo `kolumna [WITH OPTIONS] ograniczenia`, bez typu.
    fn partition_element(&mut self, t: &mut CreateTable) -> Result<()> {
        let table_level = ["constraint", "primary", "unique", "foreign", "check"].into_iter().any(|k| self.is_kw(k))
            || (self.is_kw("exclude") && (self.is_kw_at(1, "using") || matches!(self.peek_at(1), Tok::Op("("))));
        if table_level {
            return self.element(t).map(drop);
        }
        let name = self.name()?;
        self.eat_kws(&["with", "options"]);
        let col = ColumnSpec::new(name, TypeName::Builtin(DataType::Integer));
        self.column_constraints(t, col)?;
        let c = &t.columns[t.columns.len() - 1];
        let (name, pos) = (&c.name.text, c.name.pos);
        if c.collation.is_some() {
            return Err(sql_err_at("42601", "syntax error: COLLATE is not allowed for a column of a partition", pos));
        }
        if c.sequence.is_some() {
            return Err(sql_err_at("0A000", "identity columns are not supported on partitions", pos));
        }
        if c.generated {
            return Err(sql_err_at("0A000", format!("a generation expression for column \"{name}\" of a partition is not supported yet"), pos));
        }
        Ok(())
    }

    /// `LIKE wzór [{ INCLUDING | EXCLUDING } co ...]` (słowo LIKE już przeczytane)
    fn like(&mut self, t: &mut CreateTable) -> Result<()> {
        let (source, at) = (self.object_name()?, t.columns.len());
        let mut like = Like { source, at, comments: false, constraints: false, defaults: false, generated: false, identity: false, indexes: false };
        loop {
            let on = self.is_kw("including");
            if !on && !self.is_kw("excluding") {
                break;
            }
            self.advance();
            let word = match self.peek() {
                Tok::Word(w) => w.clone(),
                _ => return Err(self.unexpected()),
            };
            match word.as_str() {
                "comments" => like.comments = on,
                "constraints" => like.constraints = on,
                "defaults" => like.defaults = on,
                "generated" => like.generated = on,
                "identity" => like.identity = on,
                "indexes" => like.indexes = on,
                "compression" | "statistics" | "storage" => {} // nie mamy takich ustawień, więc nie ma czego kopiować
                "all" => (like.comments, like.constraints, like.defaults, like.generated, like.identity, like.indexes) = (on, on, on, on, on, on),
                _ => return Err(self.unexpected()),
            }
            self.advance();
        }
        t.like.push(like);
        Ok(())
    }

    /// Kolumna albo ograniczenie tabeli; `true` = `CHECK` lub klucz obcy z dopiskiem `NOT VALID`.
    fn element(&mut self, t: &mut CreateTable) -> Result<bool> {
        let size = |t: &CreateTable| (t.columns.len(), t.checks.len() + t.foreign.len());
        let before = size(t);
        self.table_element(t)?;
        let pos = self.pos();
        if t.columns.len() > before.0 || !self.eat_kws(&["not", "valid"]) {
            return Ok(false);
        }
        if size(t).1 == before.1 {
            let kind = match () {
                _ if !t.unique.is_empty() => "UNIQUE",
                _ if !t.exclude.is_empty() => "EXCLUDE",
                _ => "PRIMARY KEY",
            };
            return Err(sql_err_at("0A000", format!("{kind} constraints cannot be marked NOT VALID"), pos));
        }
        Ok(true)
    }

    fn table_element(&mut self, t: &mut CreateTable) -> Result<()> {
        let constraint = if self.eat_kw("constraint") { Some(self.name()?) } else { None };
        if self.is_kw("primary") {
            let pos = self.pos();
            self.advance();
            self.expect_kw("key")?;
            if self.existing_index(t, &constraint, true)? {
                return Ok(());
            }
            let (columns, period) = self.key_names()?;
            self.reject(&["include"])?;
            self.key_storage()?;
            let defer = self.deferral()?;
            return self.set_primary_key(t, PrimaryKey { name: constraint, columns, period, defer }, pos);
        }
        if self.eat_kw("unique") {
            if self.existing_index(t, &constraint, false)? {
                return Ok(());
            }
            let nulls_equal = self.nulls_equal()?;
            let (columns, period) = self.key_names()?;
            let include = self.included()?;
            self.key_storage()?;
            t.unique.push(Unique { name: constraint, columns, period, include, nulls_equal, defer: self.deferral()? });
            return Ok(());
        }
        if self.eat_kw("foreign") {
            self.expect_kw("key")?;
            let columns = self.reference_names()?;
            return self.references(t, constraint, columns);
        }
        if self.is_kw("check") {
            self.check(t, constraint)?;
            let pos = self.pos();
            return match self.deferral()? {
                Deferral::Never => Ok(()),
                _ => Err(sql_err_at("0A000", "CHECK constraints cannot be marked DEFERRABLE", pos)),
            };
        }
        if self.is_kw("exclude") && (self.is_kw_at(1, "using") || matches!(self.peek_at(1), Tok::Op("("))) {
            self.advance();
            let e = self.exclude(constraint)?;
            t.exclude.push(e);
            return Ok(());
        }
        if constraint.is_some() {
            return Err(self.unexpected());
        }
        let name = self.name()?;
        let serial = match self.peek() {
            Tok::Word(w) => match w.as_str() {
                "smallserial" | "serial2" => Some(DataType::SmallInt),
                "serial" | "serial4" => Some(DataType::Integer),
                "bigserial" | "serial8" => Some(DataType::BigInt),
                _ => None,
            },
            _ => None,
        };
        let (ty, sequence) = match serial {
            Some(ty) => {
                self.advance();
                let max = int_max(ty);
                (TypeName::Builtin(ty), Some((None, SequenceOptions { increment: 1, min: 1, max, start: 1, cycle: false })))
            }
            None => (self.type_name()?, None),
        };
        self.column_constraints(t, ColumnSpec { not_null: serial.is_some(), sequence, ..ColumnSpec::new(name, ty) })
    }

    /// Ograniczenia za nazwą i typem kolumny; dopisuje ją do tabeli.
    fn column_constraints(&mut self, t: &mut CreateTable, mut col: ColumnSpec) -> Result<()> {
        let name = col.name.clone();
        let mut generated = None;
        let mut nullable = false;
        loop {
            let constraint = if self.eat_kw("constraint") { Some(self.name()?) } else { None };
            let pos = self.pos();
            let conflict = || {
                let (c, t) = (&name.text, &t.name.name.text);
                sql_err_at("42601", format!("conflicting NULL/NOT NULL declarations for column \"{c}\" of table \"{t}\""), pos)
            };
            if self.eat_kws(&["not", "null"]) {
                if nullable {
                    return Err(conflict());
                }
                if self.is_kw("no") {
                    return Err(self.unsupported("NOT NULL NO INHERIT"));
                }
                col.not_null = true;
            } else if self.eat_kw("null") {
                if col.not_null {
                    return Err(conflict());
                }
                nullable = true;
            } else if self.eat_kws(&["primary", "key"]) {
                self.key_storage()?;
                let defer = self.deferral()?;
                self.set_primary_key(t, PrimaryKey { name: constraint, columns: vec![name.clone()], period: false, defer }, pos)?;
            } else if self.eat_kw("default") {
                let start = self.pos();
                // NOT i porównania poza nawiasem należą już do następnych ograniczeń kolumny
                let (e, _) = self.without_subqueries("DEFAULT expression", |p| p.expr_bp(bp::RANGE))?;
                let end = self.toks[self.i - 1].end;
                if col.default.replace((e, self.sql[start..end].to_string())).is_some() {
                    let (c, t) = (&name.text, &t.name.name.text);
                    let msg = format!("multiple default values specified for column \"{c}\" of table \"{t}\"");
                    return Err(sql_err_at("42601", msg, pos));
                }
            } else if self.eat_kw("unique") {
                let nulls_equal = self.nulls_equal()?;
                // INCLUDE jest tylko w ograniczeniu tabeli, jak w PostgreSQL
                self.key_storage()?;
                t.unique.push(Unique { name: constraint, columns: vec![name.clone()], period: false, include: Vec::new(), nulls_equal, defer: self.deferral()? });
            } else if self.is_kw("check") {
                self.check(t, constraint)?;
            } else if self.is_kw("references") {
                self.references(t, constraint, (vec![name.clone()], false))?;
            } else if self.eat_kw("generated") {
                let kind = if self.eat_kw("always") {
                    Identity::Always
                } else {
                    self.expect_kw("by")?;
                    self.expect_kw("default")?;
                    Identity::ByDefault
                };
                self.expect_kw("as")?;
                if self.is_op("(") {
                    if kind != Identity::Always {
                        return Err(sql_err_at("42601", "for a generated column, GENERATED ALWAYS must be specified", pos));
                    }
                    let expr = self.generation_expression()?;
                    // jak w PostgreSQL od wersji 18: bez słowa na końcu kolumna jest wirtualna
                    let stored = self.eat_kw("stored");
                    if !stored {
                        self.eat_kw("virtual");
                    }
                    col.is_virtual = !stored;
                    if generated.replace(expr).is_some() {
                        let msg = format!("multiple generation clauses specified for column \"{}\" of table \"{}\"", name.text, t.name.name.text);
                        return Err(sql_err_at("42601", msg, pos));
                    }
                    continue;
                }
                self.expect_kw("identity")?;
                let Some(int_ty) = col.ty.builtin().filter(|t| t.is_int()) else {
                    return Err(sql_err_at("22023", "identity column type must be smallint, integer, or bigint", pos));
                };
                let max = int_max(int_ty);
                let options = if self.eat_op("(") {
                    let o = self.sequence_options(int_ty, false)?;
                    if let Some(n) = self.sequence_name.take() {
                        return Err(sql_err_at("0A000", "SEQUENCE NAME in CREATE TABLE is not supported yet", n.pos()));
                    }
                    self.expect_op(")")?;
                    o
                } else {
                    SequenceOptions { increment: 1, min: 1, max, start: 1, cycle: false }
                };
                if nullable {
                    return Err(conflict());
                }
                if col.sequence.replace((Some(kind), options)).is_some() {
                    let msg = format!("multiple identity specifications for column \"{}\" of table \"{}\"", name.text, t.name.name.text);
                    return Err(sql_err_at("42601", msg, pos));
                }
                col.not_null = true;
            } else if self.eat_kw("collate") {
                if constraint.is_some() {
                    return Err(self.unexpected());
                }
                if col.collation.replace(self.collation_name(false)?).is_some() {
                    let msg = format!("multiple COLLATE declarations for column \"{}\" of table \"{}\"", name.text, t.name.name.text);
                    return Err(sql_err_at("42601", msg, pos));
                }
            } else if constraint.is_none() && self.column_storage()? {
            } else {
                // za UNIQUE i REFERENCES czyta je już `deferral`
                let clause = [("DEFERRABLE", &["deferrable"][..]), ("NOT DEFERRABLE", &["not", "deferrable"]), ("INITIALLY", &["initially"])]
                    .into_iter()
                    .find(|(_, kws)| kws.iter().enumerate().all(|(n, kw)| self.is_kw_at(n, kw)));
                if let Some((clause, _)) = clause {
                    return Err(sql_err_at("42601", format!("misplaced {clause} clause"), pos));
                }
                if constraint.is_some() {
                    return Err(self.unexpected());
                }
                break;
            }
        }
        if col.sequence.is_some() && col.default.is_some() {
            let msg = format!("both default and identity specified for column \"{}\" of table \"{}\"", name.text, t.name.name.text);
            return Err(sql_err_at("42601", msg, name.pos));
        }
        if generated.is_some() {
            let other = match (&col.default, col.sequence) {
                (Some(_), _) | (_, Some((None, _))) => Some("default"),
                (_, Some(_)) => Some("identity"),
                _ => None,
            };
            if let Some(other) = other {
                let msg = format!("both {other} and generation expression specified for column \"{}\" of table \"{}\"", name.text, t.name.name.text);
                return Err(sql_err_at("42601", msg, name.pos));
            }
            (col.default, col.generated) = (generated, true);
        }
        t.columns.push(col);
        Ok(())
    }

    /// `STORAGE x` albo `COMPRESSION x` kolumny.
    fn column_storage(&mut self) -> Result<bool> {
        let Some(what) = ["storage", "compression"].into_iter().find(|w| self.eat_kw(w)) else { return Ok(false) };
        if !self.eat_kw("default") {
            self.name()?;
        }
        self.ignore(&what.to_uppercase(), OWN_STORAGE);
        Ok(true)
    }

    /// `(wyrażenie)` kolumny generowanej i jego tekst bez nawiasów.
    fn generation_expression(&mut self) -> Result<(Expr, String)> {
        self.expect_op("(")?;
        let start = self.pos();
        let e = self.without_subqueries("column generation expression", Self::expr)?;
        let text = self.sql[start..self.toks[self.i - 1].end].to_string();
        self.expect_op(")")?;
        Ok((e, text))
    }

    /// `REFERENCES tabela (kolumny) ON DELETE ... ON UPDATE ...`
    fn references(&mut self, t: &mut CreateTable, name: Option<Name>, (columns, period): (Vec<Name>, bool)) -> Result<()> {
        self.expect_kw("references")?;
        let table = self.object_name()?;
        let (target, target_period) = if self.is_op("(") { self.reference_names()? } else { (Vec::new(), false) };
        let (mut on_delete, mut on_update) = (Action::Nothing, Action::Nothing);
        loop {
            if self.eat_kw("match") {
                self.reject(&["full", "partial"])?;
                self.expect_kw("simple")?;
            } else if self.eat_kws(&["on", "delete"]) {
                on_delete = self.action()?;
            } else if self.eat_kws(&["on", "update"]) {
                on_update = self.action()?;
            } else {
                break;
            }
        }
        let defer = self.deferral()?;
        t.foreign.push((name, References { columns, table, target, period: (period, target_period), on_delete, on_update, defer }));
        Ok(())
    }

    /// `[NOT] DEFERRABLE` i `INITIALLY DEFERRED | IMMEDIATE` za ograniczeniem, w dowolnej kolejności.
    fn deferral(&mut self) -> Result<Deferral> {
        let (mut deferrable, mut late) = (None, None);
        loop {
            let pos = self.pos();
            let repeated = if self.eat_kw("deferrable") {
                deferrable.replace(true).is_some()
            } else if self.eat_kws(&["not", "deferrable"]) {
                deferrable.replace(false).is_some()
            } else if self.eat_kw("initially") {
                let deferred = self.eat_kw("deferred");
                if !deferred {
                    self.expect_kw("immediate")?;
                }
                late.replace(deferred).is_some()
            } else {
                break;
            };
            if repeated {
                return Err(sql_err_at("42601", "conflicting constraint properties", pos));
            }
            if deferrable == Some(false) && late == Some(true) {
                return Err(sql_err_at("42601", "constraint declared INITIALLY DEFERRED must be DEFERRABLE", pos));
            }
        }
        Ok(match (deferrable, late) {
            (_, Some(true)) => Deferral::Deferred,
            (Some(true), _) => Deferral::Immediate,
            _ => Deferral::Never,
        })
    }

    /// `SET CONSTRAINTS { ALL | nazwy } { DEFERRED | IMMEDIATE }`
    fn set_constraints(&mut self) -> Result<Statement> {
        let names = match self.eat_kw("all") {
            true => None,
            false => Some(self.comma_list(Self::object_name)?),
        };
        let deferred = self.eat_kw("deferred");
        if !deferred {
            self.expect_kw("immediate")?;
        }
        Ok(Statement::SetConstraints { names, deferred })
    }

    fn action(&mut self) -> Result<Action> {
        let action = if self.eat_kws(&["no", "action"]) {
            Action::Nothing
        } else if self.eat_kw("restrict") {
            Action::Restrict
        } else if self.eat_kw("cascade") {
            Action::Cascade
        } else if self.eat_kws(&["set", "null"]) {
            Action::SetNull
        } else if self.eat_kws(&["set", "default"]) {
            Action::SetDefault
        } else {
            return Err(self.unexpected());
        };
        if self.is_op("(") {
            return Err(self.unsupported("a column list in ON DELETE"));
        }
        Ok(action)
    }

    fn cascade(&mut self) -> bool {
        let cascade = self.eat_kw("cascade");
        if !cascade {
            self.eat_kw("restrict");
        }
        cascade
    }

    /// `CREATE [OR REPLACE] VIEW nazwa [(kolumny)] AS zapytanie`.
    fn create_view(&mut self) -> Result<Statement> {
        self.advance();
        let or_replace = self.eat_kws(&["or", "replace"]);
        if or_replace && self.is_kw("materialized") {
            return Err(self.unexpected()); // w PostgreSQL nie ma CREATE OR REPLACE MATERIALIZED VIEW
        }
        let temporary = self.temp_words(0) > 0;
        self.i += self.temp_words(0);
        let recursive = self.eat_kw("recursive");
        if let Tok::Word(w) = self.peek().clone()
            && w != "view"
            && !recursive
        {
            let prefix = if or_replace { "CREATE OR REPLACE" } else { "CREATE" };
            return Err(self.unsupported(&format!("{prefix} {}", w.to_uppercase())));
        }
        self.expect_kw("view")?;
        let name = self.object_name()?;
        // widok rekurencyjny musi podać nazwy kolumn
        let columns = if recursive || self.is_op("(") { self.names()? } else { Vec::new() };
        let mut given = ViewChange::default();
        if self.is_kw("with") && matches!(self.peek_at(1), Tok::Op("(")) {
            self.advance();
            given = self.view_options()?;
        }
        let mut options = ViewOptions { check: given.check.flatten(), invoker: given.invoker.unwrap_or(false) };
        self.expect_kw("as")?;
        if !self.starts_query() {
            return Err(self.unexpected());
        }
        let start = self.pos();
        let mut query = self.select()?;
        let mut text = self.sql[start..self.toks[self.i - 1].end].to_string();
        if recursive {
            // `CREATE RECURSIVE VIEW v (a) AS q` to skrót: `CREATE VIEW v AS WITH RECURSIVE v (a) AS (q) SELECT a FROM v`
            let list = columns.iter().map(|c| quote_ident(&c.text)).collect::<Vec<_>>().join(", ");
            let own = quote_ident(&name.name.text);
            text = format!("WITH RECURSIVE {own} ({list}) AS ({text}\n) SELECT {list} FROM {own}");
            let Statement::Select(whole) = parse(&text)?.stmt else { return Err(self.unexpected()) };
            query = *whole;
        }
        let check = self.pos();
        if self.eat_kw("with") {
            let option = if self.eat_kw("local") {
                CheckOption::Local
            } else {
                self.eat_kw("cascaded");
                CheckOption::Cascaded
            };
            self.expect_kw("check")?;
            self.expect_kw("option")?;
            if options.check.is_some() {
                return Err(sql_err("22023", "parameter \"check_option\" specified more than once"));
            }
            options.check = Some(option);
        }
        if recursive && options.check.is_some() {
            return Err(sql_err_at("0A000", "WITH CHECK OPTION not supported on recursive views", check));
        }
        self.view_query_rules()?;
        Ok(Statement::CreateView { name, or_replace, temporary, columns, query: Box::new(query), text, options })
    }

    /// `CREATE [OR REPLACE] FUNCTION|PROCEDURE nazwa(argumenty) [RETURNS typ] ...`; części za typem stoją w dowolnej kolejności.
    /// `nazwa(typy)` albo `nazwa(*)` po `DROP`, `ALTER` i `COMMENT ON AGGREGATE`.
    fn aggregate_ref(&mut self) -> Result<FunctionRef> {
        let name = self.object_name()?;
        if !self.is_op("(") {
            return Err(self.unexpected());
        }
        let args = self.aggregate_args()?.into_iter().map(|a| a.ty).collect();
        Ok(FunctionRef { name, args: Some(args) })
    }

    /// Argumenty agregatu; `(*)` = żadnych.
    fn aggregate_args(&mut self) -> Result<Vec<FunctionArg>> {
        if matches!(self.peek_at(1), Tok::Op("*")) && matches!(self.peek_at(2), Tok::Op(")")) {
            self.i += 3;
            return Ok(Vec::new());
        }
        let mut depth = 0;
        for i in 0.. {
            match self.peek_at(i) {
                Tok::Op("(") => depth += 1,
                Tok::Op(")") if depth == 1 => break,
                Tok::Op(")") => depth -= 1,
                Tok::Word(w) if w == "order" && self.is_kw_at(i + 1, "by") => return Err(self.unsupported("an ordered-set aggregate (ORDER BY in its arguments)")),
                Tok::Eof => break,
                _ => {}
            }
        }
        let (pos, args) = (self.pos(), self.function_args()?);
        if args.is_empty() {
            return Err(sql_err_at("42601", "an aggregate without arguments is written with (*)", pos));
        }
        Ok(args)
    }

    /// `CREATE [OR REPLACE] AGGREGATE nazwa(argumenty) (SFUNC = f, STYPE = t, ...)`, też w starym zapisie z `BASETYPE`.
    fn create_aggregate(&mut self) -> Result<Statement> {
        self.advance();
        let or_replace = self.eat_kws(&["or", "replace"]);
        self.expect_kw("aggregate")?;
        let name = self.object_name()?;
        let old_style = self.is_op("(") && matches!(self.peek_at(1), Tok::Word(_)) && matches!(self.peek_at(2), Tok::Op("="));
        let mut args = if old_style { None } else { Some(self.aggregate_args()?) };
        let (mut sfunc, mut stype, mut finalfunc, mut final_extra, mut init) = (None, None, None, false, None);
        self.expect_op("(")?;
        loop {
            let (pos, key) = (self.pos(), self.name()?);
            let has_value = self.eat_op("=");
            match key.text.as_str() {
                "sfunc" | "sfunc1" => sfunc = Some(self.step_name()?),
                "stype" | "stype1" => stype = Some(self.type_name()?),
                "finalfunc" => finalfunc = Some(self.step_name()?),
                "initcond" | "initcond1" => init = Some(self.aggregate_value()?),
                "finalfunc_extra" => final_extra = !has_value || !matches!(self.aggregate_value()?.as_str(), "false" | "off" | "0"),
                "basetype" => {
                    if args.is_some() {
                        return Err(sql_err_at("42P13", "basetype is redundant with aggregate input type specification", pos));
                    }
                    let any = matches!(self.peek(), Tok::Word(w) | Tok::Quoted(w) | Tok::String(w) if w.eq_ignore_ascii_case("any"));
                    args = Some(if any {
                        self.advance();
                        Vec::new()
                    } else {
                        vec![FunctionArg { name: None, ty: self.type_name()?, mode: ArgMode::In, default: None }]
                    });
                }
                "hypothetical" => return Err(self.unsupported("a hypothetical-set aggregate")),
                // te opcje mówią PostgreSQL-owi, jak liczyć szybciej; wynik jest ten sam
                "combinefunc" | "serialfunc" | "deserialfunc" | "parallel" | "sspace" | "msfunc" | "minvfunc" | "mstype" | "msspace" | "mfinalfunc" | "mfinalfunc_extra"
                | "mfinalfunc_modify" | "minitcond" | "finalfunc_modify" | "sortop" => {
                    if has_value {
                        self.skip_aggregate_value()?;
                    }
                    self.ignore(&format!("{} in CREATE AGGREGATE", key.text.to_uppercase()), "it only changes how PostgreSQL computes the aggregate");
                }
                other => {
                    if has_value {
                        self.skip_aggregate_value()?;
                    }
                    let message = format!("aggregate attribute \"{other}\" not recognized");
                    self.ignored.push(message);
                }
            }
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op(")")?;
        let missing = |what: &str| sql_err_at("42P13", format!("aggregate {what} must be specified"), name.pos());
        let stype = stype.ok_or_else(|| missing("stype"))?;
        let sfunc = sfunc.ok_or_else(|| missing("sfunc"))?;
        let args = args.ok_or_else(|| missing("input type"))?;
        Ok(Statement::CreateAggregate(Box::new(CreateAggregate { name, or_replace, args, sfunc, stype, finalfunc, final_extra, init })))
    }

    /// Nazwa funkcji w opcji agregatu, także w apostrofach.
    fn step_name(&mut self) -> Result<ObjectName> {
        let pos = self.pos();
        if let Tok::String(s) = self.peek().clone() {
            self.advance();
            return Ok(ObjectName::unqualified(Name { text: s, pos }));
        }
        self.object_name()
    }

    /// Wartość opcji jako tekst: napis, liczba albo słowo.
    fn aggregate_value(&mut self) -> Result<String> {
        let sign = if self.eat_op("-") { "-" } else { "" };
        let text = match self.peek().clone() {
            Tok::String(s) | Tok::Word(s) | Tok::Quoted(s) if sign.is_empty() => s,
            Tok::Number(n) => format!("{sign}{n}"),
            _ => return Err(self.unexpected()),
        };
        self.advance();
        Ok(text)
    }

    /// Pomija wartość opcji bez skutku: wszystko do przecinka albo końca listy.
    fn skip_aggregate_value(&mut self) -> Result<()> {
        let mut depth = 0;
        let start = self.i;
        loop {
            match self.peek() {
                Tok::Op("," | ")") if depth == 0 => break,
                Tok::Op("(") => depth += 1,
                Tok::Op(")") => depth -= 1,
                Tok::Eof => return Err(self.unexpected()),
                _ => {}
            }
            self.advance();
        }
        if self.i == start { Err(self.unexpected()) } else { Ok(()) }
    }

    fn create_function(&mut self, is_proc: bool) -> Result<Statement> {
        self.advance();
        let or_replace = self.eat_kws(&["or", "replace"]);
        if is_proc {
            self.expect_kw("procedure")?;
        } else {
            self.expect_kw("function")?;
        }
        let name = self.object_name()?;
        let mut args = self.function_args()?;
        let (mut row_of, mut set) = (None, false);
        let returns = if is_proc {
            if self.is_kw("returns") {
                return Err(sql_err_at("42601", "procedures cannot have a return type", self.pos()));
            }
            Some(AstReturnType::Procedure)
        } else if !self.eat_kw("returns") {
            if !args.iter().any(|a| a.mode.is_output()) {
                return Err(sql_err_at("42P13", "function result type must be specified", name.pos()));
            }
            None
        } else if self.eat_kw("table") {
            set = true;
            self.table_columns(&mut args)?;
            None
        } else {
            set = self.eat_kw("setof");
            Some(if self.eat_kw("void") {
                AstReturnType::Void
            } else if self.eat_kw("trigger") {
                AstReturnType::Trigger
            } else if self.eat_kw("record") {
                AstReturnType::Record
            } else {
                self.result_type(&mut row_of)?
            })
        };
        let (mut language, mut body, mut options) = (None, None, RoutineOptions::default());
        let mut inline = None;
        loop {
            let pos = self.pos();
            let twice = || sql_err_at("42601", "conflicting or redundant options", pos);
            if self.routine_option(is_proc, Some(set), &mut options)? {
                continue;
            }
            let Tok::Word(word) = self.peek().clone() else { break };
            match word.as_str() {
                "language" => {
                    self.advance();
                    let value = if let Tok::String(s) = self.peek().clone() {
                        self.advance();
                        Name { text: s.to_ascii_lowercase(), pos }
                    } else {
                        self.name()?
                    };
                    if language.replace(value).is_some() {
                        return Err(twice());
                    }
                }
                "as" => {
                    self.advance();
                    let Tok::String(s) = self.peek().clone() else { return Err(self.unexpected()) };
                    self.advance();
                    if body.replace(s).is_some() {
                        return Err(twice());
                    }
                }
                "return" | "begin" => {
                    let text = self.inline_body()?;
                    if body.replace(text).is_some() {
                        return Err(sql_err_at("42P13", "duplicate function body specified", pos));
                    }
                    inline = Some(pos);
                    break; // treść jest zawsze na końcu
                }
                "set" | "window" | "support" | "transform" => return Err(self.unsupported(&word.to_uppercase())),
                _ => break,
            }
        }
        let language = match language {
            Some(l) => l,
            None if inline.is_some() => Name { text: "sql".into(), pos: 0 },
            None => return Err(sql_err("42P13", "no language specified")),
        };
        if let Some(pos) = inline
            && language.text != "sql"
        {
            return Err(sql_err_at("42P13", "inline SQL function body only valid for language SQL", pos));
        }
        let language = match language.text.as_str() {
            "sql" => Language::Sql,
            "plpgsql" => Language::PlPgSql,
            other => return Err(sql_err_at("42704", format!("language \"{other}\" does not exist"), language.pos)),
        };
        let body = body.ok_or_else(|| sql_err("42P13", "no function body specified"))?;
        // procedura ma tylko `SECURITY`: resztę odrzuciło `routine_option`
        let (volatility, strict) = (options.volatility.unwrap_or(Volatility::Volatile), options.strict.unwrap_or(false));
        let definer = options.definer.unwrap_or(false);
        Ok(Statement::CreateFunction(Box::new(CreateFunction { name, or_replace, args, returns, row_of, set, language, volatility, strict, definer, body, inline: inline.is_some() })))
    }

    /// Cecha funkcji wspólna dla `CREATE` i `ALTER`; `false` = stoi tu coś innego. `set`: czy funkcja zwraca wiersze (`ALTER` tego nie wie).
    fn routine_option(&mut self, is_proc: bool, set: Option<bool>, out: &mut RoutineOptions) -> Result<bool> {
        let pos = self.pos();
        let once = |repeated: bool| if repeated { Err(sql_err_at("42601", "conflicting or redundant options", pos)) } else { Ok(()) };
        let Tok::Word(word) = self.peek().clone() else { return Ok(false) };
        if is_proc && ["immutable", "stable", "volatile", "strict", "called", "returns"].contains(&word.as_str()) {
            return Err(sql_err_at("42P13", "invalid attribute in procedure definition", pos));
        }
        match word.as_str() {
            "immutable" | "stable" | "volatile" => {
                self.advance();
                let value = match word.as_str() {
                    "immutable" => Volatility::Immutable,
                    "stable" => Volatility::Stable,
                    _ => Volatility::Volatile,
                };
                once(out.volatility.replace(value).is_some())?;
            }
            "strict" | "called" | "returns" => {
                self.advance();
                let rest: &[&str] = match word.as_str() {
                    "called" => &["on", "null", "input"],
                    "returns" => &["null", "on", "null", "input"],
                    _ => &[],
                };
                rest.iter().try_for_each(|k| self.expect_kw(k))?;
                once(out.strict.replace(word != "called").is_some())?;
            }
            "external" | "security" => {
                self.eat_kw("external");
                self.expect_kw("security")?;
                let definer = self.eat_kw("definer");
                if !definer {
                    self.expect_kw("invoker")?;
                }
                once(out.definer.replace(definer).is_some())?;
            }
            // Nie ma tu równoległych zapytań, a koszt funkcji nie wpływa na plan, więc reszta niczego nie zmienia.
            "not" | "leakproof" => {
                self.eat_kw("not");
                self.expect_kw("leakproof")?;
            }
            "parallel" => {
                self.advance();
                let value = self.name()?;
                if !["safe", "restricted", "unsafe"].contains(&value.text.as_str()) {
                    return Err(sql_err_at("42601", "parameter \"parallel\" must be SAFE, RESTRICTED, or UNSAFE", value.pos));
                }
            }
            "cost" | "rows" => {
                self.advance();
                let Tok::Number(_) = self.peek() else { return Err(self.unexpected()) };
                self.advance();
                if word == "rows" {
                    out.rows = true;
                    if set == Some(false) {
                        return Err(sql_err_at("22023", "ROWS is not applicable when function does not return a set", pos));
                    }
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Treść ze standardu SQL, bez napisu: `RETURN wyrażenie` albo `BEGIN ATOMIC instrukcja; ... END`. Wynik to tekst, jaki stałby po `AS`.
    fn inline_body(&mut self) -> Result<String> {
        // `$1`, sekwencje i blokady z treści nie należą do CREATE FUNCTION
        let outer = (self.params, self.sequences, self.lock);
        let text = if self.eat_kw("return") {
            let start = self.pos();
            self.expr()?;
            format!("SELECT {}", &self.sql[start..self.toks[self.i - 1].end])
        } else {
            self.expect_kw("begin")?;
            self.expect_kw("atomic")?;
            let start = self.pos();
            while !self.is_kw("end") {
                if !self.is_op(";") {
                    let allowed = ["insert", "update", "delete", "merge"].iter().any(|k| self.is_kw(k)) || self.starts_query();
                    if !allowed {
                        let Tok::Word(w) = self.peek() else { return Err(self.unexpected()) };
                        return Err(sql_err_at("0A000", format!("{} is not yet supported in unquoted SQL function body", w.to_uppercase()), self.pos()));
                    }
                    self.statement()?;
                }
                self.expect_op(";")?;
            }
            let body = self.sql[start..self.pos()].trim_end().to_string();
            self.advance();
            body
        };
        (self.params, self.sequences, self.lock) = outer;
        Ok(text)
    }

    /// `DO [LANGUAGE lang] 'treść' [LANGUAGE lang]`.
    fn do_block(&mut self) -> Result<Statement> {
        self.advance();
        let (mut language, mut body) = (None::<Name>, None::<String>);
        loop {
            let pos = self.pos();
            if self.eat_kw("language") {
                let value = if let Tok::String(s) = self.peek().clone() {
                    self.advance();
                    Name { text: s.to_ascii_lowercase(), pos }
                } else {
                    self.name()?
                };
                if language.replace(value).is_some() {
                    return Err(sql_err_at("42601", "conflicting or redundant options", pos));
                }
            } else if let Tok::String(s) = self.peek().clone() {
                self.advance();
                if body.replace(s).is_some() {
                    return Err(sql_err_at("42601", "conflicting or redundant options", pos));
                }
            } else {
                break;
            }
        }
        let body = body.ok_or_else(|| sql_err("42601", "no inline code specified"))?;
        let language = match language {
            None => Language::PlPgSql,
            Some(l) => match l.text.as_str() {
                "plpgsql" => Language::PlPgSql,
                "sql" => return Err(sql_err_at("0A000", "DO LANGUAGE sql is not supported yet", l.pos)),
                other => return Err(sql_err_at("42704", format!("language \"{other}\" does not exist"), l.pos)),
            },
        };
        Ok(Statement::Do { language, body })
    }

    /// `CALL [schemat.]nazwa([arg, ...])`.
    fn call_stmt(&mut self) -> Result<Statement> {
        self.advance();
        let name = self.object_name()?;
        self.expect_op("(")?;
        let mut variadic = false;
        let args = if self.eat_op(")") {
            Vec::new()
        } else {
            let mut names = Vec::new();
            let list = self.comma_list(|p| {
                if variadic {
                    return Err(sql_err_at("42601", "VARIADIC parameter must be the last input parameter", p.pos()));
                }
                variadic = p.eat_kw("variadic");
                Ok(p.argument(&mut names)?.0)
            })?;
            self.expect_op(")")?;
            named::keep(list, names)
        };
        Ok(Statement::Call { name, args, variadic })
    }

    /// `CREATE [OR REPLACE] [CONSTRAINT] TRIGGER nazwa BEFORE|AFTER|INSTEAD OF zdarzenia ON tabela [REFERENCING ...] [FOR [EACH] ROW|STATEMENT] [WHEN (...)] EXECUTE FUNCTION|PROCEDURE f([args])`.
    fn create_trigger(&mut self) -> Result<Statement> {
        self.advance();
        let or_replace = self.eat_kws(&["or", "replace"]);
        let constraint = self.eat_kw("constraint");
        if constraint && or_replace {
            return Err(self.unsupported("CREATE OR REPLACE CONSTRAINT TRIGGER"));
        }
        self.expect_kw("trigger")?;
        let name = self.name()?;
        let timing = if self.eat_kw("after") {
            TriggerTiming::After
        } else if constraint {
            return Err(self.unexpected()); // jak w gramatyce PostgreSQL
        } else if self.eat_kw("before") {
            TriggerTiming::Before
        } else if self.eat_kws(&["instead", "of"]) {
            TriggerTiming::InsteadOf
        } else {
            return Err(self.unexpected());
        };
        let mut events = 0u8;
        let mut columns = Vec::new();
        loop {
            let pos = self.pos();
            if self.eat_kw("insert") {
                if events & TRIG_INSERT != 0 {
                    return Err(sql_err_at("42601", "duplicate trigger event", pos));
                }
                events |= TRIG_INSERT;
            } else if self.eat_kw("delete") {
                if events & TRIG_DELETE != 0 {
                    return Err(sql_err_at("42601", "duplicate trigger event", pos));
                }
                events |= TRIG_DELETE;
            } else if self.eat_kw("update") {
                if events & TRIG_UPDATE != 0 {
                    return Err(sql_err_at("42601", "duplicate trigger event", pos));
                }
                events |= TRIG_UPDATE;
                if self.eat_kw("of") {
                    for col in self.comma_list(Self::name)? {
                        if columns.iter().any(|c: &Name| c.text == col.text) {
                            return Err(sql_err_at("42701", format!("column \"{}\" specified more than once", col.text), col.pos));
                        }
                        columns.push(col);
                    }
                }
            } else if self.eat_kw("truncate") {
                if events & TRIG_TRUNCATE != 0 {
                    return Err(sql_err_at("42601", "duplicate trigger event", pos));
                }
                events |= TRIG_TRUNCATE;
            } else {
                return Err(self.unexpected());
            }
            if !self.eat_kw("or") {
                break;
            }
        }
        self.expect_kw("on")?;
        let table = self.object_name()?;
        let mut defer = Deferral::Never;
        let (mut old_table, mut new_table) = (None, None);
        if constraint {
            if self.is_kw("from") {
                return Err(self.unsupported("FROM in CONSTRAINT TRIGGER"));
            }
            defer = self.deferral()?;
        } else if self.eat_kw("referencing") {
            self.transition_tables(timing, events, !columns.is_empty(), &mut old_table, &mut new_table)?;
        }
        let level = if constraint {
            self.expect_kw("for")?;
            self.expect_kw("each")?;
            self.expect_kw("row")?;
            TriggerLevel::Row
        } else if self.eat_kw("for") {
            self.eat_kw("each");
            if self.eat_kw("row") {
                TriggerLevel::Row
            } else if self.eat_kw("statement") {
                TriggerLevel::Statement
            } else {
                return Err(self.unexpected());
            }
        } else {
            // W PostgreSQL pominięcie `FOR EACH ...` oznacza `FOR EACH STATEMENT`.
            TriggerLevel::Statement
        };
        let when = if self.eat_kw("when") {
            self.expect_op("(")?;
            let start = self.pos();
            let expr = self.without_subqueries("trigger WHEN condition", Self::expr)?;
            let text = self.sql[start..self.toks[self.i - 1].end].to_string();
            self.expect_op(")")?;
            Some((expr, text))
        } else {
            None
        };
        self.expect_kw("execute")?;
        if !self.eat_kw("function") && !self.eat_kw("procedure") {
            return Err(self.unexpected());
        }
        let function = self.object_name()?;
        self.expect_op("(")?;
        let args = if self.eat_op(")") {
            Vec::new()
        } else {
            let list = self.comma_list(|p| {
                let s = match p.peek().clone() {
                    Tok::String(s) | Tok::Number(s) | Tok::Word(s) | Tok::Quoted(s) => s,
                    _ => return Err(p.unexpected()),
                };
                p.advance();
                Ok(s)
            })?;
            self.expect_op(")")?;
            list
        };
        Ok(Statement::CreateTrigger(Box::new(CreateTrigger {
            name,
            or_replace,
            timing,
            level,
            events,
            columns,
            table,
            constraint,
            defer,
            old_table,
            new_table,
            when,
            function,
            args,
        })))
    }

    /// `{ OLD | NEW } TABLE [AS] nazwa ...` po `REFERENCING`, z regułami i komunikatami PostgreSQL.
    fn transition_tables(&mut self, timing: TriggerTiming, events: u8, of: bool, old: &mut Option<Name>, new: &mut Option<Name>) -> Result<()> {
        loop {
            let pos = self.pos();
            let is_new = self.eat_kw("new");
            if !is_new && !self.eat_kw("old") {
                if old.is_none() && new.is_none() {
                    return Err(self.unexpected());
                }
                break;
            }
            if self.eat_kw("row") {
                return Err(sql_err_at("0A000", "ROW variable naming in the REFERENCING clause is not supported", pos)
                    .with_hint("Use OLD TABLE or NEW TABLE for naming transition tables."));
            }
            self.expect_kw("table")?;
            self.eat_kw("as");
            let name = self.name()?;
            let bad = |code, msg: &str| Err(sql_err_at(code, msg, pos));
            if timing != TriggerTiming::After {
                return bad("42P17", "transition table name can only be specified for an AFTER trigger");
            }
            if events & TRIG_TRUNCATE != 0 {
                return bad("0A000", "TRUNCATE triggers with transition tables are not supported");
            }
            if events.count_ones() > 1 {
                return bad("0A000", "transition tables cannot be specified for triggers with more than one event");
            }
            if of {
                return bad("0A000", "transition tables cannot be specified for triggers with column lists");
            }
            let slot = if is_new {
                if events == TRIG_DELETE {
                    return bad("42P17", "NEW TABLE can only be specified for an INSERT or UPDATE trigger");
                }
                if new.is_some() {
                    return bad("42P17", "NEW TABLE cannot be specified multiple times");
                }
                &mut *new
            } else {
                if events == TRIG_INSERT {
                    return bad("42P17", "OLD TABLE can only be specified for a DELETE or UPDATE trigger");
                }
                if old.is_some() {
                    return bad("42P17", "OLD TABLE cannot be specified multiple times");
                }
                &mut *old
            };
            *slot = Some(name);
            if let (Some(o), Some(n)) = (&*old, &*new)
                && o.text == n.text
            {
                return bad("42P17", "OLD TABLE name and NEW TABLE name cannot be the same");
            }
        }
        Ok(())
    }

    /// `DROP TRIGGER [IF EXISTS] nazwa ON tabela [CASCADE | RESTRICT]`.
    fn drop_trigger(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let name = self.name()?;
        self.expect_kw("on")?;
        let table = self.object_name()?;
        let cascade = self.cascade();
        Ok(Statement::DropTrigger { name, table, if_exists, cascade })
    }

    /// `ALTER TRIGGER nazwa ON tabela RENAME TO nowa_nazwa`.
    fn alter_trigger(&mut self) -> Result<Statement> {
        self.i += 2;
        let name = self.name()?;
        self.expect_kw("on")?;
        let table = self.object_name()?;
        if self.eat_kws(&["rename", "to"]) {
            let new_name = self.name()?;
            return Ok(Statement::AlterTriggerRename { name, table, new_name });
        }
        let Tok::Word(w) = self.peek() else { return Err(self.unexpected()) };
        Err(self.unsupported(&format!("ALTER TRIGGER ... {}", w.to_uppercase())))
    }

    /// Typ wyniku: zwykły, enum albo nazwa tabeli (rozróżniane przy tworzeniu funkcji w `routine.rs`).
    fn result_type(&mut self, _row_of: &mut Option<ObjectName>) -> Result<AstReturnType> {
        let ty = self.type_name()?;
        if self.is_op("%") {
            return Err(self.unsupported("%TYPE, %ROWTYPE or an array of rows as a function result"));
        }
        Ok(AstReturnType::Value(ty))
    }

    /// Kolumny z `RETURNS TABLE (nazwa typ, ...)`.
    fn table_columns(&mut self, args: &mut Vec<FunctionArg>) -> Result<()> {
        if args.iter().any(|a| a.mode.is_output()) {
            return Err(sql_err_at("42P13", "OUT and INOUT arguments aren't allowed in TABLE functions", self.pos()));
        }
        self.expect_op("(")?;
        args.extend(self.comma_list(|p| Ok(FunctionArg { name: Some(p.name()?), ty: p.type_name()?, mode: ArgMode::Table, default: None }))?);
        self.expect_op(")")
    }

    /// `IN`, `OUT`, `INOUT`, `IN OUT` albo `VARIADIC`.
    fn arg_mode(&mut self) -> Option<ArgMode> {
        if self.eat_kw("in") {
            Some(if self.eat_kw("out") { ArgMode::InOut } else { ArgMode::In })
        } else if self.eat_kw("out") {
            Some(ArgMode::Out)
        } else if self.eat_kw("inout") {
            Some(ArgMode::InOut)
        } else {
            self.eat_kw("variadic").then_some(ArgMode::Variadic)
        }
    }

    /// Wartość domyślna parametru; zostaje z niej tekst, tak samo jak w pliku.
    #[inline(never)]
    fn arg_default(&mut self) -> Result<Option<String>> {
        if !self.eat_kw("default") && !self.eat_op("=") {
            return Ok(None);
        }
        let (start, params, sequences) = (self.pos(), self.params, self.sequences);
        self.without_subqueries("parameter default value", |p| p.expr_bp(0))?;
        if self.params != params {
            return Err(sql_err_at("42P02", "there is no parameter $1", start));
        }
        if std::mem::replace(&mut self.sequences, sequences) != sequences {
            return Err(sql_err_at("0A000", "sequence functions in a parameter default value are not supported yet", start));
        }
        Ok(Some(self.sql[start..self.toks[self.i - 1].end].to_string()))
    }

    /// Argumenty w `DROP FUNCTION`: bez wartości domyślnych.
    fn drop_args(&mut self) -> Result<Vec<FunctionArg>> {
        let (pos, args) = (self.pos(), self.function_args()?);
        match args.iter().any(|a| a.default.is_some()) {
            true => Err(sql_err_at("42601", "a default value is not allowed here", pos)),
            false => Ok(args),
        }
    }

    /// `([tryb] [nazwa] typ [DEFAULT wartość], ...)` z definicji funkcji albo z `DROP FUNCTION`.
    fn function_args(&mut self) -> Result<Vec<FunctionArg>> {
        self.expect_op("(")?;
        if self.eat_op(")") {
            return Ok(Vec::new());
        }
        let list = self.comma_list(|p| {
            let mode = p.arg_mode();
            // `f(integer)` i `f(a integer)` zaczynają się tak samo: najpierw próbujemy samego typu
            let start = p.i;
            let ends = |p: &Self| p.is_op(",") || p.is_op(")") || p.is_kw("default") || p.is_op("=");
            let plain = p.type_name();
            let (name, ty) = match plain {
                Ok(ty) if ends(p) => (None, ty),
                plain => {
                    p.i = start;
                    let name = p.name()?;
                    if ends(p) {
                        return Err(plain.err().unwrap_or_else(|| p.unexpected()));
                    }
                    // tryb może też stać za nazwą: `a OUT integer`
                    let late = if mode.is_none() { p.arg_mode() } else { None };
                    let ty = p.type_name()?;
                    let mode = mode.or(late).unwrap_or(ArgMode::In);
                    return Ok(FunctionArg { name: Some(name), ty, mode, default: p.arg_default()? });
                }
            };
            Ok(FunctionArg { name, ty, mode: mode.unwrap_or(ArgMode::In), default: p.arg_default()? })
        })?;
        self.expect_op(")")?;
        Ok(list)
    }

    /// Czego nie może zawierać zapytanie widoku (także zmaterializowanego).
    fn view_query_rules(&self) -> Result<()> {
        if self.params > 0 {
            return Err(sql_err("42P02", "there is no parameter $1"));
        }
        if self.sequences {
            return Err(sql_err("0A000", "a view with nextval(), setval() or pg_create_restore_point() is not supported yet"));
        }
        if self.lock.is_some() {
            return Err(sql_err("0A000", "a view with FOR UPDATE or FOR SHARE is not supported yet"));
        }
        Ok(())
    }

    /// `CREATE MATERIALIZED VIEW [IF NOT EXISTS] nazwa [(kolumny)] AS zapytanie [WITH [NO] DATA]`.
    fn create_matview(&mut self) -> Result<Statement> {
        self.i += 3;
        let if_not_exists = self.eat_kws(&["if", "not", "exists"]);
        let name = self.object_name()?;
        let columns = if self.is_op("(") { self.names()? } else { Vec::new() };
        self.table_storage()?;
        self.tablespace()?;
        self.expect_kw("as")?;
        if !self.starts_query() {
            return Err(self.unexpected());
        }
        let start = self.pos();
        let query = self.select()?;
        let text = self.sql[start..self.toks[self.i - 1].end].to_string();
        let data = self.with_data()?;
        if self.params > 0 {
            return Err(sql_err("0A000", "materialized views may not be defined using bound parameters"));
        }
        self.view_query_rules()?;
        Ok(Statement::CreateMatView { name, if_not_exists, columns, query: Box::new(query), text, data })
    }

    /// `[WITH [NO] DATA]` – domyślnie `WITH DATA`.
    fn with_data(&mut self) -> Result<bool> {
        if !self.eat_kw("with") {
            return Ok(true);
        }
        let no = self.eat_kw("no");
        self.expect_kw("data")?;
        Ok(!no)
    }

    /// `REFRESH MATERIALIZED VIEW [CONCURRENTLY] nazwa [WITH [NO] DATA]`.
    fn refresh_matview(&mut self) -> Result<Statement> {
        self.advance();
        self.expect_kw("materialized")?;
        self.expect_kw("view")?;
        let concurrently = self.eat_kw("concurrently");
        let name = self.object_name()?;
        let data = self.with_data()?;
        Ok(Statement::RefreshMatView { name, concurrently, data })
    }

    /// `REINDEX [(opcje)] INDEX | TABLE | SCHEMA | DATABASE | SYSTEM [CONCURRENTLY] nazwa`. `CONCURRENTLY` i `VERBOSE` niczego nie
    /// zmieniają: czytelnicy i tak nie czekają, a pisarz jest jeden.
    fn reindex(&mut self) -> Result<Statement> {
        self.advance();
        if self.eat_op("(") {
            loop {
                let option = self.option_name()?;
                match option.text.as_str() {
                    "verbose" | "concurrently" => {
                        let _ = self.eat_kw("true") || self.eat_kw("false") || self.eat_kw("on") || self.eat_kw("off");
                    }
                    "tablespace" => return Err(sql_err_at("0A000", "TABLESPACE is not supported yet", option.pos)),
                    o => return Err(sql_err_at("42601", format!("unrecognized REINDEX option \"{o}\""), option.pos)),
                }
                if !self.eat_op(",") {
                    break;
                }
            }
            self.expect_op(")")?;
        }
        let Some(kind) = ["index", "table", "schema", "database", "system"].into_iter().find(|k| self.eat_kw(k)) else {
            return Err(self.unexpected());
        };
        self.eat_kw("concurrently");
        Ok(Statement::Reindex(match kind {
            "index" => Reindex::Index(self.object_name()?),
            "table" => Reindex::Table(self.object_name()?),
            "schema" => Reindex::Schema(self.name()?),
            _ => {
                if !matches!(self.peek(), Tok::Eof) && !self.is_op(";") {
                    let name = self.name()?;
                    if name.text != "jadeite" {
                        return Err(sql_err_at("0A000", "can only reindex the currently open database", name.pos));
                    }
                }
                Reindex::Everything { system: kind == "system" }
            }
        }))
    }

    /// `BACKUP TO 'plik'` albo `BACKUP TO $1`.
    fn backup(&mut self) -> Result<Statement> {
        self.advance();
        self.expect_kw("to")?;
        if !matches!(self.peek(), Tok::String(_) | Tok::Param(_)) {
            return Err(self.unexpected());
        }
        Ok(Statement::Backup(self.primary()?.0))
    }

    /// `RUNSCRIPT FROM 'plik' [[WITH] (CONTINUE_ON_ERROR [wartość logiczna])]`, plik także jako `$1`.
    fn run_script(&mut self) -> Result<Statement> {
        self.advance();
        self.expect_kw("from")?;
        if !matches!(self.peek(), Tok::String(_) | Tok::Param(_)) {
            return Err(self.unexpected());
        }
        let file = self.primary()?.0;
        let mut continue_on_error = false;
        if self.eat_kw("with") && !self.is_op("(") {
            return Err(self.unexpected());
        }
        if self.eat_op("(") {
            self.expect_kw("continue_on_error")?;
            continue_on_error = if self.eat_kw("false") || self.eat_kw("off") {
                false
            } else {
                let _ = self.eat_kw("true") || self.eat_kw("on");
                true
            };
            self.expect_op(")")?;
        }
        Ok(Statement::RunScript { file, continue_on_error })
    }

    /// `VACUUM [(opcje)] | [FULL] [FREEZE] [VERBOSE] [ANALYZE] [[ONLY] tabela [(kol, ...)], ...]`.
    fn vacuum(&mut self) -> Result<Statement> {
        self.advance();
        let mut truncate = true;
        let mut analyze = false;
        let eat_bool = |p: &mut Self| -> Option<bool> {
            if p.eat_kw("true") || p.eat_kw("on") {
                Some(true)
            } else if p.eat_kw("false") || p.eat_kw("off") {
                Some(false)
            } else {
                None
            }
        };
        if self.eat_op("(") {
            loop {
                let option = self.option_name()?;
                match option.text.as_str() {
                    "analyze" | "analyse" => analyze = eat_bool(self).unwrap_or(true),
                    "truncate" => truncate = eat_bool(self).unwrap_or(true),
                    "full" | "freeze" | "verbose" | "disable_page_skipping" | "skip_locked" | "process_main"
                    | "process_toast" | "skip_database_stats" | "only_database_stats" => {
                        let _ = eat_bool(self);
                    }
                    "index_cleanup" => {
                        let _ = eat_bool(self).is_some() || self.eat_kw("auto");
                    }
                    o => return Err(sql_err_at("42601", format!("unrecognized VACUUM option \"{o}\""), option.pos)),
                }
                if !self.eat_op(",") {
                    break;
                }
            }
            self.expect_op(")")?;
        } else {
            let _ = self.eat_kw("full");
            let _ = self.eat_kw("freeze");
            let _ = self.eat_kw("verbose");
            analyze = self.eat_kw("analyze") || self.eat_kw("analyse");
        }
        Ok(Statement::Vacuum(Vacuum { tables: self.vacuumed(analyze)?, truncate }))
    }

    /// `ANALYZE [VERBOSE | (opcje)] [tabela [(kolumny)], ...]`.
    fn analyze(&mut self) -> Result<Statement> {
        self.advance();
        if self.eat_op("(") {
            loop {
                let option = self.option_name()?;
                match option.text.as_str() {
                    "buffer_usage_limit" => self.advance(),
                    "verbose" | "skip_locked" => {
                        let _ = ["true", "on", "false", "off"].iter().any(|w| self.eat_kw(w));
                    }
                    o => return Err(sql_err_at("42601", format!("unrecognized ANALYZE option \"{o}\""), option.pos)),
                }
                if !self.eat_op(",") {
                    break;
                }
            }
            self.expect_op(")")?;
        } else {
            self.eat_kw("verbose");
        }
        Ok(Statement::Analyze(self.vacuumed(true)?))
    }

    /// Tabele z `VACUUM` i `ANALYZE`.
    fn vacuumed(&mut self, analyze: bool) -> Result<Vec<ObjectName>> {
        let mut tables = Vec::new();
        if !matches!(self.peek(), Tok::Eof) && !self.is_op(";") {
            loop {
                self.eat_kw("only");
                tables.push(self.object_name()?);
                if self.eat_op("(") {
                    let pos = self.pos();
                    if !analyze {
                        return Err(sql_err_at("42601", "ANALYZE option must be specified when a column list is provided", pos));
                    }
                    let _ = self.comma_list(Self::name)?;
                    self.expect_op(")")?;
                }
                if !self.eat_op(",") {
                    break;
                }
            }
        }
        Ok(tables)
    }

    /// `PREPARE nazwa [(typ, ...)] AS zapytanie albo zmiana danych`. Parametry `$n` należą do tamtej instrukcji, nie do `PREPARE`.
    fn prepare(&mut self) -> Result<Statement> {
        self.advance();
        let name = self.name()?.text;
        let types = if self.eat_op("(") {
            let types = self.comma_list(Self::type_name)?;
            self.expect_op(")")?;
            types
        } else {
            Vec::new()
        };
        self.expect_kw("as")?;
        if !self.starts_query() && !self.starts_data_change() {
            return Err(self.unexpected());
        }
        let start = self.pos();
        self.statement()?;
        let text = self.sql[start..self.toks[self.i - 1].end].to_string();
        (self.params, self.sequences, self.notifies, self.lock) = (0, false, false, None);
        Ok(Statement::Prepare(Box::new(Prepare { name, types, text, start })))
    }

    fn execute(&mut self) -> Result<Statement> {
        let start = self.pos();
        self.advance();
        let name = self.name()?.text;
        let mut args = Vec::new();
        if self.eat_op("(") {
            let outer = self.no_subquery.replace("EXECUTE parameter");
            args = self.comma_list(Self::expr)?;
            self.no_subquery = outer;
            self.expect_op(")")?;
        }
        Ok(Statement::Execute(Box::new(Execute { name, args, start, end: self.toks[self.i - 1].end })))
    }

    fn lock_table(&mut self) -> Result<Statement> {
        self.advance();
        self.eat_kw("table");
        let tables = self.comma_list(|p| {
            p.eat_kw("only");
            let name = p.object_name()?;
            p.eat_op("*");
            Ok(name)
        })?;
        let mut mode = TableLock::AccessExclusive;
        if self.eat_kw("in") {
            let modes: [(&[&str], TableLock); 8] = [
                (&["access", "share"], TableLock::AccessShare),
                (&["row", "share"], TableLock::RowShare),
                (&["row", "exclusive"], TableLock::RowExclusive),
                (&["share", "update", "exclusive"], TableLock::ShareUpdateExclusive),
                (&["share", "row", "exclusive"], TableLock::ShareRowExclusive),
                (&["share"], TableLock::Share),
                (&["exclusive"], TableLock::Exclusive),
                (&["access", "exclusive"], TableLock::AccessExclusive),
            ];
            let found = modes.iter().find(|(words, _)| self.eat_kws(words)).map(|m| m.1);
            mode = found.ok_or_else(|| self.unexpected())?;
            self.expect_kw("mode")?;
        }
        Ok(Statement::LockTable(LockTable { tables, mode, nowait: self.eat_kw("nowait") }))
    }

    /// Nazwa opcji: słowa zastrzeżone z `REINDEX`/`VACUUM`, których [`Self::name`] samo nie przyjmie.
    fn option_name(&mut self) -> Result<Name> {
        let pos = self.pos();
        match ["verbose", "concurrently", "full", "freeze", "analyze", "analyse", "truncate"].into_iter().find(|k| self.eat_kw(k)) {
            Some(k) => Ok(Name { text: k.into(), pos }),
            None => self.name(),
        }
    }

    /// `DROP [MATERIALIZED] VIEW` za słowem `VIEW`.
    fn drop_view(&mut self, materialized: bool) -> Result<Statement> {
        let if_exists = self.eat_kws(&["if", "exists"]);
        let names = self.comma_list(Self::object_name)?;
        let cascade = self.cascade();
        Ok(Statement::DropView { names, if_exists, cascade, materialized })
    }

    /// Opcje widoku z `WITH (nazwa [= wartość], ...)` albo `SET (...)`.
    fn view_options(&mut self) -> Result<ViewChange> {
        self.expect_op("(")?;
        let mut out = ViewChange::default();
        let mut seen: Vec<String> = Vec::new();
        loop {
            let name = self.name()?.text;
            let value = if self.eat_op("=") {
                let v = match self.peek().clone() {
                    Tok::Word(w) | Tok::String(w) | Tok::Number(w) => w,
                    _ => return Err(self.unexpected()),
                };
                self.advance();
                Some(v)
            } else {
                None
            };
            if seen.contains(&name) {
                return Err(sql_err("22023", format!("parameter \"{name}\" specified more than once")));
            }
            match name.as_str() {
                "check_option" => {
                    out.check = Some(match value.as_deref() {
                        Some("local") => Some(CheckOption::Local),
                        Some("cascaded") => Some(CheckOption::Cascaded),
                        v => {
                            let mut e = sql_err("22023", format!("invalid value for enum option \"check_option\": {}", v.unwrap_or("true")));
                            super::exec::set_detail(&mut e, "Valid values are \"local\" and \"cascaded\".".into());
                            return Err(e);
                        }
                    });
                }
                "security_barrier" | "security_invoker" => {
                    let text = value.as_deref().unwrap_or("true");
                    let Ok(super::types::Value::Boolean(on)) = super::types::parse_text(text, DataType::Boolean) else {
                        return Err(sql_err("22023", format!("invalid value for boolean option \"{name}\": {text}")));
                    };
                    if name == "security_invoker" {
                        out.invoker = Some(on);
                    } else {
                        self.ignore(&name, "conditions of a view are always checked by the same query");
                    }
                }
                other => return Err(sql_err("22023", format!("unrecognized parameter \"{other}\""))),
            }
            seen.push(name);
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op(")")?;
        Ok(out)
    }

    /// Nazwy opcji z `ALTER VIEW ... RESET (...)`: wracają do wartości domyślnych.
    fn reset_view_options(&mut self) -> Result<ViewChange> {
        let mut out = ViewChange::default();
        for name in self.names()? {
            match name.text.as_str() {
                "check_option" => out.check = Some(None),
                "security_invoker" => out.invoker = Some(false),
                "security_barrier" => {}
                other => return Err(sql_err("22023", format!("unrecognized parameter \"{other}\""))),
            }
        }
        Ok(out)
    }

    /// `SET DEFAULT wyrażenie` albo `DROP DEFAULT` kolumny `column`; `None` = stoi tu coś innego.
    fn column_default(&mut self, column: Name) -> Result<Option<Alter>> {
        if self.eat_kws(&["drop", "default"]) {
            return Ok(Some(Alter::Default { column, default: None }));
        }
        if !self.eat_kws(&["set", "default"]) {
            return Ok(None);
        }
        let start = self.pos();
        let e = self.without_subqueries("DEFAULT expression", Self::expr)?;
        let text = self.sql[start..self.toks[self.i - 1].end].to_string();
        Ok(Some(Alter::Default { column, default: Some((e, text)) }))
    }

    /// `ALTER [MATERIALIZED] VIEW [IF EXISTS] nazwa RENAME [COLUMN] ...` lub `SET SCHEMA` (`MATERIALIZED` już przeczytane).
    fn alter_view(&mut self, materialized: bool) -> Result<Statement> {
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let name = self.object_name()?;
        if self.eat_kws(&["set", "schema"]) {
            return Ok(Statement::AlterView { name, if_exists, action: Alter::SetSchema(self.name()?), materialized });
        }
        if let Some(to) = self.owner_to()? {
            let on = if materialized { CommentOn::MatView(name) } else { CommentOn::View(name) };
            return Ok(Statement::Owner { on, if_exists, to });
        }
        if !materialized && matches!(self.peek_at(1), Tok::Op("(")) && (self.is_kw("set") || self.is_kw("reset")) {
            let set = self.is_kw("set");
            self.advance();
            let change = if set { self.view_options()? } else { self.reset_view_options()? };
            return Ok(Statement::AlterView { name, if_exists, action: Alter::ViewOptions(change), materialized });
        }
        if !materialized && self.eat_kw("alter") {
            self.eat_kw("column");
            let column = self.name()?;
            let action = self.column_default(column)?.ok_or_else(|| self.unexpected())?;
            return Ok(Statement::AlterView { name, if_exists, action, materialized });
        }
        if !self.eat_kw("rename") {
            let what = if materialized { "this form of ALTER MATERIALIZED VIEW" } else { "this form of ALTER VIEW" };
            return Err(self.unsupported(what));
        }
        let action = if self.eat_kw("to") {
            Alter::RenameTable(self.name()?)
        } else {
            self.eat_kw("column");
            let old = self.name()?;
            self.expect_kw("to")?;
            Alter::RenameColumn(old, self.name()?)
        };
        Ok(Statement::AlterView { name, if_exists, action, materialized })
    }

    fn alter_index(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let name = self.object_name()?;
        let quiet = self.eat_kws(&["alter"]) && {
            self.eat_kw("column");
            self.unsigned("a column number")?;
            self.column_hint()?
        };
        if quiet || self.storage_action(INDEX_PARAMETERS)? {
            return Ok(Statement::NoEffect { on: Some(CommentOn::Index(name)), if_exists });
        }
        if self.eat_kws(&["attach", "partition"]) {
            return Ok(Statement::AttachIndex { name, partition: self.object_name()? });
        }
        if !self.eat_kw("rename") {
            return Err(self.unsupported("this form of ALTER INDEX"));
        }
        self.expect_kw("to")?;
        Ok(Statement::RenameIndex { name, if_exists, new: self.name()? })
    }

    /// Argument wywołania; nazwa z `nazwa => wartość` trafia do `names` (po takim nie może już stać argument bez nazwy).
    fn argument(&mut self, names: &mut Vec<Name>) -> Result<Tall> {
        if matches!(self.peek(), Tok::Word(_) | Tok::Quoted(_)) && matches!(self.peek_at(1), Tok::Op("=>")) {
            let name = self.name()?;
            if let Some(n) = names.iter().find(|n| n.text == name.text) {
                return Err(sql_err_at("42601", format!("argument name \"{}\" used more than once", n.text), name.pos));
            }
            names.push(name);
            self.advance();
        } else if !names.is_empty() {
            return Err(sql_err_at("42601", "positional argument cannot follow named argument", self.pos()));
        }
        self.expr_bp(0)
    }

    fn alter_table(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let (name, only) = self.only_table()?;
        if self.eat_kws(&["set", "schema"]) {
            return Ok(Statement::AlterTable { name, if_exists, only, actions: vec![Alter::SetSchema(self.name()?)] });
        }
        if self.eat_kw("rename") {
            let constraint = self.eat_kw("constraint");
            let action = if !constraint && self.eat_kw("to") {
                Alter::RenameTable(self.name()?)
            } else {
                if !constraint {
                    self.eat_kw("column");
                }
                let old = self.name()?;
                self.expect_kw("to")?;
                let new = self.name()?;
                if constraint { Alter::RenameConstraint(old, new) } else { Alter::RenameColumn(old, new) }
            };
            return Ok(Statement::AlterTable { name, if_exists, only, actions: vec![action] });
        }
        let actions = self.comma_list(|p| p.alter_action(&name))?;
        Ok(Statement::AlterTable { name, if_exists, only, actions })
    }

    fn unsigned(&mut self, what: &str) -> Result<()> {
        let Tok::Number(n) = self.peek() else { return Err(self.unexpected()) };
        if !n.bytes().all(|b| b.is_ascii_digit()) {
            return Err(sql_err_at("42601", format!("syntax error: expected {what}"), self.pos()));
        }
        self.advance();
        Ok(())
    }

    /// `SET (...)`, `RESET (...)`, `SET TABLESPACE`: sposób zapisu tabeli albo indeksu.
    fn storage_action(&mut self, known: &[&str]) -> Result<bool> {
        let parens = matches!(self.peek_at(1), Tok::Op("("));
        if parens && (self.is_kw("set") || self.is_kw("reset")) {
            let set = self.is_kw("set");
            self.advance();
            self.storage_parameters(known, set)?;
            return Ok(true);
        }
        if self.is_kw("set") && self.is_kw_at(1, "tablespace") {
            self.advance();
            return self.tablespace();
        }
        Ok(false)
    }

    /// Za `ALTER COLUMN k`: ustawienia, które w PostgreSQL wpływają tylko na zapis i statystyki.
    fn column_hint(&mut self) -> Result<bool> {
        if self.eat_kws(&["set", "statistics"]) {
            if !self.eat_kw("default") {
                self.eat_op("-");
                self.unsigned("a number")?;
            }
            self.ignore("SET STATISTICS", OWN_ESTIMATES);
            return Ok(true);
        }
        if self.is_kw("set") && (self.is_kw_at(1, "storage") || self.is_kw_at(1, "compression")) {
            self.advance();
            return self.column_storage();
        }
        if matches!(self.peek_at(1), Tok::Op("(")) && (self.is_kw("set") || self.is_kw("reset")) {
            return self.storage_action(&["n_distinct", "n_distinct_inherited"]);
        }
        Ok(false)
    }

    /// Zmiany tabeli, które nie dotyczą danych ani wyników.
    fn quiet_action(&mut self) -> Result<Option<Alter>> {
        let mut index = None;
        if let Some(to) = self.owner_to()? {
            return Ok(Some(Alter::Owner(to)));
        }
        if self.storage_action(TABLE_PARAMETERS)? || self.eat_kws(&["set", "logged"]) {
        } else if self.eat_kws(&["set", "unlogged"]) {
            self.ignore("SET UNLOGGED", ALWAYS_LOGGED);
        } else if self.eat_kws(&["set", "without", "cluster"]) || self.eat_kws(&["set", "without", "oids"]) {
        } else if self.eat_kws(&["set", "access", "method"]) {
            if !self.eat_kw("heap") {
                self.expect_kw("default")?;
            }
        } else if self.eat_kws(&["cluster", "on"]) {
            index = Some(self.name()?);
            self.ignore("CLUSTER ON", "rows are always stored in primary key order");
        } else if self.eat_kws(&["replica", "identity"]) {
            if self.eat_kws(&["using", "index"]) {
                index = Some(self.name()?);
            } else if !["default", "full", "nothing"].into_iter().any(|k| self.eat_kw(k)) {
                return Err(self.unexpected());
            }
            self.ignore("REPLICA IDENTITY", "there is no replication");
        } else {
            return Ok(None);
        }
        Ok(Some(Alter::NoEffect { column: None, index }))
    }

    fn alter_action(&mut self, table: &ObjectName) -> Result<Alter> {
        if let Some(a) = self.quiet_action()? {
            return Ok(a);
        }
        if self.eat_kws(&["attach", "partition"]) {
            let name = self.object_name()?;
            let (bounds, pos) = self.partition_bounds()?;
            return Ok(Alter::Attach { name, bounds, pos });
        }
        if self.eat_kws(&["detach", "partition"]) {
            let name = self.object_name()?;
            // inni i tak widzą stan sprzed zmiany, więc te słowa niczego nie zmieniają
            let _ = self.eat_kw("concurrently") || self.eat_kw("finalize");
            return Ok(Alter::Detach(name));
        }
        if self.eat_kw("inherit") {
            return Ok(Alter::Inherit(self.object_name()?));
        }
        if self.eat_kws(&["no", "inherit"]) {
            return Ok(Alter::NoInherit(self.object_name()?));
        }
        if self.eat_kws(&["validate", "constraint"]) {
            return Ok(Alter::Validate(self.name()?));
        }
        if self.eat_kw("add") {
            let column = self.eat_kw("column");
            let if_not_exists = self.eat_kws(&["if", "not", "exists"]);
            let mut element = CreateTable::new(table.clone());
            let pos = self.pos();
            let not_valid = self.element(&mut element)?;
            if element.columns.is_empty() && (column || if_not_exists) {
                return Err(sql_err_at("42601", "syntax error: expected a column definition", pos));
            }
            return Ok(Alter::Add { if_not_exists, element: Box::new(element), not_valid });
        }
        if self.eat_kw("drop") {
            let constraint = self.eat_kw("constraint");
            if !constraint {
                self.eat_kw("column");
            }
            let if_exists = self.eat_kws(&["if", "exists"]);
            let name = self.name()?;
            let cascade = self.cascade();
            return Ok(match constraint {
                true => Alter::DropConstraint { name, if_exists, cascade },
                false => Alter::DropColumn { name, if_exists, cascade },
            });
        }
        for (words, force, on) in [(&["enable"][..], false, true), (&["disable"], false, false), (&["force"], true, true), (&["no", "force"], true, false)] {
            if words.iter().chain(&["row", "level", "security"]).enumerate().all(|(i, w)| self.is_kw_at(i, w)) {
                self.i += words.len() + 3;
                return Ok(Alter::RowSecurity { force, on });
            }
        }
        if self.eat_kw("enable") {
            if self.eat_kw("replica") || self.eat_kw("always") {
                self.expect_kw("trigger")?;
                let _ = if self.eat_kw("all") {
                    TriggerTarget::All
                } else if self.eat_kw("user") {
                    TriggerTarget::User
                } else {
                    TriggerTarget::Name(self.name()?)
                };
                return Err(self.unsupported("ALTER TABLE ... ENABLE REPLICA/ALWAYS TRIGGER"));
            }
            if self.eat_kw("trigger") {
                let target = if self.eat_kw("all") {
                    TriggerTarget::All
                } else if self.eat_kw("user") {
                    TriggerTarget::User
                } else {
                    TriggerTarget::Name(self.name()?)
                };
                return Ok(Alter::Trigger { target, enable: true });
            }
            return Err(self.unsupported("ALTER TABLE ... ENABLE"));
        }
        if self.eat_kw("disable") {
            if self.eat_kw("trigger") {
                let target = if self.eat_kw("all") {
                    TriggerTarget::All
                } else if self.eat_kw("user") {
                    TriggerTarget::User
                } else {
                    TriggerTarget::Name(self.name()?)
                };
                return Ok(Alter::Trigger { target, enable: false });
            }
            return Err(self.unsupported("ALTER TABLE ... DISABLE"));
        }
        if !self.eat_kw("alter") {
            let Tok::Word(w) = self.peek() else { return Err(self.unexpected()) };
            return Err(self.unsupported(&format!("ALTER TABLE ... {}", w.to_uppercase())));
        }
        if self.eat_kw("constraint") {
            let name = self.name()?;
            self.reject(&["enforced", "inherit", "no"])?;
            let start = self.i;
            let defer = self.deferral()?;
            if self.i == start {
                return Err(self.unexpected());
            }
            return Ok(Alter::Constraint { name, defer });
        }
        self.eat_kw("column");
        let column = self.name()?;
        if self.column_hint()? {
            return Ok(Alter::NoEffect { column: Some(column), index: None });
        }
        if self.eat_kw("type") || self.eat_kws(&["set", "data", "type"]) {
            let ty = self.type_name()?;
            let collation = if self.eat_kw("collate") { Some(self.collation_name(false)?) } else { None };
            let using = if self.eat_kw("using") { Some(self.without_subqueries("transform expression", Self::expr)?) } else { None };
            Ok(Alter::Type { column, ty, collation, using })
        } else if let Some(change) = self.column_default(column.clone())? {
            Ok(change)
        } else if self.eat_kws(&["set", "not", "null"]) {
            Ok(Alter::NotNull { column, set: true })
        } else if self.eat_kws(&["drop", "not", "null"]) {
            Ok(Alter::NotNull { column, set: false })
        } else if self.eat_kws(&["set", "expression"]) {
            self.expect_kw("as")?;
            let expr = Some(self.generation_expression()?);
            Ok(Alter::Expression { column, if_exists: false, expr })
        } else if self.eat_kws(&["drop", "expression"]) {
            Ok(Alter::Expression { column, if_exists: self.eat_kws(&["if", "exists"]), expr: None })
        } else if self.eat_kws(&["add", "generated"]) {
            self.add_identity(column)
        } else if self.eat_kws(&["drop", "identity"]) {
            Ok(Alter::DropIdentity { column, if_exists: self.eat_kws(&["if", "exists"]) })
        } else {
            let (mut generated, mut increment, mut restart) = (None, None, None);
            loop {
                if self.eat_kws(&["set", "generated", "always"]) {
                    generated = Some(Identity::Always);
                } else if self.eat_kws(&["set", "generated", "by", "default"]) {
                    generated = Some(Identity::ByDefault);
                } else if self.eat_kws(&["set", "increment"]) {
                    increment = Some(self.increment()?);
                } else if self.eat_kw("restart") {
                    restart = Some(self.restart()?);
                } else {
                    break;
                }
            }
            if generated.is_some() || increment.is_some() || restart.is_some() {
                self.reject(&["set"])?;
                return Ok(Alter::Identity { column, generated, increment, restart });
            }
            self.reject(&["add", "set", "drop", "reset"])?;
            Err(self.unexpected())
        }
    }

    /// Reszta `ADD GENERATED`. Typu kolumny parser nie zna, a od niego zależą granice sekwencji, więc opcje czyta dla każdego z trzech.
    fn add_identity(&mut self, column: Name) -> Result<Alter> {
        let identity = if self.eat_kw("always") {
            Identity::Always
        } else {
            self.expect_kw("by")?;
            self.expect_kw("default")?;
            Identity::ByDefault
        };
        self.expect_kw("as")?;
        self.expect_kw("identity")?;
        let types = [DataType::SmallInt, DataType::Integer, DataType::BigInt];
        if !self.eat_op("(") {
            let options = types.map(|t| Ok(SequenceOptions { increment: 1, min: 1, max: int_max(t), start: 1, cycle: false }));
            return Ok(Alter::AddIdentity { column, identity, options, sequence: None });
        }
        let start = self.i;
        // błąd granic dotyczy tylko typu, dla którego wychodzi; bigint przyjmuje wszystko, co w ogóle ma sens
        let options = types[..2].iter().map(|&t| {
            self.i = start;
            self.sequence_options(t, false).map_err(|e| match e {
                Error::Sql(e) => e.message,
                e => e.to_string(),
            })
        });
        let [small, int] = <[_; 2]>::try_from(options.collect::<Vec<_>>()).expect("two types");
        self.i = start;
        let big = Ok(self.sequence_options(DataType::BigInt, false)?);
        self.expect_op(")")?;
        Ok(Alter::AddIdentity { column, identity, options: [small, int, big], sequence: self.sequence_name.take() })
    }

    fn alter_sequence(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let name = self.object_name()?;
        if self.eat_kws(&["set", "schema"]) {
            let schema = self.name()?;
            return Ok(Statement::SetSchema { kind: SchemaObjKind::Sequence, name, args: None, if_exists, schema });
        }
        if let Some(to) = self.owner_to()? {
            return Ok(Statement::Owner { on: CommentOn::Sequence(name), if_exists, to });
        }
        if self.eat_kws(&["rename", "to"]) {
            return Ok(Statement::RenameSequence { name, if_exists, new: self.name()? });
        }
        if self.eat_kws(&["set", "logged"]) || self.eat_kws(&["set", "unlogged"]) {
            return Ok(Statement::NoEffect { on: Some(CommentOn::Sequence(name)), if_exists });
        }
        let (mut increment, mut restart, mut owned_by) = (None, None, None);
        loop {
            if self.eat_kw("increment") {
                increment = Some(self.increment()?);
            } else if self.eat_kw("restart") {
                restart = Some(self.restart()?);
            } else if self.eat_kws(&["owned", "by"]) {
                owned_by = Some(self.owned_by()?);
            } else {
                break;
            }
        }
        self.reject(&["start", "minvalue", "maxvalue", "no", "cycle", "cache", "as", "rename", "set"])?;
        if increment.is_none() && restart.is_none() && owned_by.is_none() {
            return Err(self.unexpected());
        }
        Ok(Statement::AlterSequence { name, if_exists, increment, restart, owned_by })
    }

    /// `[BY] n` za `INCREMENT`.
    fn increment(&mut self) -> Result<i64> {
        self.eat_kw("by");
        let pos = self.pos();
        match self.signed_integer()? {
            0 => Err(sql_err_at("22023", "INCREMENT must not be zero", pos)),
            n => Ok(n),
        }
    }

    /// `[[WITH] n]` za `RESTART`; `None` = od początku.
    fn restart(&mut self) -> Result<Option<i64>> {
        let with = self.eat_kw("with") || matches!(self.peek(), Tok::Number(_) | Tok::Op("-"));
        if with { self.signed_integer().map(Some) } else { Ok(None) }
    }

    /// `CHECK (warunek)`
    fn check(&mut self, t: &mut CreateTable, name: Option<Name>) -> Result<()> {
        self.advance();
        self.expect_op("(")?;
        let start = self.pos();
        let e = self.without_subqueries("check constraint", Self::expr)?;
        let text = self.sql[start..self.toks[self.i - 1].end].to_string();
        self.expect_op(")")?;
        let no_inherit = self.eat_kws(&["no", "inherit"]);
        t.checks.push(CheckSpec { name, expr: e, text, no_inherit });
        Ok(())
    }

    fn returning(&mut self) -> Result<Returning> {
        let mut out = Returning::default();
        if !self.eat_kw("returning") {
            return Ok(out);
        }
        if self.eat_kw("with") {
            self.expect_op("(")?;
            self.comma_list(|p| {
                let pos = p.pos();
                let (slot, what) = if p.eat_kw("old") {
                    (&mut out.old, "OLD")
                } else if p.eat_kw("new") {
                    (&mut out.new, "NEW")
                } else {
                    return Err(p.unexpected());
                };
                p.expect_kw("as")?;
                if slot.replace(p.name()?).is_some() {
                    return Err(sql_err_at("42601", format!("{what} cannot be specified multiple times"), pos));
                }
                Ok(())
            })?;
            self.expect_op(")")?;
        }
        out.items = self.without_subqueries("RETURNING", |p| p.comma_list(Self::select_item))?;
        Ok(out)
    }

    fn set_primary_key(&self, t: &mut CreateTable, key: PrimaryKey, pos: usize) -> Result<()> {
        if t.primary_key.replace(key).is_some() {
            let msg = format!("multiple primary keys for table \"{}\" are not allowed", t.name.name.text);
            return Err(sql_err_at("42P16", msg, pos));
        }
        Ok(())
    }

    fn drop_table(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let names = self.comma_list(Self::object_name)?;
        let cascade = self.cascade();
        Ok(Statement::DropTable { names, if_exists, cascade })
    }

    fn insert(&mut self) -> Result<Insert> {
        self.advance();
        self.expect_kw("into")?;
        let table = self.table_ref()?;
        let (columns, paths) = if self.eat_insert_columns() { self.insert_columns()? } else { (None, Vec::new()) };
        let overriding = self.eat_kws(&["overriding", "system", "value"]);
        self.reject(&["overriding"])?;
        if self.starts_query() && !self.is_kw("values") {
            let select = Some(Box::new(self.select()?));
            let on_conflict = self.on_conflict()?;
            return Ok(Insert { table, columns, paths, rows: vec![], select, overriding, on_conflict, returning: self.returning()? });
        }
        let srfs = self.srfs;
        let mut rows = if columns.is_none() && self.eat_kws(&["default", "values"]) {
            vec![Vec::new()]
        } else {
            self.expect_kw("values")?;
            self.comma_list(|p| {
                p.expect_op("(")?;
                let row = p.comma_list(Self::expr_or_default)?;
                p.expect_op(")")?;
                Ok(row)
            })?
        };
        // `VALUES (NEW.*)`: ile to kolumn, wiadomo dopiero po znalezieniu tabeli albo zmiennej
        let expands = rows.iter().flatten().flatten().any(|e| matches!(e, Expr::Expand(_)));
        if expands && (rows.len() > 1 || rows[0].iter().any(Option::is_none)) {
            return Err(sql_err("0A000", "row expansion via \"*\" is supported only in a single VALUES row without DEFAULT"));
        }
        if rows.iter().any(|r| r.len() != rows[0].len()) {
            return Err(sql_err("42601", "VALUES lists must all be the same length"));
        }
        Self::check_part_defaults(columns.as_deref(), &paths, &rows)?;
        self.reject(&["union", "intersect", "except", "order", "limit", "offset", "fetch"])?;
        // jak w PostgreSQL: jeden wiersz VALUES z funkcją zwracającą wiersze działa jak `INSERT ... SELECT`
        let mut select = None;
        if (self.srfs > srfs || expands) && rows.len() == 1 && rows[0].iter().all(Option::is_some) {
            let items = rows.remove(0).into_iter().flatten().map(|expr| SelectItem::Expr { expr, alias: None, end: 0 }).collect();
            select = Some(Box::new(Select { items, ..Select::default() }));
        }
        let on_conflict = self.on_conflict()?;
        Ok(Insert { table, columns, paths, rows, select, overriding, on_conflict, returning: self.returning()? })
    }

    /// Kolumny INSERT-a za otwartym nawiasem i ich części (`p.x`, `a[1]`); bez części druga lista jest pusta.
    #[allow(clippy::type_complexity)]
    fn insert_columns(&mut self) -> Result<(Option<Vec<Name>>, Vec<Vec<Subscript>>)> {
        let (names, mut paths): (Vec<_>, Vec<_>) = self.comma_list(Self::set_target)?.into_iter().unzip();
        self.expect_op(")")?;
        if paths.iter().all(Vec::is_empty) {
            paths.clear();
        }
        Ok((Some(names), paths))
    }

    /// `DEFAULT` może dostać tylko cała kolumna.
    fn check_part_defaults(names: Option<&[Name]>, paths: &[Vec<Subscript>], rows: &[Vec<Option<Expr>>]) -> Result<()> {
        for ((name, path), i) in names.unwrap_or(&[]).iter().zip(paths).zip(0..) {
            if rows.iter().any(|r| matches!(r.get(i), Some(None))) {
                Self::check_part_default(name, path)?;
            }
        }
        Ok(())
    }

    fn check_part_default(name: &Name, path: &[Subscript]) -> Result<()> {
        match path.last() {
            None => Ok(()),
            Some(Subscript::Field(_)) => Err(sql_err_at("0A000", "cannot set a subfield to DEFAULT", name.pos)),
            Some(_) => Err(sql_err_at("0A000", "cannot set an array element to DEFAULT", name.pos)),
        }
    }

    fn on_conflict(&mut self) -> Result<Option<OnConflict>> {
        if !self.eat_kw("on") {
            return Ok(None);
        }
        let pos = self.pos();
        self.expect_kw("conflict")?;
        let target = if self.eat_op("(") {
            let mut collations = Vec::new();
            let parts = self.comma_list(|p| {
                let part = p.index_part()?;
                collations.push(if p.eat_kw("collate") { Some(p.collation_name(false)?) } else { None });
                let named = match p.peek() {
                    Tok::Word(w) => !RESERVED.contains(&w.as_str()),
                    Tok::Quoted(_) => true,
                    _ => false,
                };
                if named {
                    return Err(p.unsupported("operator classes in ON CONFLICT"));
                }
                Ok(part)
            })?;
            self.expect_op(")")?;
            let predicate = match self.eat_kw("where") {
                true => Some(self.without_subqueries("index predicate", Self::expr)?),
                false => None,
            };
            Some(ConflictTarget::Columns { parts, collations, predicate })
        } else if self.eat_kw("on") {
            self.expect_kw("constraint")?;
            Some(ConflictTarget::Constraint(self.name()?))
        } else {
            None
        };
        self.expect_kw("do")?;
        let action = if self.eat_kw("nothing") {
            ConflictAction::Nothing
        } else if self.eat_kw("update") {
            if target.is_none() {
                return Err(sql_err_at(
                    "42601",
                    "ON CONFLICT DO UPDATE requires inference specification or constraint name",
                    pos,
                ));
            }
            self.expect_kw("set")?;
            let set = self.assignments()?;
            let filter = self.where_clause()?;
            ConflictAction::Update { set, filter }
        } else if self.eat_kw("select") {
            if target.is_none() {
                return Err(sql_err_at("42601", "ON CONFLICT DO SELECT requires inference specification or constraint name", pos));
            }
            let lock = if self.eat_kw("for") { Some(self.lock_strength()?) } else { None };
            let filter = self.where_clause()?;
            if !self.is_kw("returning") {
                return Err(sql_err_at("42601", "ON CONFLICT DO SELECT requires a RETURNING clause", pos));
            }
            ConflictAction::Select { lock, filter }
        } else {
            return Err(sql_err_at("42601", "expected NOTHING, SELECT or UPDATE after DO", self.pos()));
        };
        Ok(Some(OnConflict { target, action, pos }))
    }

    /// Siła blokady za słowem `FOR`.
    fn lock_strength(&mut self) -> Result<LockStrength> {
        Ok(if self.eat_kw("update") {
            LockStrength::Update
        } else if self.eat_kw("share") {
            LockStrength::Share
        } else if self.eat_kw("no") {
            self.expect_kw("key")?;
            self.expect_kw("update")?;
            LockStrength::NoKeyUpdate
        } else {
            self.expect_kw("key")?;
            self.expect_kw("share")?;
            LockStrength::KeyShare
        })
    }

    fn expr_or_default(&mut self) -> Result<Option<Expr>> {
        if self.eat_kw("default") { Ok(None) } else { self.expr().map(Some) }
    }

    fn assignments(&mut self) -> Result<Vec<Assignment>> {
        let mut out = Vec::new();
        self.comma_list(|p| {
            if p.eat_op("(") {
                let targets = p.comma_list(Self::set_target)?;
                p.expect_op(")")?;
                p.expect_op("=")?;
                let values = p.set_row(targets.len())?;
                for ((name, subs), value) in targets.into_iter().zip(values) {
                    out.push(Self::assignment(name, subs, value)?);
                }
                return Ok(());
            }
            let (name, subs) = p.set_target()?;
            p.expect_op("=")?;
            let value = p.expr_or_default()?;
            out.push(Self::assignment(name, subs, value)?);
            Ok(())
        })?;
        Ok(out)
    }

    fn assignment(name: Name, subs: Vec<Subscript>, value: Option<Expr>) -> Result<Assignment> {
        if value.is_none() {
            Self::check_part_default(&name, &subs)?;
        }
        Ok((name, subs, value))
    }

    /// Kolumna z lewej strony `=` w SET, z indeksami tablicy.
    fn set_target(&mut self) -> Result<(Name, Vec<Subscript>)> {
        let name = self.name()?;
        let mut path = Vec::new();
        loop {
            if self.is_op("[") {
                let pos = self.pos();
                let Expr::Subscript { subs, .. } = self.subscripts((Expr::Null, 1), pos)?.0 else { return Err(self.unexpected()) };
                path.extend(subs);
            } else if self.eat_op(".") {
                path.push(Subscript::Field(self.name()?));
            } else {
                return Ok((name, path));
            }
        }
    }

    /// Prawa strona `SET (a, b) = ...`: `(1, DEFAULT)`, `ROW(...)` albo podzapytanie.
    fn set_row(&mut self, columns: usize) -> Result<Vec<Option<Expr>>> {
        let pos = self.pos();
        let row = self.is_kw("row") && matches!(self.peek_at(1), Tok::Op("("));
        if row {
            self.advance();
        }
        let not_a_row = || sql_err_at("0A000", "source for a multiple-column UPDATE item must be a sub-SELECT or ROW() expression", pos);
        if !self.eat_op("(") {
            self.expr()?;
            return Err(not_a_row());
        }
        if !row && self.inner_query() {
            let (select, _) = self.subquery()?;
            let mut select = Some(select);
            return Ok((0..columns).map(|index| Some(Expr::SetColumn { select: select.take(), index, columns, pos })).collect());
        }
        let values = if row && self.is_op(")") { Vec::new() } else { self.comma_list(Self::expr_or_default)? };
        self.expect_op(")")?;
        if !row && values.len() == 1 {
            return Err(not_a_row());
        }
        if values.len() != columns {
            return Err(sql_err_at("42601", "number of columns does not match number of values", pos));
        }
        Ok(values)
    }

    fn update(&mut self) -> Result<Update> {
        self.advance();
        let table = self.table_ref()?;
        self.expect_kw("set")?;
        let set = self.assignments()?;
        let from = if self.eat_kw("from") { Some(self.parse_from()?) } else { None };
        let filter = self.change_filter()?;
        Ok(Update { table, set, from, filter, returning: self.returning()? })
    }

    fn delete(&mut self) -> Result<Statement> {
        self.advance();
        self.expect_kw("from")?;
        let table = self.table_ref()?;
        let using = if self.eat_kw("using") { Some(self.parse_from()?) } else { None };
        let filter = self.change_filter()?;
        Ok(Statement::Delete { table, using, filter, returning: self.returning()? })
    }

    fn merge(&mut self) -> Result<Merge> {
        self.advance();
        self.expect_kw("into")?;
        let (name, only) = self.only_table()?;
        let alias = match self.eat_kw("as") {
            true => Some(self.name()?.text),
            false => self.alias(&["using"])?,
        };
        let table = TableRef { name, alias, columns: Vec::new(), only, oid: self.oid, sample: None };
        self.expect_kw("using")?;
        let (source, _) = self.table_item()?;
        self.expect_kw("on")?;
        let on = self.expr()?;
        let mut clauses = Vec::new();
        while self.eat_kw("when") {
            let pos = self.pos();
            let kind = if self.eat_kw("matched") {
                MergeWhen::Matched
            } else {
                self.expect_kw("not")?;
                self.expect_kw("matched")?;
                if self.eat_kw("by") {
                    if self.eat_kw("source") {
                        MergeWhen::NotMatchedBySource
                    } else {
                        self.expect_kw("target")?;
                        MergeWhen::NotMatchedByTarget
                    }
                } else {
                    MergeWhen::NotMatchedByTarget
                }
            };
            let condition = if self.eat_kw("and") { Some(self.expr()?) } else { None };
            self.expect_kw("then")?;
            let action = if self.eat_kw("do") {
                self.expect_kw("nothing")?;
                MergeAction::DoNothing
            } else if self.eat_kw("delete") {
                if kind == MergeWhen::NotMatchedByTarget {
                    return Err(sql_err_at("42601", "DELETE is not supported in WHEN NOT MATCHED [BY TARGET]", pos));
                }
                MergeAction::Delete
            } else if self.eat_kw("update") {
                if kind == MergeWhen::NotMatchedByTarget {
                    return Err(sql_err_at("42601", "UPDATE is not supported in WHEN NOT MATCHED [BY TARGET]", pos));
                }
                self.expect_kw("set")?;
                MergeAction::Update(self.assignments()?)
            } else if self.eat_kw("insert") {
                if kind != MergeWhen::NotMatchedByTarget {
                    return Err(sql_err_at("42601", "INSERT is only supported in WHEN NOT MATCHED [BY TARGET]", pos));
                }
                let (columns, paths) = if self.eat_op("(") { self.insert_columns()? } else { (None, Vec::new()) };
                let overriding = self.eat_kws(&["overriding", "system", "value"]);
                self.reject(&["overriding"])?;
                let values = if columns.is_none() && self.eat_kws(&["default", "values"]) {
                    None
                } else {
                    self.expect_kw("values")?;
                    self.expect_op("(")?;
                    let row = self.comma_list(Self::expr_or_default)?;
                    self.expect_op(")")?;
                    Self::check_part_defaults(columns.as_deref(), &paths, std::slice::from_ref(&row))?;
                    Some(row)
                };
                MergeAction::Insert { columns, paths, overriding, values }
            } else {
                return Err(sql_err_at("42601", "expected INSERT, UPDATE, DELETE, or DO NOTHING after THEN", self.pos()));
            };
            if clauses.iter().any(|c: &MergeClause| c.kind == kind && c.condition.is_none()) {
                return Err(sql_err_at("42601", "unreachable WHEN clause specified after unconditional WHEN clause", pos));
            }
            clauses.push(MergeClause { kind, condition, action, pos });
        }
        if clauses.is_empty() {
            return Err(sql_err_at("42601", "MERGE requires at least one WHEN clause", self.pos()));
        }
        Ok(Merge { table, source, on, clauses, returning: self.returning()? })
    }

    /// `ONLY` przy każdej tabeli osobno; `*` nic nie zmienia.
    fn truncate(&mut self) -> Result<Statement> {
        self.advance();
        self.eat_kw("table");
        let mut only = Vec::new();
        let list = self.comma_list(Self::only_table)?;
        let names = list.into_iter().enumerate();
        let names = names.map(|(i, (name, alone))| {
            only.extend(alone.then_some(i));
            name
        });
        let names = names.collect();
        let restart = self.eat_kws(&["restart", "identity"]);
        if !restart {
            self.eat_kws(&["continue", "identity"]);
        }
        let cascade = self.cascade();
        Ok(Statement::Truncate { names, only, restart, cascade })
    }

    fn where_clause(&mut self) -> Result<Option<Expr>> {
        if self.eat_kw("where") { self.expr().map(Some) } else { Ok(None) }
    }

    /// Czy `n` tokenów dalej stoi SELECT, TABLE, VALUES lub WITH?
    fn query_word(&self, n: usize) -> bool {
        self.is_kw_at(n, "select") || self.is_kw_at(n, "table") || self.is_kw_at(n, "with") || (self.is_kw_at(n, "values") && matches!(self.peek_at(n + 1), Tok::Op("(")))
    }

    /// Czy tu zaczyna się zapytanie (także w nawiasie)?
    fn starts_query(&self) -> bool {
        self.query_word(0) || (self.is_op("(") && self.parenthesized_query())
    }

    /// Czy nawias otwarty tuż przed tym miejscem obejmuje zapytanie? `((SELECT 1) UNION SELECT 2)`
    /// – tak, `((SELECT 1) + 1)` i `((SELECT 1) x JOIN t ON true)` – nie.
    fn inner_query(&self) -> bool {
        self.query_word(0) || (self.is_op("(") && self.parenthesized_query() && self.query_goes_on(self.after_paren()))
    }

    /// Czy `n` tokenów dalej jest coś, co może stać za zapytaniem w nawiasie?
    fn query_goes_on(&self, n: usize) -> bool {
        let next = ["union", "intersect", "except", "order", "limit", "offset", "fetch"];
        matches!(self.peek_at(n), Tok::Op(")") | Tok::Eof) || next.iter().any(|kw| self.is_kw_at(n, kw))
    }

    /// Jak [`Self::inner_query`], ale dla nawiasu stojącego w tym miejscu.
    fn parenthesized_query(&self) -> bool {
        let mut opened = 0;
        while matches!(self.peek_at(opened), Tok::Op("(")) {
            opened += 1;
        }
        if !self.query_word(opened) {
            return false;
        }
        // za każdym z początkowych nawiasów (poza pierwszym) musi iść dalszy ciąg zapytania
        let (mut depth, mut i) = (opened, opened);
        while opened > 1 {
            match self.peek_at(i) {
                Tok::Eof => return true,
                Tok::Op("(") => depth += 1,
                Tok::Op(")") => {
                    depth -= 1;
                    if depth < opened {
                        if !self.query_goes_on(i + 1) {
                            return false;
                        }
                        opened = depth;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        true
    }

    /// Numer tokenu za nawiasem zamykającym ten otwarty tutaj.
    fn after_paren(&self) -> usize {
        let (mut depth, mut i) = (0, 0);
        loop {
            match self.peek_at(i) {
                Tok::Eof => return i,
                Tok::Op("(") => depth += 1,
                Tok::Op(")") => depth -= 1,
                _ => {}
            }
            i += 1;
            if depth == 0 {
                return i;
            }
        }
    }

    /// Całe zapytanie: WITH, SELECT-y połączone przez UNION itp., ORDER BY, LIMIT.
    fn select(&mut self) -> Result<Select> {
        let list = self.with_list()?;
        if !list.with.is_empty() {
            self.reject(&DATA_CHANGES)?;
        }
        self.select_after(list)
    }

    /// Lista WITH, jeśli stoi w tym miejscu.
    fn with_list(&mut self) -> Result<WithList> {
        let mut list = WithList { first_table: self.tables.len(), ..WithList::default() };
        if !self.eat_kw("with") {
            return Ok(list);
        }
        list.recursive = self.eat_kw("recursive");
        list.with = self.comma_list(|p| {
            let name = p.name()?;
            let columns = if p.is_op("(") { p.names()? } else { Vec::new() };
            p.expect_kw("as")?;
            let not = p.eat_kw("not");
            let hint = p.eat_kw("materialized");
            if not && !hint {
                return Err(p.unexpected());
            }
            list.materialized.push(hint.then_some(!not));
            p.expect_op("(")?;
            let first = p.tables.len();
            let (select, dml, height) = if p.starts_data_change() {
                if p.depth != 0 {
                    return Err(sql_err_at("0A000", "WITH clause containing a data-modifying statement must be at the top level", p.pos()));
                }
                let (dml, height) = p.dml_in_with()?;
                if list.recursive && p.tables[first..].contains(&name.text) {
                    let msg = format!("recursive query \"{}\" must not contain data-modifying statements", name.text);
                    return Err(sql_err_at("42P19", msg, name.pos));
                }
                (Box::new(Select::default()), Some(Box::new(dml)), height)
            } else {
                let (select, height) = p.subquery()?;
                (select, None, height)
            };
            list.tables.push(first..p.tables.len());
            p.reject(&["search", "cycle"])?;
            Ok(With { name, columns, select, dml, inline: false, after: false, height })
        })?;
        Ok(list)
    }

    /// Zapytanie za (być może pustą) listą WITH.
    fn select_after(&mut self, mut list: WithList) -> Result<Select> {
        let srfs = self.srfs;
        let mut s = self.set_operand(0)?;
        if !list.with.is_empty() && !s.with.is_empty() {
            return Err(sql_err("42601", "multiple WITH clauses not allowed"));
        }
        self.query_tail(&mut s)?;
        self.srfs = srfs; // licznik dotyczy tylko zapytania, w którym stoi wywołanie
        self.mark_inline(&mut list);
        if !list.with.is_empty() {
            s.with = list.with;
            s.recursive = list.recursive;
        }
        Ok(s)
    }

    /// Po przeczytaniu całej instrukcji wiadomo, ile razy czyta ona każde zapytanie z listy WITH.
    fn mark_inline(&self, list: &mut WithList) {
        for (c, hint) in list.with.iter_mut().zip(&list.materialized) {
            let uses = self.tables[list.first_table..].iter().filter(|t| **t == c.name.text).count();
            c.inline = c.dml.is_none() && hint.map_or(uses <= 1, |m| !m);
        }
    }

    /// Zapytania połączone operatorami silniejszymi niż `min` (INTERSECT wiąże mocniej).
    fn set_operand(&mut self, min: u8) -> Result<Select> {
        let mut left = if self.eat_op("(") {
            *self.subquery()?.0
        } else if self.eat_kw("values") {
            self.values()?
        } else if self.is_kw("select") {
            self.simple_select()?
        } else if self.is_kw("table") {
            self.whole_table()?
        } else {
            return Err(self.unexpected());
        };
        // `left` powstało w tej pętli, więc następny taki sam operator można dołączyć do
        // listy: (a EXCEPT b) EXCEPT c odejmuje od `a` jedno i drugie
        let mut open = false;
        loop {
            let (kind, power, what) = match self.peek() {
                Tok::Word(w) if w == "union" => (SetKind::Union, 1, "UNION"),
                Tok::Word(w) if w == "except" => (SetKind::Except, 1, "EXCEPT"),
                Tok::Word(w) if w == "intersect" => (SetKind::Intersect, 2, "INTERSECT"),
                _ => return Ok(left),
            };
            if power <= min {
                return Ok(left);
            }
            self.advance();
            let all = self.eat_kw("all");
            if !all {
                self.eat_kw("distinct");
            }
            let right = self.set_operand(power)?;
            match &mut left.set {
                Some(set) if open && kind != SetKind::Intersect && set.kind == kind && set.all == all => set.inputs.push(right),
                _ => {
                    self.tallest = self.check_height(self.tallest + SUBQUERY_HEIGHT)?;
                    let set = SetOp { kind, all, inputs: vec![left, right], what };
                    left = Select { set: Some(Box::new(set)), ..Select::default() };
                    open = true;
                }
            }
        }
    }

    /// `TABLE nazwa` = `SELECT * FROM nazwa`.
    fn whole_table(&mut self) -> Result<Select> {
        let pos = self.pos();
        self.advance();
        let (name, only) = self.only_table()?;
        let table = TableRef { name, alias: None, columns: Vec::new(), only, oid: self.oid, sample: None };
        if !table.system() {
            self.tables.push(table.name.name.text.clone());
        }
        Ok(Select { items: vec![SelectItem::All { schema: None, table: None, pos }], from: Some(From::Table(table)), ..Select::default() })
    }

    /// `VALUES (1, 'a'), (2, 'b')` = UNION ALL SELECT-ów bez FROM.
    fn values(&mut self) -> Result<Select> {
        let srfs = self.srfs;
        let mut inputs = self.comma_list(|p| {
            p.expect_op("(")?;
            p.reject(&["default"])?;
            let mut n = 0;
            let items = p.comma_list(|p| {
                n += 1;
                let expr = p.expr()?;
                if p.srfs > srfs {
                    return Err(sql_err("0A000", "set-returning functions are not allowed in VALUES"));
                }
                Ok(SelectItem::Expr { expr, alias: Some(format!("column{n}")), end: p.toks[p.i - 1].end })
            })?;
            p.expect_op(")")?;
            Ok(Select { items, ..Select::default() })
        })?;
        if inputs.len() == 1 {
            return Ok(inputs.remove(0));
        }
        self.tallest = self.check_height(self.tallest + SUBQUERY_HEIGHT)?;
        let set = SetOp { kind: SetKind::Union, all: true, inputs, what: "VALUES" };
        Ok(Select { set: Some(Box::new(set)), ..Select::default() })
    }

    /// Lista źródeł: `joined` i przecinki (przecinek to CROSS JOIN, jak w PostgreSQL).
    /// Używana przez SELECT, `UPDATE ... FROM` i `DELETE ... USING`.
    fn parse_from(&mut self) -> Result<From> {
        let (mut item, mut height) = self.joined()?;
        while self.eat_op(",") {
            let (right, h) = self.joined()?;
            height = self.check_height(height.max(h) + 1)?;
            item = From::Join { left: Box::new(item), right: Box::new(right), kind: JoinKind::Inner, on: JoinOn::Nothing };
        }
        self.tallest = self.tallest.max(height);
        Ok(item)
    }

    /// Od SELECT do HAVING.
    fn simple_select(&mut self) -> Result<Select> {
        self.advance();
        let distinct = self.eat_kw("distinct");
        let mut distinct_on = Vec::new();
        if !distinct {
            self.eat_kw("all");
        } else if self.eat_kw("on") {
            self.expect_op("(")?;
            distinct_on = self.comma_list(|p| {
                let pos = p.pos();
                Ok(OrderItem { expr: p.expr()?, desc: false, nulls_first: false, pos })
            })?;
            self.expect_op(")")?;
        }
        let items = self.comma_list(Self::select_item)?;
        self.reject(&["into"])?;
        let mut from = None;
        if self.eat_kw("from") {
            from = Some(self.parse_from()?);
        }
        let filter = self.where_clause()?;
        let (group, grouping) = if self.eat_kw("group") { self.group_by()? } else { Default::default() };
        let having = if self.eat_kw("having") { Some(self.expr()?) } else { None };
        let mut windows = Vec::new();
        if self.eat_kw("window") {
            windows = self.comma_list(|p| {
                let name = p.name()?;
                p.expect_kw("as")?;
                p.expect_op("(")?;
                Ok((name, p.over()?))
            })?;
        }
        Ok(Select { distinct, distinct_on, items, from, filter, group, grouping, having, windows, ..Select::default() })
    }

    /// Lista za GROUP (0.11.0: także `ROLLUP`, `CUBE`, `GROUPING SETS`, `DISTINCT` i `ALL` przed listą).
    #[inline(never)]
    fn group_by(&mut self) -> Result<(Vec<OrderItem>, Option<Box<Grouping>>)> {
        self.expect_kw("by")?;
        let mut group = Vec::new();
        let distinct = self.eat_kw("distinct");
        if !distinct {
            self.eat_kw("all");
        }
        let items = self.comma_list(|p| p.group_item(&mut group))?;
        let plain = items.iter().all(|i| matches!(i, GroupItem::One(_))) && !group.is_empty();
        Ok((group, (!plain).then(|| Box::new(Grouping { distinct, items }))))
    }

    fn group_item(&mut self, group: &mut Vec<OrderItem>) -> Result<GroupItem> {
        let list = matches!(self.peek_at(1), Tok::Op("("));
        if self.is_kw("grouping") && self.is_kw_at(1, "sets") && matches!(self.peek_at(2), Tok::Op("(")) {
            self.i += 3;
            self.depth += 1;
            self.check_height(self.depth)?;
            let items = self.comma_list(|p| p.group_item(group))?;
            self.depth -= 1;
            self.expect_op(")")?;
            return Ok(GroupItem::Sets(items));
        }
        let rollup = self.is_kw("rollup");
        if list && (rollup || self.is_kw("cube")) {
            self.i += 2;
            let units = self.comma_list(|p| p.group_unit(group))?;
            self.expect_op(")")?;
            return Ok(if rollup { GroupItem::Rollup(units) } else { GroupItem::Cube(units) });
        }
        if self.is_op("(") && matches!(self.peek_at(1), Tok::Op(")")) {
            self.i += 2;
            return Ok(GroupItem::One(Vec::new()));
        }
        Ok(GroupItem::One(self.group_unit(group)?))
    }

    /// Wyrażenie albo krotka `(a, b)`, której kolumny idą zawsze razem.
    fn group_unit(&mut self, group: &mut Vec<OrderItem>) -> Result<Vec<usize>> {
        let (pos, first) = (self.pos(), group.len());
        let bracket = self.is_op("(");
        match self.expr()? {
            Expr::Row(items, _) if bracket => group.extend(items.into_iter().map(|expr| OrderItem { expr, desc: false, nulls_first: false, pos })),
            expr => group.push(OrderItem { expr, desc: false, nulls_first: false, pos }),
        }
        Ok((first..group.len()).collect())
    }

    /// ORDER BY, LIMIT, OFFSET, FETCH.
    fn query_tail(&mut self, s: &mut Select) -> Result<()> {
        // zapytanie w nawiasie może mieć już własne klauzule
        let repeated = |yes: bool, what: &str| match yes {
            true => Err(sql_err("42601", format!("multiple {what} clauses not allowed"))),
            false => Ok(()),
        };
        if self.eat_kw("order") {
            repeated(!s.order.is_empty(), "ORDER BY")?;
            self.expect_kw("by")?;
            s.order = self.comma_list(Self::order_item)?;
        }
        let (mut has_limit, mut has_offset) = (false, false);
        // jak w PostgreSQL: FOR UPDATE może stać przed LIMIT/OFFSET albo za nimi
        self.locks(s)?;
        loop {
            if !has_limit && self.eat_kw("limit") {
                has_limit = true;
                repeated(s.limit.is_some(), "LIMIT")?;
                s.limit = if self.eat_kw("all") { None } else { Some(self.expr()?) };
            } else if !has_limit && self.eat_kw("fetch") {
                has_limit = true;
                repeated(s.limit.is_some(), "LIMIT")?;
                (s.limit, s.ties) = self.fetch().map(|(n, ties)| (Some(n), ties))?;
            } else if !has_offset && self.eat_kw("offset") {
                has_offset = true;
                repeated(s.offset.is_some(), "OFFSET")?;
                s.offset = Some(self.expr()?);
                let _ = self.eat_kw("row") || self.eat_kw("rows");
            } else {
                break;
            }
        }
        self.locks(s)?;
        if s.ties && s.order.is_empty() {
            return Err(sql_err("42601", "WITH TIES cannot be specified without ORDER BY clause"));
        }
        if s.ties && s.locks.iter().any(|l| l.wait == LockWait::SkipLocked) {
            return Err(sql_err("42601", "SKIP LOCKED and WITH TIES options cannot be used together"));
        }
        Ok(())
    }

    /// `FOR {UPDATE | NO KEY UPDATE | SHARE | KEY SHARE} [OF t, ...] [NOWAIT | SKIP LOCKED]`, powtarzane.
    fn locks(&mut self, s: &mut Select) -> Result<()> {
        while self.eat_kw("for") {
            let strength = self.lock_strength()?;
            let mut of = Vec::new();
            if self.eat_kw("of") {
                of = self.comma_list(|p| {
                    let n = p.name()?;
                    if p.is_op(".") {
                        return Err(sql_err_at("42601", format!("{} must specify unqualified relation names", strength.clause()), n.pos));
                    }
                    Ok(n)
                })?;
            }
            let wait = if self.eat_kw("nowait") {
                LockWait::NoWait
            } else if self.eat_kw("skip") {
                self.expect_kw("locked")?;
                LockWait::SkipLocked
            } else {
                LockWait::Block
            };
            let nowait = wait == LockWait::NoWait;
            self.lock = Some(self.lock.map_or((strength, nowait), |(first, any)| (first, any || nowait)));
            s.locks.push(Lock { strength, of, wait });
        }
        Ok(())
    }

    /// Tabela lub podzapytanie z doklejonymi JOIN-ami i wysokość drzewa.
    fn joined(&mut self) -> Result<(From, usize)> {
        self.depth += 1;
        self.check_height(self.depth)?;
        let (mut left, mut height) = self.table_item()?;
        loop {
            let start = self.pos();
            let natural = self.eat_kw("natural");
            let cross = self.eat_kw("cross");
            if natural && cross {
                return Err(self.unexpected());
            }
            let kind = if cross || self.eat_kw("inner") {
                JoinKind::Inner
            } else if let Some(kind) = [("left", JoinKind::Left), ("right", JoinKind::Right), ("full", JoinKind::Full)]
                .into_iter()
                .find_map(|(kw, kind)| self.eat_kw(kw).then_some(kind))
            {
                self.eat_kw("outer");
                kind
            } else if self.is_kw("join") {
                JoinKind::Inner
            } else {
                if natural {
                    return Err(self.unexpected());
                }
                self.depth -= 1;
                return Ok((left, height));
            };
            self.expect_kw("join")?;
            let (right, h) = if cross { self.table_item()? } else { self.joined_right()? };
            height = self.check_height(height.max(h) + 1)?;
            let on = if cross {
                JoinOn::Nothing
            } else if natural {
                if self.is_kw("on") || self.is_kw("using") {
                    return Err(sql_err_at("42601", "NATURAL JOIN may not specify ON or USING", self.pos()));
                }
                JoinOn::Natural { start, end: self.toks[self.i - 1].end }
            } else if self.eat_kw("using") {
                JoinOn::Using(self.names()?)
            } else {
                self.expect_kw("on")?;
                JoinOn::On(self.expr()?)
            };
            left = From::Join { left: Box::new(left), right: Box::new(right), kind, on };
        }
    }

    /// Prawa strona JOIN-a. Zapis `a JOIN b JOIN c ON ... ON ...` wymaga u nas nawiasów.
    fn joined_right(&mut self) -> Result<(From, usize)> {
        let item = self.table_item()?;
        if ["join", "inner", "left", "right", "full", "cross"].iter().any(|kw| self.is_kw(kw)) {
            return Err(self.unsupported("a nested JOIN without parentheses"));
        }
        Ok(item)
    }

    fn table_item(&mut self) -> Result<(From, usize)> {
        // LATERAL przed funkcją niczego nie zmienia (funkcja i tak widzi tabele po lewej);
        // przed podzapytaniem pozwala mu czytać tabele po lewej
        let mut lateral = false;
        if self.is_kw("lateral") && matches!(self.peek_at(1), Tok::Word(_) | Tok::Quoted(_)) {
            self.advance();
        } else if self.is_kw("lateral") && matches!(self.peek_at(1), Tok::Op("(")) {
            self.advance();
            lateral = true;
        }
        self.reject(&["lateral"])?;
        if self.is_kw("rows") && self.is_kw_at(1, "from") && matches!(self.peek_at(2), Tok::Op("(")) {
            self.i += 2;
            return self.function_item(None);
        }
        if self.eat_op("(") {
            if !self.inner_query() {
                let inner = self.joined()?;
                self.expect_op(")")?;
                if self.is_kw("as") {
                    return Err(self.unsupported("an alias for a parenthesized JOIN"));
                }
                return Ok(inner);
            }
            let (select, height) = self.subquery()?;
            let pos = self.pos();
            let alias = match self.eat_kw("as") {
                true => Some(self.name()?),
                false => self.alias(&[])?.map(|text| Name { text, pos }),
            };
            let columns = if alias.is_some() && self.is_op("(") { self.names()? } else { Vec::new() };
            return Ok((From::Select { select, alias, columns, lateral }, height));
        }
        let mut table = self.table_ref()?;
        if self.is_op("(") && table.alias.is_none() {
            return self.function_item(Some(table.name));
        }
        if self.is_op("(") {
            table.columns = self.names()?;
        }
        if !table.system() {
            self.tables.push(table.name.name.text.clone());
        }
        let mut height = 1;
        if self.eat_kw("tablesample") {
            let method = self.object_name()?;
            self.expect_op("(")?;
            let mut argument = |p: &mut Self| {
                let (e, h) = p.expr_bp(0)?;
                height = height.max(h);
                Ok(e)
            };
            let args = self.comma_list(&mut argument)?;
            self.expect_op(")")?;
            let seed = if self.eat_kw("repeatable") {
                self.expect_op("(")?;
                let seed = argument(self)?;
                self.expect_op(")")?;
                Some(seed)
            } else {
                None
            };
            table.sample = Some(Box::new(TableSample { method, args, seed }));
        }
        Ok((From::Table(table), height))
    }

    /// Funkcja w FROM (nazwa przeczytana, nawias jeszcze nie).
    /// Funkcja z argumentami w FROM (`name` już przeczytane) i jej wysokość.
    fn function_call(&mut self, name: ObjectName) -> Result<(FuncRef, usize)> {
        self.expect_op("(")?;
        let mut height = 0;
        let (mut names, mut variadic) = (Vec::new(), false);
        let mut args = match self.is_op(")") {
            true => Vec::new(),
            false => {
                self.comma_list(|p| {
                    if variadic {
                        return Err(sql_err_at("42601", "VARIADIC parameter must be the last input parameter", p.pos()));
                    }
                    variadic = p.eat_kw("variadic");
                    let (e, h) = p.argument(&mut names)?;
                    height = height.max(h);
                    Ok(e)
                })?
            }
        };
        if !names.is_empty() {
            args = named::arrange(name.schema_str(), &name.name, args, names)?;
        }
        self.expect_op(")")?;
        let f = FuncRef {
            name,
            args,
            variadic,
            ordinality: false,
            alias: None,
            columns: Vec::new(),
            others: Vec::new(),
            fields: Vec::new(),
            json_table: None,
        };
        Ok((f, height))
    }

    /// `f(...) [WITH ORDINALITY] [AS] alias [(kolumny)]` albo `ROWS FROM (f(...), g(...)) ...` (`first` = już przeczytana funkcja).
    fn function_item(&mut self, first: Option<ObjectName>) -> Result<(From, usize)> {
        let (mut f, height) = match first {
            Some(name) if name.schema.is_none() && name.name.text == "json_table" => self.json_table(name)?,
            Some(name) if name.schema.is_none() && name.name.text == "xmltable" => self.xml_table(name)?,
            Some(name) => self.function_call(name)?,
            None => {
                self.expect_op("(")?;
                let mut height = 0;
                let mut list = self.comma_list(|p| {
                    let name = p.object_name()?;
                    let (mut f, h) = p.function_call(name)?;
                    height = height.max(h);
                    if p.eat_kw("as") {
                        f.fields = p.field_defs()?;
                    }
                    Ok(f)
                })?;
                self.expect_op(")")?;
                let mut first = list.remove(0);
                first.others = list;
                (first, height)
            }
        };
        f.ordinality = self.eat_kws(&["with", "ordinality"]);
        let pos = self.pos();
        let alias = match self.eat_kw("as") {
            true if self.is_op("(") => None,
            true => Some(self.name()?),
            false => self.alias(&[])?.map(|text| Name { text, pos }),
        };
        // `AS x(a, b)` to same nazwy, a `AS x(a int, b text)` i `AS (a int)` – kolumny z typami
        let typed = alias.is_none() || !matches!(self.peek_at(2), Tok::Op("," | ")"));
        if self.is_op("(") && typed {
            let pos = self.pos();
            f.fields = self.field_defs()?;
            if f.ordinality {
                return Err(sql_err_at("42601", "WITH ORDINALITY cannot be used with a column definition list", pos));
            }
        } else if self.is_op("(") {
            f.columns = self.names()?;
        }
        f.alias = alias;
        Ok((From::Function(Box::new(f)), self.check_height(height + 1)?))
    }

    /// `SELECT ... )` po otwartym nawiasie. Zwraca też wysokość (do limitu zagnieżdżenia).
    fn subquery(&mut self) -> Result<(Box<Select>, usize)> {
        if !self.starts_query() {
            return Err(self.unexpected());
        }
        let out = self.open_subquery()?;
        self.expect_op(")")?;
        Ok(out)
    }

    /// Podzapytanie bez nawiasu zamykającego.
    fn open_subquery(&mut self) -> Result<(Box<Select>, usize)> {
        if let Some(place) = self.no_subquery {
            return Err(sql_err_at("0A000", format!("cannot use subquery in {place}"), self.pos()));
        }
        self.depth += SUBQUERY_HEIGHT;
        self.check_height(self.depth)?;
        let outer = std::mem::take(&mut self.tallest);
        let select = self.select()?;
        let height = self.check_height(self.tallest + SUBQUERY_HEIGHT)?;
        self.tallest = outer.max(height);
        self.depth -= SUBQUERY_HEIGHT;
        Ok((Box::new(select), height))
    }

    /// CTE modyfikujący (`INSERT`/`UPDATE`/`DELETE`/`MERGE ... RETURNING`) wewnątrz WITH.
    fn dml_in_with(&mut self) -> Result<(Statement, usize)> {
        self.depth += SUBQUERY_HEIGHT;
        self.check_height(self.depth)?;
        let outer = std::mem::take(&mut self.tallest);
        let stmt = self.data_change()?;
        self.expect_op(")")?;
        let height = self.check_height(self.tallest + SUBQUERY_HEIGHT)?;
        self.tallest = outer.max(height);
        self.depth -= SUBQUERY_HEIGHT;
        Ok((stmt, height))
    }

    /// Czyta wyrażenie w miejscu, gdzie podzapytania są niedozwolone.
    fn without_subqueries<T>(&mut self, place: &'static str, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.no_subquery = Some(place);
        let r = f(self);
        self.no_subquery = None;
        r
    }

    /// CASE liczy się za dwa poziomy zagnieżdżenia, bo zajmuje więcej stosu.
    fn case(&mut self) -> Result<Tall> {
        self.depth += 1;
        let r = self.case_parts();
        self.depth -= 1;
        r
    }

    fn case_parts(&mut self) -> Result<Tall> {
        let pos = self.pos();
        self.advance();
        let mut height = 0;
        let mut part = |p: &mut Self| {
            let (e, h) = p.expr_bp(0)?;
            height = height.max(h);
            Ok::<_, Error>(e)
        };
        let operand = if self.is_kw("when") { None } else { Some(bx(part(self)?)) };
        let mut whens = Vec::new();
        while self.eat_kw("when") {
            let when = part(self)?;
            self.expect_kw("then")?;
            whens.push((when, part(self)?));
        }
        if whens.is_empty() {
            return Err(self.unexpected());
        }
        let otherwise = if self.eat_kw("else") { Some(bx(part(self)?)) } else { None };
        self.expect_kw("end")?;
        Ok((Expr::Case { operand, whens, otherwise, pos }, self.check_height(height + 2)?))
    }

    /// `FETCH {FIRST|NEXT} [n] {ROW|ROWS} ONLY` – tak stronicuje Hibernate.
    /// Liczba wierszy i czy z `WITH TIES`.
    fn fetch(&mut self) -> Result<(Expr, bool)> {
        if !(self.eat_kw("first") || self.eat_kw("next")) {
            return Err(self.unexpected());
        }
        let n = match self.is_kw("row") || self.is_kw("rows") {
            true => Expr::Number("1".into()),
            false => self.primary()?.0,
        };
        if !(self.eat_kw("row") || self.eat_kw("rows")) {
            return Err(self.unexpected());
        }
        if self.eat_kws(&["with", "ties"]) {
            if n == Expr::Null {
                return Err(sql_err("2201W", "row count cannot be null in FETCH FIRST ... WITH TIES clause"));
            }
            return Ok((n, true));
        }
        self.expect_kw("only")?;
        Ok((n, false))
    }

    fn select_item(&mut self) -> Result<SelectItem> {
        let pos = self.pos();
        if self.eat_op("*") {
            return Ok(SelectItem::All { schema: None, table: None, pos });
        }
        // `t.* IS NULL`, `t.* = u.*`: cały wiersz jako wartość, więc zwykłe wyrażenie
        let compared = |at: usize| match self.peek_at(at) {
            Tok::Op(o) => !matches!(*o, "," | ")" | ";"),
            Tok::Word(w) => matches!(w.as_str(), "is" | "in"),
            _ => false,
        };
        if matches!(self.peek_at(1), Tok::Op(".")) && matches!(self.peek_at(2), Tok::Op("*")) && !compared(3) {
            let table = Some(self.name()?);
            self.i += 2;
            return Ok(SelectItem::All { schema: None, table, pos });
        }
        if matches!(self.peek_at(1), Tok::Op("."))
            && matches!(self.peek_at(3), Tok::Op("."))
            && matches!(self.peek_at(4), Tok::Op("*"))
            && !compared(5)
        {
            let schema = Some(self.name()?);
            self.advance();
            let table = Some(self.name()?);
            self.i += 2;
            return Ok(SelectItem::All { schema, table, pos });
        }
        let expr = self.expr()?;
        let end = self.toks[self.i - 1].end;
        // przy `(wiersz).* AS x` PostgreSQL pomija alias: kolumny mają swoje nazwy
        let alias = self.alias(NOT_BARE_ALIAS)?.filter(|_| !matches!(expr, Expr::Expand(_)));
        Ok(SelectItem::Expr { expr, alias, end })
    }

    fn order_item(&mut self) -> Result<OrderItem> {
        let pos = self.pos();
        let expr = self.expr()?;
        self.reject(&["using"])?;
        let desc = !self.eat_kw("asc") && self.eat_kw("desc");
        let nulls_first = if self.eat_kws(&["nulls", "first"]) {
            true
        } else if self.eat_kws(&["nulls", "last"]) {
            false
        } else {
            desc // domyślnie NULL jest „największy”
        };
        Ok(OrderItem { expr, desc, nulls_first, pos })
    }

    // ------------------------------------------------------------ wyrażenia

    fn expr(&mut self) -> Result<Expr> {
        let (e, height) = self.expr_bp(0)?;
        self.tallest = self.tallest.max(height);
        Ok(e)
    }

    fn check_height(&self, h: usize) -> Result<usize> {
        if h + self.outer > MAX_NESTING {
            return Err(sql_err_at("54001", "stack depth limit exceeded: expression is nested too deeply", self.pos()));
        }
        Ok(h)
    }

    /// Elementy `ARRAY[...]` za otwartym `[`; `[...]` w środku to tablica zagnieżdżona (`ARRAY[[1, 2], [3, 4]]`).
    fn array_items(&mut self, pos: usize) -> Result<Tall> {
        let mut height = 0;
        let items = match self.is_op("]") {
            true => Vec::new(),
            false => {
                let mut nested: Option<bool> = None;
                self.comma_list(|p| {
                    let is_sub = p.is_op("[");
                    match nested {
                        None => nested = Some(is_sub),
                        Some(n) if n != is_sub => return Err(p.unexpected()),
                        _ => {}
                    }
                    let (e, h) = match is_sub {
                        true => {
                            let pos = p.pos();
                            p.advance();
                            p.depth += 1;
                            p.check_height(p.depth)?;
                            let r = p.array_items(pos);
                            p.depth -= 1;
                            r?
                        }
                        false => p.expr_bp(0)?,
                    };
                    height = height.max(h);
                    Ok(e)
                })?
            }
        };
        self.expect_op("]")?;
        Ok((Expr::Array(items, pos), self.check_height(height + 1)?))
    }

    /// `[i]`, `[l:u]`, `[:u]`, `[l:]`, `[:]` za wyrażeniem (kilka po kolei – po jednym na wymiar).
    fn subscripts(&mut self, (e, mut height): Tall, pos: usize) -> Result<Tall> {
        let mut subs = Vec::new();
        while self.eat_op("[") {
            let mut bound = |p: &mut Self| -> Result<Option<Expr>> {
                if p.is_op(":") || p.is_op("]") {
                    return Ok(None);
                }
                let (e, h) = p.expr_bp(0)?;
                height = height.max(h);
                Ok(Some(e))
            };
            let lower = bound(self)?;
            subs.push(if self.eat_op(":") {
                Subscript::Slice(lower, bound(self)?)
            } else {
                Subscript::Index(lower.ok_or_else(|| self.unexpected())?)
            });
            self.expect_op("]")?;
        }
        if subs.len() > super::array::MAX_DIMS {
            let msg = format!("number of array dimensions ({}) exceeds the maximum allowed ({})", subs.len(), super::array::MAX_DIMS);
            return Err(sql_err_at("54000", msg, pos));
        }
        let e = Expr::Subscript { expr: bx(e), subs, pos };
        Ok((e, self.check_height(height + 1)?))
    }

    /// Wyrażenie z operatorami silniejszymi niż `min`.
    fn expr_bp(&mut self, min: u8) -> Result<Tall> {
        super::routine::check_depth()?;
        self.depth += 1;
        self.check_height(self.depth)?;
        let r = match self.prefix(min) {
            Ok(left) => self.infix_chain(left, min),
            e => e,
        };
        self.depth -= 1;
        r
    }

    // Osobno od `prefix`, żeby zagnieżdżone nawiasy i wywołania nie niosły też zmiennych tej funkcji (każdy bajt liczy się ×100).
    #[inline(never)]
    fn infix_chain(&mut self, mut left: Tall, min: u8) -> Result<Tall> {
        // Porównania, BETWEEN, LIKE i IS DISTINCT FROM nie łączą się w łańcuchy: `a = b = c` to błąd.
        let mut ceiling = u8::MAX;
        while let Some(power) = self.infix_power() {
            if power <= min {
                break;
            }
            if power >= ceiling {
                return Err(self.unexpected());
            }
            left = self.infix(left, power)?;
            let chainable = match left.0 {
                Expr::Between { .. } | Expr::Like { .. } | Expr::Distinct { .. } => false,
                _ => power != bp::CMP,
            };
            ceiling = if chainable { u8::MAX } else { power };
            self.check_height(left.1)?;
        }
        Ok(left)
    }

    /// Siła operatora na bieżącej pozycji; `None` = koniec wyrażenia.
    fn infix_power(&self) -> Option<u8> {
        Some(match self.peek() {
            Tok::Symbol(_) => bp::OTHER,
            Tok::Op(o) => match *o {
                "=" | "<>" | "<" | "<=" | ">" | ">=" => bp::CMP,
                "||" | "->" | "->>" | "#>" | "#>>" | "@>" | "<@" | "?" | "?|" | "?&" | "#-" | "@@" | "@?" | "^@" | "&&" | "<->" | "&" | "|" | "#" | "<<" | ">>" | "<#>" | "<=>" | "<+>" | "<~>" | "<%>" | "~" | "~*" | "!~" | "!~*" | "&<" | "&>" | "-|-" | "<<=" | ">>=" | "~~" | "~~*" | "!~~" | "!~~*" => bp::OTHER,
                "+" | "-" => bp::ADD,
                "*" | "/" | "%" => bp::MUL,
                "^" => bp::EXP,
                _ => return None,
            },
            Tok::Word(w) => match w.as_str() {
                "or" => bp::OR,
                "and" => bp::AND,
                "is" | "isnull" | "notnull" => bp::IS,
                "between" | "in" | "like" | "ilike" | "similar" | "overlaps" => bp::RANGE,
                "not" if ["between", "in", "like", "ilike", "similar"].iter().any(|k| self.is_kw_at(1, k)) => bp::RANGE,
                "collate" => bp::NEG,
                "at" if self.is_kw_at(1, "time") || self.is_kw_at(1, "local") => bp::NEG,
                // jak w PostgreSQL: każdy operator zapisany w ten sposób ma tę samą moc, nawet `+`
                "operator" if matches!(self.peek_at(1), Tok::Op("(")) => bp::OTHER,
                _ => return None,
            },
            _ => return None,
        })
    }

    fn prefix(&mut self, min: u8) -> Result<Tall> {
        let pos = self.pos();
        if min < bp::NOT && self.eat_kw("not") {
            let (e, h) = self.expr_bp(bp::NOT - 1)?;
            return Ok((Expr::Not(bx(e)), h + 1));
        }
        if self.neutral && ["-", "+", "~", "|/", "||/", "!!"].iter().any(|o| self.is_op(o)) {
            return self.neutral_prefix();
        }
        if self.eat_op("-") {
            let (e, h) = self.expr_bp(bp::NEG)?;
            return Ok(match e {
                // znak należy do liczby: -2147483648 mieści się w INTEGER, choć 2147483648 nie
                Expr::Number(n) => match n.strip_prefix('-') {
                    Some(n) => (Expr::Number(n.to_string()), h),
                    None => (Expr::Number(format!("-{n}")), h),
                },
                e => (Expr::Neg(bx(e), pos), h + 1),
            });
        }
        if self.eat_op("~") {
            // `~ x` (NOT bitowe) – jak `!!` operator przedrostkowy z mocą operatora ogólnego
            let (e, h) = self.expr_bp(bp::OTHER)?;
            let call = Expr::Call { schema: None, name: "~".into(), args: vec![e], star: false, distinct: false, variadic: false, agg: None, pos };
            return Ok((call, h + 1));
        }
        for root in ["|/", "||/"] {
            // pierwiastek kwadratowy i sześcienny; moc operatora ogólnego, więc `|/ 25 + 11` = 6
            if self.eat_op(root) {
                let (e, h) = self.expr_bp(bp::OTHER)?;
                let call = Expr::Call { schema: None, name: root.into(), args: vec![e], star: false, distinct: false, variadic: false, agg: None, pos };
                return Ok((call, h + 1));
            }
        }
        if self.eat_op("!!") {
            // `!! zapytanie` = tsquery_not (jak każdy operator przedrostkowy PostgreSQL: moc operatora ogólnego)
            let (e, h) = self.expr_bp(bp::OTHER)?;
            let call = Expr::Call { schema: None, name: "tsquery_not".into(), args: vec![e], star: false, distinct: false, variadic: false, agg: None, pos };
            return Ok((call, h + 1));
        }
        if self.eat_op("+") {
            let (e, h) = self.expr_bp(bp::NEG)?;
            return Ok(match e {
                Expr::Number(_) => (e, h),
                e => (Expr::Plus(bx(e), pos), h + 1),
            });
        }
        if self.is_prefix_operator() {
            return self.prefix_operator();
        }
        // indeksy tablicy tylko za kolumną, parametrem i nawiasem (jak w gramatyce PostgreSQL)
        let paren = self.is_op("(");
        let mut e = self.primary()?;
        let subscriptable = paren || matches!(e.0, Expr::Column { .. } | Expr::Param(_));
        loop {
            let pos = self.pos();
            if self.eat_op("::") {
                let to = self.type_name()?;
                e = (Expr::Cast { expr: bx(e.0), to, pos }, self.check_height(e.1 + 1)?);
            } else if self.is_op("[") && subscriptable {
                e = self.subscripts(e, pos)?;
            } else if self.is_op(".") && (paren || matches!(e.0, Expr::Param(_) | Expr::Subscript { .. } | Expr::Field { .. })) {
                self.advance();
                let height = self.check_height(e.1 + 1)?;
                if self.eat_op("*") {
                    return Ok((Expr::Expand(bx(e.0)), height));
                }
                e = (Expr::Field { expr: bx(e.0), name: self.name()? }, height);
            } else {
                return Ok(e);
            }
        }
    }

    /// Znak operatora, także ze schematem (`lib.+`), jak w `CREATE OPERATOR`.
    fn operator_name(&mut self) -> Result<ObjectName> {
        let schema = match self.peek() {
            Tok::Op(_) | Tok::Symbol(_) => None,
            _ => {
                let schema = self.name()?;
                self.expect_op(".")?;
                Some(schema)
            }
        };
        let pos = self.pos();
        let text = match self.peek() {
            Tok::Symbol(s) => s.clone(),
            Tok::Op(o) if super::lexer::is_operator(o) => o.to_string(),
            _ => return Err(self.unexpected()),
        };
        self.advance();
        let name = Name { text, pos };
        Ok(match schema {
            Some(s) => ObjectName::qualified(s, name),
            None => ObjectName::unqualified(name),
        })
    }

    /// Operator w wyrażeniu: znak albo `OPERATOR(schemat.znak)`, jak pisze `pg_dump`.
    fn operator(&mut self) -> Result<ObjectName> {
        if !self.eat_kw("operator") {
            return self.operator_name();
        }
        self.expect_op("(")?;
        let name = self.operator_name()?;
        self.expect_op(")")?;
        Ok(name)
    }

    /// Operator przedrostkowy inny niż te, które mają własną gałąź w [`Parser::prefix`].
    #[inline(never)]
    fn prefix_operator(&mut self) -> Result<Tall> {
        let pos = self.pos();
        let mut name = self.operator()?;
        name.schema = name.schema.filter(|_| !self.neutral);
        let (right, h) = self.expr_bp(bp::OTHER)?;
        Ok((Expr::Operator { name, left: None, right: bx(right), pos }, self.check_height(h + 1)?))
    }

    /// Operator przedrostkowy z własną gałęzią, czytany dla [`shape`].
    #[inline(never)]
    fn neutral_prefix(&mut self) -> Result<Tall> {
        let pos = self.pos();
        let power = if self.is_op("-") || self.is_op("+") { bp::NEG } else { bp::OTHER };
        let name = self.operator_name()?;
        let (right, h) = self.expr_bp(power)?;
        Ok((Expr::Operator { name, left: None, right: bx(right), pos }, h + 1))
    }

    /// Czy stoi tu operator, dla którego [`Parser::prefix`] nie ma własnej gałęzi? Jak w PostgreSQL przedrostkiem nie może być znak
    /// działania ani porównania, chyba że w `OPERATOR(...)`.
    fn is_prefix_operator(&self) -> bool {
        match self.peek() {
            Tok::Symbol(_) => true,
            Tok::Op(o) => self.infix_power() == Some(bp::OTHER) && super::lexer::is_operator(o),
            Tok::Word(w) => w == "operator" && matches!(self.peek_at(1), Tok::Op("(")) && self.infix_power() == Some(bp::OTHER),
            _ => false,
        }
    }

    fn infix(&mut self, (left, lh): Tall, power: u8) -> Result<Tall> {
        let pos = self.pos();
        match power {
            bp::AND | bp::OR => {
                let word = if power == bp::AND { "and" } else { "or" };
                let mut list = vec![left];
                let mut height = lh;
                while self.eat_kw(word) {
                    let (e, h) = self.expr_bp(power)?;
                    list.push(e);
                    height = height.max(h);
                }
                Ok((if power == bp::AND { Expr::And(list) } else { Expr::Or(list) }, height + 1))
            }
            bp::IS => self.is_test(left, lh),
            bp::RANGE if self.eat_kw("overlaps") => {
                let (right, rh) = self.expr_bp(bp::RANGE)?;
                let (Expr::Row(mut args, _), Expr::Row(end, _)) = (left, right) else {
                    return Err(sql_err_at("42601", "OVERLAPS needs a pair of values on each side", pos));
                };
                for (side, items) in [("left", &args), ("right", &end)] {
                    if items.len() != 2 {
                        return Err(sql_err_at("42601", format!("wrong number of parameters on {side} side of OVERLAPS expression"), pos));
                    }
                }
                args.extend(end);
                Ok((function("overlaps", args, pos), lh.max(rh) + 1))
            }
            bp::RANGE => self.range_test(left, lh),
            bp::NEG if self.eat_kw("collate") => {
                let collation = self.collation_name(false)?;
                Ok((Expr::Collate { expr: bx(left), collation, pos }, self.check_height(lh + 1)?))
            }
            bp::NEG if self.is_kw("at") => {
                // `x AT TIME ZONE strefa` = timezone(strefa, x), `x AT LOCAL` = timezone(x)
                self.advance();
                let (args, height) = if self.eat_kw("local") {
                    (vec![left], lh)
                } else {
                    self.expect_kw("time")?;
                    self.expect_kw("zone")?;
                    let (zone, h) = self.expr_bp(power)?;
                    (vec![zone, left], lh.max(h))
                };
                Ok((Expr::Call { schema: None, name: "timezone".into(), args, star: false, distinct: false, variadic: false, agg: None, pos }, height + 1))
            }
            _ => {
                let mut name = self.operator()?;
                name.schema = name.schema.filter(|_| !self.neutral);
                let builtin = name.schema_str() == Some("pg_catalog");
                // znany operator zostaje zwykłym działaniem; inny (albo z innego schematu) wybiera dopiero wiązanie
                let known = BinOp::of(&name.name.text).filter(|_| (builtin || name.schema.is_none()) && !self.neutral);
                if let Some(all) = self.eat_quantifier() {
                    let named = known.is_none().then(|| Box::new(name));
                    return self.quantified((bx(left), lh), (known.unwrap_or(BinOp::Match), named), all, pos);
                }
                let Some(op) = known else {
                    let (right, rh) = self.expr_bp(power)?;
                    return Ok((Expr::Operator { name, left: Some(bx(left)), right: bx(right), pos }, lh.max(rh) + 1));
                };
                let (right, rh) = self.expr_bp(power)?;
                let ordered = matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
                let rh = if ordered { self.check_height(rh + nested_by(&right))? } else { rh };
                Ok((Expr::Binary { op, left: bx(left), right: bx(right), builtin, pos }, lh.max(rh) + 1))
            }
        }
    }

    /// `ANY`, `SOME` (`false`) albo `ALL` (`true`) za operatorem.
    fn eat_quantifier(&mut self) -> Option<bool> {
        if self.eat_kw("any") || self.eat_kw("some") { Some(false) } else { self.eat_kw("all").then_some(true) }
    }

    /// Reszta `x op ANY (tablica)` albo `x op ANY (SELECT ...)`, od nawiasu.
    #[inline(never)]
    fn quantified(&mut self, (expr, lh): (Box<Expr>, usize), (op, named): (BinOp, Option<Box<ObjectName>>), all: bool, pos: usize) -> Result<Tall> {
        self.expect_op("(")?;
        if self.inner_query() {
            let (select, h) = self.subquery()?;
            return Ok((Expr::Quantified { expr, op, named, all, select, pos }, lh.max(h) + 1));
        }
        let (array, h) = self.expr_bp(0)?;
        self.expect_op(")")?;
        Ok((Expr::QuantifiedArray { expr, op, named, all, array: bx(array), pos }, self.check_height(lh.max(h) + 1)?))
    }

    fn is_test(&mut self, left: Expr, lh: usize) -> Result<Tall> {
        let pos = self.pos();
        let expr = bx(left);
        if self.eat_kw("isnull") {
            return Ok((Expr::IsNull { expr, not: false }, lh + 1));
        }
        if self.eat_kw("notnull") {
            return Ok((Expr::IsNull { expr, not: true }, lh + 1));
        }
        self.expect_kw("is")?;
        let not = self.eat_kw("not");
        let e = if self.eat_kw("null") {
            Expr::IsNull { expr, not }
        } else if self.eat_kw("true") {
            Expr::IsBool { expr, value: true, not }
        } else if self.eat_kw("false") {
            Expr::IsBool { expr, value: false, not }
        } else if self.eat_kw("unknown") {
            Expr::IsUnknown { expr, not }
        } else if self.eat_kws(&["distinct", "from"]) {
            let (right, rh) = self.expr_bp(bp::IS)?;
            return Ok((Expr::Distinct { left: expr, right: bx(right), not, pos }, lh.max(rh) + 1));
        } else if let Some(form) = self.normal_form(self.is_kw_at(1, "normalized")).or_else(|| self.is_kw("normalized").then_some("NFC")) {
            if !self.is_kw("normalized") {
                self.advance();
            }
            self.advance();
            let call = function("is_normalized", vec![*expr, Expr::String(form.into())], pos);
            return Ok((if not { Expr::Not(bx(call)) } else { call }, self.check_height(lh + 2)?));
        } else if self.eat_kw("json") {
            let test = self.is_json(*expr, pos)?;
            return Ok((if not { Expr::Not(bx(test)) } else { test }, self.check_height(lh + 2)?));
        } else if self.eat_kw("document") {
            let test = Expr::from(json::node(JsonSyntax::Xml(XmlSyntax::IsDocument), vec![*expr], pos));
            return Ok((if not { Expr::Not(bx(test)) } else { test }, self.check_height(lh + 2)?));
        } else {
            return Err(self.unexpected());
        };
        Ok((e, lh + 1))
    }

    /// Forma Unicode (`NFC`...) na bieżącej pozycji, o ile `wanted`.
    fn normal_form(&self, wanted: bool) -> Option<&'static str> {
        ["NFC", "NFD", "NFKC", "NFKD"].into_iter().find(|f| wanted && self.is_kw(&f.to_lowercase()))
    }

    fn range_test(&mut self, left: Expr, lh: usize) -> Result<Tall> {
        let pos = self.pos();
        let expr = bx(left);
        let not = self.eat_kw("not");
        if self.eat_kw("similar") {
            self.expect_kw("to")?;
            let (pattern, h1) = self.expr_bp(bp::RANGE)?;
            let (escape, h2) = if self.eat_kw("escape") {
                let (e, h) = self.expr_bp(bp::RANGE)?;
                (Some(bx(e)), h)
            } else {
                (None, 0)
            };
            return Ok((Expr::SimilarTo { expr, pattern: bx(pattern), escape, not, pos }, lh.max(h1).max(h2) + 1));
        }
        if self.eat_kw("between") {
            let symmetric = self.eat_kw("symmetric");
            if !symmetric {
                self.eat_kw("asymmetric");
            }
            let (low, h1) = self.expr_bp(bp::RANGE)?;
            self.expect_kw("and")?;
            let (high, h2) = self.expr_bp(bp::RANGE)?;
            let h2 = self.check_height(h2 + nested_by(&expr))?;
            return Ok((Expr::Between { expr, low: bx(low), high: bx(high), not, symmetric, pos }, lh.max(h1).max(h2) + 1));
        }
        if self.eat_kw("in") {
            self.expect_op("(")?;
            if self.inner_query() {
                let (select, h) = self.subquery()?;
                let op = if not { BinOp::Ne } else { BinOp::Eq };
                return Ok((Expr::Quantified { expr, op, named: None, all: not, select, pos }, lh.max(h) + 1));
            }
            let mut height = lh;
            let list = self.comma_list(|p| {
                let (e, h) = p.expr_bp(0)?;
                height = height.max(h);
                Ok(e)
            })?;
            self.expect_op(")")?;
            return Ok((Expr::In { expr, list, not, pos }, height + 1));
        }
        let ci = !self.eat_kw("like") && self.eat_kw("ilike");
        if let Some(all) = self.eat_quantifier() {
            let op = match (ci, not) {
                (false, false) => BinOp::Like,
                (false, true) => BinOp::NotLike,
                (true, false) => BinOp::ILike,
                (true, true) => BinOp::NotILike,
            };
            return self.quantified((expr, lh), (op, None), all, pos);
        }
        let (pattern, h1) = self.expr_bp(bp::RANGE)?;
        let (escape, h2) = if self.eat_kw("escape") {
            let (e, h) = self.expr_bp(bp::RANGE)?;
            (Some(bx(e)), h)
        } else {
            (None, 0)
        };
        Ok((Expr::Like { expr, pattern: bx(pattern), escape, not, ci, pos }, lh.max(h1).max(h2) + 1))
    }

    /// Pozostałe kolumny krotki `(a, b, ...)` i nawias zamykający.
    fn row(&mut self, mut items: Vec<Expr>, mut height: usize, pos: usize) -> Result<Tall> {
        items.extend(self.comma_list(|p| {
            let (e, h) = p.expr_bp(0)?;
            height = height.max(h);
            Ok(e)
        })?);
        self.expect_op(")")?;
        Ok((Expr::Row(items, pos), self.check_height(height + 1)?))
    }

    fn primary(&mut self) -> Result<Tall> {
        let pos = self.pos();
        let e = match self.peek().clone() {
            Tok::Number(n) => Expr::Number(n),
            Tok::String(s) => Expr::String(s),
            Tok::BitString(s) => Expr::Cast { expr: bx(Expr::String(s)), to: TypeName::Builtin(DataType::Bit(None)), pos },
            Tok::Param(n) => {
                self.params = self.params.max(n);
                Expr::Param(n - 1)
            }
            Tok::Op("(") => {
                self.advance();
                if self.inner_query() {
                    let (select, h) = self.subquery()?;
                    return Ok((Expr::Scalar(select, pos), h + 1));
                }
                let e = self.expr_bp(0)?;
                if self.eat_op(",") {
                    return self.row(vec![e.0], e.1, pos);
                }
                self.expect_op(")")?;
                return Ok(e);
            }
            Tok::Word(w) => match w.as_str() {
                "null" => Expr::Null,
                "true" => Expr::Boolean(true),
                "false" => Expr::Boolean(false),
                "cast" => {
                    self.advance();
                    self.expect_op("(")?;
                    let (e, h) = self.expr_bp(0)?;
                    self.expect_kw("as")?;
                    let to = self.type_name()?;
                    self.expect_op(")")?;
                    return Ok((Expr::Cast { expr: bx(e), to, pos }, h + 1));
                }
                "current_date" | "current_timestamp" | "current_time" | "localtimestamp" | "localtime" => {
                    self.advance();
                    let precision = if w == "current_date" { 6 } else { self.precision()? };
                    let e = Expr::Call { schema: None, name: w.clone(), args: vec![], star: false, distinct: false, variadic: false, agg: None, pos };
                    let to = TypeName::Builtin(match w.as_str() {
                        "localtimestamp" => DataType::Timestamp(precision),
                        "localtime" => DataType::Time(precision),
                        "current_time" => DataType::TimeTz(precision),
                        _ => DataType::Timestamptz(precision),
                    });
                    return Ok(if precision == 6 { (e, 1) } else { (Expr::Cast { expr: bx(e), to, pos }, 2) });
                }
                "current_schema" | "current_catalog" => {
                    self.advance();
                    if w == "current_schema" && self.eat_op("(") {
                        self.expect_op(")")?;
                    }
                    return Ok((Expr::Call { schema: None, name: w.clone(), args: vec![], star: false, distinct: false, variadic: false, agg: None, pos }, 1));
                }
                "case" => return self.case(),
                "exists" if matches!(self.peek_at(1), Tok::Op("(")) => {
                    self.i += 2;
                    let (select, h) = self.subquery()?;
                    return Ok((Expr::Exists(select), h + 1));
                }
                "array" if matches!(self.peek_at(1), Tok::Op("[")) => {
                    self.i += 2;
                    return self.array_items(pos);
                }
                "array" if matches!(self.peek_at(1), Tok::Op("(")) => {
                    self.i += 2;
                    let (select, h) = self.subquery()?;
                    return Ok((Expr::ArraySelect(select, pos), self.check_height(h + 1)?));
                }
                "current_user" | "current_role" | "session_user" | "system_user" | "user" => {
                    self.advance();
                    return Ok((Expr::Call { schema: None, name: w.clone(), args: vec![], star: false, distinct: false, variadic: false, agg: None, pos }, 1));
                }
                "row" if matches!(self.peek_at(1), Tok::Op("(")) => {
                    self.i += 2;
                    if self.eat_op(")") {
                        return Ok((Expr::Row(Vec::new(), pos), 1));
                    }
                    return self.row(Vec::new(), 0, pos);
                }
                "interval" if matches!(self.peek_at(1), Tok::Op("(")) => {
                    return Err(self.unsupported(&w.to_uppercase()));
                }
                "extract" | "substring" | "trim" | "position" | "overlay" | "normalize" if matches!(self.peek_at(1), Tok::Op("(")) => {
                    self.i += 2;
                    return self.special_call(&w, pos);
                }
                w if matches!(self.peek_at(1), Tok::Op("(")) && json::is_syntax(w) => return self.json_call(w, pos),
                w if matches!(self.peek_at(1), Tok::Op("(")) && xml::is_syntax(w) => return self.xml_call(w, pos),
                // słowa zastrzeżone, które mogą być nazwą funkcji
                "left" | "right" if matches!(self.peek_at(1), Tok::Op("(")) => {
                    self.i += 2;
                    return self.call(None, Name { text: w.clone(), pos });
                }
                _ => return self.column(),
            },
            Tok::Quoted(_) => return self.column(),
            _ => return Err(self.unexpected()),
        };
        self.advance();
        Ok((e, 1))
    }

    /// Za nazwą typu stoją jego rozmiary i tekst: `timetz(0) '10:00'`, `numeric(5, 2) '1.5'`, `time(0) with time zone '10:00'`.
    fn is_sized_literal(&self) -> bool {
        if !self.is_op("(") {
            return false;
        }
        let mut n = 1;
        while matches!(self.peek_at(n), Tok::Number(_)) || matches!(self.peek_at(n), Tok::Op(o) if *o == ",") {
            n += 1;
        }
        if n == 1 || !matches!(self.peek_at(n), Tok::Op(o) if *o == ")") {
            return false;
        }
        if self.is_kw_at(n + 3, "zone") {
            n += 3;
        }
        matches!(self.peek_at(n + 1), Tok::String(_))
    }

    fn column(&mut self) -> Result<Tall> {
        let start = self.i;
        let first = self.name()?;
        // DATE '2024-01-31', TIMESTAMP WITH TIME ZONE '...'
        let zone = (self.is_kw("with") || self.is_kw("without")) && self.is_kw_at(2, "zone") && matches!(self.peek_at(3), Tok::String(_));
        if zone || matches!(self.peek(), Tok::String(_)) || self.is_sized_literal() {
            self.i = start;
            let to = self.type_name()?;
            let Tok::String(s) = self.peek().clone() else { return Err(self.unexpected()) };
            self.advance();
            // INTERVAL '1' DAY: pola za tekstem
            let to = match to {
                TypeName::Builtin(DataType::Interval(IntervalFields::All, p)) => TypeName::Builtin(self.interval_fields(p)?),
                to => to,
            };
            return Ok((Expr::Cast { expr: bx(Expr::String(s)), to, pos: first.pos }, 2));
        }
        if self.eat_op("(") {
            return self.call(None, first);
        }
        if !self.eat_op(".") {
            return Ok((Expr::Column { schema: None, table: None, name: first }, 1));
        }
        if self.eat_op("*") {
            return Ok((Expr::Expand(bx(Expr::WholeRow { schema: None, table: first })), 1));
        }
        let second = self.name()?;
        if matches!(self.peek(), Tok::String(_)) {
            self.i = start;
            let to = self.type_name()?;
            let Tok::String(s) = self.peek().clone() else { return Err(self.unexpected()) };
            self.advance();
            let to = match to {
                TypeName::Builtin(DataType::Interval(IntervalFields::All, p)) => TypeName::Builtin(self.interval_fields(p)?),
                to => to,
            };
            return Ok((Expr::Cast { expr: bx(Expr::String(s)), to, pos: first.pos }, 2));
        }
        if self.eat_op("(") {
            return self.call(Some(first), second);
        }
        if self.eat_op(".") {
            if self.eat_op("*") {
                return Ok((Expr::Expand(bx(Expr::WholeRow { schema: Some(first), table: second })), 1));
            }
            let third = self.name()?;
            return Ok((Expr::Column { schema: Some(first), table: Some(second), name: third }, 1));
        }
        Ok((Expr::Column { schema: None, table: Some(first), name: second }, 1))
    }

    /// Wnętrze `OVER (...)` po otwartym nawiasie.
    fn over(&mut self) -> Result<Over> {
        let mut over = Over::default();
        // nazwa innego okna na początku; słowa zaczynające zwykłe klauzule mają pierwszeństwo, jak w PostgreSQL
        let clause = matches!(self.peek(), Tok::Word(w) if ["partition", "order", "rows", "range", "groups"].contains(&w.as_str()));
        if !clause && matches!(self.peek(), Tok::Word(_) | Tok::Quoted(_)) {
            over.base = Some(self.name()?);
        }
        if self.eat_kw("partition") {
            self.expect_kw("by")?;
            over.partition = self.comma_list(Self::expr)?;
        }
        if self.eat_kw("order") {
            self.expect_kw("by")?;
            over.order = self.comma_list(Self::order_item)?;
        }
        let mode = if self.eat_kw("rows") {
            Some(FrameMode::Rows)
        } else if self.eat_kw("range") {
            Some(FrameMode::Range)
        } else if self.eat_kw("groups") {
            Some(FrameMode::Groups)
        } else {
            None
        };
        if let Some(mode) = mode {
            let (start, end) = match self.eat_kw("between") {
                true => {
                    let start = self.frame_edge()?;
                    self.expect_kw("and")?;
                    (start, self.frame_edge()?)
                }
                false => (self.frame_edge()?, FrameEdge::Current),
            };
            let exclude = if !self.eat_kw("exclude") || self.eat_kws(&["no", "others"]) {
                Exclude::Nothing
            } else if self.eat_kws(&["current", "row"]) {
                Exclude::CurrentRow
            } else if self.eat_kw("group") {
                Exclude::Group
            } else if self.eat_kw("ties") {
                Exclude::Ties
            } else {
                return Err(self.unexpected());
            };
            over.frame = Some(OverFrame { mode, start, end, exclude });
        }
        self.expect_op(")")?;
        Ok(over)
    }

    fn frame_edge(&mut self) -> Result<FrameEdge> {
        if self.eat_kws(&["current", "row"]) {
            return Ok(FrameEdge::Current);
        }
        if self.eat_kws(&["unbounded", "preceding"]) {
            return Ok(FrameEdge::First);
        }
        if self.eat_kws(&["unbounded", "following"]) {
            return Ok(FrameEdge::Last);
        }
        let n = self.expr()?;
        match (self.eat_kw("preceding"), self.eat_kw("following")) {
            (true, false) => Ok(FrameEdge::Before(n)),
            (false, true) => Ok(FrameEdge::After(n)),
            _ => Err(self.unexpected()),
        }
    }

    /// Argumenty funkcji (nazwa i nawias już przeczytane).
    /// Funkcje ze składnią SQL zamiast przecinków (po nawiasie otwierającym); dają zwykłe wywołanie jak w PostgreSQL:
    /// `extract(f FROM x)` → `extract('f', x)`, `position(a IN b)` → `position(b, a)`,
    /// `substring(x FROM a FOR b)` → `substring(x, a, b)`, `trim(LEADING c FROM x)` → `ltrim(x, c)`,
    /// `overlay(x PLACING y FROM a FOR b)` → `overlay(x, y, a, b)`.
    fn special_call(&mut self, w: &str, pos: usize) -> Result<Tall> {
        let mut height = 0;
        let mut arg = |p: &mut Self, min: u8| -> Result<Expr> {
            let (e, h) = p.expr_bp(min)?;
            height = height.max(h);
            Ok(e)
        };
        let (name, args) = match w {
            "extract" => {
                let field = match self.peek().clone() {
                    Tok::Word(f) | Tok::Quoted(f) | Tok::String(f) => f,
                    _ => return Err(self.unexpected()),
                };
                self.advance();
                self.expect_kw("from")?;
                ("extract", vec![Expr::String(field), arg(self, 0)?])
            }
            "normalize" => {
                let mut args = vec![arg(self, 0)?];
                if self.eat_op(",") {
                    let form = self.normal_form(true).ok_or_else(|| self.unexpected())?;
                    self.advance();
                    args.push(Expr::String(form.into()));
                }
                ("normalize", args)
            }
            "position" => {
                let sub = arg(self, bp::RANGE)?;
                self.expect_kw("in")?;
                ("position", vec![arg(self, 0)?, sub])
            }
            "substring" => {
                let x = arg(self, 0)?;
                let mut args = vec![x];
                if self.eat_op(",") {
                    args.extend(self.comma_list(|p| arg(p, 0))?);
                } else {
                    let (mut from, mut count) = (None, None);
                    loop {
                        if from.is_none() && self.eat_kw("from") {
                            from = Some(arg(self, 0)?);
                        } else if count.is_none() && self.eat_kw("for") {
                            count = Some(arg(self, 0)?);
                        } else {
                            break;
                        }
                    }
                    match (from, count) {
                        (Some(f), c) => args.extend(std::iter::once(f).chain(c)),
                        (None, Some(c)) => args.extend([Expr::Number("1".into()), c]),
                        (None, None) => {}
                    }
                }
                ("substring", args)
            }
            "trim" => {
                let name = if self.eat_kw("leading") {
                    "ltrim"
                } else if self.eat_kw("trailing") {
                    "rtrim"
                } else {
                    self.eat_kw("both");
                    "btrim"
                };
                let args = if self.eat_kw("from") {
                    self.comma_list(|p| arg(p, 0))?
                } else {
                    let first = arg(self, 0)?;
                    if self.eat_kw("from") {
                        let mut list = self.comma_list(|p| arg(p, 0))?;
                        list.push(first);
                        list
                    } else {
                        let mut list = vec![first];
                        if self.eat_op(",") {
                            list.extend(self.comma_list(|p| arg(p, 0))?);
                        }
                        list
                    }
                };
                (name, args)
            }
            _ => {
                let x = arg(self, 0)?;
                let mut args = vec![x];
                if self.eat_op(",") {
                    args.extend(self.comma_list(|p| arg(p, 0))?);
                } else {
                    self.expect_kw("placing")?;
                    args.push(arg(self, 0)?);
                    self.expect_kw("from")?;
                    args.push(arg(self, 0)?);
                    if self.eat_kw("for") {
                        args.push(arg(self, 0)?);
                    }
                }
                ("overlay", args)
            }
        };
        self.expect_op(")")?;
        let call = Expr::Call { schema: None, name: name.into(), args, star: false, distinct: false, variadic: false, agg: None, pos };
        Ok((call, self.check_height(height + 1)?))
    }

    fn call(&mut self, schema: Option<Name>, name: Name) -> Result<Tall> {
        let builtin = schema.as_ref().is_none_or(|s| s.text == "pg_catalog");
        self.srfs += usize::from(builtin && super::srf::is_srf(&name.text));
        let mut args = Vec::new();
        let mut height = 0;
        let star = self.eat_op("*");
        let distinct = !star && self.eat_kw("distinct");
        let mut variadic = false;
        let mut names = Vec::new();
        if !star && !self.is_op(")") {
            self.reject(&["all"])?;
            args = self.comma_list(|p| {
                if variadic {
                    return Err(sql_err_at("42601", "VARIADIC parameter must be the last input parameter", p.pos()));
                }
                if p.eat_kw("variadic") {
                    variadic = true;
                }
                let (e, h) = p.argument(&mut names)?;
                height = height.max(h);
                Ok(e)
            })?;
            if !names.is_empty() {
                args = named::arrange(schema.as_ref().map(|s| s.text.as_str()), &name, args, names)?;
            }
        }
        if matches!(name.text.as_str(), "nextval" | "setval" | "currval") {
            args.iter_mut().take(1).for_each(plain_sequence_name);
        }
        self.call_rest(schema, name, args, height, [star, distinct, variadic])
    }

    /// Reszta wywołania za argumentami: `ORDER BY`, `)`, `FILTER`, `OVER`. Osobno z tego samego powodu co `infix_chain`.
    #[inline(never)]
    fn call_rest(&mut self, schema: Option<Name>, name: Name, args: Vec<Expr>, mut height: usize, [star, distinct, variadic]: [bool; 3]) -> Result<Tall> {
        let mut order = Vec::new();
        if !star && !args.is_empty() && self.eat_kw("order") {
            self.expect_kw("by")?;
            let outer = std::mem::take(&mut self.tallest);
            order = self.comma_list(Self::order_item)?;
            height = self.check_height(height.max(self.tallest))?;
            self.tallest = outer;
        }
        self.call_end(schema, name, args, height, [star, distinct, variadic], order)
    }

    /// Koniec wywołania od nawiasu zamykającego.
    #[inline(never)]
    fn call_end(
        &mut self,
        schema: Option<Name>,
        name: Name,
        args: Vec<Expr>,
        mut height: usize,
        [star, distinct, variadic]: [bool; 3],
        mut order: Vec<OrderItem>,
    ) -> Result<Tall> {
        self.expect_op(")")?;
        let within = self.eat_kws(&["within", "group"]);
        if within {
            height = height.max(self.within_group(&mut order, distinct, variadic)?);
        }
        let filter = if self.is_kw("filter") && matches!(self.peek_at(1), Tok::Op("(")) {
            self.advance();
            self.expect_op("(")?;
            self.expect_kw("where")?;
            let (f, fh) = self.expr_bp(0)?;
            height = self.check_height(height.max(fh))?;
            self.expect_op(")")?;
            Some(f)
        } else {
            None
        };
        let builtin = schema.as_ref().is_none_or(|s| s.text == "pg_catalog");
        self.sequences |= builtin && matches!(name.text.as_str(), "nextval" | "setval" | "pg_create_restore_point" | "txid_current" | "pg_current_xact_id");
        self.notifies |= builtin && name.text == "pg_notify";
        let pos = schema.as_ref().unwrap_or(&name).pos;
        let agg = (!order.is_empty() || filter.is_some()).then(|| Box::new(AggSpec { order, within, filter }));
        let call = Expr::Call { schema, name: name.text, args, star, distinct, variadic, agg, pos };
        if !self.eat_kw("over") {
            return Ok((call, height + 1));
        }
        let outer = std::mem::take(&mut self.tallest);
        let over = match self.eat_op("(") {
            true => self.over()?,
            false => Over { name: Some(self.name()?), ..Over::default() },
        };
        let height = self.check_height(height.max(self.tallest) + 2)?;
        self.tallest = outer.max(height);
        Ok((Expr::Window { call: bx(call), over: Box::new(over), pos }, height))
    }
}

impl Parser<'_> {
    /// `(ORDER BY ...)` za `WITHIN GROUP`. Zwraca wysokość.
    #[inline(never)]
    fn within_group(&mut self, order: &mut Vec<OrderItem>, distinct: bool, variadic: bool) -> Result<usize> {
        let wrong = [
            (!order.is_empty(), "cannot use multiple ORDER BY clauses with WITHIN GROUP"),
            (distinct, "cannot use DISTINCT with WITHIN GROUP"),
            (variadic, "cannot use VARIADIC with WITHIN GROUP"),
        ];
        if let Some((_, msg)) = wrong.iter().find(|w| w.0) {
            return Err(sql_err_at("42601", *msg, self.pos()));
        }
        self.expect_op("(")?;
        self.expect_kw("order")?;
        self.expect_kw("by")?;
        let outer = std::mem::take(&mut self.tallest);
        *order = self.comma_list(Self::order_item)?;
        self.expect_op(")")?;
        let height = self.check_height(self.tallest + 1)?;
        self.tallest = outer;
        Ok(height)
    }
}

/// `'s'::regclass` → `'s'`: tak zapisuje nazwę sekwencji `pg_dump`. Funkcje sekwencji i tak biorą nazwę, a zapisany DEFAULT nie może
/// zależeć od spisu obiektów (`Lookup::dump`): czytałby cały katalog przy każdym wierszu.
fn plain_sequence_name(e: &mut Expr) {
    if let Expr::Cast { expr, to: TypeName::Builtin(DataType::Reg(RegKind::Class)), .. } = e
        && matches!(**expr, Expr::String(_))
    {
        *e = std::mem::replace(&mut **expr, Expr::Null);
    }
}

fn int_max(t: DataType) -> i64 {
    match t {
        DataType::SmallInt => i16::MAX.into(),
        DataType::Integer => i32::MAX.into(),
        _ => i64::MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn reusable_flags_for_values() {
        assert!(parse("INSERT INTO t VALUES ($1, $2)").unwrap().reusable);
        assert!(parse("INSERT INTO t (a, b) VALUES ($1, $2), ($3, $4)").unwrap().reusable);
        assert!(!parse("INSERT INTO t VALUES ($1, (VALUES ($2)))").unwrap().reusable);
        assert!(!parse("INSERT INTO t VALUES ($1, DEFAULT)").unwrap().reusable);
        assert!(!parse("SELECT * FROM (VALUES ($1)) AS v(x)").unwrap().reusable);
        let ex = parse("SELECT EXISTS (VALUES ($1))").unwrap();
        assert!(!ex.reusable && !ex.reusable_exists);
        assert!(parse("UPDATE t SET a = $1 WHERE id = $2").unwrap().reusable);
        assert!(parse("DELETE FROM t WHERE id = $1").unwrap().reusable);
        assert!(!parse("UPDATE t SET a = (VALUES ($1)) WHERE id = $2").unwrap().reusable);
    }
}
