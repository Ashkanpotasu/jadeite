//! Typy parametrów `$n` i kolumny wyniku bez wykonania instrukcji (`PreparedStatement.getParameterMetaData` i `getMetaData` w JDBC).
//!
//! Parametr bez wartości przechodzi zwykłe wiązanie jak literał bez typu. Pierwsze miejsce, które nadaje mu typ z kontekstu
//! ([`coerce`](crate::sql::expr::coerce)), zapisuje ten typ w zmiennej wątku – tak samo działa PostgreSQL. Zmiany danych mają tu
//! własne, krótkie wiązanie na widoku tylko do odczytu: opis nie może czekać na pisarza ani niczego zapisać.
//!
//! Z tego samego opisu korzysta [`Open`]: wartość z Javy, której znaczenie zależy od typu oczekiwanego w danym miejscu.

use std::cell::{Cell, RefCell};

use super::*;
use super::super::geo::GeoKind;
use crate::sql::array::{Array, Dimension};
use crate::sql::datetime::{DAY, TimeTz};
use crate::sql::domain::{self, DomainMap};
use crate::sql::oid::RegKind;
use crate::sql::range::RangeKind;
use crate::sql::base_type;
use crate::sql::range_type;
use crate::sql::expr::Typed;

thread_local! {
    /// Typy parametrów opisywanej instrukcji; `None` poza [`describe`].
    static TYPES: RefCell<Option<Vec<Option<DataType>>>> = const { RefCell::new(None) };
    /// Opis służy do nadania wartości [`Open`], nie metadanym.
    static SETTLING: Cell<bool> = const { Cell::new(false) };
}

/// Parametr bez wartości: w opisywanej instrukcji z typem, jeśli już go zna; poza opisem zwykły NULL.
#[cold]
pub(in crate::sql) fn unset(i: usize) -> Typed {
    TYPES.with_borrow(|t| match t {
        Some(types) => {
            let ty = types[i].map_or(Ty::Unknown, Ty::Is);
            (Bound::Param(i), ty, crate::sql::collation::Derivation::for_ty(ty))
        }
        None => typed(Bound::Const(Value::Null), Ty::Unknown),
    })
}

/// Czy instrukcja jest tylko opisywana (parametry mogą nie mieć wartości)?
pub(in crate::sql) fn describing() -> bool {
    TYPES.with_borrow(Option::is_some)
}

/// Kontekst nadał parametrowi typ. Liczy się pierwszy.
pub(in crate::sql) fn infer(i: usize, ty: DataType) {
    TYPES.with_borrow_mut(|t| {
        if let Some(types) = t {
            types[i].get_or_insert(ty);
        }
    });
}

/// Typ, który `bind` nada nieznanemu argumentowi (`x << ANY ('{...}')`: typ elementu zależy od operatora); `None`, gdy żadnego.
pub(in crate::sql) fn expected_type(bind: impl FnOnce(Typed) -> Result<Typed>) -> Result<Option<DataType>> {
    struct Restore(Option<Vec<Option<DataType>>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TYPES.set(self.0.take());
        }
    }
    let _restore = Restore(TYPES.replace(Some(vec![None])));
    bind(unset(0))?;
    Ok(TYPES.with_borrow(|t| t.as_ref().and_then(|t| t[0])))
}

/// Opis instrukcji bez jej wykonania.
#[derive(Debug, Clone)]
pub struct Description {
    /// Typ każdego parametru: podanej wartości, a dla NULL-a – z miejsca w instrukcji (bez kontekstu: tekst).
    pub params: Vec<DataType>,
    /// Kolumny wyniku; `None`, gdy instrukcja nie zwraca wierszy.
    pub columns: Option<Vec<ColumnInfo>>,
    /// Mapa typów `ENUM` z chwili opisu instrukcji.
    pub(crate) enums: Option<Arc<EnumMap>>,
    /// Mapa domen z chwili opisu instrukcji.
    pub(crate) domains: Option<Arc<DomainMap>>,
}

