//! `COMMENT ON` (0.10.0, 22e). Komentarz leży w opisie obiektu w katalogu, więc zmiana nazwy, przeniesienie do innego schematu, przebudowa
//! tabeli i `DROP` nie potrzebują osobnego kodu: nowy opis powstaje z kopii starego. Sterownik JDBC czyta wszystkie komentarze z ukrytej
//! tabeli `information_schema.comments` ([`rows`]).

use super::tsobject;
use super::ast::{CommentOn, ObjectName};
use super::base_type::BaseDef;
use super::catalog::{self, Comment, Sequence, Table, UserType, View};
use super::collation;
use super::ddl;
use super::exec::Env;
use super::operator;
use super::routine;
use super::temp;
use super::types::Value;
use super::view;
use crate::error::{Error, Result, sql_err_at};
use crate::pager::{PageRead, WriteView};

pub fn set(w: &mut WriteView, env: Env, on: &CommentOn, text: Option<&str>) -> Result<()> {
    let text: Comment = text.map(Into::into);
    match on {
        CommentOn::Table(n) => {
            let mut t = relation(w, env, n)?.table(false).ok_or_else(|| view::not_a(&n.name, "table"))?;
            t.comment = text;
            catalog::save_table(w, &t)
        }
        CommentOn::MatView(n) => {
            let mut t = relation(w, env, n)?.table(true).ok_or_else(|| view::not_a(&n.name, "materialized view"))?;
            t.comment = text;
            catalog::save_table(w, &t)
        }
        CommentOn::View(n) => {
            let Relation::View(mut v) = relation(w, env, n)? else { return Err(view::not_a(&n.name, "view")) };
            v.comment = text;
            catalog::save_view(w, &v)
        }
        CommentOn::Column(n, column) if let Some(UserType::Composite(def)) = composite(w, env, n)? => {
            let mut def = (*def).clone();
            let missing = || sql_err_at("42703", format!("column \"{}\" of relation \"{}\" does not exist", column.text, def.name), column.pos);
            let i = def.position(&column.text).ok_or_else(missing)?;
            def.attributes[i].comment = text;
            catalog::save_composite(w, &def)?;
            ddl::refresh_types(w, env)
        }
        CommentOn::Column(n, column) => match relation(w, env, n)? {
            Relation::Table(mut t) => {
                let c = ddl::column(&t, column)?;
                t.columns[c].comment = text;
                catalog::save_table(w, &t)
            }
            Relation::View(mut v) => {
                let missing = || sql_err_at("42703", format!("column \"{}\" of relation \"{}\" does not exist", column.text, v.name), column.pos);
                let c = v.columns.iter().position(|c| c.name == column.text).ok_or_else(missing)?;
                v.column_comments[c] = text;
                catalog::save_view(w, &v)
            }
            other => {
                let what = if let Relation::Index(..) = other { "indexes" } else { "sequences" };
                Err(sql_err_at("42809", format!("cannot set comment on relation \"{}\"", n.name.text), n.pos())
                    .with_detail(format!("This operation is not supported for {what}.")))
            }
        },
        CommentOn::Index(n) => {
            let Relation::Index(mut t) = relation(w, env, n)? else { return Err(view::not_a(&n.name, "index")) };
            match t.indexes.iter_mut().find(|ix| ix.name == n.name.text) {
                Some(ix) => ix.comment = text,
                None => t.pk_comments[0] = text,
            }
            catalog::save_table(w, &t)
        }
        CommentOn::Sequence(n) => {
            let Relation::Sequence(mut s) = relation(w, env, n)? else { return Err(view::not_a(&n.name, "sequence")) };
            s.comment = text;
            catalog::save_sequence_entry(w, &s)
        }
        CommentOn::Constraint(name, n) => {
            let missing = |relation: &str| sql_err_at("42704", format!("constraint \"{}\" for table \"{relation}\" does not exist", name.text), name.pos);
            let mut t = match relation(w, env, n)? {
                Relation::Table(t) => t,
                Relation::View(v) => return Err(missing(&v.name)),
                _ => return Err(view::not_a(&n.name, "table")),
            };
            let checks = t.checks.iter_mut().filter(|c| c.name == name.text).map(|c| &mut c.comment);
            let foreign = t.foreign.iter_mut().filter(|f| f.name == name.text).map(|f| &mut f.comment);
            let unique = t.indexes.iter_mut().filter(|ix| ix.constraint && ix.name == name.text).map(|ix| &mut ix.constraint_comment);
            let is_key = !t.primary_key.is_empty() && t.pk_name == name.text;
            let key = is_key.then_some(&mut t.pk_comments[1]);
            match checks.chain(foreign).chain(unique).chain(key).next() {
                Some(slot) => *slot = text,
                None => return Err(missing(&t.name)),
            }
            catalog::save_table(w, &t)
        }
        CommentOn::Trigger(name, n) => {
            let missing = |relation: &str| sql_err_at("42704", format!("trigger \"{}\" for table \"{relation}\" does not exist", name.text), name.pos);
            match relation(w, env, n)? {
                Relation::Table(mut t) => {
                    match t.triggers.iter_mut().find(|tr| tr.name == name.text) {
                        Some(tr) => tr.comment = text,
                        None => return Err(missing(&t.name)),
                    }
                    catalog::save_table(w, &t)
                }
                Relation::View(mut v) => {
                    match v.triggers.iter_mut().find(|tr| tr.name == name.text) {
                        Some(tr) => tr.comment = text,
                        None => return Err(missing(&v.name)),
                    }
                    catalog::save_view(w, &v)
                }
                _ => Err(view::not_a(&n.name, "table")),
            }
        }
        CommentOn::Schema(n) => {
            let s = temp::real(Some(&n.text), env.search_path()).unwrap_or(&n.text);
            if catalog::is_reserved_schema(s) {
                return Err(sql_err_at("0A000", format!("cannot set a comment on system schema \"{}\"", n.text), n.pos));
            }
            if !catalog::schema_exists(&mut *w, s)? {
                return Err(sql_err_at("3F000", format!("schema \"{}\" does not exist", n.text), n.pos));
            }
            catalog::comment_schema(w, s, &text)
        }
        CommentOn::Type(n) => {
            match user_type(w, env, n)? {
                UserType::Enum(def) => {
                    let mut def = (*def).clone();
                    def.comment = text;
                    catalog::save_enum(w, &def)?;
                }
                UserType::Domain(def) => {
                    let mut def = (*def).clone();
                    def.comment = text;
                    catalog::save_domain(w, &def)?;
                }
                UserType::Composite(def) => {
                    let mut def = (*def).clone();
                    def.comment = text;
                    catalog::save_composite(w, &def)?;
                }
                UserType::Range(def) => {
                    let mut def = (*def).clone();
                    def.comment = text;
                    catalog::save_range(w, &def)?;
                }
                UserType::Multirange(def) => {
                    let mut def = (*def).clone();
                    def.multi_comment = text;
                    catalog::save_range(w, &def)?;
                }
                UserType::Base(def) => catalog::save_base(w, &BaseDef { comment: text, ..(*def).clone() })?,
            }
            ddl::refresh_types(w, env)
        }
        CommentOn::Domain(n) => {
            let mut def = domain(w, env, n)?;
            def.comment = text;
            catalog::save_domain(w, &def)?;
            ddl::refresh_types(w, env)
        }
        CommentOn::DomainConstraint(name, n) => {
            let mut def = domain(w, env, n)?;
            let Some(check) = def.checks.iter_mut().find(|c| c.name == name.text) else {
                return Err(sql_err_at("42704", format!("constraint \"{}\" for domain {} does not exist", name.text, def.name), name.pos));
            };
            check.comment = text;
            catalog::save_domain(w, &def)?;
            ddl::refresh_types(w, env)
        }
        CommentOn::Collation(n) => {
            let unknown = || collation::unknown(&n.name);
            let found = env.shared.objects.resolve_collation(&mut *w, true, env.search_path(), n)?.ok_or_else(unknown)?;
            if found.schema == "pg_catalog" {
                return Err(sql_err_at("0A000", format!("cannot set a comment on built-in collation \"{}\"", n.name.text), n.pos()));
            }
            let mut def = catalog::load_collation(&mut *w, &found.schema, &found.name)?.ok_or_else(unknown)?;
            def.comment = text;
            catalog::save_collation(w, &def)
        }
        CommentOn::Policy(name, table) => super::policy::comment(w, env, name, table, text),
        CommentOn::Role(role) => super::roles::change::comment(w, env, role, text),
        CommentOn::Extension(name) => super::extension::comment(w, name, text),
        CommentOn::Routine(target, kind) => {
            let mut f = routine::resolve_target(w, env, target, *kind)?.ok_or_else(|| routine::missing(target, *kind))?;
            f.comment = text;
            catalog::save_function(w, &f)
        }
        CommentOn::Text(what, n) => {
            tsobject::required(w, env, *what, n)?.with_comment(text).save(w)?;
            ddl::refresh_types(w, env)
        }
        CommentOn::Operator(target) => {
            let mut o = operator::required(w, env, target)?;
            o.comment = text;
            operator::save(w, &o)
        }
    }
}

