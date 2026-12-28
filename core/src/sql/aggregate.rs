//! Agregaty użytkownika (0.12.0, 24g): `CREATE AGGREGATE`.
//!
//! Agregat to stan, funkcja przejścia (`SFUNC`: stary stan i argumenty wiersza dają nowy stan), opcjonalnie funkcja końcowa (`FINALFUNC`:
//! stan daje wynik) i stan początkowy (`INITCOND`). W katalogu leży wśród funkcji ([`Function`]), więc wybór wariantu, schematy, komentarze
//! i usuwanie działają jak dla nich.
//!
//! Obie funkcje są zapisane jako **wyrażenia** (`lib.dodaj($1, $2)`, gdzie `$1` to stan), a nie jako same nazwy. Dzięki temu poprawia je,
//! znajduje i wiąże ten sam kod, co wszystkie inne zapisane wyrażenia (`names.rs`, `routine::dependents`).

use super::ast::{AggSpec, ArgMode, CreateAggregate, Expr, Name, ObjectName, ReturnType, SelectItem, Statement, TypeName};
use super::catalog;
use super::collation::{Collation, Derivation};
use super::exec::{Env, set_detail};
use super::func::Scalar;
use super::expr::{self, AggKind, Aggregate, Binder, Bound, Session, Ty, Typed, coerce, typed};
use super::plan::SortKey;
use super::privileges;
use super::parser::{self, Parsed, quote_ident};
use super::record::{Field, RecordOp, Shape};
use super::routine::{self, Conflict, Function, MAX_ARGS, Names, Param};
use super::types::{DataType, Value};
use super::{enum_type, names, zone};
use crate::error::{Result, sql_err, sql_err_at};
use crate::pager::WriteView;
use crate::sync::Arc;

/// Zapisane wyrażenie (jako `SELECT wyrażenie`) i jego tekst.
pub struct Step {
    parsed: Box<Parsed>,
    pub text: String,
}

impl Step {
    pub fn new(text: String) -> Result<Step> {
        Ok(Step { parsed: Box::new(parser::parse(&format!("SELECT {text}"))?), text })
    }

    pub fn statement(&self) -> &Statement {
        &self.parsed.stmt
    }

    fn expr(&self) -> Result<&Expr> {
        match &self.parsed.stmt {
            Statement::Select(s) if let [SelectItem::Expr { expr, .. }] = s.items.as_slice() => Ok(expr),
            _ => Err(sql_err("XX000", "malformed step of an aggregate")),
        }
    }
}

/// To, co agregat ma ponad zwykłą funkcję.
pub struct Definition {
    /// Typ stanu.
    pub state: DataType,
    /// Nowy stan: `$1` = stary, dalej argumenty agregatu.
    pub transition: Step,
    /// Czy wbudowana funkcja przejścia pomija NULL-e. Funkcja użytkownika mówi to sama, bo można ją podmienić.
    pub strict: bool,
    /// Wynik ze stanu (`$1`).
    pub finish: Option<Step>,
    pub init: Option<String>,
}

impl Definition {
    pub fn steps(&self) -> impl Iterator<Item = &Step> {
        std::iter::once(&self.transition).chain(&self.finish)
    }

    pub fn steps_mut(&mut self) -> impl Iterator<Item = &mut Step> {
        std::iter::once(&mut self.transition).chain(&mut self.finish)
    }
}

/// Agregat użytkownika związany w zapytaniu.
#[derive(Debug, Clone)]
pub struct UserAggregate {
    func: Arc<Function>,
    /// Liczba argumentów: jeden to sama wartość w [`Aggregate::arg`], inna liczba – wiersz.
    pub args: usize,
    /// Czyta wiersz `[stan, argumenty...]`.
    pub transition: Bound,
    pub strict: bool,
    /// Czyta wiersz `[stan]`.
    pub finish: Option<Bound>,
    pub init: Option<Bound>,
}

impl PartialEq for UserAggregate {
    fn eq(&self, o: &UserAggregate) -> bool {
        self.func.qualified_signature() == o.func.qualified_signature() && self.transition == o.transition && self.finish == o.finish && self.init == o.init
    }
}

