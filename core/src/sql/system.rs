//! `information_schema`: tabele wirtualne, liczone z katalogu przy każdym zapytaniu.
//! Kolumny i wartości jak w PostgreSQL (tylko te, które mają u nas sens).

use std::cell::OnceCell;

use super::ast::{Action, ArgMode, CheckOption, Deferral, Identity, Language, ReturnType, TRIG_DELETE, TRIG_INSERT, TRIG_UPDATE, TriggerLevel, TriggerTiming, Volatility};
use super::catalog::{self, Column, Table, Types};
use super::expr::{Binder, Session};
use super::interval::IntervalFields;
use super::pg::columns::CATALOGS;
use super::privileges::{self, Kind, Object, lists};
use super::base_type;
use super::range::RangeKind;
use super::roles::Via;
use super::routine::Function;
use super::temp;
use super::types::{DataType, Value};
use crate::error::Result;
use crate::pager::PageRead;

/// Nazwa bazy: plik zawiera zawsze jedną.
pub const CATALOG: &str = "jadeite";

pub(super) fn text(s: impl Into<String>) -> Value {
    Value::Text(s.into())
}

pub(super) fn yes(b: bool) -> Value {
    text(if b { "YES" } else { "NO" })
}

fn int(n: Option<u32>) -> Value {
    n.map_or(Value::Null, |n| Value::Integer(n as i32))
}

/// Pełna nazwa obiektu: trzy kolumny (baza, schemat, nazwa).
pub(super) fn full(schema: &str, name: &str) -> [Value; 3] {
    [text(CATALOG), text(schema), text(name)]
}

struct Constraint<'a> {
    name: &'a str,
    kind: &'static str,
    columns: Vec<usize>,
    defer: Deferral,
    /// Tylko UNIQUE: czy NULL-e są od siebie różne.
    nulls_distinct: Option<bool>,
}

/// Ograniczenia tabeli oprócz NOT NULL.
fn constraints(t: &Table) -> Vec<Constraint<'_>> {
    let mut out = Vec::new();
    if !t.primary_key.is_empty() {
        out.push(Constraint { name: &t.pk_name, kind: "PRIMARY KEY", columns: t.primary_key.clone(), defer: Deferral::Never, nulls_distinct: None });
    }
    for ix in t.indexes.iter().filter(|ix| ix.constraint && (ix.exclude.is_empty() || ix.period)) {
        out.push(Constraint { name: &ix.name, kind: ix.constraint_kind(), columns: ix.key_columns(), defer: ix.defer, nulls_distinct: (!ix.primary).then_some(!ix.nulls_equal) });
    }
    for f in &t.foreign {
        out.push(Constraint { name: &f.name, kind: "FOREIGN KEY", columns: f.columns.clone(), defer: f.defer, nulls_distinct: None });
    }
    for c in &t.checks {
        let mut columns = Vec::new();
        c.expr.visit_columns(&mut |_, n| columns.extend(t.column(&n.text)));
        columns.sort_unstable();
        columns.dedup();
        out.push(Constraint { name: &c.name, kind: "CHECK", columns, defer: Deferral::Never, nulls_distinct: None });
    }
    out
}

fn rule(a: Action) -> Value {
    text(match a {
        Action::Nothing => "NO ACTION",
        Action::Restrict => "RESTRICT",
        Action::Cascade => "CASCADE",
        Action::SetNull => "SET NULL",
        Action::SetDefault => "SET DEFAULT",
    })
}

thread_local! {
    /// Trwa sprawdzanie, czy przez widoki da się zmieniać dane.
    static BINDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Zapytanie sterownika JDBC o metadane ([`catalog_scope`]).
    static CATALOG_SCOPE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Wykonuje `f` w „trybie katalogu”: `tables` i `columns` pokazują też widoki zmaterializowane (typ
/// `MATERIALIZED VIEW`). W PostgreSQL ich tam nie ma, a pgjdbc czyta je z `pg_class`; nasz sterownik czyta metadane
/// z `information_schema`, więc włącza ten tryb na czas zapytań `DatabaseMetaData`. Tabele systemowe są liczone przy
/// planowaniu, więc wystarczy objąć nim wywołanie `execute`/`query`.
pub fn catalog_scope<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            CATALOG_SCOPE.set(self.0);
        }
    }
    let _reset = Reset(CATALOG_SCOPE.replace(true));
    f()
}

/// Widoki `information_schema`, które zna [`columns`] (bez naszego `comments`).
pub const NAMES: &[&str] = &[
    "administrable_role_authorizations", "applicable_roles", "attributes", "check_constraints", "collations", "column_column_usage",
    "column_domain_usage", "column_privileges", "columns", "constraint_column_usage", "domain_constraints", "domains", "enabled_roles",
    "key_column_usage", "parameters", "referential_constraints", "role_column_grants", "role_routine_grants", "role_table_grants",
    "role_udt_grants", "role_usage_grants", "routine_privileges", "routines", "schemata", "sequences", "table_constraints",
    "table_privileges", "tables", "triggered_update_columns", "triggers", "udt_privileges", "usage_privileges", "user_defined_types",
    "view_column_usage", "view_table_usage", "views",
];

