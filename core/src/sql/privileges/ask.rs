//! `has_table_privilege` i podobne funkcje. Nazwa obiektu jest zwykłym tekstem i bywa znana dopiero przy liczeniu wiersza, gdy źródło stron
//! może być zajęte, dlatego spis obiektów ([`Directory`]) powstaje przy wiązaniu. Należy do tej samej wersji schematu co plan.

use std::collections::BTreeMap;

use super::super::ast::{FunctionRef, ObjectName, RoutineKind, TypeName};
use super::super::routine::{self, Function};
use super::super::types::DataType;
use super::super::{parser, temp};
use super::*;
use crate::error::unknown_type;

/// O jaki obiekt pyta funkcja.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ask {
    Table,
    Column,
    AnyColumn,
    Schema,
    Sequence,
    Function,
    Database,
    Type,
    /// `row_security_active(tabela)`: czy polityki ograniczają rolę, która pyta.
    RowSecurity,
}

impl Ask {
    pub fn named(name: &str) -> Option<Ask> {
        Some(match name {
            "has_table_privilege" => Ask::Table,
            "has_column_privilege" => Ask::Column,
            "has_any_column_privilege" => Ask::AnyColumn,
            "has_schema_privilege" => Ask::Schema,
            "has_sequence_privilege" => Ask::Sequence,
            "has_function_privilege" => Ask::Function,
            "has_database_privilege" => Ask::Database,
            "has_type_privilege" => Ask::Type,
            "row_security_active" => Ask::RowSecurity,
            _ => return None,
        })
    }

    /// Liczba argumentów bez roli.
    pub fn arguments(self) -> usize {
        match self {
            Ask::RowSecurity => 1,
            Ask::Column => 3,
            _ => 2,
        }
    }

    /// Czy funkcja przyjmuje tyle argumentów? Rola na początku jest nieobowiązkowa.
    pub fn takes(self, count: usize) -> bool {
        count == self.arguments() || self != Ask::RowSecurity && count == self.arguments() + 1
    }

    /// Prawa, o które wolno pytać.
    fn rights(self) -> u16 {
        match self {
            Ask::Table => Kind::Table.all(),
            Ask::Column | Ask::AnyColumn => COLUMN,
            Ask::Schema => Kind::Schema.all(),
            Ask::Sequence => Kind::Sequence.all(),
            Ask::Function => EXECUTE,
            Ask::Database => Kind::Database.all(),
            Ask::Type => USAGE,
            Ask::RowSecurity => 0,
        }
    }
}

type Pair = (String, String);

/// Obiekty, o które może zapytać jedna z funkcji.
#[derive(Debug, Default)]
pub struct Directory {
    roles: Arc<Roles>,
    access: Arc<AccessMap>,
    path: Vec<String>,
    schemas: Vec<String>,
    relations: BTreeMap<Pair, (Object, Vec<String>)>,
    /// Klucze tabel z włączonymi politykami i to, czy dotyczą także właściciela.
    secured: BTreeMap<Vec<u8>, bool>,
    /// Schemat, nazwa i typy argumentów (same opisy funkcji trzymałyby wyrażenia, a z nimi ten spis).
    functions: Vec<(String, String, Vec<DataType>, Object)>,
    types: BTreeMap<Pair, (DataType, Object)>,
}

