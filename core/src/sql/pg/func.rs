//! Funkcje katalogu (`pg_get_indexdef`, `obj_description`, `to_regclass`...) i jawne rzutowania na `reg*`. Wywołanie trzyma spis obiektów ([`Dump`])
//! z chwili wiązania, bo przy liczeniu wiersza źródło stron może być zajęte.

use super::super::tsobject::What as TextKind;
use super::super::array::Array;
use super::super::ast::BinOp;
use super::super::collation::{Collation, Derivation};
use super::super::expr::{Bound, Case, Lookup, Subqueries, Ty, Typed, coerce, eval, typed};
use super::super::numeric::Numeric;
use super::super::record;
use super::super::routine;
use super::super::types::{DataType, cast};
use super::super::xmlmap::{self, Map, What};
use super::*;
use crate::error::no_match;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum F {
    /// Rzutowanie tekstu albo numeru na `reg*` lub tablicę `reg*`.
    Cast(DataType),
    /// `to_regclass`: jak rzutowanie, ale brak obiektu to NULL.
    To(RegKind),
    ToTypmod,
    FormatType,
    GetExpr,
    IndexDef,
    ConstraintDef,
    ViewDef,
    /// Widok podany nazwą.
    ViewDefNamed,
    FunctionDef,
    Arguments,
    IdentityArguments,
    Returns,
    ArgDefault,
    TriggerDef,
    RuleDef,
    PartitionKey,
    SerialSequence,
    UserById,
    ObjDescription,
    ColDescription,
    SharedDescription,
    Visible(Class),
    /// Zawsze NULL: rzecz, której nie mamy.
    Nothing,
    No,
    Yes,
    Size,
    TableSize,
    IndexesSize,
    TotalSize,
    DatabaseSize,
    Filenode,
    /// Najwyższa tabela partycjonowana nad partycją.
    Root,
    Pretty,
    Bytes,
    EncodingName,
    EncodingNumber,
    BackendPid,
    StartTime,
    TempSchema,
    Describe,
    LastValue,
    Updatable,
    /// Numer partycji, do której należy wiersz (argumenty to jego kolumny).
    Partition(usize),
    /// `has_table_privilege(numer, ...)`: nazwa obiektu dla funkcji, która zna tylko nazwy.
    NameOf(RegKind),
    /// Nazwa kolumny o numerze z drugiego argumentu.
    ColumnOf,
    DatabaseName,
    /// `information_schema._pg_*`: co znaczy parametr typu (`atttypmod`).
    Typmod(Typmod),
    InputValid,
    /// `table_to_xml` i podobne.
    Xml(Map),
    /// Kolumna funkcji zwracającej wiersze jako tablica ([`set`]).
    Column(Set, usize),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Typmod {
    CharLength,
    OctetLength,
    Precision,
    Radix,
    Scale,
    DateTime,
    Interval,
}

/// Funkcje katalogu, które zwracają wiersze.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Set {
    /// `information_schema._pg_expandarray(tablica)`: elementy z numerami, używana przez sterowniki JDBC.
    ExpandArray(DataType),
    AclExplode,
    OptionsToTable,
    Keywords,
    PartitionTree,
    PartitionAncestors,
    // dalej funkcje z zawsze jednym wierszem
    InputError,
    Identify,
    SequenceParameters,
}

const OID: DataType = DataType::Oid;
const TXT: DataType = DataType::Text;
const BOO: DataType = DataType::Boolean;
const I4: DataType = DataType::Integer;
const I8: DataType = DataType::BigInt;
const NUM: DataType = DataType::Numeric(None);
const NET: DataType = DataType::Inet;
const TZ: DataType = DataType::Timestamptz(6);
const REL: DataType = DataType::Reg(RegKind::Class);

type Row = (&'static str, &'static [DataType], DataType, F);