impl Description {
    /// Nazwa typu z uwzględnieniem nazw `ENUM` i `DOMAIN` (np. `mood`, `mood[]`).
    pub fn type_name(&self, ty: DataType) -> String {
        let _domains = domain::enter(self.domains.clone());
        enum_type::type_name_in(self.enums.as_deref(), ty)
    }

    /// Nazwa bazowa typu `ENUM` do protokołu JDBC (np. `mood` dla `mood` i `mood[]`).
    #[doc(hidden)]
    pub fn wire_type_name(&self, ty: DataType) -> Option<String> {
        self.enums().wire_type_name(ty)
    }

    /// Mapa typów użytkownika tego opisu (używana przez FFI).
    #[doc(hidden)]
    pub fn enums(&self) -> enum_type::RowsEnums {
        enum_type::RowsEnums::new(self.enums.clone(), self.domains.clone())
    }
}

/// Typ, który `date_trunc` daje argumentowi bez typu. W PostgreSQL to `timestamptz`, ale jego sterownik ustawia strefę sesji na strefę
/// JVM, a u nas sesja jest w UTC: dzień liczony z chwili byłby dniem w UTC. Dlatego `Timestamp` zostaje tu czasem lokalnym.
pub(in crate::sql) fn preferred_moment() -> DataType {
    if SETTLING.get() { DataType::Timestamp(6) } else { DataType::Timestamptz(6) }
}

/// Typy parametrów zapamiętane dla ostatniej instrukcji połączenia: ta sama instrukcja w pętli nie jest opisywana co raz.
#[derive(Debug, Default)]
pub struct Settled {
    sql: String,
    schema: u64,
    search_path: Vec<String>,
    given: Vec<Option<DataType>>,
    types: Vec<DataType>,
    /// Instrukcja z rzutowaniem parametrów na typ rozszerzenia ([`base_type::with_casts`]); pusty tekst = nic do dopisania.
    text: Option<String>,
}

impl Settled {
    /// Tekst, który ma się wykonać.
    pub fn sql<'s>(&'s self, sql: &'s str) -> &'s str {
        self.text.as_deref().filter(|t| !t.is_empty()).unwrap_or(sql)
    }

    /// Przygotowuje tekst dla [`Settled::sql`]; mapy typów wątku są ustawione.
    pub(in crate::sql) fn cast(&mut self, sql: &str) -> Result<()> {
        if self.text.is_some() {
            return Ok(());
        }
        let ty = |i: usize| self.types.get(i).copied().filter(|_| self.given.get(i) == Some(&None));
        let text = base_type::with_casts(sql, ty)?.unwrap_or_default();
        self.text = Some(text);
        Ok(())
    }

    /// `schema` to wersja schematu; `None` = transakcja sama go zmieniła, więc niczego nie pamiętamy.
    pub(in crate::sql) fn types(
        &mut self,
        sql: &str,
        params: &[Value],
        schema: Option<u64>,
        search_path: &[String],
        describe: impl FnOnce() -> Result<Description>,
    ) -> &[DataType] {
        let same = schema == Some(self.schema)
            && self.search_path == search_path
            && self.sql == sql
            && self.given.iter().copied().eq(params.iter().map(Value::data_type));
        if !same {
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    SETTLING.set(false);
                }
            }
            SETTLING.set(true);
            let _reset = Reset;
            // błąd samej instrukcji zgłosi jej wykonanie
            self.types = describe().map(|d| d.params).unwrap_or_default();
            self.given = params.iter().map(Value::data_type).collect();
            self.schema = schema.unwrap_or(u64::MAX); // takiej wersji nie ma żaden plik
            self.search_path.clear();
            self.search_path.extend_from_slice(search_path);
            self.sql.clear();
            self.sql.push_str(sql);
            self.text = None;
        }
        &self.types
    }
}

