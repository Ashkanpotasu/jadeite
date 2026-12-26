//! Tabele, widoki i sekwencje tymczasowe (0.10.0, 22c): `CREATE TEMP TABLE ... [ON COMMIT ...]`.
//!
//! Jak w PostgreSQL obiekt tymczasowy to zwykły obiekt w ukrytym schemacie swojej sesji (`pg_temp_N`), więc indeksy, klucze obce,
//! savepointy i MVCC działają bez osobnego kodu. Różnice są trzy: schemat jest niejawnie pierwszy na `search_path` tylko tej sesji
//! ([`paths`]), `ON COMMIT` działa tuż przed zatwierdzeniem ([`finish`]), a z końcem sesji schemat jest usuwany. Sesja nie może usunąć
//! go sama (kończy się w `Drop`, gdy pisarzem może być ktoś inny), więc zostawia tylko jego nazwę ([`Graves`]), a sprząta najbliższy wolny
//! pisarz. To, czego nikt nie posprzątał (awaria, kopia zapasowa), znika przy otwarciu bazy.

use crate::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use crate::sync::{Arc, Mutex, OnceLock};

use super::ast::{Name, ObjectName, OnCommit, Statement};
use super::catalog::{self, Table};
use super::exec::{Env, set_detail};
use super::privileges::{self, Object};
use super::settings::Settings;
use super::{ddl, parser::Parsed};
use crate::btree::BTree;
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::pager::{PageRead, WriteView};

/// Nazwa, pod którą sesja widzi swój schemat tymczasowy.
pub(crate) const ALIAS: &str = "pg_temp";
const PREFIX: &str = "pg_temp_";

/// Numer schematu następnej sesji (wspólny dla procesu, więc dwie sesje nigdy nie mają tego samego).
static NEXT: AtomicU64 = AtomicU64::new(1);

/// Czy to schemat tymczasowy którejś sesji (`pg_temp_3`)?
pub(crate) fn is_temp_schema(name: &str) -> bool {
    number(name).is_some()
}

fn number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix(PREFIX)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(digits.parse().unwrap_or(u64::MAX))
}

/// Schematy porzucone przez zakończone sesje; czekają na wolnego pisarza.
#[derive(Debug, Default)]
pub(crate) struct Graves {
    any: AtomicBool,
    names: Mutex<Vec<String>>,
}

impl Graves {
    fn names(&self) -> crate::sync::MutexGuard<'_, Vec<String>> {
        self.names.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Czy jest coś do posprzątania? Pytane przy każdym zapisie, więc bez blokady.
    pub(crate) fn any(&self) -> bool {
        self.any.load(Relaxed)
    }

    pub(crate) fn take(&self) -> Vec<String> {
        let mut names = self.names();
        self.any.store(false, Relaxed);
        std::mem::take(&mut names)
    }

    pub(crate) fn put_back(&self, list: Vec<String>) {
        let mut names = self.names();
        names.extend(list);
        self.any.store(true, Relaxed);
    }
}

/// Schemat tymczasowy jednej sesji. Dopóki sesja nic tymczasowego nie utworzy, jest tylko nazwą: nie ma go w pliku ani na
/// `search_path`, więc zwykłe sesje dzielą zapamiętane plany i niczego nie szukają dwa razy.
#[derive(Debug)]
pub(crate) struct Temp {
    pub(crate) schema: String,
    /// Schemat (być może jeszcze niezatwierdzony) jest w pliku.
    active: AtomicBool,
    /// Istnienie schematu zostało zatwierdzone (po rollbacku `CREATE` zostaje samo `active`).
    committed: AtomicBool,
    /// Któraś tabela ma `ON COMMIT DELETE ROWS` albo `DROP`.
    on_commit: AtomicBool,
    graves: OnceLock<Arc<Graves>>,
    /// Numery z sekwencji wydane tej sesji (`currval`).
    pub(crate) sequences: Mutex<super::seqmem::Seen>,
    /// Ciąg liczb losowych po `setseed`.
    pub(crate) random: Mutex<Option<super::func::Seeded>>,
    /// Blokady doradcze sesji.
    pub(crate) advisory: crate::advisory::Holder,
    /// `LISTEN` i `NOTIFY` sesji.
    pub(crate) notifier: crate::notify::Notifier,
    /// Własne parametry aplikacji (`app.user`), które sesja kiedyś ustawiła.
    pub(crate) parameters: Mutex<std::collections::BTreeSet<String>>,
    /// Instrukcje z `PREPARE`.
    pub(crate) prepared: super::prepared::Statements,
    /// Otwarte kursory.
    pub(crate) cursors: super::cursor::Cursors,
    /// Ustawienia tej sesji (dla `set_config`).
    pub(crate) control: OnceLock<super::settings::Control>,
}