#[rustfmt::skip]
const TABLE: &[Row] = &[
    ("format_type", &[OID, I4], TXT, F::FormatType),
    ("pg_get_expr", &[TXT, OID], TXT, F::GetExpr), ("pg_get_expr", &[TXT, OID, BOO], TXT, F::GetExpr),
    ("pg_get_indexdef", &[OID], TXT, F::IndexDef), ("pg_get_indexdef", &[OID, I4, BOO], TXT, F::IndexDef),
    ("pg_get_constraintdef", &[OID], TXT, F::ConstraintDef), ("pg_get_constraintdef", &[OID, BOO], TXT, F::ConstraintDef),
    ("pg_get_viewdef", &[OID], TXT, F::ViewDef), ("pg_get_viewdef", &[OID, BOO], TXT, F::ViewDef), ("pg_get_viewdef", &[OID, I4], TXT, F::ViewDef),
    ("pg_get_viewdef", &[TXT], TXT, F::ViewDefNamed), ("pg_get_viewdef", &[TXT, BOO], TXT, F::ViewDefNamed),
    ("pg_get_functiondef", &[OID], TXT, F::FunctionDef),
    ("pg_get_function_arguments", &[OID], TXT, F::Arguments),
    ("pg_get_function_identity_arguments", &[OID], TXT, F::IdentityArguments),
    ("pg_get_function_result", &[OID], TXT, F::Returns),
    ("pg_get_function_arg_default", &[OID, I4], TXT, F::ArgDefault),
    ("pg_get_function_sqlbody", &[OID], TXT, F::Nothing),
    ("pg_get_triggerdef", &[OID], TXT, F::TriggerDef), ("pg_get_triggerdef", &[OID, BOO], TXT, F::TriggerDef),
    ("pg_get_ruledef", &[OID], TXT, F::RuleDef), ("pg_get_ruledef", &[OID, BOO], TXT, F::RuleDef),
    ("pg_get_statisticsobjdef", &[OID], TXT, F::Nothing), ("pg_get_statisticsobjdef_columns", &[OID], TXT, F::Nothing),
    ("pg_get_partkeydef", &[OID], TXT, F::PartitionKey),
    ("pg_get_partition_constraintdef", &[OID], TXT, F::Nothing),
    ("pg_get_serial_sequence", &[TXT, TXT], TXT, F::SerialSequence),
    ("pg_get_userbyid", &[OID], TXT, F::UserById),
    ("pg_get_replica_identity_index", &[REL], REL, F::Nothing),
    ("obj_description", &[OID, TXT], TXT, F::ObjDescription), ("obj_description", &[OID], TXT, F::ObjDescription),
    ("col_description", &[OID, I4], TXT, F::ColDescription),
    ("shobj_description", &[OID, TXT], TXT, F::SharedDescription),
    ("pg_table_is_visible", &[OID], BOO, F::Visible(Class::Relation)),
    ("pg_type_is_visible", &[OID], BOO, F::Visible(Class::Type)),
    ("pg_function_is_visible", &[OID], BOO, F::Visible(Class::Proc)),
    ("pg_collation_is_visible", &[OID], BOO, F::Visible(Class::Collation)),
    ("pg_operator_is_visible", &[OID], BOO, F::Visible(Class::Operator)), ("pg_opclass_is_visible", &[OID], BOO, F::Yes),
    ("pg_opfamily_is_visible", &[OID], BOO, F::Yes), ("pg_conversion_is_visible", &[OID], BOO, F::Yes),
    ("pg_statistics_obj_is_visible", &[OID], BOO, F::Yes), ("pg_ts_config_is_visible", &[OID], BOO, F::Visible(Class::TextConfig)),
    ("pg_ts_dict_is_visible", &[OID], BOO, F::Visible(Class::TextDictionary)), ("pg_ts_parser_is_visible", &[OID], BOO, F::Yes),
    ("pg_ts_template_is_visible", &[OID], BOO, F::Yes),
    ("to_regclass", &[TXT], REL, F::To(RegKind::Class)),
    ("to_regtype", &[TXT], DataType::Reg(RegKind::Type), F::To(RegKind::Type)),
    ("to_regproc", &[TXT], DataType::Reg(RegKind::Proc), F::To(RegKind::Proc)),
    ("to_regprocedure", &[TXT], DataType::Reg(RegKind::Procedure), F::To(RegKind::Procedure)),
    ("to_regnamespace", &[TXT], DataType::Reg(RegKind::Namespace), F::To(RegKind::Namespace)),
    ("to_regrole", &[TXT], DataType::Reg(RegKind::Role), F::To(RegKind::Role)),
    ("to_regcollation", &[TXT], DataType::Reg(RegKind::Collation), F::To(RegKind::Collation)),
    ("to_regtypemod", &[TXT], I4, F::ToTypmod),
    ("pg_relation_size", &[REL], I8, F::Size), ("pg_relation_size", &[REL, TXT], I8, F::Size),
    ("pg_table_size", &[REL], I8, F::TableSize), ("pg_indexes_size", &[REL], I8, F::IndexesSize),
    ("pg_total_relation_size", &[REL], I8, F::TotalSize),
    ("pg_database_size", &[OID], I8, F::DatabaseSize), ("pg_database_size", &[TXT], I8, F::DatabaseSize),
    ("pg_tablespace_size", &[OID], I8, F::DatabaseSize), ("pg_tablespace_size", &[TXT], I8, F::DatabaseSize),
    ("pg_tablespace_location", &[OID], TXT, F::Nothing),
    ("pg_partition_root", &[REL], REL, F::Root), ("pg_relation_filenode", &[REL], OID, F::Filenode), ("pg_relation_filepath", &[REL], TXT, F::Nothing),
    ("pg_size_pretty", &[I8], TXT, F::Pretty), ("pg_size_pretty", &[NUM], TXT, F::Pretty),
    ("pg_size_bytes", &[TXT], I8, F::Bytes),
    ("pg_encoding_to_char", &[I4], TXT, F::EncodingName), ("pg_char_to_encoding", &[TXT], I4, F::EncodingNumber),
    ("pg_is_in_recovery", &[], BOO, F::No), ("pg_jit_available", &[], BOO, F::No),
    ("pg_backend_pid", &[], I4, F::BackendPid),
    ("pg_postmaster_start_time", &[], TZ, F::StartTime), ("pg_conf_load_time", &[], TZ, F::StartTime),
    ("inet_client_addr", &[], NET, F::Nothing), ("inet_client_port", &[], I4, F::Nothing),
    ("inet_server_addr", &[], NET, F::Nothing), ("inet_server_port", &[], I4, F::Nothing),
    ("pg_my_temp_schema", &[], OID, F::TempSchema), ("pg_is_other_temp_schema", &[OID], BOO, F::No),
    ("pg_input_is_valid", &[TXT, TXT], BOO, F::InputValid),
    ("pg_describe_object", &[OID, OID, I4], TXT, F::Describe),
    ("pg_sequence_last_value", &[REL], I8, F::LastValue),
    ("pg_relation_is_updatable", &[REL, BOO], I4, F::Updatable),
    ("pg_relation_is_publishable", &[REL], BOO, F::No),
    ("table_to_xml", &[REL, BOO, BOO, TXT], DataType::Xml, F::Xml(Map { what: What::Table, data: true, schema: false })),
    ("table_to_xmlschema", &[REL, BOO, BOO, TXT], DataType::Xml, F::Xml(Map { what: What::Table, data: false, schema: true })),
    ("table_to_xml_and_xmlschema", &[REL, BOO, BOO, TXT], DataType::Xml, F::Xml(Map { what: What::Table, data: true, schema: true })),
    ("query_to_xml", &[TXT, BOO, BOO, TXT], DataType::Xml, F::Xml(Map { what: What::Query, data: true, schema: false })),
    ("query_to_xmlschema", &[TXT, BOO, BOO, TXT], DataType::Xml, F::Xml(Map { what: What::Query, data: false, schema: true })),
    ("query_to_xml_and_xmlschema", &[TXT, BOO, BOO, TXT], DataType::Xml, F::Xml(Map { what: What::Query, data: true, schema: true })),
    ("schema_to_xml", &[TXT, BOO, BOO, TXT], DataType::Xml, F::Xml(Map { what: What::Schema, data: true, schema: false })),
    ("schema_to_xmlschema", &[TXT, BOO, BOO, TXT], DataType::Xml, F::Xml(Map { what: What::Schema, data: false, schema: true })),
    ("schema_to_xml_and_xmlschema", &[TXT, BOO, BOO, TXT], DataType::Xml, F::Xml(Map { what: What::Schema, data: true, schema: true })),
    ("database_to_xml", &[BOO, BOO, TXT], DataType::Xml, F::Xml(Map { what: What::Database, data: true, schema: false })),
    ("database_to_xmlschema", &[BOO, BOO, TXT], DataType::Xml, F::Xml(Map { what: What::Database, data: false, schema: true })),
    ("database_to_xml_and_xmlschema", &[BOO, BOO, TXT], DataType::Xml, F::Xml(Map { what: What::Database, data: true, schema: true })),
];

/// Funkcje pomocnicze ze schematu `information_schema`, o które pytają narzędzia (np. generator jOOQ).
#[rustfmt::skip]
const STANDARD: &[Row] = &[
    ("_pg_char_max_length", &[OID, I4], I4, F::Typmod(Typmod::CharLength)), ("_pg_char_octet_length", &[OID, I4], I4, F::Typmod(Typmod::OctetLength)),
    ("_pg_numeric_precision", &[OID, I4], I4, F::Typmod(Typmod::Precision)), ("_pg_numeric_precision_radix", &[OID, I4], I4, F::Typmod(Typmod::Radix)),
    ("_pg_numeric_scale", &[OID, I4], I4, F::Typmod(Typmod::Scale)), ("_pg_datetime_precision", &[OID, I4], I4, F::Typmod(Typmod::DateTime)),
    ("_pg_interval_type", &[OID, I4], TXT, F::Typmod(Typmod::Interval)),
];

/// `_pg_truetypid(a, t)` i `_pg_truetypmod(a, t)`: typ kolumny (wiersz `pg_attribute`), a przy domenie typ pod nią (wiersz `pg_type`).
const TRUE_TYPE: [(&str, &str, &str); 2] = [("_pg_truetypid", "typbasetype", "atttypid"), ("_pg_truetypmod", "typtypmod", "atttypmod")];

pub fn in_information_schema(name: &str) -> bool {
    name == "_pg_expandarray" || STANDARD.iter().any(|r| r.0 == name) || TRUE_TYPE.iter().any(|r| r.0 == name)
}

fn true_type(name: &str, args: &[Typed]) -> Result<Option<Typed>> {
    let Some(&(_, base, own)) = TRUE_TYPE.iter().find(|r| r.0 == name) else { return Ok(None) };
    let [(column, _, Derivation::Fields(a)), (ty, _, Derivation::Fields(t))] = args else { return Ok(None) };
    let field = |e: &Bound, shape: &record::Shape, name: &str| shape.fields.iter().position(|f| f.name == name).map(|i| record::field_at(e.clone(), shape, i));
    let (Some(own), Some(kind), Some(base)) = (field(column, a, own), field(ty, t, "typtype"), field(ty, t, base)) else { return Ok(None) };
    if own.1 != base.1 {
        return Ok(None);
    }
    let result = own.1;
    let domain = Bound::Compare(BinOp::Eq, Collation::default(), Box::new(kind.0), Box::new(Bound::Const(Value::Text("d".into()))));
    Ok(Some(typed(Bound::Case(Box::new(Case::choice(domain, base.0, own.0))), result)))
}

fn variants(name: &str) -> impl Iterator<Item = &'static Row> {
    TABLE.iter().chain(STANDARD).filter(move |r| r.0 == name)
}

fn set_named(name: &str) -> Option<Set> {
    Some(match name {
        "_pg_expandarray" => Set::ExpandArray(TXT),
        "aclexplode" => Set::AclExplode,
        "pg_options_to_table" => Set::OptionsToTable,
        "pg_get_keywords" => Set::Keywords,
        "pg_partition_tree" => Set::PartitionTree,
        "pg_partition_ancestors" => Set::PartitionAncestors,
        "pg_input_error_info" => Set::InputError,
        "pg_identify_object" => Set::Identify,
        "pg_sequence_parameters" => Set::SequenceParameters,
        _ => return None,
    })
}