/// `$1`, `$2`... w zapisanym kroku: kolumny wiersza ze stanem i argumentami.
struct StepRow(Vec<(DataType, Derivation)>);

impl Names for StepRow {
    fn param(&self, i: usize) -> Result<Typed> {
        let (ty, deriv) = self.0.get(i).cloned().ok_or_else(|| sql_err("42P02", format!("there is no parameter ${}", i + 1)))?;
        Ok((Bound::Column(i), Ty::Is(ty), deriv))
    }

    fn find(&self, _: Option<&Name>, _: &Name) -> Result<Option<Typed>> {
        Ok(None)
    }

    fn conflict(&self) -> Conflict {
        Conflict::Column
    }
}

fn bind_step(b: &Binder, schema: &str, step: &Step, row: Vec<(DataType, Derivation)>) -> Result<Typed> {
    let row = StepRow(row);
    let _guard = privileges::trusted(); // prawo jest do agregatu, nie do jego kroków
    let _literals = zone::literals(zone::Literals::Utc);
    let bind = || expr::in_schema(b.session, schema, || Binder { vars: Some(&row), ..Binder::plain(&[], b.now, b.session) }.bind(step.expr()?));
    // miejsca w tekście kroku nie są miejscami w zapytaniu widoku
    match b.session.and_then(|s| s.recorder()) {
        Some(r) => r.check(bind),
        None => bind(),
    }
}

/// Czy wartość typu `from` jest już wartością typu `to`, bez zamiany?
fn same(from: DataType, to: DataType) -> bool {
    let text = |t: DataType| t.is_string() && !matches!(t, DataType::Char(_));
    let (f, t) = (from.unwrap_domain(), to.unwrap_domain());
    f.general() == t.general() || (text(f) && text(t))
}

fn fit(b: &Binder, (e, ty, _): Typed, to: DataType) -> Result<Bound> {
    if to.has_domain() {
        return b.wrap_domain(e, to, false);
    }
    Ok(if ty == Ty::Is(to) { e } else { Bound::Cast { expr: Box::new(e), to, explicit: false } })
}

/// Związany opis agregatu. `deriv` = sortowanie, które wynika z argumentów wywołania.
fn bind(b: &Binder, func: &Arc<Function>, deriv: &Derivation) -> Result<UserAggregate> {
    let def = func.aggregate().ok_or_else(|| sql_err("XX000", "not an aggregate"))?;
    let of = |t: DataType| (t, if t.is_collatable() && *deriv != Derivation::None { deriv.clone() } else { Derivation::for_ty(Ty::Is(t)) });
    let row = std::iter::once(def.state).chain(func.types()).map(of).collect();
    let next = bind_step(b, &func.schema, &def.transition, row)?;
    let strict = if let Bound::User(c) = &next.0 { c.func.strict } else { def.strict };
    let transition = fit(b, next, def.state)?;
    let finish = match &def.finish {
        Some(f) => Some(fit(b, bind_step(b, &func.schema, f, vec![of(def.state)])?, func.returns)?),
        None => None,
    };
    let init = match &def.init {
        Some(text) => Some(initial_state(b, text, def.state)?),
        None => None,
    };
    Ok(UserAggregate { func: func.clone(), args: func.vars.list.len(), transition, strict, finish, init })
}

/// Stan początkowy z tekstu `INITCOND`.
fn initial_state(b: &Binder, text: &str, state: DataType) -> Result<Bound> {
    let _literals = zone::literals(zone::Literals::Utc);
    let storage = state.storage_type();
    let mut e = coerce(typed(Bound::Const(Value::Text(text.into())), Ty::Unknown), storage)?;
    if let DataType::Composite(id) = storage {
        e = super::composite::bind_cast(e, id, false)?;
    }
    fit(b, e, state)
}

