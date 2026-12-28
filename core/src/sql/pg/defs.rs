//! Teksty definicji: `pg_get_indexdef`, `pg_get_constraintdef`, `pg_get_functiondef` i podobne. Układ jest z PostgreSQL, ale wyrażenia są takie, jak je
//! zapisano: PostgreSQL odtwarza je z drzewa i dopisuje rzutowania (`n > (0)::numeric`), a my mamy ich tekst (`n > 0`).

use super::super::ast::{Action, ArgMode, Deferral, Expr, Language, ReturnType, TRIG_DELETE, TRIG_INSERT, TRIG_TRUNCATE, TRIG_UPDATE, TriggerLevel, TriggerTiming, Volatility};
use super::super::catalog::{self, Column, Part, Table, Trigger};
use super::super::ast::Strategy;
use super::super::parser::quote_ident_strict as quote_ident;
use super::super::routine::{Function, Param};
use super::super::trigger::timing_name;
use super::{Dump, Rel, Rule};

fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Wyrażenie na liście (`CREATE INDEX`, `PARTITION BY`): samo wywołanie funkcji stoi bez nawiasów.
fn listed(e: &Expr, text: &str) -> String {
    if matches!(e, Expr::Call { .. }) { text.to_string() } else { format!("({text})") }
}

fn action(a: Action) -> &'static str {
    match a {
        Action::Nothing => "NO ACTION",
        Action::Restrict => "RESTRICT",
        Action::Cascade => "CASCADE",
        Action::SetNull => "SET NULL",
        Action::SetDefault => "SET DEFAULT",
    }
}

fn deferral(d: Deferral) -> &'static str {
    match d {
        Deferral::Never => "",
        Deferral::Immediate => " DEFERRABLE",
        Deferral::Deferred => " DEFERRABLE INITIALLY DEFERRED",
    }
}

fn names(t: &Table, columns: &[usize]) -> String {
    columns.iter().map(|&c| quote_ident(&t.columns[c].name)).collect::<Vec<_>>().join(", ")
}

/// DEFAULT albo wyrażenie kolumny generowanej.
pub fn column_default(t: &Table, c: &Column) -> Option<String> {
    match (&c.default, &c.sequence) {
        (Some((Expr::Null, _)), Some(_)) => None,
        (Some((_, text)), _) if c.generated => Some(format!("({text})")),
        (Some((_, text)), _) => Some(text.clone()),
        (None, Some(s)) if c.identity.is_none() => {
            let name = if t.schema == catalog::DEFAULT_SCHEMA { quote_ident(s) } else { format!("{}.{}", quote_ident(&t.schema), quote_ident(s)) };
            Some(format!("nextval({}::regclass)", literal(&name)))
        }
        _ => None,
    }
}

/// Nazwa metody dostępu z `pg_am`.
pub fn method(ix: &catalog::Index) -> &'static str {
    match ix {
        i if i.hnsw.is_some() => "hnsw",
        i if !i.gin.is_empty() => "gin",
        i if i.gist => "gist",
        _ => "btree",
    }
}

impl Dump {
    fn relation_text(&self, schema: &str, name: &str) -> String {
        let visible = self.relation(self.relation_oid(schema, name)).is_some_and(|r| self.relation_visible(r));
        self.qualified(visible, schema, name)
    }

    fn collate(&self, c: &Option<(String, String)>) -> String {
        let Some((schema, name)) = c else { return String::new() };
        let builtin = super::super::collation::is_builtin(name) && schema != catalog::DEFAULT_SCHEMA;
        format!(" COLLATE {}", self.qualified(builtin || schema == catalog::DEFAULT_SCHEMA, schema, name))
    }

    /// Klucz indeksu numer `i` (od 0), bez klasy i kierunku.
    pub fn index_key(&self, r: Rel, i: usize) -> Option<String> {
        let (t, ix) = self.index(r)?;
        let Some(ix) = ix else { return t.primary_key.get(i).map(|&c| quote_ident(&t.columns[c].name)) };
        match ix.parts.get(i) {
            Some(Part::Column(c)) => Some(quote_ident(&t.columns[*c].name)),
            Some(Part::Expr(e)) => Some(listed(&e.expr, &e.text)),
            None => ix.include.get(i - ix.parts.len()).map(|&c| quote_ident(&t.columns[c].name)),
        }
    }

    /// Klasa operatorów części, gdy nie jest domyślna.
    fn class(&self, t: &Table, ix: &catalog::Index, i: usize) -> String {
        let ty = match &ix.parts[i] {
            Part::Column(c) => t.columns[*c].ty,
            Part::Expr(e) => e.ty,
        };
        if let Some(h) = &ix.hnsw {
            return format!(" {}", h.ops.name());
        }
        match ix.gin.get(i) {
            Some(o) if super::super::gin::Ops::default_for(ty) != Some(*o) => format!(" {}", o.name(ty)),
            _ => String::new(),
        }
    }