/// Nazwy kolumn; `#` z przodu = liczba całkowita, reszta to tekst.
fn spec(name: &str) -> Option<&'static str> {
    Some(match name {
        "schemata" => "catalog_name schema_name schema_owner",
        "tables" => "table_catalog table_schema table_name table_type is_insertable_into is_typed",
        "columns" => {
            "table_catalog table_schema table_name column_name #ordinal_position column_default is_nullable data_type \
             #character_maximum_length #character_octet_length #numeric_precision #numeric_precision_radix #numeric_scale \
             #datetime_precision interval_type #interval_precision collation_catalog collation_schema collation_name \
             domain_catalog domain_schema domain_name \
             udt_catalog udt_schema udt_name is_identity identity_generation identity_start \
             identity_increment identity_maximum identity_minimum identity_cycle is_generated generation_expression is_updatable"
        }
        "domains" => {
            "domain_catalog domain_schema domain_name data_type #character_maximum_length #character_octet_length \
             character_set_catalog character_set_schema character_set_name collation_catalog collation_schema \
             collation_name #numeric_precision #numeric_precision_radix #numeric_scale #datetime_precision \
             interval_type #interval_precision domain_default udt_catalog udt_schema udt_name \
             scope_catalog scope_schema scope_name #maximum_cardinality dtd_identifier"
        }
        "domain_constraints" => {
            "constraint_catalog constraint_schema constraint_name domain_catalog domain_schema domain_name \
             is_deferrable initially_deferred"
        }
        "column_column_usage" => "table_catalog table_schema table_name column_name dependent_column",
        "column_domain_usage" => {
            "domain_catalog domain_schema domain_name table_catalog table_schema table_name column_name"
        }
        // nasza, tylko dla sterownika JDBC (`REMARKS`)
        "comments" if CATALOG_SCOPE.get() => "object_kind object_schema object_name part_name comment",
        "enabled_roles" => "role_name",
        "applicable_roles" | "administrable_role_authorizations" => "grantee role_name is_grantable",
        "collations" => "collation_catalog collation_schema collation_name pad_attribute",
        "attributes" => {
            "udt_catalog udt_schema udt_name attribute_name #ordinal_position attribute_default is_nullable data_type \
             #character_maximum_length #character_octet_length character_set_catalog character_set_schema character_set_name \
             collation_catalog collation_schema collation_name #numeric_precision #numeric_precision_radix #numeric_scale \
             #datetime_precision interval_type #interval_precision attribute_udt_catalog attribute_udt_schema attribute_udt_name \
             scope_catalog scope_schema scope_name #maximum_cardinality dtd_identifier is_derived_reference_attribute"
        }
        "user_defined_types" => {
            "user_defined_type_catalog user_defined_type_schema user_defined_type_name user_defined_type_category \
             is_instantiable is_final ordering_form ordering_category ordering_routine_catalog ordering_routine_schema \
             ordering_routine_name reference_type data_type #character_maximum_length #character_octet_length \
             character_set_catalog character_set_schema character_set_name collation_catalog collation_schema \
             collation_name #numeric_precision #numeric_precision_radix #numeric_scale #datetime_precision \
             interval_type #interval_precision source_dtd_identifier ref_dtd_identifier"
        }
        "table_constraints" => {
            "constraint_catalog constraint_schema constraint_name table_catalog table_schema table_name constraint_type \
             is_deferrable initially_deferred enforced nulls_distinct"
        }
        "key_column_usage" => {
            "constraint_catalog constraint_schema constraint_name table_catalog table_schema table_name column_name \
             #ordinal_position #position_in_unique_constraint"
        }
        "constraint_column_usage" => {
            "table_catalog table_schema table_name column_name constraint_catalog constraint_schema constraint_name"
        }
        // nazwa klucza obcego może się powtórzyć w innej tabeli, a standard nie podaje tu tabeli; sterownik JDBC jej potrzebuje
        "referential_constraints" if CATALOG_SCOPE.get() => {
            "constraint_catalog constraint_schema constraint_name unique_constraint_catalog unique_constraint_schema \
             unique_constraint_name match_option update_rule delete_rule table_name"
        }
        "referential_constraints" => {
            "constraint_catalog constraint_schema constraint_name unique_constraint_catalog unique_constraint_schema \
             unique_constraint_name match_option update_rule delete_rule"
        }
        "check_constraints" => "constraint_catalog constraint_schema constraint_name check_clause",
        "sequences" => {
            "sequence_catalog sequence_schema sequence_name data_type #numeric_precision #numeric_precision_radix \
             #numeric_scale start_value minimum_value maximum_value increment cycle_option"
        }
        "views" => {
            "table_catalog table_schema table_name view_definition check_option is_updatable is_insertable_into \
             is_trigger_updatable is_trigger_deletable is_trigger_insertable_into"
        }
        "view_table_usage" => "view_catalog view_schema view_name table_catalog table_schema table_name",
        "view_column_usage" => "view_catalog view_schema view_name table_catalog table_schema table_name column_name",
        "routines" => {
            "specific_catalog specific_schema specific_name routine_catalog routine_schema routine_name routine_type data_type \
             type_udt_catalog type_udt_schema type_udt_name routine_body routine_definition external_language is_deterministic \
             sql_data_access is_null_call schema_level_routine security_type module_catalog module_schema module_name udt_catalog udt_schema udt_name \
             #character_maximum_length #character_octet_length #numeric_precision #numeric_precision_radix #numeric_scale \
             #datetime_precision interval_type #interval_precision"
        }
        "parameters" => {
            "specific_catalog specific_schema specific_name #ordinal_position parameter_mode is_result as_locator parameter_name \
             data_type udt_catalog udt_schema udt_name parameter_default \
             #character_maximum_length #character_octet_length #numeric_precision #numeric_precision_radix #numeric_scale \
             #datetime_precision interval_type #interval_precision"
        }
        "triggers" => {
            "trigger_catalog trigger_schema trigger_name event_manipulation event_object_catalog event_object_schema \
             event_object_table #action_order action_condition action_statement action_orientation action_timing \
             action_reference_old_table action_reference_new_table action_reference_old_row action_reference_new_row created"
        }
        "triggered_update_columns" => {
            "trigger_catalog trigger_schema trigger_name event_object_catalog event_object_schema event_object_table event_object_column"
        }
        _ => lists::columns(name)?,
    })
}

