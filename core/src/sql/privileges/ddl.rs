//! Kto może zmieniać obiekty bazy: sprawdzane raz, na początku instrukcji i tylko dla ról, które nie są administratorami. Czego instrukcja
//! nie znajdzie, tego tu nie zgłaszamy – zrobi to ona sama. Prawa do danych (SELECT, INSERT...) sprawdza wiązanie, a `CREATE` w schemacie
//! i `TEMP` wybór miejsca na nowy obiekt (`ddl::target_schema`, `temp::relation_schema`).

use super::super::ast::{Alter, AlterTypeAction, AstReturnType, AttributeAction, AttributeSpec, ColumnSpec, CommentOn, Copy, CreateTable, FunctionArg, FunctionRef, Name, ObjectName, References, Reindex, RoutineKind, SchemaObjKind, Statement, TypeName};
use super::super::catalog::{Table, UserType};
use super::super::exec::Env;
use super::super::{ddl, extension, operator, routine};
use super::*;
use crate::pager::WriteView;

/// Czy po instrukcji mogło ubyć obiektów albo kolumn ([`tidy`])? Wymienione są te, po których na pewno nie: nowa instrukcja sprząta.
pub fn may_remove(stmt: &Statement) -> bool {
    !matches!(
        stmt,
        Statement::Privileges(_)
            | Statement::Owner { .. }
            | Statement::DefaultPrivileges(_)
            | Statement::ReassignOwned { .. }
            | Statement::AlterRoutine { .. }
            | Statement::Comment { .. }
            | Statement::CreateTable(_)
            | Statement::CreateIndex { .. }
            | Statement::AttachIndex { .. }
            | Statement::CreateSequence { .. }
            | Statement::CreateSchema { .. }
            | Statement::CreateRole { .. }
            | Statement::GrantRole { .. }
    )
}

pub fn check(w: &mut WriteView, env: Env, stmt: &Statement) -> Result<()> {
    let me = acting().current;
    if me == ADMIN {
        return Ok(());
    }
    let objects = &env.shared.objects;
    let roles = objects.roles(w, env.private)?;
    if roles.is_superuser(me) {
        return Ok(());
    }
    let access = objects.access(w, env.private)?;
    Rules { w, env, roles, access, me }.statement(stmt)
}

/// Kontrola uprawnień dla fazy 1 `DROP INDEX CONCURRENTLY` na snapshocie (bez pisarza).
pub fn check_drop_index(p: &mut dyn PageRead, env: Env, name: &ObjectName) -> Result<()> {
    let me = acting().current;
    if me == ADMIN {
        return Ok(());
    }
    let objects = &env.shared.objects;
    let roles = objects.roles(&mut *p, env.private)?;
    if roles.is_superuser(me) {
        return Ok(());
    }
    let access = objects.access(&mut *p, env.private)?;
    let path = env.search_path();
    let found = if let Some(t) = lenient(objects.resolve_table(&mut *p, env.private, path, name))? {
        Some(Found { object: Object::table(&t), index: None })
    } else if let Some(v) = lenient(objects.resolve_view(&mut *p, env.private, path, name))? {
        Some(Found { object: Object::view(&v), index: None })
    } else if let Some(s) = lenient(objects.resolve_sequence(&mut *p, env.private, path, name.schema_str(), &name.name.text))? {
        Some(Found { object: Object::sequence(&s.schema, &s.name), index: None })
    } else {
        lenient(ddl::resolve_index_owner_in(p, env, name))?.map(|(schema, table)| Found {
            object: Object { kind: Kind::Table, key: catalog::table_key(&schema, &table), name: table },
            index: Some(name.name.text.clone()),
        })
    };
    if let Some(f) = found {
        let owns = access.owns(&roles, me, &f.object)
            || catalog::schema_of_key(&f.object.key).is_some_and(|s| access.owns(&roles, me, &Object::schema(s)));
        if !owns {
            return Err(f.not_owner());
        }
    }
    Ok(())
}