pub fn is_set(name: &str) -> bool {
    set_named(name).is_some()
}

type SetColumn = (&'static str, DataType);

/// Funkcja zwracająca wiersze: tablica na każdą kolumnę (dalej działa jak `unnest` kilku tablic) i kolumny wyniku.
pub fn set(session: &dyn Lookup, name: &str, args: Vec<Typed>) -> Result<(Vec<Bound>, Vec<SetColumn>)> {
    let mut set = set_named(name).ok_or_else(|| no_match(format!("function {name}() does not exist")))?;
    let dump = session.dump()?;
    let missing = || {
        let types: Vec<_> = args.iter().map(|a| a.1.name()).collect();
        no_match(format!("function {name}({}) does not exist", types.join(", ")))
    };
    let (wanted, columns): (Vec<DataType>, Vec<SetColumn>) = match set {
        Set::ExpandArray(_) => {
            let [(_, Ty::Is(t), _)] = &args[..] else { return Err(missing()) };
            let elem = t.element().ok_or_else(missing)?;
            set = Set::ExpandArray(elem);
            (vec![*t], vec![("x", elem), ("n", I4)])
        }
        Set::AclExplode => (vec![TXT.array_of()], vec![("grantor", OID), ("grantee", OID), ("privilege_type", TXT), ("is_grantable", BOO)]),
        Set::OptionsToTable => (vec![TXT.array_of()], vec![("option_name", TXT), ("option_value", TXT)]),
        Set::Keywords => (vec![], vec![("word", TXT), ("catcode", TXT), ("barelabel", BOO), ("catdesc", TXT), ("baredesc", TXT)]),
        Set::PartitionTree => (vec![REL], vec![("relid", REL), ("parentrelid", REL), ("isleaf", BOO), ("level", I4)]),
        Set::PartitionAncestors => (vec![REL], vec![("relid", REL)]),
        Set::InputError => (vec![TXT, TXT], vec![("message", TXT), ("detail", TXT), ("hint", TXT), ("sql_error_code", TXT)]),
        Set::Identify => (vec![OID, OID, I4], vec![("type", TXT), ("schema", TXT), ("name", TXT), ("identity", TXT)]),
        Set::SequenceParameters => (
            vec![OID],
            vec![("start_value", I8), ("minimum_value", I8), ("maximum_value", I8), ("increment", I8), ("cycle_option", BOO), ("cache_size", I8), ("data_type", OID)],
        ),
    };
    if args.len() != wanted.len() || !routine::fits(&wanted, &args) {
        return Err(missing());
    }
    let args = args.into_iter().zip(&wanted).map(|(a, t)| argument(a, *t, &dump)).collect::<Result<Vec<_>>>()?;
    let arrays = columns.iter().enumerate().map(|(i, c)| call(F::Column(set, i), args.clone(), &dump, c.1.array_of()).0).collect();
    Ok((arrays, columns))
}

pub fn handles(name: &str) -> bool {
    (name.starts_with("pg_") || name.starts_with("to_reg") || name.starts_with("inet_") || name.ends_with("_description") || name.contains("_to_xml") || name == "format_type")
        && variants(name).next().is_some()
}

/// Wywołanie funkcji katalogu albo rzutowanie.
#[derive(Debug, Clone)]
pub struct PgCall {
    pub f: F,
    pub args: Vec<Bound>,
    dump: Held,
}

/// Spis za wskaźnikiem na trait: bez tego typ [`Bound`] zawierałby sam siebie przez cały katalog, a sprawdzanie `Send` w kodzie aplikacji
/// (`thread::spawn` z bazą) przekraczałoby limit rekurencji kompilatora.
#[derive(Debug, Clone)]
struct Held(Arc<dyn Holds>);

trait Holds: Send + Sync + std::fmt::Debug {
    fn dump(&self) -> &Dump;
}

impl Holds for Dump {
    fn dump(&self) -> &Dump {
        self
    }
}

impl std::ops::Deref for Held {
    type Target = Dump;
    fn deref(&self) -> &Dump {
        self.0.dump()
    }
}

impl PartialEq for PgCall {
    fn eq(&self, o: &PgCall) -> bool {
        self.f == o.f && self.args == o.args && std::ptr::eq::<Dump>(&*self.dump, &*o.dump)
    }
}

fn call(f: F, args: Vec<Bound>, dump: &Arc<Dump>, ty: DataType) -> Typed {
    typed(Bound::Pg(Box::new(PgCall { f, args, dump: Held(dump.clone()) })), Ty::Is(ty))
}

pub fn bind(session: &dyn Lookup, name: &str, args: Vec<Typed>) -> Result<Typed> {
    if let Some(found) = true_type(name, &args)? {
        return Ok(found);
    }
    let dump = session.dump()?;
    let mut left: Vec<&Row> = variants(name).filter(|r| r.1.len() == args.len() && routine::fits(r.1, &args)).collect();
    routine::narrow(&mut left, |r| r.1, &args);
    // jak w PostgreSQL literał bez typu to raczej tekst niż numer
    let [&(_, types, result, f)] = left[..] else {
        let types: Vec<_> = args.iter().map(|a| a.1.name()).collect();
        return Err(no_match(format!("function {name}({}) does not exist or is not supported", types.join(", "))));
    };
    let args = args.into_iter().zip(types).map(|(a, t)| argument(a, *t, &dump)).collect::<Result<_>>()?;
    Ok(call(f, args, &dump, result))
}

fn argument(a: Typed, to: DataType, dump: &Arc<Dump>) -> Result<Bound> {
    Ok(match coerce(a, to)? {
        (e, Ty::Is(from), _) if from.general() == to.general() => e,
        (e, ..) if matches!(to, DataType::Reg(_)) => call(F::Cast(to), vec![e], dump, to).0,
        (e, ..) => Bound::Cast { expr: Box::new(e), to, explicit: false },
    })
}

/// Jawne rzutowanie na `reg*` albo jego tablicę. Stała jest zamieniana od razu.
pub fn bind_reg(session: &dyn Lookup, e: Typed, to: DataType) -> Result<Typed> {
    let dump = session.dump()?;
    let (e, from, _) = match e.1 {
        Ty::Unknown => coerce(e, TXT)?,
        Ty::Is(_) => e,
    };
    let Ty::Is(from) = from else { unreachable!("coerce gives every literal a type") };
    let item = from.element().unwrap_or(from);
    if !(item.is_string() || item.is_oid() || item.is_int()) || from.element().is_some() && to.element().is_none() || to.element().is_some() && !(from.element().is_some() || from.is_string()) {
        let name = super::super::enum_type::display_type_name;
        return Err(sql_err("42846", format!("cannot cast type {} to {}", name(from), name(to))));
    }
    match e {
        Bound::Const(v) => {
            let v = dump.convert(&v, to)?;
            // widok pamięta tekst, a ten po zmianie nazwy obiektu przestałby działać; PostgreSQL trzyma numer
            if session.recorder().is_some() && matches!(&v, Value::Reg(r) if r.oid >= super::FIRST_OID) {
                return Err(sql_err("0A000", format!("a view cannot name an object of the database by a value of type {}", super::super::enum_type::display_type_name(to)))
                    .with_hint("Join pg_class, pg_type or another catalog table by name instead."));
            }
            Ok(typed(Bound::Const(v), Ty::Is(to)))
        }
        e => Ok(call(F::Cast(to), vec![e], &dump, to)),
    }
}

/// `tableoid`: numer tabeli, a w partycjonowanej numer partycji, do której trafia wiersz `columns`. Brak wiersza (strona NULL-i złączenia) to NULL.
pub fn table_oid(session: &dyn Lookup, t: &Table, columns: Vec<Bound>, optional: bool) -> Result<Typed> {
    let dump = session.dump()?;
    let oid = dump.relation_oid(&t.schema, &t.name);
    if t.scheme.is_none() && !optional {
        return Ok(typed(Bound::Const(Value::Oid(oid)), Ty::Is(OID)));
    }
    let at = dump.tables.iter().position(|x| x.same_as(&t.schema, &t.name)).unwrap_or(usize::MAX);
    Ok(call(F::Partition(at), columns, &dump, OID))
}

/// Argument `has_*_privilege` podany numerem: zamienia go na nazwę.
pub fn name_of(session: &dyn Lookup, kind: RegKind, e: Bound) -> Result<Bound> {
    Ok(call(F::NameOf(kind), vec![e], &session.dump()?, TXT).0)
}

pub fn column_of(session: &dyn Lookup, table: Bound, column: Bound) -> Result<Bound> {
    Ok(call(F::ColumnOf, vec![table, column], &session.dump()?, TXT).0)
}

pub fn database_name(session: &dyn Lookup, e: Bound) -> Result<Bound> {
    Ok(call(F::DatabaseName, vec![e], &session.dump()?, TXT).0)
}

/// Początek działania procesu: pierwsze pytanie o niego.
fn started() -> i64 {
    static AT: OnceLock<i64> = OnceLock::new();
    *AT.get_or_init(super::super::now)
}

const UNITS: [(&str, u32); 6] = [("bytes", 0), ("kB", 10), ("MB", 20), ("GB", 30), ("TB", 40), ("PB", 50)];

/// `pg_size_pretty`: pierwsza jednostka, w której liczba ma najwyżej 5 cyfr; połowy są zaokrąglane od zera.
fn pretty(bytes: i128) -> String {
    let mut n = bytes;
    for (i, (unit, _)) in UNITS.iter().enumerate() {
        // bajty są dokładne, dalsze jednostki mają jeden bit zapasu na zaokrąglenie
        let limit = if i == 0 { 10 * 1024 } else { 20 * 1024 - 1 };
        if n.abs() < limit || i == UNITS.len() - 1 {
            let shown = if i == 0 { n } else { (n + n.signum()) / 2 };
            return format!("{shown} {unit}");
        }
        n /= if i == 0 { 512 } else { 1024 };
    }
    unreachable!("the last unit always returns")
}

fn size_bytes(text: &str) -> Result<i64> {
    let bad = || sql_err("22023", format!("invalid size: \"{text}\""));
    let t = text.trim();
    // wykładnik (`1e3`) należy do liczby, ale `1 EB` już nie
    let mut end = t.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-'))).unwrap_or(t.len());
    if t[end..].starts_with(['e', 'E']) {
        let digits = t[end + 1..].trim_start_matches(['+', '-']);
        let n = digits.bytes().take_while(u8::is_ascii_digit).count();
        if n > 0 {
            end = t.len() - digits.len() + n;
        }
    }
    let number: Numeric = match cast(Value::Text(t[..end].into()), NUM, true) {
        Ok(Value::Numeric(n)) => n,
        _ => return Err(bad()),
    };
    let unit = t[end..].trim();
    let power = match unit {
        "" => 0,
        u => UNITS.iter().find(|x| x.0.eq_ignore_ascii_case(u)).map(|x| x.1).or(u.eq_ignore_ascii_case("b").then_some(0)).ok_or_else(|| {
            bad().with_detail(format!("Invalid size unit: \"{u}\".")).with_hint("Valid units are \"bytes\", \"B\", \"kB\", \"MB\", \"GB\", \"TB\", and \"PB\".")
        })?,
    };
    let bytes = number.mul(&Numeric::from(1i64 << power))?;
    match cast(Value::Numeric(bytes), I8, true)? {
        Value::BigInt(n) => Ok(n),
        _ => Err(bad()),
    }
}

impl Dump {
    /// Rzutowanie wartości na `reg*` (albo tablicy na tablicę).
    fn convert(&self, v: &Value, to: DataType) -> Result<Value> {
        let Some(DataType::Reg(kind)) = to.element().or(Some(to)) else { return Ok(Value::Null) };
        match v {
            Value::Null => Ok(Value::Null),
            Value::Array(a) => {
                let items = a.elements().iter().map(|x| self.convert(x, DataType::Reg(kind))).collect::<Result<_>>()?;
                Ok(Value::Array(Box::new(Array::with_dims(DataType::Reg(kind), a.dims().to_vec(), items)?)))
            }
            v => match (v.as_str(), v.as_i64()) {
                (Some(s), _) if to.element().is_some() => match cast(Value::Text(s.into()), TXT.array_of(), true)? {
                    v @ Value::Array(_) => self.convert(&v, to),
                    _ => Ok(Value::Null),
                },
                (Some(s), _) => Ok(self.reg(kind, self.parse(kind, s)?)),
                (None, Some(n)) => {
                    let small = i32::try_from(n).map(|n| n as u32);
                    let oid = u32::try_from(n).or(small).map_err(|_| sql_err("22003", "OID out of range"))?;
                    Ok(self.reg(kind, oid))
                }
                _ => Ok(Value::Null),
            },
        }
    }

    fn comments(&self, oid: u32, class: Option<u32>, column: i32) -> Option<Value> {
        let found = rows::comments(self).into_iter().find(|c| c.object == oid && c.column == column && class.is_none_or(|k| k == c.class));
        found.map(|c| Value::Text(c.text))
    }

    fn root_pages(&self, cx: Subqueries, r: Rel) -> Result<i64> {
        let cx = cx.ok_or_else(|| sql_err("0A000", "cannot ask about sizes here"))?;
        Ok(match r {
            Rel::Table(t) if self.tables[t].scheme.is_none() => cx.pages(self.tables[t].root)?,
            Rel::Index(t, i) if self.tables[t].scheme.is_none() => {
                let ix = &self.tables[t].indexes[i];
                if ix.hnsw.is_some() { cx.graph_pages(ix)? } else { cx.pages(ix.root)? }
            }
            _ => 0,
        } as i64
            * crate::page::PAGE_SIZE as i64)
    }

    /// `pg_input_is_valid`: błąd, który dałoby wczytanie tekstu jako wartości typu; `Err` = nie ma takiego typu.
    fn input_error(&self, text: &str, type_name: &str, cx: Subqueries) -> Result<Option<Box<crate::error::SqlError>>> {
        self.parse_type(type_name)?;
        let cx = cx.ok_or_else(|| sql_err("0A000", "cannot check a value here"))?;
        let ty = cx.query(&format!("SELECT CAST(NULL AS {type_name})"), false)?.0.first().map_or(TXT, |c| c.1);
        let reg = matches!(ty.element().unwrap_or(ty), DataType::Reg(_));
        let read = match reg {
            true => self.convert(&Value::Text(text.into()), ty).map(drop),
            // sam tekst sprawdza długość (`varchar(3)`), a rzutowanie warunki domeny
            false => super::super::types::parse_text(text, ty).map(drop).and_then(|()| match ty.has_domain() {
                true => cx.query(&format!("SELECT CAST({} AS {type_name})", super::super::format::quote_literal(text)), true).map(drop),
                false => Ok(()),
            }),
        };
        match read {
            Ok(()) => Ok(None),
            Err(crate::error::Error::Sql(e)) if reg || matches!(e.code.get(..2), Some("22" | "23")) => Ok(Some(e)),
            Err(e) => Err(e),
        }
    }

    fn sequence_parameters(&self, oid: u32) -> Result<Vec<Value>> {
        let Some(r) = self.relation(oid) else { return Err(sql_err("42P01", format!("relation with OID {oid} does not exist"))) };
        let Rel::Sequence(i) = r.is else { return Err(sql_err("42809", format!("\"{}\" is not a sequence", r.name))) };
        let q = &self.sequences[i];
        let o = &q.options;
        Ok(vec![Value::BigInt(o.start), Value::BigInt(o.min), Value::BigInt(o.max), Value::BigInt(o.increment), Value::Boolean(o.cycle), Value::BigInt(1), Value::Oid(rows::sequence_type(q))])
    }

    /// Typ zawsze ze schematem; tylko nazwy ze standardu SQL (`integer`, `character varying`) stoją same, jak w PostgreSQL.
    fn type_identity(&self, oid: u32) -> String {
        let Some(t) = self.type_row(oid) else { return self.format_type(oid, None) };
        if t.element != 0 && t.category == 'A' && t.name.starts_with('_') {
            return format!("{}[]", self.type_identity(t.element));
        }
        let shown = self.format_type(oid, None);
        let standard = t.schema == PG_CATALOG && (shown != quote_ident(&t.name) || matches!(t.name.as_str(), "numeric" | "interval" | "json"));
        if standard { shown } else { format!("{}.{}", quote_ident(&t.schema), quote_ident(&t.name)) }
    }

    /// Rodzaj, schemat, nazwa (gdy sama wskazuje obiekt) i pełny zapis obiektu.
    fn identify(&self, class: u32, oid: u32, column: i32) -> Option<(&'static str, Option<String>, Option<String>, String)> {
        let class = &self.relation(class)?.name;
        let whole = |schema: &str, name: &str| format!("{}.{}", quote_ident(schema), quote_ident(name));
        let on_table = |ty, name: &str, schema: &str, table: &str| (ty, None, None, format!("{} on {}", quote_ident(name), whole(schema, table)));
        Some(match class.as_str() {
            "pg_class" => {
                let r = self.relation(oid)?;
                let ty = match r.is {
                    Rel::Table(t) if self.tables[t].materialized.is_some() => ["materialized view", "materialized view column"],
                    Rel::Table(_) | Rel::System(_) => ["table", "table column"],
                    Rel::Key(_) | Rel::Index(..) => ["index", "index column"],
                    Rel::View(_) | Rel::Information(_) => ["view", "view column"],
                    Rel::Sequence(_) => ["sequence", "sequence column"],
                    Rel::Composite(_) => ["composite type", "composite type column"],
                };
                let name = whole(&r.schema, &r.name);
                match column {
                    0 => (ty[0], Some(quote_ident(&r.schema)), Some(quote_ident(&r.name)), name),
                    n => (ty[1], Some(quote_ident(&r.schema)), Some(quote_ident(&r.name)), format!("{name}.{}", quote_ident(&rows::column_name(self, r.is, n)?))),
                }
            }
            "pg_type" => {
                let t = self.type_row(oid)?;
                let shown = self.type_identity(oid);
                ("type", Some(quote_ident(&t.schema)), Some(quote_ident(&t.name)), shown)
            }
            "pg_proc" => {
                let p = self.proc(oid)?;
                let args: Vec<_> = p.args.iter().map(|t| self.type_identity(*t)).collect();
                let ty = match p.kind {
                    'p' => "procedure",
                    'a' => "aggregate",
                    _ => "function",
                };
                (ty, Some(quote_ident(&p.schema)), None, format!("{}({})", whole(&p.schema, &p.name), args.join(",")))
            }
            "pg_namespace" => {
                let name = quote_ident(&self.schemas.iter().find(|s| s.0 == oid)?.1);
                ("schema", None, Some(name.clone()), name)
            }
            "pg_authid" => {
                let name = quote_ident(&self.roles.list.iter().find(|r| self.role_oid(r.id) == oid)?.name);
                ("role", None, Some(name.clone()), name)
            }
            "pg_constraint" => {
                let c = self.constraints.iter().find(|c| c.oid == oid)?;
                let (ty, schema, owner) = match c.is {
                    Rule::Domain(i, _) | Rule::DomainNotNull(i) => ("domain constraint", &self.types.domains[i].schema, &self.types.domains[i].name),
                    Rule::Key(i) | Rule::Index(i, _) | Rule::Foreign(i, _) | Rule::Check(i, _) | Rule::NotNull(i, _) => ("table constraint", &self.tables[i].schema, &self.tables[i].name),
                    Rule::Trigger(i) => {
                        let t = &self.tables[self.triggers[i].owner];
                        ("table constraint", &t.schema, &t.name)
                    }
                };
                let (ty, _, name, identity) = on_table(ty, &c.name, schema, owner);
                (ty, Some(quote_ident(schema)), name, identity)
            }
            "pg_trigger" => {
                let t = self.triggers.iter().find(|t| t.oid == oid)?;
                let (schema, name, trigger) = if t.view {
                    let v = &self.views[t.owner];
                    (&v.schema, &v.name, &v.triggers[t.at].name)
                } else {
                    let v = &self.tables[t.owner];
                    (&v.schema, &v.name, &v.triggers[t.at].name)
                };
                on_table("trigger", trigger, schema, name)
            }
            _ => return None,
        })
    }

    /// Schemat i nazwa konfiguracji albo słownika użytkownika.
    fn text_object(&self, what: TextKind, oid: u32) -> Option<(&str, &str)> {
        self.types.texts.list(what).into_iter().find(|x| x.2 == oid).map(|x| (x.0, x.1))
    }

    fn text_visible(&self, what: TextKind, oid: u32) -> Option<bool> {
        let Some((schema, name)) = self.text_object(what, oid) else {
            return what.builtin_name(oid).map(|_| true);
        };
        let all = self.types.texts.list(what);
        let first = self.path.iter().find(|s| all.iter().any(|x| x.0 == **s && x.1 == name));
        Some(what.builtin(name).is_none() && first.is_some_and(|s| s == schema))
    }

    fn text_name(&self, what: TextKind, oid: u32) -> Option<String> {
        let Some((schema, name)) = self.text_object(what, oid) else { return what.builtin_name(oid) };
        Some(if self.text_visible(what, oid)? { quote_ident(name) } else { self.qualified(false, schema, name) })
    }

    fn describe(&self, class: u32, oid: u32, column: i32) -> Option<String> {
        let class = &self.relation(class)?.name;
        Some(match class.as_str() {
            "pg_class" => {
                let r = self.relation(oid)?;
                let what = match r.is {
                    Rel::Table(t) if self.tables[t].materialized.is_some() => "materialized view",
                    Rel::Table(_) | Rel::System(_) => "table",
                    Rel::Key(_) | Rel::Index(..) => "index",
                    Rel::View(_) | Rel::Information(_) => "view",
                    Rel::Sequence(_) => "sequence",
                    Rel::Composite(_) => "composite type",
                };
                let whole = format!("{what} {}", self.shown(RegKind::Class, oid));
                if column == 0 { whole } else { format!("column {} of {whole}", rows::column_name(self, r.is, column)?) }
            }
            "pg_type" => format!("type {}", self.type_row(oid).map(|_| self.format_type(oid, None))?),
            "pg_proc" => format!("function {}", self.proc(oid).map(|_| self.shown(RegKind::Procedure, oid))?),
            "pg_namespace" => format!("schema {}", self.schemas.iter().find(|s| s.0 == oid)?.1),
            "pg_authid" => format!("role {}", self.roles.list.iter().find(|r| self.role_oid(r.id) == oid)?.name),
            "pg_collation" => format!("collation {}", self.shown(RegKind::Collation, oid)),
            "pg_ts_config" => format!("text search configuration {}", self.text_name(TextKind::Configuration, oid)?),
            "pg_ts_dict" => format!("text search dictionary {}", self.text_name(TextKind::Dictionary, oid)?),
            "pg_constraint" => format!("constraint {}", self.constraints.iter().find(|c| c.oid == oid)?.name),
            _ => return None,
        })
    }
}

/// `interval day to second(3)` → `DAY TO SECOND(3)`, a `interval(3)` → nic.
fn interval_fields(shown: &str) -> Option<String> {
    let rest = shown.strip_prefix("interval")?.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '(' | ')')).trim();
    (!rest.is_empty()).then(|| rest.to_uppercase())
}