/// Kolumny widoku; `None` = nie ma takiego.
pub fn columns(name: &str) -> Option<Vec<Column>> {
    let column = |c: &str| Column::plain(c.trim_start_matches('#').into(), if c.starts_with('#') { DataType::Integer } else { DataType::Text });
    Some(spec(name)?.split_whitespace().map(column).collect())
}

/// Opis i wiersze tabeli systemowej; `None` = nie ma takiej.
pub fn view(p: &mut dyn PageRead, name: &str, search_path: &[String]) -> Result<Option<(Table, Vec<Vec<Value>>)>> {
    let Some(columns) = columns(name) else { return Ok(None) };
    let view = Table::in_schema(0, 0, "information_schema".into(), name.into(), columns, vec![], String::new(), vec![], vec![]);

    if name == "comments" {
        return Ok(Some((view, super::comment::rows(p, search_path)?)));
    }
    let catalog_scope = CATALOG_SCOPE.get();
    let types = catalog::load_all_types(p)?;
    let Types { enums, domains, composites, ranges, bases, .. } = &types;
    let mut tables = catalog::load_all(p)?;
    let mut views = catalog::load_all_views(p)?;
    // obiekty tymczasowe widzi tylko ich sesja
    let visible = |schema: &str| temp::visible(schema, search_path);
    tables.retain(|t| visible(&t.schema));
    views.retain(|v| visible(&v.schema));
    // jak w PostgreSQL widoki zmaterializowane nie są tabelami ani widokami `information_schema` (także jako zależności)
    let materialized: Vec<(String, String)> = views.iter().filter(|v| v.materialized).map(|v| (v.schema.clone(), v.name.clone())).collect();
    views.retain(|v| !v.materialized);
    for v in &mut views {
        v.deps.retain(|d| !materialized.iter().any(|(s, n)| s == &d.schema && n == &d.relation));
    }
    let matviews: Vec<Table> = match catalog_scope && matches!(name, "tables" | "columns") {
        true => tables.iter().filter(|t| t.materialized.is_some()).cloned().collect(),
        false => Vec::new(),
    };
    tables.retain(|t| t.materialized.is_none());
    // czy przez widok da się zmieniać dane i które kolumny (jak `pg_relation_is_updatable` w PostgreSQL)
    let updatable: Vec<Option<Vec<bool>>> = match name {
        // wiązanie widoku może sięgnąć do `information_schema` (podzapytanie w WHERE) – bez tej blokady rekurencja bez końca
        "tables" | "columns" | "views" if !views.is_empty() && !BINDING.get() => {
            BINDING.set(true);
            let _guard = privileges::trusted();
            let objects = catalog::Objects::default();
            let session = Session::new(&mut *p, &objects, true, false).with_search_path(search_path).with_plain_operators();
            let now = OnceCell::new();
            let b = Binder::plain(&[], &now, Some(&session));
            let out = views.iter().map(|v| super::view::updatability(&b, v)).collect::<Result<_>>();
            BINDING.set(false);
            out?
        }
        _ => Vec::new(),
    };
    // jak w PostgreSQL standard nie odróżnia widoku tymczasowego od tabeli; sterownik JDBC (`CATALOG_SCOPE`) tak
    let kind = |schema: &str, what: &'static str| match temp::is_temp_schema(schema) {
        false => what,
        true if !catalog_scope => "LOCAL TEMPORARY",
        true if what == "VIEW" => "TEMPORARY VIEW",
        true => "TEMPORARY TABLE",
    };
    let columns_of = |i: usize| updatable.get(i).and_then(Option::as_ref);
    let find = |schema: &str, name: &str| tables.iter().find(|t| t.schema == schema && t.name == name);
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let seen = lists::Seen::load(p)?;
    match name {
        _ if lists::columns(name).is_some() => rows = seen.privileges(p, name, &tables, &views, search_path)?,
        "schemata" => {
            rows.push(vec![text(CATALOG), text("information_schema"), text(seen.roles.name_of(super::roles::ADMIN)?)]);
            for s in catalog::load_schemas(p)?.into_iter().filter(|s| visible(s) && (catalog_scope || seen.schema(s))) {
                let owner = seen.owner(&Object::schema(&s))?;
                rows.push(vec![text(CATALOG), text(s), owner]);
            }
        }
        "enabled_roles" => {
            let roles = &seen.roles;
            let me = super::roles::acting().current;
            rows.extend(roles.list.iter().filter(|r| roles.can(me, r.id, Via::Usage)).map(|r| vec![text(&r.name)]));
        }
        "applicable_roles" | "administrable_role_authorizations" => {
            let roles = &seen.roles;
            let me = super::roles::acting().current;
            for g in roles.memberships.iter().filter(|g| roles.can(me, g.member, Via::Usage) && (g.admin || name == "applicable_roles")) {
                let row = vec![text(roles.name_of(g.member)?), text(roles.name_of(g.role)?), yes(g.admin)];
                // tę samą rolę mogło nadać kilka osób
                if !rows.contains(&row) {
                    rows.push(row);
                }
            }
        }
        "collations" => {
            for name in ["default", "C", "POSIX", "C.UTF-8", "ucs_basic", "unicode", "und-x-icu", "en-x-icu", "pl-x-icu", "de-x-icu", "fr-x-icu", "es-x-icu", "sv-x-icu"] {
                rows.push(vec![text(CATALOG), text("pg_catalog"), text(name), text("NO PAD")]);
            }
            for c in catalog::load_all_collations(p)? {
                rows.push(vec![text(CATALOG), text(&c.schema), text(&c.name), text("NO PAD")]);
            }
        }
        "attributes" => {
            for c in composites {
                for (i, a) in c.attributes.iter().enumerate() {
                    let (length, octets, precision, radix, scale, time, interval_type) = type_facets(a.ty);
                    let (data_type, udt_schema, udt_name) = type_names(a.ty, &types);
                    let mut row = full(&c.schema, &c.name).to_vec();
                    row.extend([text(&a.name), int(Some(i as u32 + 1)), Value::Null, text("YES"), text(data_type)]);
                    row.extend([length, octets].map(int));
                    row.extend([Value::Null, Value::Null, Value::Null]);
                    match (&a.collation_schema, &a.collation_name) {
                        (Some(cs), Some(name)) => row.extend([text(CATALOG), text(cs), text(name)]),
                        _ => row.extend([Value::Null, Value::Null, Value::Null]),
                    }
                    row.extend([precision, radix, scale, time].map(int));
                    row.extend([interval_type, Value::Null, text(CATALOG), text(udt_schema), text(udt_name)]);
                    row.extend([Value::Null, Value::Null, Value::Null, Value::Null, text((i + 1).to_string()), text("NO")]);
                    rows.push(row);
                }
            }
        }
        "user_defined_types" => {
            for c in composites {
                let mut row = Vec::with_capacity(29);
                row.extend([text(CATALOG), text(&c.schema), text(&c.name), text("STRUCTURED"), text("YES")]);
                row.extend(std::iter::repeat_n(Value::Null, 24));
                rows.push(row);
            }
            // W PostgreSQL 19 `information_schema.user_defined_types` nie pokazuje typów ENUM ani zakresów;
            // udostępniamy je tylko w zakresie katalogowym (`CATALOG_SCOPE`) dla JDBC/Flyway.
            if catalog_scope {
                for (r, multi) in ranges.iter().flat_map(|r| [(r, false), (r, true)]) {
                    let mut row = Vec::with_capacity(29);
                    let category = if multi { "MULTIRANGE" } else { "RANGE" };
                    row.extend([text(CATALOG), text(r.schema_of(multi)), text(r.name_of(multi)), text(category), text("NO"), text("YES")]);
                    row.extend(std::iter::repeat_n(Value::Null, 23));
                    rows.push(row);
                }
                for b in bases {
                    let mut row = Vec::with_capacity(29);
                    row.extend([text(CATALOG), text(&b.schema), text(b.kind.name()), text("BASE"), text("NO"), text("YES")]);
                    row.extend(std::iter::repeat_n(Value::Null, 23));
                    rows.push(row);
                }
                for e in enums {
                    let mut row = Vec::with_capacity(29);
                    row.extend([text(CATALOG), text(&e.schema), text(&e.name), text("ENUM"), text("NO"), text("YES")]);
                    row.extend(std::iter::repeat_n(Value::Null, 23));
                    rows.push(row);
                }
            }
        }
        "sequences" => {
            // jak w PostgreSQL: sekwencje kolumn IDENTITY są ukryte, SERIAL – widoczne
            let hidden = |schema: &str, n: &str| {
                tables
                    .iter()
                    .filter(|t| t.schema == schema)
                    .flat_map(|t| &t.columns)
                    .any(|c| c.identity.is_some() && c.sequence.as_deref() == Some(n))
            };
            for s in catalog::load_sequences(p)?.iter().filter(|s| visible(&s.schema) && !hidden(&s.schema, &s.name)) {
                let o = &s.options;
                let mut row = full(&s.schema, &s.name).to_vec();
                row.extend([text("bigint"), int(Some(64)), int(Some(2)), int(Some(0))]);
                row.extend([o.start, o.min, o.max, o.increment].map(|n| text(n.to_string())));
                row.push(yes(o.cycle));
                rows.push(row);
            }
        }
        "columns" => {
            for t in &tables {
                for (i, c) in t.columns.iter().enumerate() {
                    let sequence = match &c.sequence {
                        Some(s) if c.identity.is_some() => catalog::load_sequence(&mut *p, &t.schema, s)?,
                        _ => None,
                    };
                    rows.push(column_row(&t.schema, &t.name, i, c, sequence.map(|s| s.options), true, &types));
                }
            }
            for t in &matviews {
                rows.extend(t.columns.iter().enumerate().map(|(i, c)| column_row(&t.schema, &t.name, i, c, None, false, &types)));
            }
            for (n, v) in views.iter().enumerate() {
                for (i, c) in v.columns.iter().enumerate() {
                    let c = Column { default: v.defaults[i].clone(), ..Column::plain(c.name.clone(), c.data_type) };
                    rows.push(column_row(&v.schema, &v.name, i, &c, None, columns_of(n).is_some_and(|u| u[i]), &types));
                }
            }
        }
        "domains" => {
            for d in domains {
                let bt = d.base_type;
                let (mut data_type, udt_schema, udt_name) = type_names(bt, &types);
                if bt.element().is_some() {
                    data_type = if udt_schema == "pg_catalog" { bt.base_name().into() } else { "USER-DEFINED".into() };
                }
                let (length, octets, precision, radix, scale, time, interval_type) = type_facets(bt);
                let mut row = full(&d.schema, &d.name).to_vec();
                row.push(text(data_type));
                row.extend([length, octets].map(int));
                row.extend([Value::Null, Value::Null, Value::Null]);
                match &d.collation_name {
                    Some(name) => {
                        let cs = d.collation_schema.as_deref().unwrap_or_else(|| {
                            if super::collation::is_builtin(name) { "pg_catalog" } else { "public" }
                        });
                        row.extend([text(CATALOG), text(cs), text(name)]);
                    }
                    None => row.extend([Value::Null, Value::Null, Value::Null]),
                }
                row.extend([precision, radix, scale, time].map(int));
                row.extend([interval_type, Value::Null]);
                row.push(d.default.as_deref().map_or(Value::Null, text));
                row.extend([text(CATALOG), text(udt_schema), text(udt_name)]);
                row.extend([Value::Null, Value::Null, Value::Null, Value::Null, text("1")]);
                rows.push(row);
            }
        }
        "domain_constraints" => {
            for d in domains {
                for chk in &d.checks {
                    rows.push([&full(&d.schema, &chk.name)[..], &full(&d.schema, &d.name), &[yes(false), yes(false)]].concat());
                }
            }
        }
        "column_column_usage" => {
            for t in &tables {
                for (i, c) in t.columns.iter().enumerate() {
                    for g in t.generated_from(i) {
                        rows.push([&full(&t.schema, &t.name)[..], &[text(&c.name), text(&t.columns[g].name)]].concat());
                    }
                }
            }
        }
        "column_domain_usage" => {
            for t in &tables {
                for c in &t.columns {
                    if let DataType::Domain(id) = c.ty && let Some(d) = domains.iter().find(|d| d.id == id) {
                        rows.push([&full(&d.schema, &d.name)[..], &full(&t.schema, &t.name), &[text(&c.name)]].concat());
                    }
                }
            }
            for v in &views {
                for c in &v.columns {
                    if let DataType::Domain(id) = c.data_type && let Some(d) = domains.iter().find(|d| d.id == id) {
                        rows.push([&full(&d.schema, &d.name)[..], &full(&v.schema, &v.name), &[text(&c.name)]].concat());
                    }
                }
            }
        }
        "routines" => {
            for f in catalog::load_all_functions(p)? {
                let (routine_type, data_type, udt_schema, udt_name) = match f.return_type {
                    ReturnType::Void => ("FUNCTION", text("void"), text("pg_catalog"), text("void")),
                    ReturnType::Trigger => ("FUNCTION", text("trigger"), text("pg_catalog"), text("trigger")),
                    ReturnType::Procedure => ("PROCEDURE", Value::Null, Value::Null, Value::Null),
                    ReturnType::Record => match &f.row_of {
                        Some((ts, t)) => ("FUNCTION", text("USER-DEFINED"), text(ts), text(t)),
                        None => ("FUNCTION", text("record"), text("pg_catalog"), text("record")),
                    },
                    ReturnType::Value(ty) => {
                        let (dt, us, un) = type_names(ty, &types);
                        ("FUNCTION", text(dt), text(us), text(un))
                    }
                };
                // jak w PostgreSQL: agregat jest na liście, ale bez rodzaju
                let routine_type = if f.is_aggregate() { Value::Null } else { text(routine_type) };
                let is_proc = f.is_procedure();
                let udt_catalog = if is_proc { Value::Null } else { text(CATALOG) };
                let is_null_call = if is_proc { Value::Null } else { yes(f.strict) };
                let language = match f.language {
                    Language::Sql => "SQL",
                    Language::PlPgSql => "PLPGSQL",
                    Language::Internal => "INTERNAL",
                    Language::Native => "C",
                };
                rows.push([&full(&f.schema, &specific_name(&f))[..], &full(&f.schema, f.name()), &[routine_type, data_type], &[udt_catalog, udt_schema, udt_name], &[
                    text(if f.language == Language::Sql { "SQL" } else { "EXTERNAL" }),
                    text(f.source()),
                    text(language),
                    yes(f.volatility == Volatility::Immutable || f.is_aggregate()),
                    text("MODIFIES"),
                    is_null_call,
                    yes(true),
                    text(if f.definer { "DEFINER" } else { "INVOKER" }),
                ]].concat());
            }
        }
        // wyzwalaczy TRUNCATE standard nie zna, więc PostgreSQL ich tu nie pokazuje
        "triggers" => {
            for (schema, relation, list) in tables
                .iter()
                .map(|t| (&t.schema, &t.name, &t.triggers))
                .chain(views.iter().map(|v| (&v.schema, &v.name, &v.triggers)))
            {
                let mut orders = [[0u32; 3]; 3];
                for tr in list {
                    let ti = match tr.timing {
                        TriggerTiming::Before => 0,
                        TriggerTiming::After => 1,
                        TriggerTiming::InsteadOf => 2,
                    };
                    let level = match tr.level {
                        TriggerLevel::Row => "ROW",
                        TriggerLevel::Statement => "STATEMENT",
                    };
                    let args: Vec<String> = tr.args.iter().map(|a| format!("'{}'", a.replace('\'', "''"))).collect();
                    let schema_of = if tr.function_schema == "pg_catalog" { String::new() } else { format!("{}.", tr.function_schema) };
                    let stmt = format!("EXECUTE FUNCTION {schema_of}{}({})", tr.function, args.join(", "));
                    let cond = tr.when.as_ref().map_or(Value::Null, |(_, s)| text(s));
                    let transition = |n: &Option<String>| n.as_ref().map_or(Value::Null, text);
                    for (idx, (bit, event)) in [(TRIG_INSERT, "INSERT"), (TRIG_DELETE, "DELETE"), (TRIG_UPDATE, "UPDATE")].into_iter().enumerate() {
                        if tr.events & bit != 0 {
                            orders[ti][idx] += 1;
                            rows.push(vec![
                                text(CATALOG),
                                text(schema),
                                text(&tr.name),
                                text(event),
                                text(CATALOG),
                                text(schema),
                                text(relation),
                                int(Some(orders[ti][idx])),
                                cond.clone(),
                                text(&stmt),
                                text(level),
                                text(super::trigger::timing_name(tr.timing)),
                                transition(&tr.old_table),
                                transition(&tr.new_table),
                                Value::Null,
                                Value::Null,
                                Value::Null,
                            ]);
                        }
                    }
                }
            }
        }
        "triggered_update_columns" => {
            for t in &tables {
                for tr in &t.triggers {
                    for &c in &tr.columns {
                        rows.push([&full(&t.schema, &tr.name)[..], &full(&t.schema, &t.name), &[text(&t.columns[c].name)]].concat());
                    }
                }
            }
            for v in &views {
                for tr in &v.triggers {
                    for &c in &tr.columns {
                        rows.push([&full(&v.schema, &tr.name)[..], &full(&v.schema, &v.name), &[text(&v.columns[c].name)]].concat());
                    }
                }
            }
        }
        "parameters" => {
            for f in catalog::load_all_functions(p)? {
                for (i, p) in f.params.iter().enumerate() {
                    let (data_type, udt_schema, udt_name) = type_names(p.ty, &types);
                    let name = if p.name.is_empty() { Value::Null } else { text(&p.name) };
                    let mode = match p.mode {
                        ArgMode::In | ArgMode::Variadic => "IN",
                        ArgMode::InOut => "INOUT",
                        ArgMode::Out | ArgMode::Table => "OUT",
                    };
                    rows.push([&full(&f.schema, &specific_name(&f))[..], &[int(Some(i as u32 + 1)), text(mode), yes(false), yes(false), name], &[
                        text(data_type),
                        text(CATALOG),
                        text(udt_schema),
                        text(udt_name),
                        p.default.as_ref().map_or(Value::Null, |d| text(&d.1)),
                    ]].concat());
                }
            }
        }
        "views" => {
            for (n, v) in views.iter().enumerate() {
                let check = match v.options.check {
                    None => "NONE",
                    Some(CheckOption::Local) => "LOCAL",
                    Some(CheckOption::Cascaded) => "CASCADED",
                };
                let can = columns_of(n).is_some();
                let instead = |event: u8| yes(v.triggers.iter().any(|tr| tr.timing == TriggerTiming::InsteadOf && tr.events & event != 0));
                let rest = [text(&v.text), text(check), yes(can), yes(can), instead(TRIG_UPDATE), instead(TRIG_DELETE), instead(TRIG_INSERT)];
                rows.push([&full(&v.schema, &v.name)[..], &rest].concat());
            }
        }
        "view_table_usage" | "view_column_usage" => {
            for v in &views {
                for d in &v.deps {
                    let head = [&full(&v.schema, &v.name)[..], &full(&d.schema, &d.relation)].concat();
                    match name {
                        "view_table_usage" => rows.push(head),
                        _ => rows.extend(d.columns.iter().map(|c| [&head[..], &[text(c)]].concat())),
                    }
                }
            }
        }
        _ => {
            if name == "tables" {
                for (n, v) in views.iter().enumerate() {
                    rows.push([&full(&v.schema, &v.name)[..], &[text(kind(&v.schema, "VIEW")), yes(columns_of(n).is_some()), yes(false)]].concat());
                }
            }
            for t in &matviews {
                rows.push([&full(&t.schema, &t.name)[..], &[text("MATERIALIZED VIEW"), yes(false), yes(false)]].concat());
            }
            for t in &tables {
                if name == "tables" {
                    rows.push([&full(&t.schema, &t.name)[..], &[text(kind(&t.schema, if catalog_scope && t.is_partitioned() { "PARTITIONED TABLE" } else { "BASE TABLE" })), yes(true), yes(false)]].concat());
                    continue;
                }
                for c in constraints(t) {
                    let (id, owner) = (full(&t.schema, c.name), full(&t.schema, &t.name));
                    let foreign = t.foreign.iter().find(|f| c.kind == "FOREIGN KEY" && f.name == c.name);
                    // tabela docelowa, jej unikalny klucz i jego kolumny
                    let target = match foreign.and_then(|f| Some((f, find(&f.schema, &f.table)?))) {
                        Some((f, p)) => {
                            let cols = p.positions(&f.target)?;
                            let key = match f.period {
                                true => p.period_key(&cols).map(|ix| (&ix.name, ix.key_columns())),
                                false => p.unique_key(&cols).map(|(_, ix, key)| (ix.map_or(&p.pk_name, |ix| &ix.name), key.to_vec())),
                            };
                            key.map(|(name, key)| (p, name, key, cols.clone()))
                        }
                        None => None,
                    };
                    match name {
                        "table_constraints" => {
                            let rest = [text(c.kind), yes(c.defer != Deferral::Never), yes(c.defer == Deferral::Deferred), yes(true), c.nulls_distinct.map_or(Value::Null, yes)];
                            rows.push([&id[..], &owner, &rest].concat());
                        }
                        "key_column_usage" if c.kind != "CHECK" => {
                            for (i, &col) in c.columns.iter().enumerate() {
                                let position = target.as_ref().and_then(|(_, _, key, cols)| key.iter().position(|k| *k == cols[i]));
                                let rest = [text(&t.columns[col].name), int(Some(i as u32 + 1)), int(position.map(|p| p as u32 + 1))];
                                rows.push([&id[..], &owner, &rest].concat());
                            }
                        }
                        "constraint_column_usage" => {
                            let (owner, columns) = match &target {
                                Some((p, _, _, cols)) => (*p, cols),
                                None => (t, &c.columns),
                            };
                            for &col in columns {
                                rows.push([&full(&owner.schema, &owner.name)[..], &[text(&owner.columns[col].name)], &id].concat());
                            }
                        }
                        "referential_constraints" => {
                            if let (Some(f), Some((p, key, ..))) = (foreign, &target) {
                                let rest = [text("NONE"), rule(f.on_update), rule(f.on_delete)];
                                let table = [text(&t.name)];
                                let table = if catalog_scope { &table[..] } else { &[] };
                                rows.push([&id[..], &full(&p.schema, key), &rest, table].concat());
                            }
                        }
                        "check_constraints" if c.kind == "CHECK" && (catalog_scope || seen.owns(&Object::table(t))) => {
                            let clause = t.checks.iter().find(|x| x.name == c.name).map_or("", |x| &x.text);
                            rows.push([&id[..], &[text(format!("({clause})"))]].concat());
                        }
                        _ => {}
                    }
                }
            }
            // za ograniczeniami tabel: na tej kolejności polega generator jOOQ (`JadeiteDatabase.loadCheckConstraints`)
            if name == "check_constraints" {
                let owned = |d: &&super::domain::DomainDef| catalog_scope || seen.owns(&Object::type_at(Kind::Domain, &d.schema, &d.name));
                for d in domains.iter().filter(owned) {
                    for chk in &d.checks {
                        rows.push([&full(&d.schema, &chk.name)[..], &[text(format!("({})", chk.expr))]].concat());
                    }
                }
            }
        }
    }
    // PostgreSQL nie podaje długości ani precyzji parametrów i wyników: te kolumny ma zawsze puste
    if matches!(name, "routines" | "parameters") {
        rows.iter_mut().for_each(|r| r.resize(view.columns.len(), Value::Null));
    }
    // sterownik JDBC pokazuje w metadanych wszystko, tak jak pgjdbc, które czyta `pg_class`
    if !catalog_scope {
        seen.filter(p, name, &views, domains, &mut rows)?;
        // jak w PostgreSQL `tables` i `columns` pokazują każdemu także tabele systemowe; po nich np. generator jOOQ poznaje, co baza potrafi
        match name {
            "tables" => rows.extend(system_relations().map(|(schema, name, kind)| [&full(schema, name)[..], &[text(kind), yes(kind == "BASE TABLE"), yes(false)]].concat())),
            "columns" => system_columns(&types, &mut rows),
            _ => {}
        }
    }
    Ok(Some((view, rows)))
}