/// `TRUNCATE ... RESTART IDENTITY`: sekwencje tabeli może zerować tylko ich właściciel.
pub fn check_restart(w: &mut WriteView, env: Env, t: &Table) -> Result<()> {
    let me = acting().current;
    let (roles, access) = (env.shared.objects.roles(w, env.private)?, env.shared.objects.access(w, env.private)?);
    for seq in t.columns.iter().filter_map(|c| c.sequence.as_deref()) {
        let o = Object::sequence(&t.schema, seq);
        if !roles.is_superuser(me) && !access.owns(&roles, me, &o) {
            return Err(not_owner(&o));
        }
    }
    Ok(())
}

/// Obiekt z instrukcji i jego schemat. Indeks nie ma własnych uprawnień: `object` jest wtedy jego tabelą, a `index` nazwą do błędu.
struct Found {
    object: Object,
    index: Option<String>,
}

impl Found {
    fn not_owner(&self) -> Error {
        match &self.index {
            Some(name) => sql_err("42501", format!("must be owner of index {name}")),
            None => not_owner(&self.object),
        }
    }
}

/// Brak obiektu zgłosi sama instrukcja, a brak `USAGE` do schematu zgłaszamy od razu.
fn lenient<T>(r: Result<Option<T>>) -> Result<Option<T>> {
    match r {
        Err(Error::Sql(e)) if e.code != "42501" => Ok(None),
        r => r,
    }
}

struct Rules<'a, 'w> {
    w: &'w mut WriteView<'a>,
    env: Env<'w>,
    roles: Arc<Roles>,
    access: Arc<AccessMap>,
    me: u32,
}

impl Rules<'_, '_> {
    fn has(&self, o: &Object, right: u16) -> bool {
        self.access.rights(&self.roles, self.me, o) & right != 0
    }

    fn owns(&self, o: &Object) -> bool {
        self.access.owns(&self.roles, self.me, o)
    }

    fn need(&self, o: &Object, right: u16) -> Result<()> {
        if self.has(o, right) { Ok(()) } else { Err(denied(o)) }
    }

    fn own(&self, o: &Object) -> Result<()> {
        if self.owns(o) { Ok(()) } else { Err(not_owner(o)) }
    }

    fn superuser(&self, what: &str) -> Result<()> {
        check_file(&self.roles, what)
    }

    fn table(&mut self, n: &ObjectName) -> Result<Option<Arc<Table>>> {
        lenient(self.env.shared.objects.resolve_table(&mut *self.w, self.env.private, self.env.search_path(), n))
    }

    fn relation(&mut self, n: &ObjectName) -> Result<Option<Found>> {
        let env = self.env;
        let (objects, path, private) = (&env.shared.objects, env.search_path(), env.private);
        let whole = |object| Ok(Some(Found { object, index: None }));
        if let Some(t) = self.table(n)? {
            return whole(Object::table(&t));
        }
        if let Some(v) = lenient(objects.resolve_view(&mut *self.w, private, path, n))? {
            return whole(Object::view(&v));
        }
        if let Some(s) = lenient(objects.resolve_sequence(&mut *self.w, private, path, n.schema_str(), &n.name.text))? {
            return whole(Object::sequence(&s.schema, &s.name));
        }
        Ok(lenient(ddl::resolve_index_owner(self.w, self.env, n))?.map(|(schema, table)| Found {
            object: Object { kind: Kind::Table, key: catalog::table_key(&schema, &table), name: table },
            index: Some(n.name.text.clone()),
        }))
    }

    fn routine(&mut self, f: &FunctionRef, kind: RoutineKind) -> Result<Option<Object>> {
        Ok(lenient(routine::resolve_target(self.w, self.env, f, kind))?.map(|f| Object::function(&f)))
    }

    fn user_type(&mut self, n: &ObjectName) -> Result<Option<UserType>> {
        lenient(self.env.shared.objects.resolve_type(&mut *self.w, self.env.private, self.env.search_path(), n))
    }

    fn collation(&mut self, n: &ObjectName) -> Result<Option<Object>> {
        let found = lenient(self.env.shared.objects.resolve_collation(&mut *self.w, self.env.private, self.env.search_path(), n))?;
        Ok(found.map(|c| Object::collation(&c.schema, &c.name)))
    }

    fn operator(&mut self, f: &FunctionRef) -> Result<Option<Object>> {
        Ok(lenient(operator::resolve(self.w, self.env, f))?.map(|o| Object::operator(&o)))
    }