/// Czy obiekt instrukcji istnieje? Z `if_exists` jego brak nie jest błędem.
pub fn require(w: &mut WriteView, env: Env, on: &CommentOn, if_exists: bool) -> Result<bool> {
    match found(w, env, on) {
        Err(Error::Sql(e)) if if_exists && matches!(e.code, "42P01" | "42704" | "42883" | "3F000") => Ok(false),
        r => r.map(|()| true),
    }
}

fn found(w: &mut WriteView, env: Env, on: &CommentOn) -> Result<()> {
    let is = |ok: bool, n: &ObjectName, what: &str| if ok { Ok(()) } else { Err(view::not_a(&n.name, what)) };
    match on {
        CommentOn::Table(n) => is(relation(w, env, n)?.table(false).is_some(), n, "table"),
        CommentOn::MatView(n) => is(relation(w, env, n)?.table(true).is_some(), n, "materialized view"),
        CommentOn::View(n) => is(matches!(relation(w, env, n)?, Relation::View(_)), n, "view"),
        CommentOn::Index(n) => is(matches!(relation(w, env, n)?, Relation::Index(_)), n, "index"),
        CommentOn::Sequence(n) => is(matches!(relation(w, env, n)?, Relation::Sequence(_)), n, "sequence"),
        CommentOn::Schema(n) => match catalog::schema_exists(&mut *w, temp::real(Some(&n.text), env.search_path()).unwrap_or(&n.text))? {
            true => Ok(()),
            false => Err(sql_err_at("3F000", format!("schema \"{}\" does not exist", n.text), n.pos)),
        },
        CommentOn::Type(n) => user_type(w, env, n).map(drop),
        CommentOn::Domain(n) => domain(w, env, n).map(drop),
        CommentOn::Collation(n) => {
            let c = env.shared.objects.resolve_collation(&mut *w, true, env.search_path(), n)?;
            c.map(drop).ok_or_else(|| collation::unknown(&n.name))
        }
        CommentOn::Routine(target, kind) => routine::resolve_target(w, env, target, *kind)?.map(drop).ok_or_else(|| routine::missing(target, *kind)),
        CommentOn::Operator(target) => operator::required(w, env, target).map(drop),
        CommentOn::Text(what, n) => tsobject::required(w, env, *what, n).map(drop),
        CommentOn::Extension(n) => super::extension::required(w, n).map(drop),
        // te miejsca mają tylko komentarze
        CommentOn::Column(..) | CommentOn::Constraint(..) | CommentOn::Trigger(..) | CommentOn::DomainConstraint(..) | CommentOn::Role(_) | CommentOn::Policy(..) => Ok(()),
    }
}