    pub fn index_def(&self, r: Rel, pretty: bool) -> Option<String> {
        let (t, ix) = self.index(r)?;
        let table = if pretty { self.relation_text(&t.schema, &t.name) } else { format!("{}.{}", quote_ident(&t.schema), quote_ident(&t.name)) };
        let only = if t.scheme.is_some() { "ONLY " } else { "" };
        let Some(ix) = ix else {
            return Some(format!("CREATE UNIQUE INDEX {} ON {only}{table} USING btree ({})", quote_ident(&t.pk_name), names(t, &t.primary_key)));
        };
        let mut out = format!("CREATE {}INDEX {} ON {only}{table} USING {} (", if ix.is_unique() || ix.period { "UNIQUE " } else { "" }, quote_ident(&ix.name), method(ix));
        for i in 0..ix.parts.len() {
            if i > 0 {
                out += ", ";
            }
            out += &self.index_key(r, i)?;
            out += &self.collate(ix.collations.get(i).unwrap_or(&None));
            out += &self.class(t, ix, i);
            let o = ix.options.get(i).copied().unwrap_or(catalog::KeyOpt::ASC);
            out += if o.desc { " DESC" } else { "" };
            out += match (o.desc, o.nulls_first) {
                (true, false) => " NULLS LAST",
                (false, true) => " NULLS FIRST",
                _ => "",
            };
        }
        out.push(')');
        if !ix.include.is_empty() {
            out += &format!(" INCLUDE ({})", names(t, &ix.include));
        }
        if ix.nulls_equal {
            out += " NULLS NOT DISTINCT";
        }
        if let Some(h) = &ix.hnsw {
            out += &format!(" WITH (m='{}', ef_construction='{}')", h.m, h.ef_construction);
        }
        if let Some(p) = &ix.predicate {
            out += &format!(" WHERE ({})", p.text);
        }
        Some(out)
    }

    pub fn constraint_def(&self, r: Rule) -> String {
        match r {
            Rule::Key(t) => format!("PRIMARY KEY ({})", names(&self.tables[t], &self.tables[t].primary_key)),
            Rule::Index(t, i) => {
                let (t, ix) = (&self.tables[t], &self.tables[t].indexes[i]);
                if !ix.exclude.is_empty() && !ix.period {
                    let at = |n: usize| self.index_key(Rel::Index(self.place(t), i), n).unwrap_or_default();
                    let parts: Vec<_> = ix.exclude.iter().enumerate().map(|(n, o)| format!("{} WITH {}", at(n), o.text())).collect();
                    let filter = ix.predicate.as_ref().map_or_else(String::new, |p| format!(" WHERE ({})", p.text));
                    return format!("EXCLUDE USING gist ({}){filter}{}", parts.join(", "), deferral(ix.defer));
                }
                let mut out = String::from(if ix.primary { "PRIMARY KEY" } else { "UNIQUE" });
                out += if ix.nulls_equal { " NULLS NOT DISTINCT" } else { "" };
                out += &format!(" ({}{})", names(t, &ix.key_columns()), if ix.period { " WITHOUT OVERLAPS" } else { "" });
                if !ix.include.is_empty() {
                    out += &format!(" INCLUDE ({})", names(t, &ix.include));
                }
                out + deferral(ix.defer)
            }
            Rule::Foreign(t, i) => {
                let (t, f) = (&self.tables[t], &self.tables[t].foreign[i]);
                let list = |columns: Vec<&str>| {
                    let last = columns.len() - 1;
                    let one = |(i, c): (usize, &&str)| format!("{}{}", if f.period && i == last { "PERIOD " } else { "" }, quote_ident(c));
                    columns.iter().enumerate().map(one).collect::<Vec<_>>().join(", ")
                };
                let own = list(f.columns.iter().map(|&c| t.columns[c].name.as_str()).collect());
                let target = list(f.target.iter().map(String::as_str).collect());
                let mut out = format!("FOREIGN KEY ({own}) REFERENCES {}({target})", self.relation_text(&f.schema, &f.table));
                for (what, a) in [("UPDATE", f.on_update), ("DELETE", f.on_delete)] {
                    if a != Action::Nothing {
                        out += &format!(" ON {what} {}", action(a));
                    }
                }
                out + deferral(f.defer) + if f.not_valid { " NOT VALID" } else { "" }
            }
            Rule::Check(t, i) => {
                let c = &self.tables[t].checks[i];
                format!("CHECK (({})){}", c.text, if c.not_valid { " NOT VALID" } else { "" })
            }
            Rule::NotNull(t, c) => format!("NOT NULL {}", quote_ident(&self.tables[t].columns[c].name)),
            Rule::Domain(d, i) => {
                let c = &self.types.domains[d].checks[i];
                format!("CHECK (({})){}", c.expr, if c.validated { "" } else { " NOT VALID" })
            }
            Rule::DomainNotNull(_) => "NOT NULL".into(),
            Rule::Trigger(i) => format!("TRIGGER{}", deferral(super::rows::trigger(self, &self.triggers[i]).defer)),
        }
    }

