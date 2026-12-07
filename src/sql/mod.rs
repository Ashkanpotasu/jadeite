//! Warstwa SQL (dialekt PostgreSQL) nad B+drzewami.
//!
//! Droga zapytania: tekst → `lexer` (tokeny) → `parser` (AST) → `expr`/`exec` (nazwy, typy,
//! wybór zakresu klucza) → wiersze. Opis tabel trzyma `catalog`, zapis wierszy – `codec`.

mod ast;
mod catalog;
mod codec;
mod exec;
mod expr;
mod lexer;
mod parser;
mod types;

use std::collections::HashMap;
use std::ops::Bound;
use std::sync::{Arc, RwLock};

pub use exec::{ColumnInfo, Row, Rows};
pub use types::{DataType, Value};

use crate::btree::{BTree, Checker, Iter, Root, Source, TreeStats};
use crate::error::{Result, sql_err};
use crate::pager::{PageRead, WriteView};

/// Ile sparsowanych zapytań pamiętamy.
const STATEMENTS: usize = 256;

/// Pamięć wspólna dla wszystkich transakcji jednej bazy.
#[derive(Default)]
pub(crate) struct Shared {
    schema: catalog::SchemaCache,
    /// Tekst SQL → sparsowana instrukcja (aplikacje wysyłają w kółko te same teksty).
    statements: RwLock<HashMap<String, Arc<parser::Parsed>>>,
}

/// Instrukcja gotowa do wykonania (sparsowana, z właściwą liczbą parametrów).
pub(crate) struct Prepared(Arc<parser::Parsed>);

impl Shared {
    pub fn prepare(&self, sql: &str, params: &[Value]) -> Result<Prepared> {
        let cached = self.statements.read().unwrap_or_else(|e| e.into_inner()).get(sql).cloned();
        let parsed = match cached {
            Some(p) => p,
            None => {
                let p = Arc::new(parser::parse(sql).map_err(|e| e.with_char_position(sql))?);
                let mut map = self.statements.write().unwrap_or_else(|e| e.into_inner());
                if map.len() >= STATEMENTS {
                    map.clear();
                }
                map.insert(sql.to_string(), p.clone());
                p
            }
        };
        if params.len() != parsed.params {
            return Err(sql_err(
                "08P01",
                format!("{} parameters were supplied, but the statement requires {}", params.len(), parsed.params),
            ));
        }
        if params.iter().any(|p| p.as_str().is_some_and(|s| s.contains('\0'))) {
            return Err(sql_err("22021", "invalid byte sequence for encoding \"UTF8\": 0x00"));
        }
        Ok(Prepared(parsed))
    }

    /// Wykonuje SELECT. `private`: patrz [`WriteView::schema_changed`].
    pub fn query<'a>(
        &self,
        source: Source<'a>,
        private: bool,
        p: &Prepared,
        sql: &str,
        params: &[Value],
    ) -> Result<Rows<'a>> {
        let ast::Statement::Select(s) = &p.0.stmt else {
            return Err(sql_err("02000", "no results were returned by the query; use execute()"));
        };
        exec::select(source, self, private, s, params).map_err(|e| e.with_char_position(sql))
    }

    pub fn execute(&self, w: &mut WriteView, p: &Prepared, sql: &str, params: &[Value]) -> Result<u64> {
        exec::execute(w, self, &p.0.stmt, params).map_err(|e| e.with_char_position(sql))
    }
}

/// Sprawdza cały plik: drzewo klucz–wartość, katalog, drzewo i każdy wiersz każdej tabeli,
/// listę wolnych stron.
pub(crate) fn check_database<P: PageRead>(mut pager: P) -> Result<TreeStats> {
    let mut c = Checker::default();
    BTree::new(&mut pager, Root::Kv).check(&mut c)?;
    BTree::new(&mut pager, Root::Catalog).check(&mut c)?;
    for t in catalog::load_all(&mut pager)? {
        BTree::new(&mut pager, t.tree()).check(&mut c)?;
        for entry in Iter::new(Source::Borrowed(&mut pager), t.tree(), Bound::Unbounded, Bound::Unbounded) {
            let (k, v) = entry?;
            codec::decode_row(&t, &k, &v)?;
        }
    }
    c.finish(pager)
}