/// Typ złożony o tej nazwie, gdy nie ma takiej relacji.
fn composite(w: &mut WriteView, env: Env, n: &ObjectName) -> Result<Option<UserType>> {
    match relation(w, env, n) {
        Err(Error::Sql(e)) if e.code == "42P01" => env.shared.objects.resolve_type(&mut *w, env.private, env.search_path(), n),
        _ => Ok(None),
    }
}

/// `ALTER TABLE nazwa OWNER TO`: tak samo działa dla widoków, indeksów i sekwencji.
pub fn require_relation(w: &mut WriteView, env: Env, n: &ObjectName, if_exists: bool) -> Result<bool> {
    match relation(w, env, n) {
        Err(Error::Sql(e)) if if_exists && matches!(e.code, "42P01" | "3F000") => Ok(false),
        r => r.map(|_| true),
    }
}

/// Co stoi pod nazwą relacji. Indeks niesie swoją tabelę.
enum Relation {
    /// Także widok zmaterializowany.
    Table(Box<Table>),
    View(Box<View>),
    Index(Box<Table>),
    Sequence(Box<Sequence>),
}

impl Relation {
    fn table(self, materialized: bool) -> Option<Box<Table>> {
        match self {
            Relation::Table(t) if t.materialized.is_some() == materialized => Some(t),
            _ => None,
        }
    }
}

