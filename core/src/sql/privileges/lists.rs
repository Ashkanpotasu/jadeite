//! Uprawnienia w `information_schema`: które wiersze widzi bieżąca rola (jak w PostgreSQL: tylko obiekty, do których ma jakieś prawo)
//! oraz tabele `*_privileges` i `role_*_grants`.

use std::collections::BTreeSet;

use super::super::catalog::{self, Column, Table, View};
use super::super::domain::DomainDef;
use super::super::system::{full, text, yes};
use super::super::temp;
use super::super::types::Value;
use super::*;

/// Prawa, o których wie standard SQL (bez `MAINTAIN`).
const TABLE: u16 = SELECT | CHANGE;
/// To samo bez `SELECT`: samo czytanie danych nie pokazuje ograniczeń ani wyzwalaczy.
const CHANGE: u16 = INSERT | UPDATE | DELETE | TRUNCATE | REFERENCES | TRIGGER;

/// Role, uprawnienia i pytający.
pub struct Seen {
    pub roles: Roles,
    access: AccessMap,
    me: u32,
}

impl Seen {
    pub fn load(p: &mut dyn PageRead) -> Result<Seen> {
        Ok(Seen { roles: super::super::roles::load(&mut *p)?, access: load(p)?, me: acting().current })
    }

    pub fn owns(&self, o: &Object) -> bool {
        self.access.owns(&self.roles, self.me, o)
    }

    pub fn owner(&self, o: &Object) -> Result<Value> {
        Ok(text(self.roles.name_of(self.access.owner(o))?))
    }

    /// Właściciel albo ktoś z choć jednym prawem z `rights` (do całości albo do którejś kolumny).
    fn any(&self, o: &Object, rights: u16) -> bool {
        self.owns(o) || self.access.any_column(&self.roles, self.me, o) & rights != 0
    }

    fn column(&self, o: &Object, column: &Value, rights: u16) -> bool {
        self.owns(o) || self.access.column_rights(&self.roles, self.me, o, column.as_str().unwrap_or_default()) & rights != 0
    }

    pub fn schema(&self, name: &str) -> bool {
        self.any(&Object::schema(name), CREATE | USAGE)
    }

    /// Usuwa z tabeli systemowej `name` wiersze, których rola nie powinna widzieć, i treści widoczne tylko dla właściciela.
    pub fn filter(&self, p: &mut dyn PageRead, name: &str, views: &[View], domains: &[DomainDef], rows: &mut Vec<Vec<Value>>) -> Result<()> {
        if self.roles.is_superuser(self.me) {
            return Ok(());
        }
        let cell = |r: &[Value], i: usize| r[i].as_str().unwrap_or_default().to_string();
        let relation = |r: &[Value], i: usize| {
            let (schema, name) = (cell(r, i), cell(r, i + 1));
            match views.iter().find(|v| v.schema == schema && v.name == name) {
                Some(v) => Object::view(v),
                None => Object { kind: Kind::Table, key: catalog::table_key(&schema, &name), name },
            }
        };
        let user_type = |r: &[Value], i: usize| {
            let (schema, name) = (cell(r, i), cell(r, i + 1));
            let kind = if domains.iter().any(|d| d.schema == schema && d.name == name) { Kind::Domain } else { Kind::Type };
            Object::type_at(kind, &schema, &name)
        };
        match name {
            "tables" | "views" => rows.retain_mut(|r| {
                let o = relation(r, 1);
                if name == "views" && !self.owns(&o) {
                    r[3] = Value::Null;
                }
                self.any(&o, TABLE)
            }),
            "columns" => rows.retain(|r| self.column(&relation(r, 1), &r[3], COLUMN)),
            "key_column_usage" => rows.retain(|r| self.column(&relation(r, 4), &r[6], COLUMN)),
            "triggered_update_columns" => rows.retain(|r| self.column(&relation(r, 4), &r[6], COLUMN & !SELECT)),
            "table_constraints" => rows.retain(|r| self.any(&relation(r, 4), CHANGE)),
            "triggers" => rows.retain_mut(|r| {
                let o = relation(r, 5);
                if !self.owns(&o) {
                    r[8] = Value::Null;
                }
                self.any(&o, CHANGE)
            }),
            "constraint_column_usage" | "column_column_usage" => rows.retain(|r| self.owns(&relation(r, 1))),
            "view_table_usage" | "view_column_usage" => rows.retain(|r| self.owns(&relation(r, 4))),
            "domains" | "attributes" | "user_defined_types" => rows.retain(|r| self.any(&user_type(r, 1), USAGE)),
            "domain_constraints" => rows.retain(|r| self.any(&user_type(r, 4), USAGE)),
            "column_domain_usage" => rows.retain(|r| self.owns(&user_type(r, 1))),
            "sequences" => rows.retain(|r| self.any(&Object::sequence(&cell(r, 1), &cell(r, 2)), SELECT | UPDATE | USAGE)),
            "routines" | "parameters" => {
                let functions: BTreeMap<_, _> = catalog::load_all_functions(p)?.iter().map(|f| ((f.schema.clone(), f.signature()), Object::function(f))).collect();
                let secret = if name == "routines" { 12 } else { 12.min(rows.first().map_or(0, |r| r.len() - 1)) };
                rows.retain_mut(|r| {
                    let Some(o) = functions.get(&(cell(r, 1), cell(r, 2))) else { return false };
                    if !self.owns(o) {
                        r[secret] = Value::Null;
                    }
                    self.any(o, EXECUTE)
                });
            }
            _ => {}
        }
        Ok(())
    }