/// Granice i skala zapisane w `atttypmod`, według numeru typu.
fn typmod(what: Typmod, ty: u32, m: i32) -> Value {
    let chars = matches!(ty, 1042 | 1043);
    let n = match what {
        Typmod::CharLength if m == -1 => None,
        Typmod::CharLength if chars => Some(m - 4),
        Typmod::CharLength => matches!(ty, 1560 | 1562).then_some(m),
        Typmod::OctetLength if ty == 25 || chars => Some(if m == -1 { 1 << 30 } else { (m - 4).saturating_mul(4) }),
        Typmod::OctetLength => None,
        Typmod::Precision => match ty {
            21 => Some(16),
            23 => Some(32),
            20 => Some(64),
            1700 if m != -1 => Some(((m - 4) >> 16) & 0xFFFF),
            700 => Some(24),
            701 => Some(53),
            _ => None,
        },
        Typmod::Radix => match ty {
            20 | 21 | 23 | 700 | 701 => Some(2),
            1700 => Some(10),
            _ => None,
        },
        Typmod::Scale => match ty {
            20 | 21 | 23 => Some(0),
            1700 if m != -1 => Some((m - 4) & 0x7FF),
            _ => None,
        },
        Typmod::DateTime => match ty {
            1082 => Some(0),
            1083 | 1114 | 1184 | 1266 => Some(if m < 0 { 6 } else { m }),
            1186 => Some(if m < 0 || m & 0xFFFF == 0xFFFF { 6 } else { m & 0xFFFF }),
            _ => None,
        },
        Typmod::Interval => None,
    };
    n.map_or(Value::Null, Value::Integer)
}