/// `specific_name` funkcji: nazwa z numerem (jak `nameconcatoid` w PostgreSQL), a w metadanych JDBC czytelna nazwa z typami argumentów.
pub(super) fn specific_name(f: &Function) -> String {
    if CATALOG_SCOPE.get() { f.signature() } else { name_with_oid(f.name(), f.oid) }
}

/// Nazwa skrócona tak, żeby z numerem zmieściła się w 63 bajtach.
pub fn name_with_oid(name: &str, oid: u32) -> String {
    let suffix = format!("_{oid}");
    let end = (0..=name.len().min(63 - suffix.len())).rev().find(|i| name.is_char_boundary(*i)).unwrap_or(0);
    format!("{}{suffix}", &name[..end])
}

/// Tabele i widoki systemowe: schemat, nazwa i rodzaj.
fn system_relations() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    let kind = |view| if view { "VIEW" } else { "BASE TABLE" };
    let catalogs = CATALOGS.iter().map(move |c| ("pg_catalog", c.name, kind(c.view)));
    catalogs.chain(NAMES.iter().map(|n| ("information_schema", *n, "VIEW")))
}

/// Kolumny tabel systemowych.
fn system_columns(types: &Types, rows: &mut Vec<Vec<Value>>) {
    for c in CATALOGS {
        for (i, (column, spec)) in super::pg::columns::columns(c).iter().zip(c.specs()).enumerate() {
            let mut row = column_row("pg_catalog", c.name, i, column, None, !c.view, types);
            // typy, których nie mamy, są u nas tekstem albo liczbą, ale tu mają swoją nazwę
            if column.ty.is_array() {
                row[24] = text(spec.ty.strip_suffix("[]").map_or(spec.ty.to_string(), |e| format!("_{e}")));
            } else if column.ty.udt_name() != spec.ty {
                row[7] = text(if spec.ty == "char" { "\"char\"" } else { spec.ty });
                row[8..14].fill(Value::Null);
                row[24] = text(spec.ty);
            }
            rows.push(row);
        }
    }
    for name in NAMES {
        for (i, column) in columns(name).unwrap_or_default().iter().enumerate() {
            rows.push(column_row("information_schema", name, i, column, None, false, types));
        }
    }
}