impl Temp {
    pub(crate) fn new() -> Temp {
        Temp {
            schema: format!("{PREFIX}{}", NEXT.fetch_add(1, Relaxed)),
            active: AtomicBool::new(false),
            committed: AtomicBool::new(false),
            on_commit: AtomicBool::new(false),
            graves: OnceLock::new(),
            sequences: Mutex::default(),
            random: Mutex::default(),
            advisory: Default::default(),
            notifier: Default::default(),
            parameters: Mutex::default(),
            prepared: Mutex::default(),
            cursors: Default::default(),
            control: OnceLock::new(),
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Relaxed)
    }

    /// Koniec instrukcji; w autocommit także koniec transakcji.
    pub(crate) fn end_statement(&self, ok: bool) {
        self.advisory.end_statement();
        self.notifier.end_statement(ok);
        self.cursors.end_statement(ok);
    }

    /// Stan przed instrukcją, która może zacząć się od nowa.
    pub(crate) fn before_statement(&self) -> Mark {
        Mark(self.advisory.mark_all(), self.notifier.mark(), self.cursors.mark_all())
    }

    /// Instrukcja zaczyna się od nowa.
    pub(crate) fn undo_statement(&self, mark: &Mark) {
        self.advisory.restore_all(&mark.0);
        self.notifier.restore(mark.1);
        self.cursors.restore_all(&mark.2);
    }

    pub(crate) fn mark(&self) -> Mark {
        Mark(self.advisory.mark(), self.notifier.mark(), self.cursors.mark())
    }

    /// `ROLLBACK TO SAVEPOINT`.
    pub(crate) fn restore(&self, mark: &Mark) {
        self.advisory.restore(&mark.0);
        self.notifier.restore(mark.1);
        self.cursors.restore(&mark.2);
    }
}

/// To, co sesja robi do końca transakcji poza danymi (blokady `_xact_`, `NOTIFY`, `LISTEN`, kursory), w chwili savepointu.
#[derive(Debug, Clone, Default)]
pub(crate) struct Mark(crate::advisory::Mark, crate::notify::Mark, super::cursor::Mark);

impl Drop for Temp {
    fn drop(&mut self) {
        if self.is_active()
            && let Some(g) = self.graves.get()
        {
            g.put_back(vec![std::mem::take(&mut self.schema)]);
        }
    }
}

/// Schemat tymczasowy razem z policzonymi raz ścieżkami wyszukiwania.
#[derive(Debug)]
pub(crate) struct TempPath {
    pub(crate) temp: Arc<Temp>,
    /// `search_path`, gdy sesja nie ma nic tymczasowego, i gdy ma.
    idle: Arc<[String]>,
    active: Arc<[String]>,
}

impl PartialEq for TempPath {
    fn eq(&self, other: &TempPath) -> bool {
        Arc::ptr_eq(&self.temp, &other.temp) && self.active == other.active
    }
}

impl TempPath {
    pub(crate) fn new(temp: Arc<Temp>, path: &Arc<[String]>) -> TempPath {
        let (idle, active) = paths(path, &temp.schema);
        TempPath { temp, idle, active }
    }

    pub(crate) fn path(&self) -> &Arc<[String]> {
        if self.temp.is_active() { &self.active } else { &self.idle }
    }
}

/// Ścieżki dla kodu, który szuka nazw. Bez `pg_temp` na liście schemat tymczasowy jest niejawnie pierwszy; z nim stoi tam, gdzie
/// chciał użytkownik, i ma przed sobą samo słowo `pg_temp`. Po tym słowie poznajemy, że w tym miejscu wolno też tworzyć
/// ([`catalog::Objects::creation_schema`]) i że pokazuje go `current_schema()`. Cudze schematy tymczasowe są pomijane.
fn paths(path: &Arc<[String]>, own: &str) -> (Arc<[String]>, Arc<[String]>) {
    let mut idle = Vec::with_capacity(path.len());
    let mut active = Vec::with_capacity(path.len() + 1);
    let mut listed = false;
    for s in path.iter() {
        if s == ALIAS || s == own {
            idle.push(ALIAS.to_string());
            if !listed {
                active.extend([ALIAS.to_string(), own.to_string()]);
                listed = true;
            }
        } else if !is_temp_schema(s) {
            idle.push(s.clone());
            active.push(s.clone());
        }
    }
    if !listed {
        active.insert(0, own.to_string());
    }
    let idle = if idle[..] == path[..] { path.clone() } else { idle.into() };
    (idle, active.into())
}

/// Schemat tymczasowy sesji, do której należy ta ścieżka wyszukiwania.
pub(crate) fn own(search_path: &[String]) -> Option<&str> {
    search_path.iter().map(String::as_str).find(|s| is_temp_schema(s))
}