impl PgCall {
    /// Czy liczenie czyta strony bazy?
    pub fn reads_pages(&self) -> bool {
        match self.f {
            F::Size | F::TableSize | F::IndexesSize | F::TotalSize | F::DatabaseSize | F::Xml(_) | F::InputValid | F::Column(Set::InputError, _) => true,
            // klucz podziału może wołać funkcje użytkownika
            F::Partition(_) => self.dump.tables.iter().any(|t| t.scheme.as_ref().is_some_and(|s| s.calls)),
            _ => false,
        }
    }

    pub fn run(&self, row: &[Value], cx: Subqueries) -> Result<Value> {
        let d = &*self.dump;
        let mut v = Vec::with_capacity(self.args.len());
        for a in &self.args {
            v.push(eval(a, row, cx)?.into_owned());
        }
        match self.f {
            F::Partition(at) => return self.partition(at, &v, cx),
            F::Column(set, n) => return self.column(set, n, &v, cx),
            F::FormatType => {
                let Some(oid) = v[0].as_i64() else { return Ok(Value::Null) };
                return Ok(Value::Text(d.format_type(oid as u32, v[1].as_i64().map(|m| m as i32))));
            }
            _ if v.iter().any(Value::is_null) => return Ok(Value::Null),
            _ => {}
        }
        let oid = v.first().and_then(Value::as_i64).unwrap_or_default() as u32;
        let s = |i: usize| v.get(i).and_then(Value::as_str).unwrap_or_default();
        let int = |i: usize| v.get(i).and_then(Value::as_i64).unwrap_or_default();
        let text = |s: Option<String>| Ok(s.map_or(Value::Null, Value::Text));
        let relation = || d.relation(oid).map(|r| r.is);
        let table = || match relation() {
            Some(Rel::Table(t)) => Some(&d.tables[t]),
            _ => None,
        };
        let function = || d.proc(oid).and_then(|p| p.own).map(|i| &d.functions[i]);
        let pretty_form = |i: usize| v.get(i) == Some(&Value::Boolean(true));
        let view = |oid: u32| {
            let r = d.relation(oid)?;
            let is = |x: &&View| x.schema == r.schema && x.name == r.name;
            d.views.iter().find(is).map(|x| format!(" {};", x.text))
        };
        match self.f {
            F::Xml(map) => xmlmap::eval(d, map, &v, cx),
            F::InputValid => Ok(Value::Boolean(d.input_error(s(0), s(1), cx)?.is_none())),
            F::Typmod(Typmod::Interval) if oid == 1186 => text(interval_fields(&d.format_type(oid, Some(int(1) as i32)))),
            F::Typmod(what) => Ok(typmod(what, oid, int(1) as i32)),
            F::Cast(to) => d.convert(&v[0], to),
            F::To(kind) => match d.parse(kind, s(0)) {
                Ok(0) if s(0).trim() == "-" => Ok(d.reg(kind, 0)),
                Ok(oid) => Ok(d.reg(kind, oid)),
                // zły zapis nazwy jest błędem także tutaj
                Err(e) if matches!(e.sqlstate(), "42601" | "42602" | "22P02") => Err(e),
                Err(_) => Ok(Value::Null),
            },
            F::ToTypmod => match d.parse_type(s(0)) {
                Ok((_, m)) => Ok(Value::Integer(m)),
                Err(e) if matches!(e.sqlstate(), "42601" | "42602") => Err(e),
                Err(_) => Ok(Value::Null),
            },
            F::GetExpr => Ok(v[0].clone()),
            F::IndexDef => match (relation(), int(1)) {
                (None, _) => Ok(Value::Null),
                (Some(r), 0) => text(d.index_def(r, pretty_form(2))),
                (Some(r), n) if n > 0 => match d.index(r) {
                    None => Ok(Value::Null),
                    Some(_) => text(Some(d.index_key(r, n as usize - 1).unwrap_or_default())),
                },
                _ => text(Some(String::new())),
            },
            F::ConstraintDef => text(d.constraints.iter().find(|c| c.oid == oid).map(|c| d.constraint_def(c.is))),
            F::ViewDef => text(view(oid)),
            F::ViewDefNamed => text(view(d.parse(RegKind::Class, s(0))?)),
            F::FunctionDef => match function() {
                Some(f) if f.is_aggregate() => Err(sql_err("42809", format!("\"{}\" is an aggregate function", f.name()))),
                f => text(f.map(|f| d.function_def(f))),
            },
            F::Arguments | F::IdentityArguments => text(d.proc(oid).map(|p| match p.own {
                Some(i) => d.arguments(&d.functions[i], self.f == F::Arguments),
                None => p.args.iter().map(|t| d.format_type(*t, None)).collect::<Vec<_>>().join(", "),
            })),
            F::Returns => text(d.proc(oid).and_then(|p| match p.own {
                Some(i) => d.result(&d.functions[i]),
                None => Some(format!("{}{}", if p.set { "SETOF " } else { "" }, d.format_type(p.result, None))),
            })),
            F::ArgDefault => {
                let n = usize::try_from(int(1) - 1).unwrap_or(usize::MAX);
                text(function().and_then(|f| f.params.iter().filter(|p| p.mode.is_input()).nth(n)?.default.as_ref().map(|x| x.1.clone())))
            }
            F::TriggerDef => text(d.triggers.iter().find(|t| t.oid == oid).map(|t| d.trigger_def(t.view, t.owner, t.at, pretty_form(1)))),
            F::RuleDef => text(rows::rules(d).into_iter().find(|r| r.0 == oid).and_then(|(_, r)| {
                let x = &d.views[r];
                let relation = d.relation_oid(&x.schema, &x.name);
                Some(format!("CREATE RULE \"_RETURN\" AS\n    ON SELECT TO {}.{} DO INSTEAD {}", quote_ident(&x.schema), quote_ident(&x.name), view(relation)?))
            })),
            F::PartitionKey => text(table().and_then(|t| d.partition_key(t))),
            F::SerialSequence => {
                let oid = d.parse(RegKind::Class, s(0))?;
                let Some(Rel::Table(t)) = d.relation(oid).map(|r| r.is) else {
                    return Err(sql_err("42809", format!("relation \"{}\" is not a table", s(0))));
                };
                let t = &d.tables[t];
                let c = t.column(s(1)).ok_or_else(|| sql_err("42703", format!("column \"{}\" of relation \"{}\" does not exist", s(1), t.name)))?;
                text(t.columns[c].sequence.as_ref().map(|q| format!("{}.{}", quote_ident(&t.schema), quote_ident(q))))
            }
            F::UserById => {
                let found = d.roles.list.iter().find(|r| d.role_oid(r.id) == oid);
                text(Some(found.map_or_else(|| format!("unknown (OID={oid})"), |r| r.name.clone())))
            }
            F::ObjDescription => match self.args.len() {
                1 => Ok(d.comments(oid, None, 0).unwrap_or(Value::Null)),
                _ => match d.relation_oid(PG_CATALOG, s(1)) {
                    0 => Ok(Value::Null),
                    class => Ok(d.comments(oid, Some(class), 0).unwrap_or(Value::Null)),
                },
            },
            F::ColDescription => Ok(d.comments(oid, Some(1259), int(1) as i32).filter(|_| int(1) != 0).unwrap_or(Value::Null)),
            F::SharedDescription => {
                let role = d.roles.list.iter().find(|r| s(1) == "pg_authid" && d.role_oid(r.id) == oid);
                text(role.and_then(|r| r.comment.as_deref()).map(str::to_string))
            }
            F::Visible(class) => Ok(match class {
                Class::Relation => d.relation(oid).map(|r| d.relation_visible(r)),
                Class::Type => d.type_row(oid).map(|t| d.type_visible(t)),
                Class::Proc => d.proc(oid).map(|p| d.proc_visible(p)),
                Class::Operator => match d.operators.iter().find(|o| o.0 == oid) {
                    // widać pierwszy na ścieżce o tym znaku i typach
                    Some((_, o)) => {
                        let same = |x: &Operator, s: &str| x.schema == s && x.name == o.name && x.types() == o.types();
                        let builtin = operators::list().iter().any(|b| b.symbol == o.name && b.types.as_ref() == Some(&o.types()));
                        let first = d.path.iter().find(|s| *s == PG_CATALOG && builtin || d.operators.iter().any(|x| same(&x.1, s)));
                        Some(first == Some(&o.schema))
                    }
                    None => operators::list().iter().any(|b| b.oid == oid).then_some(true),
                },
                Class::TextConfig => d.text_visible(TextKind::Configuration, oid),
                Class::TextDictionary => d.text_visible(TextKind::Dictionary, oid),
                _ => d.collation_name(oid).map(|(schema, _)| d.path.contains(&schema)),
            }
            .map_or(Value::Null, Value::Boolean)),
            F::Nothing => Ok(Value::Null),
            F::No => Ok(Value::Boolean(false)),
            F::Yes => Ok(Value::Boolean(true)),
            F::Size | F::TableSize | F::IndexesSize | F::TotalSize => self.size(cx, relation()),
            F::DatabaseSize => {
                let known = match v[0].as_str() {
                    Some(n) => n == super::super::system::CATALOG || n == "pg_default",
                    None => oid == DATABASE_OID || oid == rows::TABLESPACE,
                };
                if !known {
                    return Err(sql_err("3D000", format!("database \"{}\" does not exist", v[0])));
                }
                let pages = cx.ok_or_else(|| sql_err("0A000", "cannot ask about sizes here"))?.pages(0)?;
                Ok(Value::BigInt(pages as i64 * crate::page::PAGE_SIZE as i64))
            }
            F::Root => {
                let mut top = d.relation(oid).filter(|r| d.parent_of(r) != 0 || d.is_split(r));
                while let Some(up) = top.and_then(|r| d.relation(d.parent_of(r))) {
                    top = Some(up);
                }
                Ok(top.map_or(Value::Null, |r| d.reg(RegKind::Class, r.oid)))
            }
            F::Filenode => Ok(relation().filter(|r| !matches!(r, Rel::View(_) | Rel::Information(_) | Rel::Composite(_))).map_or(Value::Null, |_| Value::Oid(oid))),
            F::Pretty => {
                let whole = match &v[0] {
                    Value::Numeric(_) => cast(v[0].clone(), I8, true)?.as_i64(),
                    n => n.as_i64(),
                };
                text(whole.map(|n| pretty(n.into())))
            }
            F::Bytes => size_bytes(s(0)).map(Value::BigInt),
            F::EncodingName => text(Some(match int(0) {
                6 => "UTF8".into(),
                0 => "SQL_ASCII".into(),
                _ => String::new(),
            })),
            F::EncodingNumber => {
                let plain: String = s(0).chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_lowercase();
                Ok(Value::Integer(match plain.as_str() {
                    "utf8" | "unicode" => 6,
                    "sqlascii" => 0,
                    _ => -1,
                }))
            }
            F::BackendPid => Ok(Value::Integer(std::process::id() as i32)),
            F::StartTime => Ok(Value::Timestamptz(started())),
            F::TempSchema => Ok(Value::Oid(d.path.iter().find(|s| temp::is_temp_schema(s)).map_or(0, |s| d.schema_oid(s)))),
            F::Describe => text(d.describe(oid, int(1) as u32, int(2) as i32)),
            F::LastValue => match relation() {
                Some(Rel::Sequence(i)) => Ok(d.sequences[i].last_value().map_or(Value::Null, Value::BigInt)),
                _ => Err(sql_err("42809", format!("\"{}\" is not a sequence", v[0]))),
            },
            // INSERT, UPDATE i DELETE jako bity 3, 2 i 4
            F::Updatable => Ok(Value::Integer(match relation() {
                Some(Rel::Table(t)) if d.tables[t].materialized.is_none() => 28,
                _ => 0,
            })),
            F::NameOf(kind) => text(Some(match kind {
                RegKind::Class => d.relation(oid).map(|r| format!("{}.{}", quote_ident(&r.schema), quote_ident(&r.name))),
                RegKind::Namespace => d.schemas.iter().find(|x| x.0 == oid).map(|x| x.1.clone()),
                RegKind::Role => d.roles.list.iter().find(|r| d.role_oid(r.id) == oid).map(|r| r.name.clone()),
                RegKind::Type => d.type_row(oid).map(|t| if t.schema == PG_CATALOG { d.format_type(oid, None) } else { d.qualified(false, &t.schema, &t.name) }),
                RegKind::Proc | RegKind::Procedure => d.proc(oid).map(|p| {
                    let args: Vec<_> = p.args.iter().map(|t| d.format_type(*t, None)).collect();
                    format!("{}.{}({})", quote_ident(&p.schema), quote_ident(&p.name), args.join(", "))
                }),
                RegKind::Collation | RegKind::Config | RegKind::Dictionary => None,
            })
            .flatten()),
            F::ColumnOf => {
                let r = d.relation(d.parse(RegKind::Class, s(0))?);
                text(r.and_then(|r| rows::column_name(d, r.is, int(1) as i32)))
            }
            F::DatabaseName => text((oid == DATABASE_OID).then(|| super::super::system::CATALOG.to_string())),
            F::FormatType | F::Partition(_) | F::Column(..) => unreachable!("handled above"),
        }
    }