/// Wyrażenia agregatu z katalogu; służą tylko do sprawdzenia, czego on używa.
pub fn parts(b: &Binder, func: Function) -> Result<Vec<Bound>> {
    let u = bind(b, &Arc::new(func), &Derivation::None)?;
    Ok([Some(u.transition), u.finish, u.init].into_iter().flatten().collect())
}

impl Binder<'_> {
    /// Wywołanie agregatu użytkownika, zwykłe albo z OVER (`self` = zakres jego argumentów). `None` = to nie jest agregat.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub fn user_aggregate(&self, schema: Option<&Name>, name: &str, args: &[Expr], star: bool, distinct: bool, variadic: bool, spec: Option<&AggSpec>, pos: usize) -> Result<Option<(Aggregate, DataType)>> {
        let Some(session) = self.session else { return Ok(None) };
        let list = session.functions(schema.map(|s| s.text.as_str()), name)?;
        if !list.iter().any(|f| f.is_aggregate()) {
            return Ok(None);
        }
        let mixed = list.iter().any(|f| !f.is_aggregate());
        let call = match self.call_args(args, variadic) {
            Ok(call) => call,
            Err(_) if mixed => return Ok(None), // to samo zgłosi zwykłe wywołanie, o ile to naprawdę błąd
            Err(e) => return Err(e),
        };
        let chosen = self.variant(schema, name, &call)?;
        if !chosen.func.is_aggregate() {
            return Ok(None);
        }
        if !call.names.is_empty() {
            return Err(sql_err("0A000", "aggregates cannot use named arguments"));
        }
        if args.is_empty() && !star {
            return Err(sql_err("42809", format!("{name}(*) must be used to call a parameterless aggregate function")));
        }
        self.uses(&chosen.func, pos);
        let mut deriv = Derivation::None;
        for a in &call.args {
            deriv = deriv.combine(&a.2)?;
        }
        let (func, bound) = chosen.bind(self, call.args)?;
        let filter = self.aggregate_filter(spec)?;
        let mut order = match spec {
            Some(s) => self.aggregate_order(s)?,
            None => Vec::new(),
        };
        for (a, ty) in bound.iter().zip(func.types()) {
            if ty.is_string() && !ty.folds_case() {
                order.iter_mut().filter(|o| *a == o.expr || matches!(a, Bound::Cast { expr, .. } if **expr == o.expr)).for_each(SortKey::as_text_argument);
            }
        }
        self.check_level(bound.iter().chain(&filter).chain(order.iter().map(|s| &s.expr)))?;
        let is_arg = |e: &Bound| bound.iter().any(|a| a == e || matches!(a, Bound::Cast { expr, .. } if **expr == *e));
        if distinct {
            if !order.iter().all(|o| is_arg(&o.expr)) {
                return Err(sql_err("42P10", "in an aggregate with DISTINCT, ORDER BY expressions must appear in argument list"));
            }
            // jak w PostgreSQL: różne wartości przychodzą posortowane
            for (a, ty) in bound.iter().zip(func.types()) {
                ty.require(true)?;
                let collation = if ty.is_collatable() { deriv.resolve(name)? } else { Collation::of_type(ty) };
                if !order.iter().any(|o| *a == o.expr || matches!(a, Bound::Cast { expr, .. } if **expr == o.expr)) {
                    order.push(SortKey { expr: a.clone(), desc: false, nulls_first: false, collation });
                }
            }
        }
        let collation = match func.types().next() {
            Some(t) if distinct && bound.len() == 1 => if t.is_collatable() { deriv.resolve(name)? } else { Collation::of_type(t) },
            _ => Collation::default(),
        };
        let user = bind(self, &func, &deriv)?;
        let arg = match <[Bound; 1]>::try_from(bound) {
            Ok([one]) => one,
            Err(parts) => {
                let field = |(n, ty): &(String, DataType)| Field { name: n.clone(), ty: *ty, deriv: if ty.is_collatable() { deriv.clone() } else { Derivation::for_ty(Ty::Is(*ty)) } };
                let shape = Shape::new(func.vars.list.iter().map(field).collect());
                Bound::Record(Box::new(RecordOp::Build { parts, shape, nullable: false, literals: Vec::new() }))
            }
        };
        let deriv = if func.returns.is_collatable() && deriv != Derivation::None { deriv } else { Derivation::for_ty(Ty::Is(func.returns)) };
        let result = func.returns;
        let agg = Aggregate { kind: AggKind::User, arg: Some(arg), arg2: None, distinct, filter, order, direct: Vec::new(), collation, deriv, user: Some(Box::new(user)) };
        Ok(Some((agg, result)))
    }
}