fn relation(w: &mut WriteView, env: Env, n: &ObjectName) -> Result<Relation> {
    let objects = &env.shared.objects;
    if let Some(t) = objects.resolve_table(&mut *w, env.private, env.search_path(), n)? {
        return Ok(Relation::Table(Box::new((*t).clone())));
    }
    if let Some(v) = objects.resolve_view(&mut *w, env.private, env.search_path(), n)? {
        return Ok(Relation::View(Box::new((*v).clone())));
    }
    if let Some((schema, table)) = ddl::resolve_index_owner(w, env, n)? {
        let t = catalog::load(&mut *w, &schema, &table)?;
        return Ok(Relation::Index(Box::new(t.ok_or_else(|| Error::Corruption(format!("index without table \"{schema}.{table}\"")))?)));
    }
    match objects.resolve_sequence(&mut *w, true, env.search_path(), n.schema_str(), &n.name.text)? {
        Some(s) => Ok(Relation::Sequence(Box::new((*s).clone()))),
        None => Err(missing_relation(n)),
    }
}

fn missing_relation(n: &ObjectName) -> Error {
    sql_err_at("42P01", format!("relation \"{}\" does not exist", n.name.text), n.pos())
}

fn user_type(w: &mut WriteView, env: Env, n: &ObjectName) -> Result<UserType> {
    let found = env.shared.objects.resolve_type(&mut *w, env.private, env.search_path(), n)?;
    found.ok_or_else(|| sql_err_at("42704", format!("type \"{}\" does not exist", n.name.text), n.pos()))
}

fn domain(w: &mut WriteView, env: Env, n: &ObjectName) -> Result<super::domain::DomainDef> {
    match user_type(w, env, n)? {
        UserType::Domain(def) => Ok((*def).clone()),
        _ => Err(sql_err_at("42809", format!("\"{}\" is not a domain", n.name.text), n.pos())),
    }
}

