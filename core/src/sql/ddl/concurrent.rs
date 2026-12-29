//! `CREATE INDEX CONCURRENTLY` i `DROP INDEX CONCURRENTLY` (0.16.0, 28e).
//!
//! Budowa indeksu bez blokowania równoległych zapisów działa w trzech fazach:
//! 1. **Krótka walidacja pod pisarzem**: sprawdza uprawnienia, tabelę i definicję indeksu,
//!    a następnie rejestruje obserwatora zmian kluczy w drzewie tabeli (`Pager::watch_root`)
//!    i od razu oddaje blokadę pisarza.
//! 2. **Ciężka budowa na snapshocie (bez pisarza)**: skanuje wiersze na `Snapshot`, buduje
//!    równolegle graf HNSW albo sortuje wpisy B+drzewa/GIN/GiST do `EntrySorter` (z przelewem
//!    do plików tymczasowych zgodnie z `maintenance_work_mem`). Zapisy innych transakcji idą
//!    w tym czasie bez blokowania.
//! 3. **Dogonienie zmian i atomowe podpięcie (`writer_alone`)**: ponownie sprawdza definicję
//!    i uprawnienia; jeśli nie było operacji wymuszającej pełną przebudowę (`TRUNCATE`, DDL),
//!    zapisuje gotowy indeks z pominięciem kluczy zmienionych w fazie 2, a potem dopisuje
//!    bieżące wersje tych wierszy.

use std::collections::HashSet;

use super::*;
use crate::interrupt;
use crate::sql::spill;

pub(crate) enum PreparedCreate {
    AlreadyExists,
    Ready {
        table: Box<Table>,
        ix: Box<Index>,
        base_lsn: u64,
        encrypted: bool,
    },
}

pub(crate) enum BuiltIndex {
    Hnsw {
        staged: Box<hnsw::StagedGraph>,
        overflow: Option<spill::EntryStream>,
    },
    Gin {
        entries: spill::EntryStream,
    },
    Entries {
        entries: spill::EntryStream,
    },
}

fn as_index_def<'a>(stmt: &'a Statement, table_pos: usize) -> Result<(Option<&'a Name>, bool, &'a ObjectName, bool, IndexDef<'a>)> {
    let Statement::CreateIndex {
        name,
        if_not_exists,
        unique,
        table,
        only,
        method,
        parts,
        options,
        include,
        nulls_equal,
        opclasses,
        collations,
        with,
        predicate,
        ..
    } = stmt
    else {
        return Err(sql_err_at("XX000", "expected CREATE INDEX statement", table_pos));
    };
    let def = IndexDef {
        unique: *unique,
        method: *method,
        parts,
        options,
        include,
        nulls_equal: *nulls_equal,
        opclasses,
        collations,
        with,
        predicate: predicate.as_ref(),
        exclude: &[],
    };
    Ok((name.as_ref(), *if_not_exists, table, *only, def))
}

/// Faza 1 `CREATE INDEX CONCURRENTLY`: krótka walidacja pod pisarzem przed założeniem obserwatora.
pub(crate) fn prepare_create(w: &mut WriteView, env: Env, stmt: &Statement) -> Result<PreparedCreate> {
    privileges::ddl::check(w, env, stmt)?;
    let (name, if_not_exists, table, _only, def) = as_index_def(stmt, 0)?;
    let Some(t_arc) = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), table)? else {
        if env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), table)?.is_some() {
            let mut e = sql_err_at("42809", format!("cannot create index on relation \"{}\"", table.name.text), table.pos());
            set_detail(&mut e, "This operation is not supported for views.".into());
            return Err(e);
        }
        return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", table.name.text), table.pos()));
    };
    let t = (*t_arc).clone();
    if t.is_partitioned() {
        return Err(sql_err_at(
            "0A000",
            format!("cannot create index on partitioned table \"{}\" concurrently", t.name),
            table.pos(),
        ));
    }
    if let Some(n) = name
        && !free_name(w, &t.schema, n, if_not_exists)?
    {
        return Ok(PreparedCreate::AlreadyExists);
    }
    env.check_idle(w, &t.schema, &t.name, "CREATE INDEX")?;
    let (mut ix, labels) = described_index(w, env, &t, def, table.pos())?;
    ix.name = match name {
        Some(n) => n.text.clone(),
        None => pick_name(w, &t.schema, &t.name, &format!("{}_{}", t.name, labels.join("_")), "idx")?,
    };
    Ok(PreparedCreate::Ready {
        table: Box::new(t),
        ix: Box::new(ix),
        base_lsn: w.base_lsn(),
        encrypted: w.is_encrypted(),
    })
}

