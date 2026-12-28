//! `REASSIGN OWNED` i `DROP OWNED` (0.13.0, 25a3): wszystko, co należy do roli, przechodzi na inną albo znika. Zwykle po to, żeby samą rolę
//! dało się usunąć.

use super::super::ast::{Name, ObjectName, RoleSpec};
use super::super::exec::Env;
use super::super::roles::change::{forget_grantor, resolve};
use super::super::roles::{CREATEDB, SUPERUSER};
use super::super::{ddl, extension, operator, policy, routine, temp, view};
use super::change::{List, check_set_role, hand_over, known};
use super::*;
use crate::pager::WriteView;

/// Role z instrukcji. Bieżąca musi mieć ich uprawnienia, a administratora ruszyć nie można.
fn owners(roles: &Roles, specs: &[RoleSpec], verb: &str, refusal: &str) -> Result<Vec<u32>> {
    let list = specs.iter().map(|r| resolve(roles, r)).collect::<Result<Vec<_>>>()?;
    for r in &list {
        if !roles.can(acting().current, r.id, Via::Usage) {
            let detail = format!("Only roles with privileges of role \"{}\" may {verb} objects owned by it.", r.name);
            return Err(sql_err("42501", format!("permission denied to {verb} objects")).with_detail(detail));
        }
    }
    if let Some(r) = list.iter().find(|r| r.id == ADMIN) {
        return Err(sql_err("2BP01", format!("cannot {refusal} objects owned by role {} because they are required by the database system", r.name)));
    }
    Ok(list.iter().map(|r| r.id).collect())
}

pub fn reassign(w: &mut WriteView, env: Env, from: &[RoleSpec], to: &RoleSpec) -> Result<()> {
    let (roles, access) = known(w, env)?;
    let ids = owners(&roles, from, "reassign", "reassign ownership of")?;
    let new = resolve(&roles, to)?.id;
    check_set_role(&roles, new)?;
    let me = acting().current;
    for (key, a) in &access.0 {
        if !ids.contains(&a.owner) || a.owner == new {
            continue;
        }
        if !roles.has(me, SUPERUSER) {
            let need = |who: u32, o: Object| if access.rights(&roles, who, &o) & CREATE == 0 { Err(denied(&o)) } else { Ok(()) };
            match (catalog::kind_of_key(key), catalog::schema_of_key(key)) {
                (None, _) if !roles.has(me, CREATEDB) => return Err(sql_err("42501", "permission denied to change owner of database")),
                (Some(Kind::Schema), _) => need(me, Object::database())?,
                // przy tabelach i typach PostgreSQL tego nie sprawdza
                (Some(Kind::Function | Kind::Collation), Some(s)) => need(new, Object::schema(s))?,
                _ => {}
            }
        }
        let mut a = a.clone();
        hand_over(&mut a, new);
        save(w, key, &a)?;
    }
    Ok(())
}

/// Najpierw znikają uprawnienia ról, potem ich obiekty. Bez `CASCADE` usuwamy tak samo jak z nim, a na końcu sprawdzamy, czy nie ucierpiało
/// coś cudzego: wtedy błąd cofa całą instrukcję. Dzięki temu kolejność i zależności między własnymi obiektami roli nie mają znaczenia.
pub fn drop(w: &mut WriteView, env: Env, from: &[RoleSpec], cascade: bool) -> Result<()> {
    let (roles, access) = known(w, env)?;
    let ids = owners(&roles, from, "drop", "drop")?;
    for (key, a) in &access.0 {
        let mut new = a.clone();
        for list in new.acl.iter_mut().chain(new.columns.values_mut()) {
            let mut left = List { roles: &roles, owner: a.owner, list: std::mem::take(list) };
            if !ids.contains(&a.owner) {
                left.forget(&ids)?;
            }
            *list = left.list;
        }
        new.columns.retain(|_, l| !l.is_empty());
        if new != *a {
            save(w, key, &new)?;
        }
    }
    defaults::forget(w, &roles, &ids)?;
    forget_grantor(w, env, &ids)?;
    policy::forget(w, &roles, &access, &ids)?;

    // baza zostaje, tak jak schemat tymczasowy: po nim sprząta jego sesja
    let mut owned: Vec<Vec<u8>> = access.0.iter().filter(|(_, a)| ids.contains(&a.owner)).map(|(k, _)| k.clone()).collect();
    owned.retain(|k| match catalog::kind_of_key(k) {
        None => false,
        Some(Kind::Schema) => !std::str::from_utf8(&k[1..]).is_ok_and(temp::is_temp_schema),
        Some(_) => true,
    });
    let others = if cascade { Vec::new() } else { others(w, &owned)? };
    {
        let _guard = trusted();
        let env = Env { private: w.schema_changed(), ..env };
        remove_objects(w, env, &owned)?;
    }
    let mut hurt = Vec::new();
    for (key, before, what) in others {
        if BTree::new(&mut *w, Root::Catalog).get(&key)?.is_none_or(|now| now != before) {
            hurt.push(format!("{what} depends on an object to be dropped"));
        }
    }
    if hurt.is_empty() {
        return Ok(());
    }
    let e = sql_err("2BP01", "cannot drop desired object(s) because other objects depend on them").with_detail(hurt.join("\n"));
    Err(e.with_hint("Use DROP ... CASCADE to drop the dependent objects too."))
}

/// Klucz wpisu katalogu, jego treść i opis obiektu.
type Entry = (Vec<u8>, Vec<u8>, String);