/// Wartość parametru JDBC, o której znaczeniu decyduje miejsce w instrukcji (pgjdbc wysyła takie wartości bez typu).
#[derive(Debug, Clone, PartialEq)]
pub enum Open {
    /// Tekst bez typu, jak literał `'...'` (`setObject(x, Types.OTHER)`), np. dla kolumny `jsonb` albo `enum`.
    Text(String),
    /// `java.sql.Timestamp`, `Date` i `Time`: dla `timestamptz` ta sama chwila (dla `timetz` z przesunięciem JVM), dla innych typów czas lokalny JVM.
    Moment { local: Value, instant: i64 },
    /// Tablica enumów (`createArrayOf("mood", ...)`): nazwa typu elementów, wymiary i etykiety. Z nazwą `timestamptz` to tablica
    /// chwil, w której część nie ma strefy (`LocalDateTime`): czyta je strefa sesji, jak w literale.
    Array { type_name: String, dims: Vec<Dimension>, items: Vec<Option<String>> },
}

impl Open {
    /// Wartość dla miejsca, które oczekuje typu `t`.
    pub(in crate::sql) fn settle(self, t: DataType, search_path: &[String]) -> Result<Value> {
        match (self, t) {
            (Open::Moment { instant, .. }, ty) if matches!(ty.storage_type(), DataType::Timestamptz(_)) => Ok(Value::Timestamptz(instant)),
            // `java.sql.Time` to chwila 1 stycznia 1970: różnica wobec zegara JVM daje przesunięcie strefy
            (Open::Moment { local: Value::Time(time), instant }, ty) if matches!(ty.storage_type(), DataType::TimeTz(_)) => {
                let half = DAY / 2;
                let offset = match time - instant.rem_euclid(DAY) {
                    d if d <= -half => d + DAY,
                    d if d > half => d - DAY,
                    d => d,
                };
                Ok(Value::TimeTz(TimeTz { time, offset: (offset / 1_000_000) as i32 }))
            }
            (Open::Moment { local, .. }, _) => Ok(local),
            (Open::Text(s), t) => crate::sql::types::parse_text(&s, t.storage_type().general()),
            (Open::Array { type_name, dims, items }, target) => {
                let elem = match target.element() {
                    Some(t @ (DataType::Enum(_) | DataType::Composite(_))) => t,
                    Some(t) if range_type::is_user(t) => t,
                    Some(DataType::Domain(id)) => DataType::Domain(id).storage_type(),
                    _ if let Some((kind, multi)) = RangeKind::by_name(&type_name) => {
                        if multi { DataType::Multirange(kind) } else { DataType::Range(kind) }
                    }
                    _ if type_name == "timestamptz" => DataType::Timestamptz(6),
                    _ if type_name == "inet" => DataType::Inet,
                    _ if type_name == "cidr" => DataType::Cidr,
                    _ if type_name == "macaddr" => DataType::MacAddr,
                    _ if type_name == "macaddr8" => DataType::MacAddr8,
                    _ if type_name == "money" => DataType::Money,
                    _ if type_name == "xml" => DataType::Xml,
                    _ if let Some(kind) = GeoKind::from_name(&type_name) => DataType::Geo(kind),
                    _ if type_name == "refcursor" => DataType::RefCursor,
                    _ if type_name == "regconfig" => DataType::Reg(RegKind::Config),
                    _ if type_name == "regdictionary" => DataType::Reg(RegKind::Dictionary),
                    _ => {
                        let emap = enum_type::current();
                        let found_enum = emap.as_deref().and_then(|m| {
                            if let Some((schema, name)) = type_name.split_once('.') {
                                m.values().find(|d| d.schema == schema && d.name == name)
                            } else {
                                search_path.iter().find_map(|s| m.values().find(|d| d.schema == *s && d.name == type_name))
                            }
                        });
                        if let Some(def) = found_enum {
                            DataType::Enum(def.id)
                        } else {
                            let dmap = domain::current();
                            let found_domain = dmap.as_deref().and_then(|m| {
                                if let Some((schema, name)) = type_name.split_once('.') {
                                    m.values().find(|d| d.schema == schema && d.name == name)
                                } else {
                                    search_path.iter().find_map(|s| m.values().find(|d| d.schema == *s && d.name == type_name))
                                }
                            });
                            let found_composite = dmap.as_deref().and_then(|m| {
                                let named = |s: &str, n: &str| m.composites.values().find(|c| c.def.schema == s && c.def.name == n);
                                match type_name.split_once('.') {
                                    Some((schema, name)) => named(schema, name),
                                    None => search_path.iter().find_map(|s| named(s, &type_name)),
                                }
                            });
                            let found_range = dmap.as_deref().and_then(|m| {
                                let named = |s: &str, n: &str| [false, true].into_iter().find_map(|multi| {
                                    m.ranges.values().find(|r| r.def.schema_of(multi) == s && r.def.name_of(multi) == n).map(|r| r.def.data_type(multi))
                                });
                                match type_name.split_once('.') {
                                    Some((schema, name)) => named(schema, name),
                                    None => search_path.iter().find_map(|s| named(s, &type_name)),
                                }
                            });
                            let found_base = dmap.as_deref().and_then(|m| match type_name.split_once('.') {
                                Some((schema, name)) => base_type::named(m, schema, name),
                                None => search_path.iter().find_map(|s| base_type::named(m, s, &type_name)),
                            });
                            match found_domain {
                                None if let Some(t) = found_range.or(found_base) => t,
                                None if let Some(c) = found_composite => DataType::Composite(c.def.id),
                                Some(def) => DataType::Domain(def.id).storage_type(),
                                None => return Err(sql_err("42704", format!("type \"{type_name}\" does not exist"))),
                            }
                        }
                    }
                };
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(match item {
                        None => Value::Null,
                        Some(s) => crate::sql::types::parse_text(&s, elem)?,
                    });
                }
                let arr = if dims.is_empty() { Array::new(elem, vals) } else { Array::with_dims(elem, dims, vals)? };
                Ok(arr.into())
            }
        }
    }
}