    /// Nadania obiektu widoczne dla roli: (kto, komu, prawa, które wolno nadawać dalej).
    fn visible(&self, o: &Object, list: &[Grant], with_public: bool) -> Result<Vec<(Value, Value, u16, u16)>> {
        let owner = self.access.owner(o);
        let enabled = |id: u32| id != PUBLIC && self.roles.can(self.me, id, Via::Usage);
        let mut out = Vec::new();
        for g in list {
            if !enabled(g.grantor) && !enabled(g.grantee) && !(with_public && g.grantee == PUBLIC) {
                continue;
            }
            let options = if g.grantee != PUBLIC && self.roles.can(g.grantee, owner, Via::Usage) { u16::MAX } else { g.options };
            let grantee = if g.grantee == PUBLIC { "PUBLIC" } else { self.roles.name_of(g.grantee)? };
            out.push((text(self.roles.name_of(g.grantor)?), text(grantee), g.privs, options));
        }
        Ok(out)
    }

    /// Wiersze `*_privileges` (z nadaniami dla PUBLIC) i `role_*_grants` (bez nich).
    pub fn privileges(&self, p: &mut dyn PageRead, name: &str, tables: &[Table], views: &[View], search_path: &[String]) -> Result<Vec<Vec<Value>>> {
        let with_public = !name.starts_with("role_");
        let seen = |schema: &str| temp::visible(schema, search_path);
        let mut rows = Vec::new();
        let mut add = |o: &Object, list: &[Grant], allowed: u16, middle: &[Value], after: &dyn Fn(u16) -> Option<Value>| -> Result<()> {
            for (grantor, grantee, privs, options) in self.visible(o, list, with_public)? {
                for &(privilege, bit) in NAMES.iter().filter(|(_, bit)| privs & allowed & bit != 0) {
                    let mut row = vec![grantor.clone(), grantee.clone()];
                    row.extend_from_slice(middle);
                    row.extend([text(if matches!(o.kind, Kind::Type) { "TYPE USAGE" } else { privilege }), yes(options & bit != 0)]);
                    row.extend(after(bit));
                    rows.push(row);
                }
            }
            Ok(())
        };
        let none = |_: u16| None;
        let relations = tables.iter().filter(|t| t.materialized.is_none()).map(|t| (Object::table(t), &t.schema, t.columns.iter().map(|c: &Column| &c.name).collect()));
        let relations = relations.chain(views.iter().map(|v| (Object::view(v), &v.schema, v.columns.iter().map(|c| &c.name).collect::<Vec<_>>())));
        match name {
            "table_privileges" | "role_table_grants" => {
                for (o, schema, _) in relations {
                    // `with_hierarchy`: prawo do tabel dziedziczących, w PostgreSQL ma je zawsze SELECT
                    add(&o, &self.access.of(&o).grants(&o), TABLE, &full(schema, &o.name), &|bit| Some(yes(bit == SELECT)))?;
                }
            }
            "column_privileges" | "role_column_grants" => {
                for (o, schema, columns) in relations {
                    let access = self.access.of(&o);
                    for c in columns {
                        let mut list = access.grants(&o);
                        list.extend(access.columns.get(c).into_iter().flatten());
                        add(&o, &list, COLUMN, &[&full(schema, &o.name)[..], &[text(c)]].concat(), &none)?;
                    }
                }
            }
            "routine_privileges" | "role_routine_grants" => {
                for f in catalog::load_all_functions(p)? {
                    let o = Object::function(&f);
                    add(&o, &self.access.of(&o).grants(&o), EXECUTE, &[full(&f.schema, &f.signature()), full(&f.schema, f.name())].concat(), &none)?;
                }
            }
            "udt_privileges" | "role_udt_grants" => {
                for c in catalog::load_all_types(p)?.composites {
                    let o = Object::type_at(Kind::Type, &c.schema, &c.name);
                    add(&o, &self.access.of(&o).grants(&o), USAGE, &full(&c.schema, &c.name), &none)?;
                }
            }
            _ => {
                for d in catalog::load_all_types(p)?.domains {
                    let o = Object::type_at(Kind::Domain, &d.schema, &d.name);
                    add(&o, &self.access.of(&o).grants(&o), USAGE, &[&full(&d.schema, &d.name)[..], &[text("DOMAIN")]].concat(), &none)?;
                }
                for s in catalog::load_sequences(p)?.iter().filter(|s| seen(&s.schema)) {
                    let o = Object::sequence(&s.schema, &s.name);
                    add(&o, &self.access.of(&o).grants(&o), USAGE, &[&full(&s.schema, &s.name)[..], &[text("SEQUENCE")]].concat(), &none)?;
                }
            }
        }
        // prawo do kolumny może wynikać z dwóch nadań naraz: całej tabeli i samej kolumny
        let mut known = BTreeSet::new();
        rows.retain(|r| known.insert(r.iter().map(|v| v.as_str().unwrap_or_default().to_string()).collect::<Vec<_>>()));
        Ok(rows)
    }
}

/// Kolumny tabel z tego pliku; `None` = to nie jest żadna z nich.
pub fn columns(name: &str) -> Option<&'static str> {
    const TABLES: &str = "grantor grantee table_catalog table_schema table_name privilege_type is_grantable with_hierarchy";
    const COLUMNS: &str = "grantor grantee table_catalog table_schema table_name column_name privilege_type is_grantable";
    const ROUTINES: &str = "grantor grantee specific_catalog specific_schema specific_name routine_catalog routine_schema routine_name privilege_type is_grantable";
    const TYPES: &str = "grantor grantee udt_catalog udt_schema udt_name privilege_type is_grantable";
    const USAGES: &str = "grantor grantee object_catalog object_schema object_name object_type privilege_type is_grantable";
    Some(match name {
        "table_privileges" | "role_table_grants" => TABLES,
        "column_privileges" | "role_column_grants" => COLUMNS,
        "routine_privileges" | "role_routine_grants" => ROUTINES,
        "udt_privileges" | "role_udt_grants" => TYPES,
        "usage_privileges" | "role_usage_grants" => USAGES,
        _ => return None,
    })
}