    /// Miejsce tabeli na liście.
    fn place(&self, t: &Table) -> usize {
        self.tables.iter().position(|x| x.same_as(&t.schema, &t.name)).unwrap_or(0)
    }

    pub fn trigger_def(&self, view: bool, owner: usize, at: usize, pretty: bool) -> String {
        let (schema, name, list, columns): (_, _, &[Trigger], Vec<&str>) = if view {
            let v = &self.views[owner];
            (&v.schema, &v.name, &v.triggers, v.columns.iter().map(|c| c.name.as_str()).collect())
        } else {
            let t = &self.tables[owner];
            (&t.schema, &t.name, &t.triggers, t.columns.iter().map(|c| c.name.as_str()).collect())
        };
        let tr = &list[at];
        let mut events = Vec::new();
        for (bit, word) in [(TRIG_INSERT, "INSERT"), (TRIG_DELETE, "DELETE"), (TRIG_UPDATE, "UPDATE"), (TRIG_TRUNCATE, "TRUNCATE")] {
            if tr.events & bit != 0 {
                let of: Vec<_> = tr.columns.iter().filter_map(|&c| columns.get(c)).map(|c| quote_ident(c)).collect();
                events.push(if bit == TRIG_UPDATE && !of.is_empty() { format!("UPDATE OF {}", of.join(", ")) } else { word.into() });
            }
        }
        let table = if pretty { self.relation_text(schema, name) } else { format!("{}.{}", quote_ident(schema), quote_ident(name)) };
        let constraint = if tr.constraint { "CONSTRAINT " } else { "" };
        let mut out = format!("CREATE {constraint}TRIGGER {} {} {} ON {table}", quote_ident(&tr.name), timing_name(tr.timing), events.join(" OR "));
        out += match tr.defer {
            Deferral::Never if tr.constraint => " NOT DEFERRABLE INITIALLY IMMEDIATE",
            Deferral::Never => "",
            Deferral::Immediate => " DEFERRABLE INITIALLY IMMEDIATE",
            Deferral::Deferred => " DEFERRABLE INITIALLY DEFERRED",
        };
        if tr.old_table.is_some() || tr.new_table.is_some() {
            out += " REFERENCING";
            for (what, n) in [("OLD", &tr.old_table), ("NEW", &tr.new_table)] {
                if let Some(n) = n {
                    out += &format!(" {what} TABLE AS {}", quote_ident(n));
                }
            }
        }
        out += if tr.level == TriggerLevel::Row { " FOR EACH ROW" } else { " FOR EACH STATEMENT" };
        if let Some((_, when)) = &tr.when {
            out += &format!(" WHEN (({when}))");
        }
        let args: Vec<_> = tr.args.iter().map(|a| literal(a)).collect();
        let visible = tr.function_schema == "pg_catalog" || self.procs().any(|p| p.schema == tr.function_schema && p.name == tr.function && p.own.is_some() && self.proc_visible(p));
        out + &format!(" EXECUTE FUNCTION {}({})", self.qualified(visible, &tr.function_schema, &tr.function), args.join(", "))
    }

    /// `tgtype`: bity poziomu, chwili i zdarzeń.
    pub fn trigger_bits(t: &Trigger) -> i16 {
        let mut n = i16::from(t.level == TriggerLevel::Row);
        n |= match t.timing {
            TriggerTiming::Before => 2,
            TriggerTiming::After => 0,
            TriggerTiming::InsteadOf => 64,
        };
        for (ours, bit) in [(TRIG_INSERT, 4), (TRIG_DELETE, 8), (TRIG_UPDATE, 16), (TRIG_TRUNCATE, 32)] {
            if t.events & ours != 0 {
                n |= bit;
            }
        }
        n
    }