    fn text(&mut self, what: What, n: &ObjectName) -> Result<Option<Object>> {
        Ok(lenient(tsobject::resolve(self.w, self.env, what, n))?.map(|o| tsobject::privilege_object(&o)))
    }

    fn schema(&mut self, n: &Name) -> Result<Option<Object>> {
        Ok(catalog::schema_exists(&mut *self.w, &n.text)?.then(|| Object::schema(&n.text)))
    }

    /// Zmiana obiektu, który już jest.
    fn alter(&mut self, n: &ObjectName) -> Result<()> {
        match self.relation(n)? {
            Some(f) if !self.owns(&f.object) => Err(f.not_owner()),
            _ => Ok(()),
        }
    }

    /// Nowa nazwa obiektu wymaga prawa tworzenia w jego schemacie.
    fn create_beside(&self, o: &Object) -> Result<()> {
        catalog::schema_of_key(&o.key).filter(|s| !super::super::temp::is_temp_schema(s)).map_or(Ok(()), |s| self.need(&Object::schema(s), CREATE))
    }

    fn rename(&mut self, n: &ObjectName) -> Result<()> {
        self.alter(n)?;
        match self.relation(n)? {
            Some(f) => self.create_beside(&f.object),
            None => Ok(()),
        }
    }

    /// Usunąć obiekt może też właściciel jego schematu. Zależnych obiektów z `CASCADE` nikt nie sprawdza, jak w PostgreSQL.
    fn may_drop(&self, o: &Object) -> bool {
        self.owns(o) || catalog::schema_of_key(&o.key).is_some_and(|s| self.owns(&Object::schema(s)))
    }

    fn drop(&self, o: Option<Object>) -> Result<()> {
        match o {
            Some(o) if !self.may_drop(&o) => Err(not_owner(&o)),
            _ => Ok(()),
        }
    }

    fn drop_relations(&mut self, names: &[ObjectName]) -> Result<()> {
        for n in names {
            if let Some(f) = self.relation(n)?
                && !self.may_drop(&f.object)
            {
                return Err(f.not_owner());
            }
        }
        Ok(())
    }

    /// Typ użytkownika w opisie nowego obiektu.
    fn uses(&mut self, ty: &TypeName) -> Result<()> {
        let TypeName::Custom { name, .. } = ty else { return Ok(()) };
        match self.user_type(name)? {
            Some(t) => self.need(&Object { kind: Kind::Type, ..Object::user_type(&t) }, USAGE),
            None => Ok(()),
        }
    }

    fn columns(&mut self, list: &[ColumnSpec]) -> Result<()> {
        list.iter().try_for_each(|c| self.uses(&c.ty))
    }

    fn attributes(&mut self, list: &[AttributeSpec]) -> Result<()> {
        list.iter().try_for_each(|a| self.uses(&a.ty))
    }

    fn arguments(&mut self, list: &[FunctionArg]) -> Result<()> {
        list.iter().try_for_each(|a| self.uses(&a.ty))
    }

    /// Klucz obcy: `REFERENCES` do wskazywanych kolumn.
    fn references(&mut self, r: &References) -> Result<()> {
        let Some(t) = self.table(&r.table)? else { return Ok(()) };
        let o = Object::table(&t);
        let target: Vec<&str> = match r.target.is_empty() {
            true => t.primary_key.iter().map(|&c| t.columns[c].name.as_str()).collect(),
            false => r.target.iter().map(|n| n.text.as_str()).collect(),
        };
        let may = |c: &str| self.access.column_rights(&self.roles, self.me, &o, c) & REFERENCES != 0;
        if self.has(&o, REFERENCES) || !target.is_empty() && target.into_iter().all(may) { Ok(()) } else { Err(denied(&o)) }
    }

    fn table_elements(&mut self, c: &CreateTable) -> Result<()> {
        if let Some(of) = &c.partition_of {
            self.alter(&of.parent)?; // typy kolumn są z tabeli nadrzędnej
        } else {
            self.columns(&c.columns)?;
        }
        c.inherits.iter().try_for_each(|p| self.alter(p))?;
        for l in &c.like {
            if let Some(f) = self.relation(&l.source)? {
                self.need(&f.object, SELECT)?;
            }
        }
        // wskazywana tabela może być tą, która dopiero powstaje: wtedy jej nie znajdziemy
        c.foreign.iter().try_for_each(|(_, r)| self.references(r))
    }