// ---------------------------------------------------------------- tworzenie

/// Wbudowane funkcje, które PostgreSQL woła także z NULL-em (nie są `STRICT`).
const NOT_STRICT: &[&str] = &[
    "array_append", "array_prepend", "array_cat", "array_remove", "array_replace", "array_position", "array_positions", "coalesce", "concat", "concat_ws", "format",
    "greatest", "least", "json_build_array", "json_build_object", "jsonb_build_array", "jsonb_build_object", "jsonb_set_lax", "nullif", "num_nonnulls", "num_nulls",
    "quote_nullable", "row_to_json", "string_to_array",
];

/// Funkcje, które w PostgreSQL stoją za operatorami: u nas nie mają nazw, a w `SFUNC` są najczęstsze. Zwraca wyrażenie i czy pomija NULL-e.
fn behind_operator(name: &str) -> Option<(&'static str, bool)> {
    let e = match name {
        "int2pl" | "int4pl" | "int8pl" | "int24pl" | "int42pl" | "int28pl" | "int82pl" | "int48pl" | "int84pl" | "float4pl" | "float8pl" | "float48pl" | "float84pl"
        | "numeric_add" | "interval_pl" | "date_pli" | "vector_add" | "halfvec_add" => "$1 + $2",
        "int2mi" | "int4mi" | "int8mi" | "int84mi" | "float4mi" | "float8mi" | "numeric_sub" | "interval_mi" => "$1 - $2",
        "int2mul" | "int4mul" | "int8mul" | "int84mul" | "float4mul" | "float8mul" | "float84mul" | "numeric_mul" | "range_intersect" => "$1 * $2",
        "textcat" | "byteacat" | "bitcat" | "jsonb_concat" | "tsvector_concat" => "$1 || $2",
        "int2and" | "int4and" | "int8and" | "bitand" => "$1 & $2",
        "int2or" | "int4or" | "int8or" | "bitor" => "$1 | $2",
        "int2xor" | "int4xor" | "int8xor" | "bitxor" => "$1 # $2",
        "booland_statefunc" => "$1 AND $2",
        "boolor_statefunc" => "$1 OR $2",
        "int8inc" | "int8inc_any" => "$1 + 1::bigint",
        "int2_sum" | "int4_sum" => return Some(("coalesce($1 + $2, $1, $2::bigint)", false)),
        _ => {
            let kinds = ["int2", "int4", "int8", "float4", "float8", "numeric_", "text_", "bpchar_", "date_", "time_", "timetz_", "timestamp_", "timestamptz_", "interval_", "array_", "network_"];
            return match (name.strip_suffix("larger"), name.strip_suffix("smaller")) {
                (Some(k), _) if kinds.contains(&k) => Some(("greatest($1, $2)", true)),
                (_, Some(k)) if kinds.contains(&k) => Some(("least($1, $2)", true)),
                _ => None,
            };
        }
    };
    Some((e, true))
}