impl Directory {
    pub fn load(p: &mut dyn PageRead, ask: Ask, known: Known, path: &[String]) -> Result<Directory> {
        let mut d = Directory { roles: known.0, access: known.1, path: path.to_vec(), schemas: catalog::load_schemas(&mut *p)?, ..Directory::default() };
        match ask {
            Ask::Table | Ask::Column | Ask::AnyColumn | Ask::Sequence | Ask::RowSecurity => {
                for s in catalog::load_sequences(&mut *p)? {
                    d.relations.insert((s.schema.clone(), s.name.clone()), (Object::sequence(&s.schema, &s.name), Vec::new()));
                }
                for v in catalog::load_all_views(&mut *p)? {
                    let columns = v.columns.iter().map(|c| c.name.clone()).collect();
                    d.relations.insert((v.schema.clone(), v.name.clone()), (Object::view(&v), columns));
                }
                for t in catalog::load_all_unbound(&mut *p)? {
                    let columns = t.columns.iter().map(|c| c.name.clone()).collect();
                    if t.row_security {
                        d.secured.insert(Object::table(&t).key, t.force_security);
                    }
                    d.relations.insert((t.schema.clone(), t.name.clone()), (Object::table(&t), columns));
                }
            }
            Ask::Function | Ask::Type => {
                let catalog::Types { enums, domains, composites, ranges, bases, .. } = catalog::load_all_types(&mut *p)?;
                let all = enums.iter().map(|e| (&e.schema, &e.name, DataType::Enum(e.id), Kind::Type));
                let all = all.chain(domains.iter().map(|e| (&e.schema, &e.name, DataType::Domain(e.id), Kind::Domain)));
                let all = all.chain(composites.iter().map(|e| (&e.schema, &e.name, DataType::Composite(e.id), Kind::Type)));
                d.types = all.map(|(s, n, ty, kind)| ((s.clone(), n.clone()), (ty, Object::type_at(kind, s, n)))).collect();
                d.types.extend(bases.iter().map(|b| ((b.schema.clone(), b.kind.name().into()), (DataType::Base(b.kind), Object::type_at(Kind::Type, &b.schema, b.kind.name())))));
                for r in ranges {
                    for multi in [false, true] {
                        d.types.insert((r.schema_of(multi).into(), r.name_of(multi).into()), (r.data_type(multi), Object::range(&r, multi)));
                    }
                }
                if ask == Ask::Function {
                    let types = |f: &Function| f.vars.list.iter().map(|v| v.1).collect();
                    d.functions = catalog::load_all_functions(p)?.iter().map(|f| (f.schema.clone(), f.name().to_string(), types(f), Object::function(f))).collect();
                }
            }
            Ask::Schema | Ask::Database => {}
        }
        Ok(d)
    }

    fn enters(&self, schema: &str) -> bool {
        temp::is_temp_schema(schema) || self.access.rights(&self.roles, acting().current, &Object::schema(schema)) & USAGE != 0
    }

    /// Pierwszy obiekt o tej nazwie na ścieżce albo w podanym schemacie.
    fn find<T>(&self, name: &ObjectName, get: impl Fn(&str) -> Option<T>) -> Result<Option<T>> {
        match temp::real(name.schema_str(), &self.path) {
            Some(s) if !self.schemas.iter().any(|x| x == s) => Err(sql_err("3F000", format!("schema \"{s}\" does not exist"))),
            Some(s) if !self.enters(s) => Err(denied(&Object::schema(s))),
            Some(s) => Ok(get(s)),
            None => Ok(self.path.iter().filter(|s| !temp::skipped(s) && self.enters(s)).find_map(|s| get(s))),
        }
    }

    fn relation(&self, text: &str) -> Result<(Object, Vec<String>)> {
        let name = parser::parse_name(text)?;
        let found = self.find(&name, |s| self.relations.get(&(s.to_string(), name.name.text.clone())).cloned())?;
        found.ok_or_else(|| {
            let shown = name.schema_str().map_or_else(|| name.name.text.clone(), |s| format!("{s}.{}", name.name.text));
            sql_err("42P01", format!("relation \"{shown}\" does not exist"))
        })
    }

    fn data_type(&self, t: &TypeName) -> Result<(DataType, Option<Object>)> {
        match t {
            TypeName::Builtin(d) => Ok((d.general(), None)),
            TypeName::Custom { name, array } => {
                let found = self.find(name, |s| self.types.get(&(s.to_string(), name.name.text.clone())).cloned())?;
                let Some(found) = found else {
                    return TypeName::geometric(name, *array).map(|d| (d, None)).ok_or_else(|| without_position(unknown_type(name)));
                };
                Ok((if *array { found.0.array_of() } else { found.0 }, Some(found.1)))
            }
        }
    }

    /// `None` = funkcja wbudowana, którą może wołać każdy.
    fn function(&self, text: &str) -> Result<Option<Object>> {
        let f = parser::parse_signature(text)?;
        let args = f.args.iter().flatten().map(|t| Ok(self.data_type(t)?.0)).collect::<Result<Vec<_>>>()?;
        let name = &f.name.name.text;
        let builtin = f.name.schema_str().is_none_or(|s| s == "pg_catalog") && routine::is_builtin(name);
        if f.name.schema_str() == Some("pg_catalog") && builtin {
            return Ok(None);
        }
        let found = self.find(&f.name, |s| self.functions.iter().find(|g| g.0 == s && g.1 == *name && g.2 == args).map(|g| g.3.clone()))?;
        match found {
            Some(o) => Ok(Some(o)),
            None if builtin => Ok(None),
            None => Err(missing(&f, text)),
        }
    }