pub(in crate::sql) fn describe<P: PageRead>(p: &mut P, env: Env, stmt: &Statement, returns_rows: bool, types: &[Option<DataType>]) -> Result<Description> {
    // opis `EXECUTE` opisuje w środku przygotowaną instrukcję
    struct Restore(Option<Vec<Option<DataType>>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TYPES.set(self.0.take());
        }
    }
    let _restore = Restore(TYPES.replace(Some(types.to_vec())));
    let columns = statement(p, env, stmt)?;
    let params = TYPES.take().unwrap_or_default().into_iter().map(|t| t.unwrap_or(DataType::Text)).collect();
    // `CALL` daje wiersz tylko wtedy, gdy procedura ma parametry `OUT`
    let returns_rows = returns_rows || matches!(stmt, Statement::Call { .. } | Statement::Execute(_)) && !columns.is_empty();
    Ok(Description { params, columns: returns_rows.then_some(columns), enums: enum_type::current(), domains: domain::current() })
}

/// Wiąże instrukcję; zwraca kolumny wyniku (RETURNING czyta też dalsza część `WITH`).
pub(super) fn statement<P: PageRead>(p: &mut P, env: Env, stmt: &Statement) -> Result<Vec<ColumnInfo>> {
    match stmt {
        Statement::Select(s) => select(p, env, s),
        Statement::Explain(_, inner) => statement(p, env, inner).map(|_| vec![explain_column()]),
        Statement::Show { .. } => {
            let rows = crate::sql::settings::command(stmt, Some(&mut env.settings.clone()), None, crate::SyncMode::Full, Some(env.shared.role_source(p)))?;
            Ok(rows.map_or_else(Vec::new, |r| r.columns().to_vec()))
        }
        Statement::Insert(i) => insert(p, env, i),
        Statement::Update(u) => change(p, env, &u.table, view::Op::Update, u.from.as_ref(), &u.set, u.filter.as_ref(), &u.returning),
        Statement::Delete { table, using, filter, returning } => {
            change(p, env, table, view::Op::Delete, using.as_ref(), &[], filter.as_ref(), returning)
        }
        Statement::Merge(m) => merge(p, env, m),
        Statement::With { list, body } => {
            let scope = Ctes::new(env.ctes, list)?;
            let env = Env { ctes: Some(&scope), ..env };
            with_list(p, env, &scope, list)?;
            statement(p, env, body)
        }
        Statement::Call { name, args, variadic } => {
            let session = Session::new(p, &env.shared.objects, env.private, true).with_search_path(env.search_path());
            let (f, _) = routine::bind_procedure(&env.binder(&session), name, args, *variadic)?;
            Ok(f.outs.iter().map(|o| ColumnInfo { name: o.0.clone(), data_type: o.1 }).collect())
        }
        Statement::Copy(c) if c.from => {
            if c.file.is_none() {
                infer(0, DataType::Bytea);
            }
            Ok(Vec::new())
        }
        Statement::Copy(c) => super::copy::describe_source(p, env, c).map(|()| super::copy::columns()),
        Statement::Execute(x) => crate::sql::prepared::describe(p, env, x),
        Statement::CreateTableAs(c) => statement(p, env, &c.query).map(|_| Vec::new()),
        Statement::Declare(d) => statement(p, env, &d.query).map(|_| Vec::new()),
        Statement::Fetch(_) => crate::sql::cursor::describe(env, stmt),
        _ => Ok(Vec::new()), // pozostałe instrukcje nie mają wyrażeń, w których parametr dostałby typ
    }
}