/// Typy argumentów funkcji z [`behind_operator`] zapisane w jej nazwie (`int84pl` = `bigint` i `integer`). Operator policzyłby też inne
/// typy, a PostgreSQL nie rzutuje ich w agregacie.
fn operands(name: &str) -> Option<[DataType; 2]> {
    let number = |prefix: &str, size: u8| Some(match (prefix, size) {
        ("int", b'2') => DataType::SmallInt,
        ("int", b'4') => DataType::Integer,
        ("int", b'8') => DataType::BigInt,
        ("float", b'4') => DataType::Real,
        ("float", b'8') => DataType::Double,
        _ => return None,
    });
    for prefix in ["int", "float"] {
        let Some(rest) = name.strip_prefix(prefix) else { continue };
        let b = rest.as_bytes();
        let first = number(prefix, *b.first()?)?;
        return Some(match &rest[1..] {
            "_sum" => [DataType::BigInt, first],
            _ => [first, b.get(1).and_then(|c| number(prefix, *c)).unwrap_or(first)],
        });
    }
    let t = match name {
        "textcat" => DataType::Text,
        "byteacat" => DataType::Bytea,
        "jsonb_concat" => DataType::Jsonb,
        n if n.starts_with("numeric_") => DataType::Numeric(None),
        n if n.starts_with("text_") => DataType::Text,
        n if n.starts_with("boo") => DataType::Boolean,
        _ => return None,
    };
    Some([t, t])
}