    /// Kolumna `n` funkcji zwracającej wiersze.
    fn column(&self, set: Set, n: usize, v: &[Value], cx: Subqueries) -> Result<Value> {
        let d = &*self.dump;
        let mut rows: Vec<Vec<Value>> = Vec::new();
        let text = |s: &str| Value::Text(s.into());
        let list = match v.first() {
            Some(Value::Array(a)) => a.elements(),
            _ => &[],
        };
        match set {
            Set::ExpandArray(_) => rows.extend(list.iter().zip(1..).map(|(x, i)| vec![x.clone(), Value::Integer(i)])),
            Set::OptionsToTable => {
                for (name, value) in list.iter().filter_map(Value::as_str).map(|s| s.split_once('=').map_or((s, None), |(n, v)| (n, Some(v)))) {
                    rows.push(vec![text(name), value.map_or(Value::Null, text)]);
                }
            }
            Set::AclExplode => {
                for item in list.iter().filter_map(Value::as_str) {
                    rows.extend(d.explode(item)?);
                }
            }
            Set::Keywords => {
                for (word, code) in parser::keywords() {
                    let (kind, bare) = match code {
                        'R' => ("reserved", !matches!(word, "array" | "as" | "create" | "except" | "fetch" | "for" | "from" | "grant" | "group" | "having" | "intersect" | "into" | "limit" | "offset" | "on" | "order" | "returning" | "to" | "union" | "where" | "window" | "with")),
                        'T' => ("reserved (can be function or type name)", !matches!(word, "isnull" | "notnull" | "overlaps")),
                        'C' => ("unreserved (cannot be function or type name)", !matches!(word, "char" | "character" | "precision")),
                        _ => ("unreserved", true),
                    };
                    let label = if bare { "can be bare label" } else { "requires AS" };
                    rows.push(vec![text(word), Value::Text(code.into()), Value::Boolean(bare), text(kind), text(label)]);
                }
            }
            Set::InputError => {
                let missing = v.iter().any(Value::is_null);
                let e = if missing { None } else { d.input_error(v[0].as_str().unwrap_or_default(), v[1].as_str().unwrap_or_default(), cx)? };
                rows.push(match e {
                    Some(e) => {
                        let some = |s: &Option<String>| s.as_deref().map_or(Value::Null, text);
                        vec![text(&e.message), some(&e.detail), some(&e.hint), text(e.code)]
                    }
                    None => vec![Value::Null; 4],
                });
            }
            Set::Identify => {
                let part = |i: usize| v[i].as_i64().map(|n| n as u32);
                let found = part(0).zip(part(1)).zip(v[2].as_i64()).and_then(|((class, oid), column)| d.identify(class, oid, column as i32));
                rows.push(found.map_or_else(|| vec![Value::Null; 4], |(ty, schema, name, identity)| {
                    let some = |s: Option<String>| s.map_or(Value::Null, Value::Text);
                    vec![text(ty), some(schema), some(name), Value::Text(identity)]
                }));
            }
            Set::SequenceParameters => rows.push(match v[0].as_i64() {
                Some(n) => d.sequence_parameters(n as u32)?,
                None => vec![Value::Null; 7],
            }),
            Set::PartitionTree | Set::PartitionAncestors => {
                let Some(start) = v.first().and_then(Value::as_i64).and_then(|n| d.relation(n as u32)) else { return Ok(empty(self.element(set, n))) };
                let reg = |oid: u32| if oid == 0 { Value::Null } else { d.reg(RegKind::Class, oid) };
                let part = |r: &Relation| d.parent_of(r) != 0 || d.is_split(r);
                if part(start) && set == Set::PartitionAncestors {
                    let mut at = Some(start);
                    while let Some(r) = at {
                        rows.push(vec![reg(r.oid)]);
                        at = d.relation(d.parent_of(r));
                    }
                } else if part(start) {
                    let mut level = vec![(start, 0)];
                    let mut i = 0;
                    while let Some(&(r, depth)) = level.get(i) {
                        i += 1;
                        rows.push(vec![reg(r.oid), reg(d.parent_of(r)), Value::Boolean(!d.is_split(r)), Value::Integer(depth)]);
                        level.extend(d.relations.iter().filter(|x| d.parent_of(x) == r.oid).map(|x| (x, depth + 1)));
                    }
                }
            }
        }
        let items: Vec<Value> = rows.into_iter().map(|mut r| r.swap_remove(n)).collect();
        Ok(Value::Array(Box::new(Array::new(self.element(set, n), items))))
    }