/// `data_type`, `udt_schema` i `udt_name`. Typy pgvector są w PostgreSQL typami rozszerzenia (w schemacie `public`).
/// Same domeny są `USER-DEFINED`; widoki `domains`/`columns` rozpakowują je o jeden poziom (`d.base_type`).
fn type_names(ty: DataType, types: &Types) -> (String, String, String) {
    let Types { enums, domains, composites, ranges, bases, .. } = types;
    if let DataType::Composite(id) = ty.element().unwrap_or(ty)
        && let Some(c) = composites.iter().find(|c| c.id == id)
    {
        return match ty.element() {
            Some(_) => ("ARRAY".into(), c.schema.clone(), format!("_{}", c.name)),
            None => ("USER-DEFINED".into(), c.schema.clone(), c.name.clone()),
        };
    }
    if let Some((RangeKind::User(id), multi)) = ty.element().unwrap_or(ty).range_kind()
        && let Some(r) = ranges.iter().find(|r| r.id == id)
    {
        let (schema, name) = (r.schema_of(multi).to_string(), r.name_of(multi));
        return if ty.is_array() { ("ARRAY".into(), schema, format!("_{name}")) } else { ("USER-DEFINED".into(), schema, name.into()) };
    }
    if let Some(b) = base_type::kind_of(ty).and_then(|k| bases.iter().find(|b| b.kind == k)) {
        let kind = if ty.is_array() { "ARRAY" } else { "USER-DEFINED" };
        return (kind.into(), b.schema.clone(), ty.udt_name().into());
    }
    if let DataType::Domain(id) = ty
        && let Some(d) = domains.iter().find(|d| d.id == id)
    {
        return ("USER-DEFINED".into(), d.schema.clone(), d.name.clone());
    }
    if let Some(DataType::Domain(id)) = ty.element()
        && let Some(d) = domains.iter().find(|d| d.id == id)
    {
        return ("ARRAY".into(), d.schema.clone(), format!("_{}", d.name));
    }
    if let DataType::Enum(id) = ty
        && let Some(e) = enums.iter().find(|e| e.id == id)
    {
        return ("USER-DEFINED".into(), e.schema.clone(), e.name.clone());
    }
    if let Some(DataType::Enum(id)) = ty.element()
        && let Some(e) = enums.iter().find(|e| e.id == id)
    {
        return ("ARRAY".into(), e.schema.clone(), format!("_{}", e.name));
    }
    match (ty.element(), ty.is_vector()) {
        (Some(e), _) => ("ARRAY".into(), if e.is_vector() { "public" } else { "pg_catalog" }.into(), ty.udt_name().to_string()),
        (None, true) => ("USER-DEFINED".into(), "public".into(), ty.udt_name().to_string()),
        (None, false) => (ty.base_name().into(), "pg_catalog".into(), ty.udt_name().to_string()),
    }
}