    /// Odpowiedź na `has_*_privilege`; `args` bez roli.
    pub fn answer(&self, ask: Ask, who: Option<&str>, args: &[String]) -> Result<bool> {
        let who = match who {
            None => acting().current,
            Some("public") => PUBLIC,
            Some(n) => self.roles.by_name(n).map(|r| r.id).ok_or_else(|| super::super::roles::unknown(n))?,
        };
        let name = args[0].as_str();
        if ask == Ask::RowSecurity {
            let o = self.relation(name)?.0;
            let limited = |force: &bool| !self.roles.has(who, super::super::roles::BYPASSRLS) && (*force || !self.access.owns(&self.roles, who, &o));
            return Ok(self.secured.get(&o.key).is_some_and(limited));
        }
        let mut column = None;
        // `None` = obiekt wbudowany, z którego może korzystać każdy, ale nikt nie nadaje do niego praw
        let object = match ask {
            Ask::Table | Ask::AnyColumn | Ask::RowSecurity => Some(self.relation(name)?.0),
            Ask::Column => {
                let (o, columns) = self.relation(name)?;
                let c = &args[1];
                if !columns.contains(c) {
                    return Err(sql_err("42703", format!("column \"{c}\" of relation \"{}\" does not exist", o.name)));
                }
                column = Some(c.as_str());
                Some(o)
            }
            Ask::Sequence => match self.relation(name)?.0 {
                o if o.kind == Kind::Sequence => Some(o),
                o => return Err(sql_err("42809", format!("\"{}\" is not a sequence", o.name))),
            },
            Ask::Schema if matches!(name, "pg_catalog" | "information_schema") => None,
            Ask::Schema => match self.schemas.iter().any(|s| s == name) {
                true => Some(Object::schema(name)),
                false => return Err(sql_err("3F000", format!("schema \"{name}\" does not exist"))),
            },
            Ask::Database if name == super::super::system::CATALOG => Some(Object::database()),
            Ask::Database => return Err(sql_err("3D000", format!("database \"{name}\" does not exist"))),
            Ask::Function => self.function(name)?,
            Ask::Type => self.data_type(&parser::parse_type(name)?)?.1,
        };
        let mut any = false;
        for wanted in args[args.len() - 1].split(',') {
            let wanted = wanted.trim();
            let upper = wanted.to_uppercase();
            let base = upper.strip_suffix(" WITH GRANT OPTION");
            let base_name = base.unwrap_or(&upper);
            let bit = NAMES.iter().find(|n| n.0 == base_name).map(|n| n.1).or((base_name == "TEMP").then_some(TEMP));
            let Some(bit) = bit.filter(|b| ask.rights() & b != 0) else {
                return Err(sql_err("22023", format!("unrecognized privilege type: \"{wanted}\"")));
            };
            let superuser = who != PUBLIC && self.roles.is_superuser(who);
            let held = match (&object, base.is_some()) {
                (None, true) => if superuser { u16::MAX } else { 0 },
                (None, false) => if superuser { u16::MAX } else { USAGE | EXECUTE },
                (Some(o), true) if ask == Ask::AnyColumn => self.access.grantable_any(&self.roles, who, o),
                (Some(o), true) => self.access.grantable(&self.roles, who, o, column),
                (Some(o), false) => match column {
                    Some(c) => self.access.column_rights(&self.roles, who, o, c),
                    None if ask == Ask::AnyColumn => self.access.any_column(&self.roles, who, o),
                    None => self.access.rights(&self.roles, who, o),
                },
            };
            any |= held & bit != 0;
        }
        Ok(any)
    }
}

fn missing(f: &FunctionRef, text: &str) -> Error {
    match &f.args {
        Some(_) => sql_err("42883", format!("function \"{text}\" does not exist")),
        None => without_position(routine::missing(f, RoutineKind::Function)),
    }
}

/// Miejsce błędu dotyczy tekstu z nazwą, a nie zapytania.
fn without_position(mut e: Error) -> Error {
    if let Error::Sql(s) = &mut e {
        s.position = None;
    }
    e
}