    fn parameter(&self, p: &Param, procedure: bool, default: bool) -> String {
        let mode = match p.mode {
            ArgMode::In if procedure => "IN ",
            ArgMode::In | ArgMode::Table => "",
            ArgMode::Out => "OUT ",
            ArgMode::InOut => "INOUT ",
            ArgMode::Variadic => "VARIADIC ",
        };
        let name = if p.name.is_empty() { String::new() } else { format!("{} ", quote_ident(&p.name)) };
        let default = p.default.as_ref().filter(|_| default).map_or_else(String::new, |d| format!(" DEFAULT {}", d.1));
        format!("{mode}{name}{}{default}", self.format_type(self.type_oid(p.ty), None))
    }

    pub fn arguments(&self, f: &Function, defaults: bool) -> String {
        let list = f.params.iter().filter(|p| p.mode != ArgMode::Table);
        list.map(|p| self.parameter(p, f.is_procedure(), defaults)).collect::<Vec<_>>().join(", ")
    }

    /// `RETURNS`; procedura nie ma wyniku.
    pub fn result(&self, f: &Function) -> Option<String> {
        let table: Vec<_> = f.params.iter().filter(|p| p.mode == ArgMode::Table).map(|p| self.parameter(p, false, false)).collect();
        if !table.is_empty() {
            return Some(format!("TABLE({})", table.join(", ")));
        }
        let set = if f.set { "SETOF " } else { "" };
        Some(match (&f.return_type, &f.row_of) {
            (ReturnType::Procedure, _) => return None,
            (ReturnType::Void, _) => "void".into(),
            (ReturnType::Trigger, _) => "trigger".into(),
            (ReturnType::Record, Some((s, n))) => format!("{set}{}", self.relation_text(s, n)),
            (ReturnType::Record, None) => format!("{set}record"),
            (ReturnType::Value(t), _) => format!("{set}{}", self.format_type(self.type_oid(*t), None)),
        })
    }

    /// Typ wyniku jako numer.
    pub fn result_oid(&self, f: &Function) -> u32 {
        match (&f.return_type, &f.row_of) {
            (ReturnType::Procedure | ReturnType::Void, _) => 2278,
            (ReturnType::Trigger, _) => 2279,
            (ReturnType::Record, Some((s, n))) => self.row_type_oid(s, n),
            (ReturnType::Record, None) => 2249,
            (ReturnType::Value(t), _) => self.type_oid(*t),
        }
    }

    pub fn function_def(&self, f: &Function) -> String {
        let (kind, tag) = if f.is_procedure() { ("PROCEDURE", "$procedure$") } else { ("FUNCTION", "$function$") };
        let mut out = format!("CREATE OR REPLACE {kind} {}.{}({})\n", quote_ident(&f.schema), quote_ident(f.name()), self.arguments(f, true));
        if let Some(r) = self.result(f) {
            out += &format!(" RETURNS {r}\n");
        }
        out += match f.language {
            Language::Sql => " LANGUAGE sql\n",
            Language::Native => " LANGUAGE c\n",
            _ => " LANGUAGE plpgsql\n",
        };
        let volatility = match f.volatility {
            Volatility::Immutable => " IMMUTABLE",
            Volatility::Stable => " STABLE",
            Volatility::Volatile => "",
        };
        let options = format!("{volatility}{}{}", if f.strict { " STRICT" } else { "" }, if f.definer { " SECURITY DEFINER" } else { "" });
        if !options.is_empty() {
            out += &format!("{options}\n");
        }
        // znacznik nie może wystąpić w treści
        let mut tag = tag.to_string();
        while f.body.contains(&tag) {
            tag.insert(tag.len() - 1, 'x');
        }
        let library = f.extension().map_or(String::new(), |e| format!("'$libdir/{e}', "));
        out + &format!("AS {library}{tag}{}{tag}\n", f.source())
    }

    /// `PARTITION BY ...` bez dwóch pierwszych słów.
    pub fn partition_key(&self, t: &Table) -> Option<String> {
        let s = t.scheme.as_ref()?;
        let word = match s.strategy {
            Strategy::Range => "RANGE",
            Strategy::List => "LIST",
            Strategy::Hash => "HASH",
        };
        let part = |k: &super::super::partition::Key| {
            let e = match &k.part {
                Part::Column(c) => quote_ident(&t.columns[*c].name),
                Part::Expr(e) => listed(&e.expr, &e.text),
            };
            e + &self.collate(&k.collation)
        };
        Some(format!("{word} ({})", s.keys.iter().map(part).collect::<Vec<_>>().join(", ")))
    }

    /// Granice partycji.
    pub fn partition_bound(&self, t: &Table) -> Option<String> {
        let (schema, name) = t.parent.as_deref()?;
        let up = self.tables.iter().find(|x| x.same_as(schema, name))?;
        up.scheme.as_ref()?.children.iter().find(|c| c.schema == t.schema && c.name == t.name).map(|c| c.bounds.text())
    }
}