/// Jawnie podany schemat; `pg_temp` to schemat tymczasowy tej sesji.
pub(crate) fn real<'a>(schema: Option<&'a str>, search_path: &'a [String]) -> Option<&'a str> {
    match schema {
        Some(ALIAS) => own(search_path).or(schema),
        s => s,
    }
}

/// Miejsca na ścieżce, w których nie szukamy obiektów użytkownika.
pub(crate) fn skipped(s: &str) -> bool {
    s == "$user" || s == "pg_catalog" || s == "information_schema" || s == ALIAS
}

/// Czy pozycja `i` ścieżki to schemat tymczasowy dodany niejawnie?
pub(crate) fn is_implicit(search_path: &[String], i: usize) -> bool {
    is_temp_schema(&search_path[i]) && (i == 0 || search_path[i - 1] != ALIAS)
}

/// Schemat dla nowej tabeli, widoku albo sekwencji. Obiekt jest tymczasowy, gdy mówi to słowo `TEMP`, nazwa `pg_temp.x`
/// albo `pg_temp` stojące pierwsze na `search_path`; pierwszy taki obiekt sesji tworzy jej schemat.
pub(super) fn relation_schema(w: &mut WriteView, env: Env, name: &ObjectName, temporary: bool) -> Result<String> {
    let own = env.settings.temp().map(|t| t.schema.as_str());
    let schema = match &name.schema {
        Some(s) if s.text == ALIAS || Some(s.text.as_str()) == own => None,
        Some(s) if is_temp_schema(&s.text) => {
            return Err(sql_err_at("42P16", "cannot create relations in temporary schemas of other sessions", s.pos));
        }
        Some(s) if temporary => {
            return Err(sql_err_at("42P16", "cannot create temporary relation in non-temporary schema", s.pos));
        }
        Some(_) => Some(ddl::target_schema(w, env, name)?),
        None if temporary => None,
        None => Some(env.shared.objects.creation_schema(&mut *w, env.private, env.search_path())?).filter(|s| s != ALIAS),
    };
    let Some(schema) = schema else {
        let Some(temp) = env.settings.temp() else {
            return Err(sql_err_at("0A000", "temporary objects require a session", name.pos()).with_hint("Execute the statement through Db::session()."));
        };
        if !env.shared.objects.allows(&mut *w, env.private, Object::database, privileges::TEMP)? {
            return Err(sql_err("42501", format!("permission denied to create temporary tables in database \"{}\"", super::system::CATALOG)));
        }
        if !catalog::schema_exists(&mut *w, &temp.schema)? {
            catalog::create_schema(w, &temp.schema)?;
        }
        temp.graves.get_or_init(|| env.shared.graves.clone());
        temp.active.store(true, Relaxed);
        return Ok(temp.schema.clone());
    };
    Ok(schema)
}

/// Zapamiętuje, że przed zatwierdzeniem trzeba zajrzeć do tabel tymczasowych.
pub(super) fn has_on_commit(settings: &Settings) {
    if let Some(t) = settings.temp() {
        t.on_commit.store(true, Relaxed);
    }
}

/// Instrukcja użytkownika nie może sięgać do obiektów tymczasowych innej sesji. Sprawdzamy jej tekst, a nie każde szukanie nazwy, bo
/// `DROP FUNCTION` i zmiany nazw planują wszystkie zapisane widoki, także tymczasowe z innych sesji.
pub(super) fn check_foreign(p: &mut dyn PageRead, stmt: &Parsed, settings: &Settings) -> Result<()> {
    for (schema, pos) in &stmt.temps {
        if settings.temp().is_some_and(|t| t.schema == *schema) || !catalog::schema_exists(&mut *p, schema)? {
            continue;
        }
        let created = match &stmt.stmt {
            Statement::CreateTable(c) => Some(&c.name),
            Statement::CreateTableAs(c) => Some(&c.name),
            Statement::CreateView { name, .. } | Statement::CreateSequence { name, .. } => Some(name),
            _ => None,
        };
        if created.is_some_and(|n| n.schema.as_ref().is_some_and(|s| s.pos == *pos)) {
            continue; // własny błąd ma `relation_schema`
        }
        return Err(sql_err_at("0A000", "cannot access temporary tables of other sessions", *pos));
    }
    Ok(())
}

fn qualified(schema: &str, name: &str) -> ObjectName {
    let part = |text: &str| Name { text: text.to_string(), pos: 0 };
    ObjectName::qualified(part(schema), part(name))
}