    fn alter_table(&mut self, name: &ObjectName, actions: &[Alter]) -> Result<()> {
        self.alter(name)?;
        for a in actions {
            match a {
                Alter::RenameTable(_) => self.rename(name)?,
                Alter::Add { element, .. } => self.table_elements(element)?,
                Alter::Type { ty, .. } => self.uses(ty)?,
                // `SET SCHEMA`: prawo do nowego schematu sprawdza samo przeniesienie
                Alter::SetSchema(_)
                | Alter::Owner(_)
                | Alter::ViewOptions(_)
                | Alter::Validate(_)
                | Alter::NoEffect { .. }
                | Alter::DropColumn { .. }
                | Alter::DropConstraint { .. }
                | Alter::Default { .. }
                | Alter::NotNull { .. }
                | Alter::Expression { .. }
                | Alter::DropIdentity { .. }
                | Alter::AddIdentity { .. }
                | Alter::Identity { .. }
                | Alter::RenameColumn(..)
                | Alter::RenameConstraint(..)
                | Alter::Constraint { .. }
                | Alter::RowSecurity { .. }
                | Alter::Trigger { .. }
                | Alter::Detach(_) => {}
                Alter::Attach { name, .. } | Alter::Inherit(name) => self.alter(name)?,
                Alter::NoInherit(_) => {}
            }
        }
        Ok(())
    }

    fn own_type(&mut self, n: &ObjectName) -> Result<()> {
        match self.user_type(n)? {
            // w błędach domena jest typem
            Some(t) => self.own(&Object { kind: Kind::Type, ..Object::user_type(&t) }),
            None => Ok(()),
        }
    }

    fn drop_types(&mut self, names: &[ObjectName]) -> Result<()> {
        for n in names {
            let t = self.user_type(n)?.map(|t| Object { kind: Kind::Type, ..Object::user_type(&t) });
            self.drop(t)?;
        }
        Ok(())
    }

    /// Nowa nazwa albo nowy schemat funkcji i sortowania.
    fn own_and_rename(&mut self, o: Option<Object>, rename: bool) -> Result<()> {
        let Some(o) = o else { return Ok(()) };
        self.own(&o)?;
        if rename { self.create_beside(&o) } else { Ok(()) }
    }

    /// `CREATE OR REPLACE` podmienia tylko własny obiekt.
    fn replace_function(&mut self, name: &ObjectName, args: &[FunctionArg]) -> Result<()> {
        let args = args.iter().filter(|a| a.mode.is_input()).map(|a| a.ty.clone()).collect();
        let found = self.routine(&FunctionRef { name: name.clone(), args: Some(args) }, RoutineKind::Any)?;
        let Some(o) = found else { return Ok(()) };
        // bez schematu w nazwie nowa funkcja powstaje w bieżącym, a znaleziona może leżeć dalej na ścieżce
        let here = match &name.schema {
            Some(_) => true,
            None => {
                let current = self.env.shared.objects.current_schema(&mut *self.w, self.env.private, self.env.search_path())?;
                current.as_deref() == catalog::schema_of_key(&o.key)
            }
        };
        if here { self.own(&o) } else { Ok(()) }
    }

    /// Miejsce komentarza: kolumna, ograniczenie i wyzwalacz należą do relacji.
    fn comment(&mut self, on: &CommentOn) -> Result<()> {
        match on {
            CommentOn::Table(n) | CommentOn::View(n) | CommentOn::MatView(n) | CommentOn::Index(n) | CommentOn::Sequence(n) => self.alter(n),
            CommentOn::Column(n, _) | CommentOn::Constraint(_, n) | CommentOn::Trigger(_, n) | CommentOn::Policy(_, n) => self.own_relation(n),
            CommentOn::Type(n) | CommentOn::Domain(n) | CommentOn::DomainConstraint(_, n) => self.own_type(n),
            CommentOn::Schema(n) => self.schema(n)?.map_or(Ok(()), |o| self.own(&o)),
            CommentOn::Collation(n) => {
                let o = self.collation(n)?;
                self.own_and_rename(o, false)
            }
            CommentOn::Routine(f, kind) => {
                let o = self.routine(f, *kind)?;
                self.own_and_rename(o, false)
            }
            CommentOn::Operator(f) => {
                let o = self.operator(f)?;
                self.own_and_rename(o, false)
            }
            CommentOn::Text(what, n) => {
                let o = self.text(*what, n)?;
                self.own_and_rename(o, false)
            }
            CommentOn::Extension(n) => self.own_extension(n),
            CommentOn::Role(_) => Ok(()), // sprawdza `roles::change`
        }
    }