/// Krok z nazwy funkcji i jej argumentów, już związany i sprawdzony (`takes` = ich typy). Drugi wynik: czy pomija NULL-e.
fn step(w: &mut WriteView, env: Env, schema: &str, name: &ObjectName, args: &[String], variadic: bool, takes: &[DataType]) -> Result<(Step, bool, Option<DataType>)> {
    let builtin = name.schema_str().is_none_or(|s| s == "pg_catalog");
    let known = !env.shared.objects.resolve_functions(&mut *w, env.private, env.search_path(), name.schema_str(), &name.name.text)?.is_empty();
    let template = behind_operator(&name.name.text).filter(|_| builtin && !known);
    let call = |args: &[String]| {
        let qualifier = if builtin { String::new() } else { name.schema_str().map_or(String::new(), |s| format!("{}.", quote_ident(s))) };
        format!("{qualifier}{}({})", quote_ident(&name.name.text), args.join(", "))
    };
    let mut texts = vec![template.map_or_else(|| call(args), |t| t.0.to_string())];
    if template.is_none() && variadic && let Some((last, rest)) = args.split_last() {
        texts.push(call(&rest.iter().cloned().chain([format!("VARIADIC {last}")]).collect::<Vec<_>>()));
    }
    let mut failed = None;
    for text in texts {
        // schemat dopisujemy dopiero do tekstu, więc szukamy jeszcze ścieżką sesji
        let text = names::anchor(w, env, schema, &text)?.unwrap_or(text);
        let step = Step::new(text)?;
        let session = Session::new(&mut *w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_plain_operators();
        let row = takes.iter().map(|t| (*t, Derivation::for_ty(Ty::Is(*t)))).collect();
        match bind_step(&Binder::plain(&[], env.now, Some(&session)), schema, &step, row) {
            Ok((e, ty, _)) => {
                let Ty::Is(returns) = ty else { return Err(sql_err("XX000", "a step of an aggregate has no type")) };
                if let Bound::Call(c) = &e
                    && let Scalar::Native { def, .. } = c.f
                    && let Some(at) = def.args.iter().zip(takes).position(|(want, given)| !same(*given, want.1))
                {
                    let mut e = sql_err_at("42804", format!("function {} requires run-time type coercion", name.name.text), name.pos());
                    set_detail(&mut e, format!("Argument {} has type {}.", at + 1, enum_type::display_type_name(takes[at])));
                    return Err(e);
                }
                if let Bound::User(c) = &e {
                    if let Some(at) = c.func.types().zip(takes).position(|(want, given)| !same(*given, want)) {
                        let mut e = sql_err_at("42804", format!("function {} requires run-time type coercion", c.func.display_signature()), name.pos());
                        set_detail(&mut e, format!("Argument {} has type {}.", at + 1, enum_type::display_type_name(takes[at])));
                        return Err(e);
                    }
                    if c.func.set {
                        return Err(sql_err_at("42804", format!("function {} returns a set", c.func.display_signature()), name.pos()));
                    }
                }
                let wants = template.and_then(|_| operands(&name.name.text)).filter(|_| !name.name.text.starts_with("int8inc"));
                if let Some(at) = wants.and_then(|w| w.iter().zip(takes).position(|(want, given)| !same(*given, *want))) {
                    let mut e = sql_err_at("42804", format!("function {} requires run-time type coercion", name.name.text), name.pos());
                    set_detail(&mut e, format!("Argument {} has type {}.", at + 1, enum_type::display_type_name(takes[at])));
                    return Err(e);
                }
                let strict = match (&e, template) {
                    (Bound::User(c), _) => c.func.strict,
                    (_, Some((_, strict))) => strict,
                    _ => !NOT_STRICT.contains(&name.name.text.as_str()),
                };
                let nothing = matches!(&e, Bound::User(c) if !matches!(c.func.return_type, ReturnType::Value(_) | ReturnType::Record));
                return Ok((step, strict, (!nothing).then_some(returns)));
            }
            Err(e) if e.sqlstate() == "42883" => failed = failed.or(Some(e)),
            Err(e) => return Err(routine::without_position(e)),
        }
    }
    Err(routine::without_position(failed.unwrap_or_else(|| sql_err("XX000", "an aggregate without a step"))))
}

pub fn create(w: &mut WriteView, env: Env, c: &CreateAggregate) -> Result<()> {
    let name = &c.name;
    let bad = |msg: String| Err(sql_err_at("42P13", msg, name.pos()));
    let schema = super::ddl::target_schema(w, env, name)?;
    if routine::is_builtin(&name.name.text) && name.schema.is_none() {
        let msg = format!("cannot create function \"{}\": built-in functions cannot be overloaded yet", name.name.text);
        return Err(sql_err_at("0A000", msg, name.pos()));
    }
    // stan zajmuje jedno miejsce wśród argumentów funkcji przejścia
    if c.args.len() >= MAX_ARGS {
        return Err(sql_err_at("54023", format!("aggregates cannot have more than {} arguments", MAX_ARGS - 1), name.pos()));
    }
    let mut params: Vec<Param> = Vec::with_capacity(c.args.len());
    for (i, a) in c.args.iter().enumerate() {
        let ty = routine::resolve_type_name_in(w, env, &a.ty)?.general();
        if a.default.is_some() {
            return Err(sql_err_at("42601", "aggregates cannot have default arguments", name.pos()));
        }
        if a.mode.is_output() {
            return Err(sql_err_at("0A000", "aggregates cannot have output arguments", name.pos()));
        }
        if a.mode == ArgMode::Variadic && !ty.is_array() {
            return bad("VARIADIC parameter must be an array".into());
        }
        if a.mode == ArgMode::Variadic && i + 1 < c.args.len() {
            return bad("VARIADIC parameter must be the last input parameter".into());
        }
        let text = a.name.as_ref().map_or(String::new(), |n| n.text.clone());
        if !text.is_empty() && params.iter().any(|p| p.name == text) {
            return bad(format!("parameter name \"{text}\" used more than once"));
        }
        params.push(Param::new(text, ty, a.mode, None)?);
    }
    let state = routine::resolve_type_name_in(w, env, &c.stype)?.general();
    if params.iter().map(|p| p.ty).chain([state]).any(|t| t == DataType::Record || t.element() == Some(DataType::Record)) {
        return Err(sql_err_at("0A000", "parameters and results of type record are not supported yet", name.pos()));
    }
    let wrong_result = |what: &str, f: &ObjectName, want: DataType| {
        let msg = format!("return type of {what} function {} is not {}", f.name.text, enum_type::display_type_name(want));
        Err(sql_err_at("42804", msg, f.pos()))
    };

    let variadic = c.args.last().is_some_and(|a| a.mode == ArgMode::Variadic);
    let args: Vec<String> = (1..=params.len() + 1).map(|i| format!("${i}")).collect();
    let takes: Vec<DataType> = std::iter::once(state).chain(params.iter().map(|p| p.ty)).collect();
    let (transition, strict, returns) = step(w, env, &schema, &c.sfunc, &args, variadic, &takes)?;
    if !returns.is_some_and(|t| same(t, state)) {
        return wrong_result("transition", &c.sfunc, state);
    }
    if strict && c.init.is_none() && !params.first().is_some_and(|p| same(p.ty, state)) {
        return bad("must not omit initial value when transition function is strict and transition type is not compatible with input type".into());
    }
    let (finish, result) = match &c.finalfunc {
        None => (None, state),
        Some(f) => {
            let mut args = vec!["$1".to_string()];
            let mut takes = vec![state];
            if c.final_extra {
                for (p, a) in params.iter().zip(&c.args) {
                    args.push(format!("NULL::{}", type_text(w, env, &a.ty, p.ty)?));
                    takes.push(p.ty);
                }
            }
            match step(w, env, &schema, f, &args, variadic && c.final_extra, &takes)? {
                (step, _, Some(t)) => (Some(step), t),
                _ => return bad(format!("final function {} must return a value", f.name.text)),
            }
        }
    };
    let def = Definition { state, transition, strict, finish, init: c.init.clone() };
    let mut new = Function::new_aggregate(schema.clone(), name.name.text.clone(), params, result.general(), def);

    super::ddl::ranges::no_constructor(w, &schema, &name.name)?;
    let mut variants = catalog::load_functions(&mut *w, &schema, &name.name.text)?;
    let old = variants.iter().position(|f| f.types().eq(new.types())).map(|i| variants.swap_remove(i));
    if let Some(old) = &old {
        if !c.or_replace {
            return Err(sql_err_at("42723", format!("function \"{}\" already exists with same argument types", name.name.text), name.pos()));
        }
        if !old.is_aggregate() {
            return Err(routine::changed_kind(old, name));
        }
        if old.returns != new.returns {
            let hint = format!("Use DROP AGGREGATE {} first.", old.signature());
            return Err(sql_err("42P13", "cannot change return type of existing function").with_hint(hint));
        }
    }
    // jak przy funkcji: lepiej pasujący wariant po cichu zmieniłby znaczenie zapisanych wywołań
    let shadows = schema != catalog::DEFAULT_SCHEMA && !catalog::load_functions(&mut *w, catalog::DEFAULT_SCHEMA, &name.name.text)?.is_empty();
    let captures = old.is_none() && (!variants.is_empty() || shadows);
    let created = old.is_none();
    new.oid = old.as_ref().map_or(0, |o| o.oid);
    new.comment = old.and_then(|o| o.comment);
    catalog::save_function(w, &new)?;
    if created {
        privileges::created(w, &catalog::function_key(&new))?;
    }
    let mut initial = None;
    {
        let session = Session::new(&mut *w, &env.shared.objects, true, false);
        let b = Binder::plain(&[], env.now, Some(&session));
        if let Some(text) = &c.init {
            initial = Some(initial_state(&b, text, state).map_err(routine::without_position)?);
        }
    }
    if let Some(e) = initial {
        // dziedzina może mieć warunek; jak w PostgreSQL błąd wychodzi od razu
        expr::eval(&e, &[], Some(&env.cx(crate::btree::Source::Borrowed(w))))?;
    }
    if captures && let Some(d) = routine::first_dependent(w, env, &new)? {
        let msg = format!("cannot create function {}: {d} would start to use it", new.display_signature());
        return Err(sql_err_at("0A000", msg, name.pos()));
    }
    Ok(())
}

/// Typ argumentu jako tekst do zapisanego wyrażenia; typ użytkownika razem ze schematem, bo ścieżka sesji się zmieni.
fn type_text(w: &mut WriteView, env: Env, written: &TypeName, ty: DataType) -> Result<String> {
    let TypeName::Custom { name, array } = written else { return Ok(enum_type::display_type_name(ty)) };
    let found = env.shared.objects.resolve_type(&mut *w, env.private, env.search_path(), name)?;
    if found.is_none() && TypeName::geometric(name, *array).is_some() {
        return Ok(enum_type::display_type_name(ty));
    }
    let t = found.ok_or_else(|| sql_err_at("42704", format!("type \"{}\" does not exist", name.name.text), name.pos()))?;
    Ok(format!("{}.{}{}", quote_ident(t.schema()), quote_ident(t.name()), if *array { "[]" } else { "" }))
}