    fn element(&self, set: Set, n: usize) -> DataType {
        match (set, n) {
            (Set::ExpandArray(elem), 0) => elem,
            (Set::ExpandArray(_), _) | (Set::PartitionTree, 3) => I4,
            (Set::AclExplode, 0 | 1) => OID,
            (Set::AclExplode, 3) | (Set::Keywords | Set::PartitionTree, 2) => BOO,
            (Set::PartitionTree | Set::PartitionAncestors, _) => REL,
            (Set::SequenceParameters, 4) => BOO,
            (Set::SequenceParameters, 6) => OID,
            (Set::SequenceParameters, _) => I8,
            _ => TXT,
        }
    }

    fn size(&self, cx: Subqueries, r: Option<Rel>) -> Result<Value> {
        let Some(r) = r else { return Ok(Value::Null) };
        let d = &*self.dump;
        let indexes = || match r {
            Rel::Table(t) => (0..d.tables[t].indexes.len()).try_fold(0, |n, i| Ok::<_, crate::error::Error>(n + d.root_pages(cx, Rel::Index(t, i))?)),
            _ => Ok(0),
        };
        Ok(Value::BigInt(match self.f {
            F::IndexesSize => indexes()?,
            F::TotalSize => d.root_pages(cx, r)? + indexes()?,
            _ => d.root_pages(cx, r)?,
        }))
    }