/// Wiersze ukrytej tabeli `information_schema.comments`: rodzaj, schemat, nazwa obiektu, nazwa części (kolumny, ograniczenia,
/// wyzwalacza) i tekst. Nazwa funkcji zawiera typy argumentów, jak `specific_name` w `information_schema.routines`.
pub fn rows(p: &mut dyn PageRead, search_path: &[String]) -> Result<Vec<Vec<Value>>> {
    let mut out = Vec::new();
    let mut add = |kind: &str, schema: &str, object: &str, part: Option<&str>, comment: &Comment| {
        if let Some(text) = comment
            && temp::visible(schema, search_path)
        {
            let part = part.map_or(Value::Null, |s| Value::Text(s.into()));
            out.push(vec![Value::Text(kind.into()), Value::Text(schema.into()), Value::Text(object.into()), part, Value::Text(text.to_string())]);
        }
    };
    for s in catalog::load_schemas(p)? {
        add("SCHEMA", &s, &s, None, &catalog::schema_comment(&mut *p, &s)?);
    }
    for r in &super::roles::load(p)?.list {
        add("ROLE", "", &r.name, None, &r.comment);
    }
    for t in catalog::load_all(p)? {
        let (s, n) = (t.schema.as_str(), t.name.as_str());
        add("RELATION", s, n, None, &t.comment);
        t.columns.iter().for_each(|c| add("COLUMN", s, n, Some(&c.name), &c.comment));
        if !t.primary_key.is_empty() {
            add("INDEX", s, &t.pk_name, None, &t.pk_comments[0]);
            add("CONSTRAINT", s, n, Some(&t.pk_name), &t.pk_comments[1]);
        }
        for ix in &t.indexes {
            add("INDEX", s, &ix.name, None, &ix.comment);
            add("CONSTRAINT", s, n, Some(&ix.name), &ix.constraint_comment);
        }
        t.checks.iter().for_each(|c| add("CONSTRAINT", s, n, Some(&c.name), &c.comment));
        t.foreign.iter().for_each(|f| add("CONSTRAINT", s, n, Some(&f.name), &f.comment));
        t.triggers.iter().for_each(|tr| add("TRIGGER", s, n, Some(&tr.name), &tr.comment));
    }
    for v in catalog::load_all_views(p)? {
        let (s, n) = (v.schema.as_str(), v.name.as_str());
        add("RELATION", s, n, None, &v.comment);
        v.columns.iter().zip(&v.column_comments).for_each(|(c, comment)| add("COLUMN", s, n, Some(&c.name), comment));
        v.triggers.iter().for_each(|tr| add("TRIGGER", s, n, Some(&tr.name), &tr.comment));
    }
    for s in catalog::load_sequences(p)? {
        add("RELATION", &s.schema, &s.name, None, &s.comment);
    }
    let catalog::Types { enums, domains, composites, ranges, bases, texts } = catalog::load_all_types(p)?;
    for c in &texts.configs {
        add("TEXT SEARCH CONFIGURATION", &c.schema, &c.name, None, &c.comment);
    }
    for d in &texts.dictionaries {
        add("TEXT SEARCH DICTIONARY", &d.schema, &d.name, None, &d.comment);
    }
    for c in &composites {
        add("TYPE", &c.schema, &c.name, None, &c.comment);
        c.attributes.iter().for_each(|a| add("ATTRIBUTE", &c.schema, &c.name, Some(&a.name), &a.comment));
    }
    bases.iter().for_each(|b| add("TYPE", &b.schema, b.kind.name(), None, &b.comment));
    for r in &ranges {
        add("TYPE", &r.schema, &r.name, None, &r.comment);
        add("TYPE", &r.multi_schema, &r.multi_name, None, &r.multi_comment);
    }
    enums.iter().for_each(|e| add("TYPE", &e.schema, &e.name, None, &e.comment));
    for d in &domains {
        add("TYPE", &d.schema, &d.name, None, &d.comment);
        d.checks.iter().for_each(|c| add("DOMAIN CONSTRAINT", &d.schema, &d.name, Some(&c.name), &c.comment));
    }
    for c in catalog::load_all_collations(p)? {
        add("COLLATION", &c.schema, &c.name, None, &c.comment);
    }
    for o in operator::load(p)? {
        add("OPERATOR", &o.schema, &o.signature(), None, &o.comment);
    }
    for f in catalog::load_all_functions(p)? {
        add("ROUTINE", &f.schema, &f.signature(), None, &f.comment);
    }
    Ok(out)
}