fn select<P: PageRead>(p: &mut P, env: Env, s: &Select) -> Result<Vec<ColumnInfo>> {
    if !s.with.iter().any(|c| c.dml.is_some()) {
        let (session, points) = Session::new(p, &env.shared.objects, env.private, true).with_search_path(env.search_path()).with_points();
        let (plan, columns) = plan::select(env.context(&session), s, &[])?;
        drop((session, points));
        note_plan(p, env, &plan)?;
        return Ok(columns);
    }
    let scope = Ctes::new(env.ctes, s)?;
    let env = Env { ctes: Some(&scope), ..env };
    with_list(p, env, &scope, s)?;
    let (session, points) = Session::new(p, &env.shared.objects, env.private, true).with_search_path(env.search_path()).with_points();
    let (plan, columns) = plan::body(Context { level: 1, ..env.context(&session) }, s, &[])?;
    drop((session, points));
    note_plan(p, env, &plan)?;
    Ok(columns)
}

/// Przy `EXPLAIN` dopisuje plan do opisu.
fn note_plan<P: PageRead>(p: &mut P, env: Env, plan: &plan::SelectPlan) -> Result<()> {
    if noting(env) { explain::query(plan, &env.cx(Source::Borrowed(p))) } else { Ok(()) }
}

/// Lista WITH, jak w `with_changes`: każde zapytanie widzi poprzednie.
fn with_list<P: PageRead>(p: &mut P, env: Env, scope: &Ctes, s: &Select) -> Result<()> {
    for c in &s.with {
        match &c.dml {
            Some(dml) => {
                let columns = match noting(env) {
                    true => explain::section(&c.name.text, || statement(p, env, dml))?,
                    false => statement(p, env, dml)?,
                };
                scope.rows(c, (!columns.is_empty()).then(|| (columns, Vec::new(), Vec::new())))?;
            }
            None => {
                let session = Session::new(p, &env.shared.objects, env.private, true).with_search_path(env.search_path());
                scope.query(env.context(&session), s.recursive, c)?
            }
        }
    }
    Ok(())
}