    fn partition(&self, at: usize, row: &[Value], cx: Subqueries) -> Result<Value> {
        // jak przy całym wierszu tabeli po stronie NULL-i złączenia: same NULL-e = nie ma wiersza
        let d = &*self.dump;
        let Some(mut t) = d.tables.get(at) else { return Ok(Value::Null) };
        if row.iter().all(Value::is_null) && t.scheme.is_none() {
            return Ok(Value::Null);
        }
        while let Some(s) = &t.scheme {
            let next = s.route(row, cx)?.map(|i| &s.children[i]);
            match next.and_then(|c| d.tables.iter().find(|x| x.same_as(&c.schema, &c.name))) {
                Some(x) => t = x,
                None => return Ok(Value::Null),
            }
        }
        Ok(Value::Oid(d.relation_oid(&t.schema, &t.name)))
    }
}

fn empty(elem: DataType) -> Value {
    Value::Array(Box::new(Array::new(elem, Vec::new())))
}

impl Dump {
    /// Numer tabeli (indeksu), której ta jest partycją; 0 = nie jest.
    pub(super) fn parent_of(&self, r: &Relation) -> u32 {
        if let Rel::Table(i) = r.is {
            return self.tables[i].parent.as_deref().map_or(0, |(s, n)| self.relation_oid(s, n));
        }
        let Some((t, ix)) = self.index(r.is) else { return 0 };
        let up = ix.map_or(t.pk_parent.as_ref(), |ix| ix.parent.as_ref());
        up.zip(t.parent.as_ref()).map_or(0, |(n, p)| self.relation_oid(&p.0, n))
    }

    fn is_split(&self, r: &Relation) -> bool {
        matches!(r.is, Rel::Table(i) | Rel::Key(i) | Rel::Index(i, _) if self.tables[i].scheme.is_some())
    }

    /// Jeden `aclitem` (`rola=arw*/nadający`) jako wiersze `aclexplode`.
    fn explode(&self, item: &str) -> Result<Vec<Vec<Value>>> {
        let bad = || sql_err("22P02", format!("invalid input syntax for type aclitem: \"{item}\""));
        let (head, grantor) = item.rsplit_once('/').ok_or_else(bad)?;
        let (grantee, letters) = head.rsplit_once('=').ok_or_else(bad)?;
        let role = |name: &str| match name {
            "" => Ok(0),
            n => self.parse(RegKind::Role, n),
        };
        let (grantor, grantee) = (role(grantor)?, role(grantee)?);
        let mut out: Vec<Vec<Value>> = Vec::new();
        for c in letters.chars() {
            let word = match c {
                '*' => {
                    *out.last_mut().and_then(|r| r.last_mut()).ok_or_else(bad)? = Value::Boolean(true);
                    continue;
                }
                'a' => "INSERT",
                'r' => "SELECT",
                'w' => "UPDATE",
                'd' => "DELETE",
                'D' => "TRUNCATE",
                'x' => "REFERENCES",
                't' => "TRIGGER",
                'X' => "EXECUTE",
                'U' => "USAGE",
                'C' => "CREATE",
                'T' => "TEMPORARY",
                'c' => "CONNECT",
                's' => "SET",
                'A' => "ALTER SYSTEM",
                'm' => "MAINTAIN",
                _ => return Err(bad()),
            };
            out.push(vec![Value::Oid(grantor), Value::Oid(grantee), Value::Text(word.into()), Value::Boolean(false)]);
        }
        Ok(out)
    }
}