    fn own_extension(&mut self, n: &Name) -> Result<()> {
        let o = extension::object(&n.text);
        if catalog::has_key(&mut *self.w, &o.key)? { self.own(&o) } else { Ok(()) }
    }

    /// Część relacji: PostgreSQL mówi wtedy o „relacji”, nie o tabeli.
    fn own_relation(&mut self, n: &ObjectName) -> Result<()> {
        match self.relation(n)? {
            Some(f) if !self.owns(&f.object) => Err(sql_err("42501", format!("must be owner of relation {}", f.object.name))),
            _ => Ok(()),
        }
    }

    fn maintain(&mut self, n: &ObjectName) -> Result<()> {
        match self.relation(n)? {
            Some(f) if !self.has(&f.object, MAINTAIN) => Err(match f.index {
                Some(i) => sql_err("42501", format!("permission denied for index {i}")),
                None => denied(&f.object),
            }),
            _ => Ok(()),
        }
    }

    fn statement(&mut self, stmt: &Statement) -> Result<()> {
        match stmt {
            // dane: sprawdza wiązanie
            Statement::Empty
            | Statement::Select(_)
            | Statement::Insert(_)
            | Statement::Update(_)
            | Statement::Delete { .. }
            | Statement::Merge(_)
            | Statement::With { .. }
            | Statement::Truncate { .. }
            | Statement::Call { .. }
            | Statement::Do { .. }
            | Statement::Explain(..) => Ok(()),
            // sesja
            Statement::Set { .. }
            | Statement::Reset { .. }
            | Statement::Show { .. }
            | Statement::SetRole { .. }
            | Statement::Listen(_)
            | Statement::Unlisten(_)
            | Statement::Notify { .. }
            | Statement::Savepoint(_)
            | Statement::Prepare(_)
            | Statement::Execute(_)
            | Statement::Deallocate(_)
            | Statement::Discard(_)
            | Statement::LockTable(_)
            | Statement::Declare(_)
            | Statement::Fetch(_)
            | Statement::CloseCursor(_)
            | Statement::Analyze(_)
            | Statement::SetConstraints { .. } => Ok(()),
            // własne reguły mają `roles::change` i `privileges::change`
            Statement::CreateRole { .. }
            | Statement::AlterRole { .. }
            | Statement::DropRole { .. }
            | Statement::GrantRole { .. }
            | Statement::RevokeRole { .. }
            | Statement::Privileges(_)
            | Statement::DefaultPrivileges(_)
            | Statement::ReassignOwned { .. }
            | Statement::DropOwned { .. }
            | Statement::Owner { .. } => Ok(()),
            Statement::NoEffect { on: None, .. } => Ok(()),
            Statement::CreateExtension(c) => {
                if extension::is_built_in(&c.name.text) || self.has(&Object::database(), CREATE) || catalog::has_key(&mut *self.w, &extension::key(&c.name.text))? {
                    return Ok(());
                }
                let e = sql_err("42501", format!("permission denied to create extension \"{}\"", c.name.text));
                Err(e.with_hint("Must have CREATE privilege on current database to create this extension."))
            }
            Statement::AlterExtension { name, .. } => self.own_extension(name),
            Statement::DropExtension { names, .. } => names.iter().try_for_each(|n| self.own_extension(n)),
            Statement::NoEffect { on: Some(on), .. } | Statement::Comment { on, .. } => self.comment(on),
            Statement::Copy(c) => match c.file {
                Some(_) => self.superuser(copy_file(c)),
                None => Ok(()),
            },
            Statement::Backup(_) => self.superuser("back up the database"),
            Statement::RunScript { .. } => self.superuser("run a script from a file"),
            Statement::CreateSchema { .. } => self.need(&Object::database(), CREATE),
            Statement::DropSchema { names, .. } => {
                for n in names {
                    if let Some(o) = self.schema(n)? {
                        self.own(&o)?;
                    }
                }
                Ok(())
            }
            Statement::AlterSchemaRename { name, .. } => {
                let Some(o) = self.schema(name)? else { return Ok(()) };
                self.own(&o)?;
                self.need(&Object::database(), CREATE)
            }
            Statement::SetSchema { kind, name, args, .. } => {
                let routine = |kind| (FunctionRef { name: name.clone(), args: args.clone() }, kind);
                let (f, kind) = match kind {
                    SchemaObjKind::Sequence => return self.alter(name),
                    SchemaObjKind::Type | SchemaObjKind::Domain => return self.own_type(name),
                    SchemaObjKind::Collation => {
                        let o = self.collation(name)?;
                        return self.own_and_rename(o, false);
                    }
                    SchemaObjKind::Operator => {
                        let o = self.operator(&FunctionRef { name: name.clone(), args: args.clone() })?;
                        return self.own_and_rename(o, false);
                    }
                    SchemaObjKind::Text(what) => {
                        let o = self.text(*what, name)?;
                        return self.own_and_rename(o, false);
                    }
                    SchemaObjKind::Function => routine(RoutineKind::Function),
                    SchemaObjKind::Procedure => routine(RoutineKind::Procedure),
                    SchemaObjKind::Aggregate => routine(RoutineKind::Aggregate),
                    SchemaObjKind::Routine => routine(RoutineKind::Any),
                };
                let o = self.routine(&f, kind)?;
                self.own_and_rename(o, false)
            }
            Statement::RenameRoutine { target, kind, .. } => {
                let o = self.routine(target, *kind)?;
                self.own_and_rename(o, true)
            }
            Statement::AlterRoutine { target, kind, .. } => {
                let o = self.routine(target, *kind)?;
                self.own_and_rename(o, false)
            }
            Statement::CreateType { .. } => Ok(()),
            Statement::CreateRange(c) => self.uses(&c.subtype),
            Statement::CreateComposite { attributes, .. } => self.attributes(attributes),
            Statement::AlterType { name, action } => {
                self.own_type(name)?;
                match action {
                    AlterTypeAction::Attributes(list) => list.iter().try_for_each(|a| match a {
                        AttributeAction::Add(s) | AttributeAction::Alter(s) => self.uses(&s.ty),
                        AttributeAction::Drop { .. } => Ok(()),
                    }),
                    AlterTypeAction::AddValue { .. } | AlterTypeAction::RenameValue { .. } | AlterTypeAction::RenameTo(_) | AlterTypeAction::RenameAttribute { .. } => Ok(()),
                }
            }
            Statement::CreateDomain { ty, .. } => self.uses(ty),
            Statement::AlterDomain { name, .. } => self.own_type(name),
            Statement::DropType { names, .. } | Statement::DropDomain { names, .. } => self.drop_types(names),
            Statement::CreateTable(c) => self.table_elements(c),
            Statement::CreateTableAs(_) | Statement::CreateMatView { .. } => Ok(()),
            Statement::CreateView { name, or_replace: true, .. } => {
                // tylko widok z tego samego schematu, w którym powstałby nowy
                let Some(f) = self.relation(name)?.filter(|f| f.index.is_none()) else { return Ok(()) };
                let current = self.env.shared.objects.current_schema(&mut *self.w, self.env.private, self.env.search_path())?;
                let here = name.schema.is_some() || catalog::schema_of_key(&f.object.key).is_some_and(|s| current.as_deref() == Some(s) || super::super::temp::is_temp_schema(s));
                if here { self.own(&f.object) } else { Ok(()) }
            }
            Statement::CreateView { .. } => Ok(()),
            Statement::DropTable { names, .. } | Statement::DropView { names, .. } | Statement::DropSequence { names, .. } | Statement::DropIndex { names, .. } => {
                self.drop_relations(names)
            }
            Statement::AlterTable { name, actions, .. } => self.alter_table(name, actions),
            Statement::AlterView { name, action, .. } => self.alter_table(name, std::slice::from_ref(action)),
            Statement::AlterSequence { name, .. } => self.alter(name),
            Statement::CreateSequence { .. } => Ok(()),
            Statement::RenameIndex { name, .. } | Statement::RenameSequence { name, .. } => self.rename(name),
            Statement::AttachIndex { name, partition } => {
                self.alter(name)?;
                self.alter(partition)
            }
            Statement::CreateIndex { table, .. } => self.rename(table),
            Statement::RefreshMatView { name, .. } => self.maintain(name),
            Statement::Reindex(Reindex::Index(n) | Reindex::Table(n)) => self.maintain(n),
            Statement::Reindex(Reindex::Schema(n)) => self.schema(n)?.map_or(Ok(()), |o| self.own(&o)),
            Statement::Reindex(Reindex::Everything { .. }) => self.own(&Object::database()),
            Statement::Vacuum(_) => Ok(()), // pomija tabele bez prawa `MAINTAIN`
            Statement::CreateCollation { .. } => Ok(()),
            Statement::DropCollation { names, .. } => {
                for n in names {
                    let o = self.collation(n)?;
                    self.drop(o)?;
                }
                Ok(())
            }
            Statement::CreateFunction(c) => {
                self.arguments(&c.args)?;
                if let Some(AstReturnType::Value(ty)) = &c.returns {
                    self.uses(ty)?;
                }
                if c.or_replace { self.replace_function(&c.name, &c.args) } else { Ok(()) }
            }
            Statement::CreateAggregate(c) => {
                self.arguments(&c.args)?;
                self.uses(&c.stype)?;
                if c.or_replace { self.replace_function(&c.name, &c.args) } else { Ok(()) }
            }
            Statement::CreateOperator(c) => c.left.iter().chain(&c.right).try_for_each(|t| self.uses(t)),
            Statement::AlterOperator { target, .. } => {
                let o = self.operator(target)?;
                self.own_and_rename(o, false)
            }
            Statement::DropOperator { list, .. } => {
                for f in list {
                    let o = self.operator(f)?;
                    self.drop(o)?;
                }
                Ok(())
            }
            Statement::CreateTextConfig { .. } | Statement::CreateTextDictionary { .. } => Ok(()),
            Statement::AlterTextConfig { name, .. } => {
                let o = self.text(What::Configuration, name)?;
                self.own_and_rename(o, false)
            }
            Statement::AlterTextDictionary { name, .. } => {
                let o = self.text(What::Dictionary, name)?;
                self.own_and_rename(o, false)
            }
            Statement::RenameTextObject { what, name, .. } => {
                let o = self.text(*what, name)?;
                self.own_and_rename(o, true)
            }
            Statement::DropTextObject { what, list, .. } => {
                for n in list {
                    let o = self.text(*what, n)?;
                    self.drop(o)?;
                }
                Ok(())
            }
            Statement::DropFunction { list, kind, .. } => {
                for f in list {
                    let o = self.routine(f, *kind)?;
                    self.drop(o)?;
                }
                Ok(())
            }
            Statement::CreateTrigger(c) => {
                if let Some(f) = self.relation(&c.table)? {
                    self.need(&f.object, TRIGGER)?;
                }
                match self.routine(&FunctionRef { name: c.function.clone(), args: Some(Vec::new()) }, RoutineKind::Function)? {
                    Some(o) => self.need(&o, EXECUTE),
                    None => Ok(()),
                }
            }
            Statement::DropTrigger { table, .. } => self.own_relation(table),
            Statement::CreatePolicy(c) => self.alter(&c.table),
            Statement::AlterPolicy(c) => self.alter(&c.table),
            Statement::RenamePolicy { table, .. } => self.alter(table),
            Statement::DropPolicy { table, .. } => self.own_relation(table),
            Statement::AlterTriggerRename { table, .. } => self.alter(table),
        }
    }
}

pub fn copy_file(c: &Copy) -> &'static str {
    if c.from { "COPY from a file" } else { "COPY to a file" }
}

/// Ścieżka instrukcji, która sięga do plików, zanim dojdzie do [`check`] (`BACKUP TO`, `RUNSCRIPT`).
pub fn check_file(roles: &Roles, what: &str) -> Result<()> {
    match roles.is_superuser(acting().current) {
        true => Ok(()),
        false => Err(sql_err("42501", format!("permission denied to {what}")).with_detail(format!("Only roles with the \"SUPERUSER\" attribute may {what}."))),
    }
}