/// Obiekty, które mają przetrwać `DROP OWNED`.
fn others(w: &mut WriteView, owned: &[Vec<u8>]) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for entry in Iter::new(Source::Borrowed(&mut *w), Root::Catalog, Bound::Unbounded, Bound::Unbounded) {
        let (k, v) = entry?;
        if (catalog::kind_of_key(&k).is_some() || catalog::table_of_policy(&k).is_some()) && !owned.contains(&k) {
            entries.push((k, v));
        }
    }
    // funkcje rozszerzenia znikają razem z nim
    let gone: Vec<_> = extension::load(&mut *w)?.into_iter().filter(|e| owned.contains(&extension::key(&e.name))).collect();
    let functions = if gone.is_empty() { Vec::new() } else { catalog::load_all_functions(&mut *w)? };
    let members: Vec<_> = functions.iter().filter(|f| gone.iter().any(|e| e.functions.contains(&f.oid))).map(catalog::function_key).collect();
    entries.retain(|(k, _)| !members.contains(k));
    let mut out = Vec::new();
    for (k, v) in entries {
        // zapytanie widoku zmaterializowanego to osobny wpis; właściciela ma jego tabela
        let twin = match catalog::kind_of_key(&k) {
            Some(Kind::View) => name_of(&k).map(|(s, n)| catalog::table_key(&s, &n))?,
            Some(Kind::Type) => catalog::range_of_entry(&mut *w, &k, &v)?.unwrap_or_default(),
            _ => catalog::table_of_policy(&k).unwrap_or_default(), // polityki znikają ze swoją tabelą
        };
        if !owned.contains(&twin) {
            let what = catalog::describe_key(&mut *w, &k)?;
            out.push((k, v, what));
        }
    }
    Ok(out)
}

fn name_of(key: &[u8]) -> Result<(String, String)> {
    let (schema, rest) = catalog::parts_of_key(key)?;
    let name = std::str::from_utf8(rest).map_err(|_| malformed())?;
    Ok((schema.into(), name.into()))
}

fn remove_objects(w: &mut WriteView, env: Env, owned: &[Vec<u8>]) -> Result<()> {
    let part = |text: &str| Name { text: text.into(), pos: 0 };
    // to, co jeszcze jest: wcześniejsze usunięcie mogło zabrać też następne obiekty
    let left = |w: &mut WriteView, kind: Kind| -> Result<Vec<ObjectName>> {
        let mut out = Vec::new();
        for k in owned.iter().filter(|k| catalog::kind_of_key(k) == Some(kind)) {
            if catalog::has_key(&mut *w, k)? {
                let (schema, name) = name_of(k)?;
                out.push(ObjectName::qualified(part(&schema), part(&name)));
            }
        }
        Ok(out)
    };
    // przed resztą, bo ich obiekty należą do administratora
    for k in owned.iter().filter(|k| catalog::kind_of_key(k) == Some(Kind::Extension)) {
        extension::remove_key(w, env, k)?;
    }
    let views = left(w, Kind::View)?;
    view::drop_views(w, env, &views, true, true, false)?;
    let mut tables = Vec::new();
    for n in left(w, Kind::Table)? {
        match catalog::load_view(&mut *w, n.schema_str().unwrap_or_default(), &n.name.text)? {
            Some(_) => view::drop_views(w, env, &[n], true, true, true)?,
            None => tables.push(n),
        }
    }
    if !tables.is_empty() {
        ddl::drop_tables(w, env, &tables, true, true)?;
    }
    for k in owned.iter().filter(|k| catalog::kind_of_key(k) == Some(Kind::Operator)) {
        if let Some(o) = operator::load(&mut *w)?.into_iter().find(|o| o.key() == *k) {
            operator::drop_with_dependents(w, env, &o, true)?;
        }
    }
    for what in [What::Configuration, What::Dictionary] {
        for k in owned.iter().filter(|k| tsobject::what_of_key(k) == Some(what)) {
            if let Some(o) = tsobject::at_key(w, k)? {
                tsobject::drop_with_dependents(w, env, &o, true)?;
            }
        }
    }
    for k in owned.iter().filter(|k| catalog::kind_of_key(k) == Some(Kind::Function)) {
        let (schema, rest) = catalog::parts_of_key(k)?;
        let name = rest.split(|b| *b == 0).next().and_then(|n| std::str::from_utf8(n).ok()).ok_or_else(malformed)?;
        if let Some(f) = catalog::load_functions(&mut *w, schema, name)?.into_iter().find(|f| catalog::function_key(f) == *k) {
            routine::drop_dependents(w, env, &f, true)?;
            catalog::drop_function(w, &f)?;
        }
    }
    for n in left(w, Kind::Sequence)? {
        ddl::drop_sequence(w, env, &n, true, true)?;
    }
    let collations = left(w, Kind::Collation)?;
    ddl::drop_collation(w, env, &collations, true, true)?;
    let mut types = Vec::new();
    for n in left(w, Kind::Type)? {
        types.extend(catalog::load_type(&mut *w, n.schema_str().unwrap_or_default(), &n.name.text)?);
    }
    let types = ddl::users_first(w, types)?;
    let types: Vec<_> = types.iter().map(|t| ObjectName::qualified(part(t.schema()), part(t.name()))).collect();
    ddl::drop_type(w, env, &types, true, true)?;
    for k in owned.iter().filter(|k| catalog::kind_of_key(k) == Some(Kind::Schema)) {
        let name = std::str::from_utf8(&k[1..]).map_err(|_| malformed())?;
        ddl::drop_schema(w, env, &[part(name)], true, true)?;
    }
    Ok(())
}