/// Faza 2 `CREATE INDEX CONCURRENTLY`: skan i sortowanie/budowa HNSW na snapshocie bez blokady pisarza.
pub(crate) fn build_off_lock(
    view: &mut dyn PageRead,
    env: Env,
    t: &Table,
    ix: &Index,
    encrypted: bool,
) -> Result<BuiltIndex> {
    let budget = env.settings.maintenance_work_mem();
    if let Some(spec) = ix.hnsw {
        let mut builder = hnsw::Builder::new(spec, budget);
        let mut overflow: Option<spill::EntrySorter> = None;
        let mut after = None;
        while let Some(batch) = super::super::next_rows(&mut *view, t, &mut after)? {
            for (k, v) in &batch {
                interrupt::check()?;
                let row = decode_row(t, k, v)?;
                for (ek, ev) in exec::entries_of(&mut *view, env, t, ix, &row, k)? {
                    if let Some(sorter) = &mut overflow {
                        sorter.push(ek, ev, Vec::new())?;
                    } else if !builder.try_push_staged(&ek, &ev)? {
                        let mut sorter = spill::EntrySorter::new(budget, encrypted);
                        sorter.push(ek, ev, Vec::new())?;
                        overflow = Some(sorter);
                    }
                }
            }
        }
        let staged = builder.build_staged()?;
        let overflow = match overflow {
            Some(s) => Some(s.finish()?),
            None => None,
        };
        return Ok(BuiltIndex::Hnsw { staged: Box::new(staged), overflow });
    }
    if !ix.gin.is_empty() && ix.compact {
        let mut sorter = spill::EntrySorter::new(budget, encrypted);
        let mut after = None;
        while let Some(batch) = super::super::next_rows(&mut *view, t, &mut after)? {
            for (k, v) in &batch {
                interrupt::check()?;
                let row = decode_row(t, k, v)?;
                for (term, rk) in exec::checked_entries(&mut *view, env, t, ix, &row, k)? {
                    sorter.push(term, rk, Vec::new())?;
                }
            }
        }
        return Ok(BuiltIndex::Gin { entries: sorter.finish()? });
    }
    let mut sorter = spill::EntrySorter::new(budget, encrypted);
    let mut after = None;
    while let Some(batch) = super::super::next_rows(&mut *view, t, &mut after)? {
        for (k, v) in &batch {
            interrupt::check()?;
            let row = decode_row(t, k, v)?;
            for (ek, ev) in exec::checked_entries(&mut *view, env, t, ix, &row, k)? {
                sorter.push(ek, ev, k.to_vec())?;
            }
        }
    }
    Ok(BuiltIndex::Entries { entries: sorter.finish()? })
}

fn duplicate_index_error(w: &mut WriteView, env: Env, t: &Table, ix: &Index, row: &[Value]) -> Error {
    let mut e = sql_err("23505", format!("could not create unique index \"{}\"", ix.name));
    set_detail(&mut e, format!("{} is duplicated.", index_key_text(w, env, t, ix, row)));
    e
}

fn catch_up_row(w: &mut WriteView, env: Env, t: &Table, ix: &Index, rk: &[u8]) -> Result<()> {
    let raw = BTree::new(&mut *w, t.tree()).get(rk)?;
    let Some(bytes) = raw else { return Ok(()) };
    let row = decode_row(t, rk, &bytes)?;
    match add_index_entry(w, env, t, ix, rk, &row) {
        Err(Error::Sql(s)) if s.code == "23505" => Err(duplicate_index_error(w, env, t, ix, &row)),
        other => other,
    }
}