/// Wiersz wartości INSERT: każda przyjmuje typ swojej kolumny.
fn values(b: &Binder, shape: &Table, targets: &[usize], paths: &[Vec<Subscript>], row: &[Option<Expr>]) -> Result<Vec<Bound>> {
    if row.len() > targets.len() {
        return Err(sql_err("42601", "INSERT has more expressions than target columns"));
    }
    if !paths.is_empty() {
        let label = |i: usize| &*shape.columns[targets[i]].name;
        return whole_columns(b, shape, &targets[..row.len()], paths, &label, &mut |i, name, ty| match &row[i] {
            Some(e) => b.assign(e, name, ty),
            None => Ok(Bound::Const(Value::Null)),
        });
    }
    let given = row.iter().zip(targets).filter_map(|(e, &c)| e.as_ref().map(|e| (e, &shape.columns[c])));
    given.map(|(e, c)| b.assign(e, &c.name, c.ty)).collect()
}

fn insert<P: PageRead>(p: &mut P, env: Env, ins: &Insert) -> Result<Vec<ColumnInfo>> {
    let relation = env.relation(p, &ins.table.name)?;
    let session = Session::new(p, &env.shared.objects, env.private, true).with_search_path(env.search_path());
    let b = env.binder(&session);
    let target = Target::new(relation, &b, view::Op::Insert)?;
    let shape = target.shape();
    let targets = insert_targets(shape, ins.columns.as_deref(), &ins.paths)?;
    let query = match &ins.select {
        Some(s) => {
            let types: Vec<DataType> = targets.iter().enumerate().map(|(i, &c)| part_type(shape.columns[c].ty, part_of(&ins.paths, i))).collect();
            Some(plan::select(env.context(&session), s, &types)?.0)
        }
        None => None,
    };
    let rows = ins.rows.iter().map(|row| values(&b, shape, &targets, &ins.paths, row)).collect::<Result<Vec<_>>>()?;
    if let Some(oc) = &ins.on_conflict {
        bind_conflict(&b, &target, visible(&ins.table), oc)?;
    }
    let columns = Returning::new(&b, &target, visible(&ins.table), &ins.returning)?.columns;
    if noting(env) {
        drop(session);
        let given = query.is_none().then_some(rows.len());
        target.note(&env.cx(Source::Borrowed(p)), Noted { verb: "Insert", source: query.as_ref(), values: given, exprs: rows.iter().flatten().collect(), ..Noted::default() })?;
    }
    Ok(columns)
}

/// UPDATE i DELETE.
#[allow(clippy::too_many_arguments)]
fn change<P: PageRead>(
    p: &mut P,
    env: Env,
    table: &TableRef,
    op: view::Op,
    from: Option<&From>,
    set: &[Assignment],
    filter: Option<&Expr>,
    returning: &crate::sql::ast::Returning,
) -> Result<Vec<ColumnInfo>> {
    let relation = env.named(p, table)?;
    if noting(env)
        && op == view::Op::Delete
        && from.is_none()
        && filter.is_none()
        && returning.is_empty()
        && let Some(t) = clears(p, env, &relation)?
        && env.shared.objects.allows(p, env.private, || Object::table(t), privileges::DELETE)?
    {
        return note_clear(&env.cx(Source::Borrowed(p)), t).map(|()| Vec::new());
    }
    let session = Session::new(p, &env.shared.objects, env.private, true).with_search_path(env.search_path());
    let plain = env.binder(&session);
    let target = Target::new(relation, &plain, op)?;
    if op == view::Op::Delete {
        target.may_delete()?;
    }
    let mut from = from.map(|f| from_side(env, &session, f, visible(table), false)).transpose()?;
    let (tables, merged) = match &from {
        Some(f) => combined(&target, visible(table), f, target.shape().columns.len()),
        None => (scope(visible(table), target.shape()).to_vec(), Vec::new()),
    };
    let b = Binder { tables: &tables, merged: &merged, ..plain };
    let width = target.shape().columns.len();
    let set = bind_assignments(&b, &plain, &target, set, &|e| remap_target(&target, e, width))?;
    let user = filter.map(|f| b.boolean(f, "WHERE")).transpose()?;
    let columns = Returning::beside(&b, &target, returning, from.as_ref().map_or(0, FromSide::width))?.columns;
    if noting(env) {
        let (filter, rest) = if let Some(f) = &mut from {
            let (filter, rest, own) = split_where(&target, user, width);
            f.restrict(own);
            (filter, rest)
        } else {
            target.filters(user)
        };
        let filter = target.secured(&plain, Some(if op == view::Op::Delete { PolicyCommand::Delete } else { PolicyCommand::Update }), filter)?;
        drop(session);
        let verb = if op == view::Op::Delete { "Delete" } else { "Update" };
        let source = from.as_ref().map(|f| &*f.plan);
        let exprs = rest.iter().chain(set.iter().map(|s| &s.1)).collect();
        let cx = env.cx(Source::Borrowed(p));
        let key = joined_index(&target, &cx, filter.as_ref(), rest.as_ref(), from.as_ref())?;
        target.note(&cx, Noted { verb, reads: true, filter: filter.as_ref(), key, source, exprs, ..Noted::default() })?;
    }
    Ok(columns)
}