#[allow(clippy::type_complexity)]
fn type_facets(ty: DataType) -> (Option<u32>, Option<u32>, Option<u32>, Option<u32>, Option<u32>, Option<u32>, Value) {
    let (length, octets) = match ty {
        DataType::Varchar(Some(n)) | DataType::Char(Some(n)) => (Some(n), Some(n.saturating_mul(4))),
        DataType::Text | DataType::Varchar(None) | DataType::Char(None) => (None, Some(1 << 30)),
        // jak w PostgreSQL: długość ciągu bitów w `character_maximum_length`, bez długości w bajtach
        DataType::Bit(n) | DataType::VarBit(n) => (n, None),
        _ => (None, None),
    };
    let (precision, radix, scale) = match ty {
        DataType::SmallInt => (Some(16), Some(2), Some(0)),
        DataType::Integer => (Some(32), Some(2), Some(0)),
        DataType::BigInt => (Some(64), Some(2), Some(0)),
        DataType::Double => (Some(53), Some(2), None),
        DataType::Real => (Some(24), Some(2), None),
        DataType::Numeric(Some((p, s))) => (Some(p.into()), Some(10), Some(s.into())),
        DataType::Numeric(None) => (None, Some(10), None),
        _ => (None, None, None),
    };
    let time = match ty {
        DataType::Date => Some(0),
        DataType::Time(p) | DataType::TimeTz(p) | DataType::Timestamp(p) | DataType::Timestamptz(p) => Some(p.into()),
        DataType::Interval(_, p) => Some(p.unwrap_or(6).into()),
        _ => None,
    };
    // jak w PostgreSQL: pola dużymi literami, `interval_precision` zawsze NULL
    let interval_type = match ty {
        DataType::Interval(f, _) if f != IntervalFields::All => text(f.to_string().to_uppercase()),
        _ => Value::Null,
    };
    (length, octets, precision, radix, scale, time, interval_type)
}