/// Koniec transakcji, tuż przed zatwierdzeniem i po odłożonych sprawdzeniach: `ON COMMIT DELETE ROWS` i `DROP`. Gdy w schemacie nic nie
/// zostało, znika też on, a sesja wraca do zwykłej ścieżki i wspólnych planów.
pub(super) fn finish(w: &mut WriteView, env: Env) -> Result<()> {
    let Some(temp) = env.settings.temp().filter(|t| t.is_active()) else { return Ok(()) };
    let s = temp.schema.as_str();
    if temp.on_commit.load(Relaxed) {
        let tables = catalog::load_tables_in(&mut *w, s)?;
        let cleared = |t: &&Table| t.on_commit == OnCommit::DeleteRows;
        for t in tables.iter().filter(cleared) {
            let other = tables.iter().find(|o| !cleared(o) && o.foreign.iter().any(|f| f.schema == s && f.table == t.name));
            if let Some(o) = other {
                let mut e = sql_err("0A000", "unsupported ON COMMIT and foreign key combination");
                set_detail(&mut e, format!("Table \"{}\" references \"{}\", but they do not have the same ON COMMIT setting.", o.name, t.name));
                return Err(e);
            }
        }
        for t in tables.iter().filter(cleared) {
            // pustej tabeli nie ruszamy: transakcja, która jej nie dotknęła, nie ma czego zapisywać
            if !t.is_partitioned() && super::next_rows(w, t, &mut None)?.is_some() {
                t.indexes.iter().try_for_each(|ix| catalog::clear_index_storage(&mut *w, ix))?;
                BTree::new(&mut *w, t.tree()).clear()?;
            }
        }
        let gone: Vec<ObjectName> = tables.iter().filter(|t| t.on_commit == OnCommit::Drop).map(|t| qualified(s, &t.name)).collect();
        if !gone.is_empty() {
            ddl::drop_tables(w, env, &gone, true, true)?;
            privileges::tidy(w)?;
        }
    }
    if w.schema_changed() || !temp.committed.load(Relaxed) {
        let used = !catalog::load_tables_in(&mut *w, s)?.is_empty()
            || !catalog::load_views_in(&mut *w, s)?.is_empty()
            || !catalog::load_sequences_in(&mut *w, s)?.is_empty();
        if !used {
            if catalog::schema_exists(&mut *w, s)? {
                catalog::drop_schema_entry(w, s)?;
            }
            temp.on_commit.store(false, Relaxed);
        }
        temp.active.store(used, Relaxed);
        temp.committed.store(used, Relaxed);
    }
    Ok(())
}

/// Usuwa schematy tymczasowe zakończonych sesji.
pub(super) fn bury(w: &mut WriteView, env: Env, names: &[String]) -> Result<()> {
    for s in names {
        if catalog::schema_exists(&mut *w, s)? {
            ddl::drop_schema_contents(w, env, s, 0)?;
            catalog::drop_schema_entry(w, s)?;
            privileges::tidy(w)?;
        }
    }
    Ok(())
}

/// Schematy tymczasowe w pliku, którego nikt jeszcze nie używa (zostały po awarii albo w kopii zapasowej). Nowe sesje dostaną
/// wyższe numery, więc nie trafią na nie nawet, gdyby sprzątanie się nie udało.
pub(crate) fn orphans(p: &mut dyn PageRead) -> Result<Vec<String>> {
    let list: Vec<String> = catalog::load_schemas(p)?.into_iter().filter(|s| is_temp_schema(s)).collect();
    if let Some(max) = list.iter().filter_map(|s| number(s)).max() {
        NEXT.fetch_max(max.saturating_add(1), Relaxed);
    }
    Ok(list)
}

/// Czy obiekt z tego schematu wolno pokazać sesji o tej ścieżce (`information_schema`, lista indeksów)?
pub(crate) fn visible(schema: &str, search_path: &[String]) -> bool {
    !is_temp_schema(schema) || own(search_path) == Some(schema)
}

/// Błąd dla obiektów, których w schemacie tymczasowym nie tworzymy (funkcje, typy, sortowania).
pub(super) fn only_relations(pos: usize) -> Error {
    sql_err_at("0A000", "only tables, views and sequences can be created in a temporary schema", pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(list: &[&str]) -> Arc<[String]> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn search_paths_with_temporary_schema() {
        let check = |raw: &[&str], idle: &[&str], active: &[&str]| {
            assert_eq!(paths(&path(raw), "pg_temp_5"), (path(idle), path(active)), "{raw:?}");
        };
        check(&["$user", "public"], &["$user", "public"], &["pg_temp_5", "$user", "public"]);
        check(&["public", "pg_temp"], &["public", "pg_temp"], &["public", "pg_temp", "pg_temp_5"]);
        check(&["pg_temp_5", "pg_temp_7", "a"], &["pg_temp", "a"], &["pg_temp", "pg_temp_5", "a"]);
        check(&[], &[], &["pg_temp_5"]);
        assert!(!is_temp_schema("pg_temp") && !is_temp_schema("pg_temp_") && !is_temp_schema("pg_temp_x") && is_temp_schema("pg_temp_12"));
    }
}