fn merge<P: PageRead>(p: &mut P, env: Env, m: &Merge) -> Result<Vec<ColumnInfo>> {
    let relation = env.named(p, &m.table)?;
    let session = Session::new(p, &env.shared.objects, env.private, true).with_search_path(env.search_path());
    let plain = env.binder(&session);
    let target = Target::for_merge(relation, &plain, m)?;
    let shape = target.shape();
    let width = shape.columns.len();
    let vis = visible(&m.table);
    let from = from_side(env, &session, &m.source, vis, m.may_lack_source())?;
    let (tables, merged) = combined(&target, vis, &from, width);
    let both = Binder { tables: &tables, merged: &merged, ..plain };
    // zakres samego źródła (kolumny od 0) i samego celu, jak przy wykonaniu
    let source_tables: Vec<ScopeTable> = tables[1..].iter().map(|t| ScopeTable { offset: t.offset - width, ..*t }).collect();
    let source = Binder { tables: &source_tables, merged: &from.merged, ..plain };
    let target_only = Binder { tables: &tables[..1], ..plain };
    let mut on = both.boolean(&m.on, "ON")?;
    remap_target(&target, &mut on, width);
    let mut exprs = Vec::new();
    for c in &m.clauses {
        let b = match c.kind {
            MergeWhen::Matched => &both,
            MergeWhen::NotMatchedBySource => &target_only,
            MergeWhen::NotMatchedByTarget => &source,
        };
        exprs.extend(c.condition.as_ref().map(|e| b.boolean(e, "WHEN")).transpose()?);
        match &c.action {
            MergeAction::DoNothing | MergeAction::Delete => {}
            MergeAction::Update(set) => {
                exprs.extend(bind_assignments(b, &plain, &target, set, &|_| {})?.into_iter().map(|s| s.1));
            }
            MergeAction::Insert { columns, paths, values: row, .. } => {
                exprs.extend(values(b, shape, &insert_targets(shape, columns.as_deref(), paths)?, paths, row.as_deref().unwrap_or(&[]))?);
            }
        }
    }
    let source_width = from.width();
    let mut shown = tables.clone();
    shown.rotate_left(1);
    let columns = Returning::beside(&Binder { tables: &shown, merge_action: Some(width + source_width), ..both }, &target, &m.returning, source_width + 1)?.columns;
    if noting(env) {
        let (filter, rest) = target.filters(None);
        let filter = target.secured(&plain, None, filter)?;
        drop(session);
        let cx = env.cx(Source::Borrowed(p));
        let by_source = m.clauses.iter().any(|c| c.kind == MergeWhen::NotMatchedBySource);
        let equalities = if by_source || target.instead().is_some() { Vec::new() } else { pair_equalities(&on, target.extended_width()) };
        let key = pair_index(&cx, &target.table, &equalities, filter.as_ref(), &from.plan)?;
        let exprs = rest.iter().chain([&on]).chain(&exprs).collect();
        target.note(&cx, Noted { verb: "Merge", reads: true, filter: filter.as_ref(), key, source: Some(&from.plan), exprs, ..Noted::default() })?;
    }
    Ok(columns)
}