/// `updatable` = kolumna tabeli (widoki jeszcze nie przyjmują zmian).
#[allow(clippy::too_many_arguments)]
fn column_row(schema: &str, relation: &str, i: usize, c: &Column, identity: Option<super::ast::SequenceOptions>, updatable: bool, types: &Types) -> Vec<Value> {
    let default = match (&c.default, &c.sequence) {
        // jak w PostgreSQL `DEFAULT NULL` to brak wartości domyślnej
        (Some((super::ast::Expr::Null, _)), _) => Value::Null,
        (Some((_, sql)), _) if !c.generated => text(sql),
        (None, Some(s)) if c.identity.is_none() => {
            text(format!("nextval('{}'::regclass)", super::catalog::display_object(schema, s)))
        }
        _ => Value::Null,
    };
    let domains = &types.domains;
    let base_ty = match c.ty {
        DataType::Domain(id) => domains.iter().find(|d| d.id == id).map_or(c.ty, |d| d.base_type),
        t => t,
    };
    let (length, octets, precision, radix, scale, time, interval_type) = type_facets(base_ty);
    let mut row = full(schema, relation).to_vec();
    let (data_type, udt_schema, udt_name) = type_names(base_ty, types);
    row.extend([text(&c.name), int(Some(i as u32 + 1)), default, yes(!c.not_null), text(data_type)]);
    row.extend([length, octets, precision, radix, scale, time].map(int));
    row.extend([interval_type, Value::Null]);
    match &c.collation_name {
        Some(name) => {
            let cs = c.collation_schema.as_deref().unwrap_or_else(|| {
                if super::collation::is_builtin(name) { "pg_catalog" } else { "public" }
            });
            row.extend([text(CATALOG), text(cs), text(name)]);
        }
        None => row.extend([Value::Null, Value::Null, Value::Null]),
    }
    match c.ty {
        DataType::Domain(id) => match domains.iter().find(|d| d.id == id) {
            Some(d) => row.extend([text(CATALOG), text(&d.schema), text(&d.name)]),
            None => row.extend([Value::Null, Value::Null, Value::Null]),
        },
        _ => row.extend([Value::Null, Value::Null, Value::Null]),
    }
    row.extend([text(CATALOG), text(udt_schema), text(udt_name), yes(c.identity.is_some())]);
    row.push(match c.identity {
        None => Value::Null,
        Some(Identity::Always) => text("ALWAYS"),
        Some(Identity::ByDefault) => text("BY DEFAULT"),
    });
    let option = |get: fn(&super::ast::SequenceOptions) -> i64| identity.as_ref().map_or(Value::Null, |o| text(get(o).to_string()));
    row.extend([option(|o| o.start), option(|o| o.increment), option(|o| o.max), option(|o| o.min)]);
    row.extend([yes(identity.is_some_and(|o| o.cycle)), if c.generated { text("ALWAYS") } else { text("NEVER") }]);
    row.push(c.default.as_ref().filter(|_| c.generated).map_or(Value::Null, |(_, sql)| text(sql)));
    row.push(yes(updatable));
    row
}