/// Faza 3 `CREATE INDEX CONCURRENTLY`: ponowna walidacja, dołączenie gotowego indeksu i nadrobienie `dirty_keys`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_create(
    w: &mut WriteView,
    env: Env,
    stmt: &Statement,
    orig_table: &Table,
    mut ix: Index,
    built: BuiltIndex,
    dirty_keys: HashSet<Vec<u8>>,
    rescan: bool,
) -> Result<()> {
    privileges::ddl::check(w, env, stmt)?;
    let (name, if_not_exists, table, _only, def) = as_index_def(stmt, 0)?;
    let Some(t_arc) = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), table)? else {
        return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", table.name.text), table.pos()));
    };
    let mut t = (*t_arc).clone();
    if t.oid != orig_table.oid {
        return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", table.name.text), table.pos()));
    }
    if t.is_partitioned() {
        return Err(sql_err_at(
            "0A000",
            format!("cannot create index on partitioned table \"{}\" concurrently", t.name),
            table.pos(),
        ));
    }
    if let Some(n) = name
        && !free_name(w, &t.schema, n, if_not_exists)?
    {
        return Ok(());
    }
    env.check_idle(w, &t.schema, &t.name, "CREATE INDEX")?;
    let notices_before = super::super::notice_count();
    let described = described_index(w, env, &t, def, table.pos());
    super::super::forget_notices(notices_before);
    let (mut checked_ix, labels) = described?;
    checked_ix.name = match name {
        Some(n) => n.text.clone(),
        None => pick_name(w, &t.schema, &t.name, &format!("{}_{}", t.name, labels.join("_")), "idx")?,
    };
    if name.is_none() {
        ix.name = checked_ix.name.clone();
    }
    // Przy równoczesnej zmianie schematu albo TRUNCATE bezpieczniej zbudować indeks od zera.
    if rescan || t.root != orig_table.root || t.oid != orig_table.oid {
        build_index(w, env, &mut t, checked_ix)?;
        return catalog::save_table(w, &t);
    }

    partitions::check_index(&t, &ix)?;
    catalog::register_index(w, &t.schema, &ix.name, &t.name)?;
    ix.root = catalog::create_index_storage(w, &ix)?;

    match built {
        BuiltIndex::Hnsw { staged, overflow } => {
            w.note_unlogged(false);
            let _ = staged.flush_to_disk(w, &ix)?;
            if let Some(mut entries) = overflow {
                while let Some((ek, ev, _)) = entries.next_entry()? {
                    if dirty_keys.contains(&ek) {
                        continue;
                    }
                    hnsw::insert(&mut *w, &ix, &ek, &ev)?;
                }
            }
            for rk in &dirty_keys {
                let _ = hnsw::delete_if_present(&mut *w, &ix, rk)?;
                catch_up_row(w, env, &t, &ix, rk)?;
            }
        }
        BuiltIndex::Gin { mut entries } => {
            gin::build_compact_filtered(&mut *w, ix.root, &mut entries, &dirty_keys)?;
            for rk in &dirty_keys {
                catch_up_row(w, env, &t, &ix, rk)?;
            }
        }
        BuiltIndex::Entries { mut entries } => {
            {
                let mut tree = BTree::new(&mut *w, Root::Fixed(ix.root));
                while let Some((k, v, rk)) = entries.next_entry()? {
                    if dirty_keys.contains(&rk) {
                        continue;
                    }
                    if !tree.insert_new(&k, &v)? {
                        if !ix.unique {
                            return Err(Error::Corruption(format!("table \"{}\" returns the same row twice", t.name)));
                        }
                        let row = BTree::new(&mut *w, t.tree())
                            .get_with(&rk, |bytes| decode_row(&t, &rk, bytes))?
                            .ok_or_else(|| Error::Corruption(format!("row disappeared while building index \"{}\"", ix.name)))?;
                        return Err(duplicate_index_error(w, env, &t, &ix, &row));
                    }
                }
            }
            for rk in &dirty_keys {
                catch_up_row(w, env, &t, &ix, rk)?;
            }
            check_duplicates(w, env, &t, &ix)?;
        }
    }

    t.indexes.push(ix);
    catalog::save_table(w, &t)
}

/// Faza 1 `DROP INDEX CONCURRENTLY`: sprawdzenie bez blokady pisarza. Zwraca `Ok(false)`, gdy `IF EXISTS` nie ma czego usuwać.
pub(crate) fn precheck_drop(p: &mut dyn PageRead, env: Env, name: &ObjectName, if_exists: bool) -> Result<bool> {
    privileges::ddl::check_drop_index(p, env, name)?;
    let found = match resolve_index_owner_in(p, env, name) {
        Ok(f) => f,
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(false),
        Err(e) => return Err(e),
    };
    let Some((schema, owner)) = found else {
        return match if_exists {
            true => Ok(false),
            false => Err(sql_err_at("42704", format!("index \"{}\" does not exist", name.name.text), name.pos())),
        };
    };
    let t = catalog::load(&mut *p, &schema, &owner)?.ok_or_else(|| Error::Corruption(format!("index without table \"{schema}.{owner}\"")))?;
    if !t.indexes.iter().any(|ix| ix.name == name.name.text && !ix.constraint) {
        let msg = format!("cannot drop index {0} because constraint {0} on table {owner} requires it", name.name.text);
        let hint = format!("You can drop constraint {} on table {owner} instead.", name.name.text);
        return Err(sql_err_at("2BP01", msg, name.pos()).with_hint(hint));
    }
    if t.is_partitioned() {
        return Err(sql_err_at(
            "0A000",
            format!("cannot drop index on partitioned table \"{}\" concurrently", t.name),
            name.pos(),
        ));
    }
    Ok(true)
}

/// Faza 2 `DROP INDEX CONCURRENTLY`: atomowe usunięcie pod `writer_alone`.
pub(crate) fn finish_drop(w: &mut WriteView, env: Env, stmt: &Statement, name: &ObjectName, if_exists: bool) -> Result<()> {
    privileges::ddl::check(w, env, stmt)?;
    let found = match resolve_index_owner(w, env, name) {
        Ok(f) => f,
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(()),
        Err(e) => return Err(e),
    };
    if let Some((schema, owner)) = found
        && let Some(t) = catalog::load(&mut *w, &schema, &owner)?
        && t.is_partitioned()
    {
        return Err(sql_err_at(
            "0A000",
            format!("cannot drop index on partitioned table \"{}\" concurrently", t.name),
            name.pos(),
        ));
    }
    drop_index(w, env, name, if_exists)
}
