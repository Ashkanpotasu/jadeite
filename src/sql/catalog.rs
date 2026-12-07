//! Katalog: opis tabel zapisany w osobnym B+drzewie (korzeń w nagłówku pliku).
//!
//! ```text
//! klucz [1]                        → następny wolny numer tabeli u32 LE
//! klucz [2] "public" 00 nazwa      → opis tabeli:
//!   [wersja opisu u8 = 1][numer u32 LE][strona korzenia u64 LE]
//!   [liczba kolumn varint] i na kolumnę:
//!       [nazwa][typ u8][długość VARCHAR varint, 0 = bez limitu][flagi u8: 1 = NOT NULL, 2 = ma DEFAULT]
//!       [tekst wyrażenia DEFAULT, jeśli jest]
//!   [nazwa klucza głównego][liczba jego kolumn varint][numery kolumn varint...]
//! (nazwy i teksty: [długość varint][bajty UTF-8])
//! ```

use std::collections::HashMap;
use std::ops::Bound;
use std::sync::{Arc, RwLock};

use super::ast::Expr;
use super::codec::{Reader, key_is_lossless, put_varint};
use super::parser::parse_expr;
use super::types::DataType;
use crate::btree::{BTree, Iter, Root, Source, prefix_end};
use crate::error::{Error, Result};
use crate::page::PageId;
use crate::pager::{PageRead, PageWrite};

const NEXT_ID: &[u8] = &[1];
const TABLE_PREFIX: &[u8] = b"\x02public\0";
const TABLE_VERSION: u8 = 1;
const NOT_NULL: u8 = 1;
const HAS_DEFAULT: u8 = 2;

#[derive(Debug, Clone)]
pub struct Column {
    pub name: String,
    pub ty: DataType,
    pub not_null: bool,
    /// Wyrażenie DEFAULT i jego tekst.
    pub default: Option<(Expr, String)>,
}

#[derive(Debug)]
pub struct Table {
    pub id: u32,
    /// Stała strona korzenia drzewa z wierszami.
    pub root: PageId,
    pub name: String,
    pub columns: Vec<Column>,
    /// Kolumny klucza głównego; puste = ukryty numer wiersza.
    pub primary_key: Vec<usize>,
    pub pk_name: String,
    /// Kolumny trzymane w wartości wpisu (reszta jest w kluczu).
    pub stored: Vec<usize>,
}

impl Table {
    pub fn new(
        id: u32,
        root: PageId,
        name: String,
        columns: Vec<Column>,
        primary_key: Vec<usize>,
        pk_name: String,
    ) -> Table {
        let stored =
            (0..columns.len()).filter(|c| !primary_key.contains(c) || !key_is_lossless(columns[*c].ty)).collect();
        Table { id, root, name, columns, primary_key, pk_name, stored }
    }

    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == name)
    }

    pub fn tree(&self) -> Root {
        Root::Fixed(self.root)
    }
}

fn table_key(name: &str) -> Vec<u8> {
    [TABLE_PREFIX, name.as_bytes()].concat()
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_varint(out, s.len() as u64);
    out.extend(s.as_bytes());
}

fn encode_table(t: &Table) -> Vec<u8> {
    let mut out = vec![TABLE_VERSION];
    out.extend(t.id.to_le_bytes());
    out.extend(t.root.to_le_bytes());
    put_varint(&mut out, t.columns.len() as u64);
    for c in &t.columns {
        put_str(&mut out, &c.name);
        let (tag, len) = match c.ty {
            DataType::Boolean => (1, 0),
            DataType::SmallInt => (2, 0),
            DataType::Integer => (3, 0),
            DataType::BigInt => (4, 0),
            DataType::Double => (5, 0),
            DataType::Text => (6, 0),
            DataType::Varchar(n) => (7, n.unwrap_or(0)),
            DataType::Bytea => (8, 0),
        };
        out.push(tag);
        put_varint(&mut out, len.into());
        out.push(if c.not_null { NOT_NULL } else { 0 } | if c.default.is_some() { HAS_DEFAULT } else { 0 });
        if let Some((_, text)) = &c.default {
            put_str(&mut out, text);
        }
    }
    put_str(&mut out, &t.pk_name);
    put_varint(&mut out, t.primary_key.len() as u64);
    for &c in &t.primary_key {
        put_varint(&mut out, c as u64);
    }
    out
}

pub fn decode_table(name: &str, data: &[u8]) -> Result<Table> {
    let corrupt = || Error::Corruption(format!("malformed catalog entry of table \"{name}\""));
    let mut r = Reader(data);
    if r.u8()? != TABLE_VERSION {
        return Err(corrupt());
    }
    let id = u32::from_le_bytes(r.array()?);
    let root = u64::from_le_bytes(r.array()?);
    let mut columns = Vec::new();
    for _ in 0..r.len()? {
        let name = r.string()?;
        let tag = r.u8()?;
        let len = u32::try_from(r.varint()?).map_err(|_| corrupt())?;
        let ty = match tag {
            1 => DataType::Boolean,
            2 => DataType::SmallInt,
            3 => DataType::Integer,
            4 => DataType::BigInt,
            5 => DataType::Double,
            6 => DataType::Text,
            7 => DataType::Varchar((len > 0).then_some(len)),
            8 => DataType::Bytea,
            _ => return Err(corrupt()),
        };
        let flags = r.u8()?;
        let default = if flags & HAS_DEFAULT != 0 {
            let text = r.string()?;
            Some((parse_expr(&text).map_err(|_| corrupt())?, text))
        } else {
            None
        };
        columns.push(Column { name, ty, not_null: flags & NOT_NULL != 0, default });
    }
    let pk_name = r.string()?;
    let mut primary_key = Vec::new();
    for _ in 0..r.len()? {
        let c = r.len()?;
        if c >= columns.len() || primary_key.contains(&c) {
            return Err(corrupt());
        }
        primary_key.push(c);
    }
    r.finish()?;
    Ok(Table::new(id, root, name.to_string(), columns, primary_key, pk_name))
}

pub fn load<P: PageRead>(pager: P, name: &str) -> Result<Option<Table>> {
    let data = BTree::new(pager, Root::Catalog).get(&table_key(name))?;
    data.map(|d| decode_table(name, &d)).transpose()
}

/// Wszystkie tabele, w kolejności nazw.
pub fn load_all(pager: &mut dyn PageRead) -> Result<Vec<Table>> {
    let mut it = Iter::new(Source::Borrowed(pager), Root::Catalog, Bound::Included(TABLE_PREFIX), Bound::Unbounded);
    it.set_end(prefix_end(TABLE_PREFIX));
    it.map(|entry| {
        let (k, v) = entry?;
        let name = std::str::from_utf8(&k[TABLE_PREFIX.len()..])
            .map_err(|_| Error::Corruption("table name is not valid UTF-8".into()))?;
        decode_table(name, &v)
    })
    .collect()
}

/// Tworzy tabelę (nazwa musi być wolna).
pub fn create<P: PageWrite>(
    pager: &mut P,
    name: &str,
    columns: Vec<Column>,
    primary_key: Vec<usize>,
    pk_name: String,
) -> Result<()> {
    let root = BTree::create(pager)?;
    let mut cat = BTree::new(&mut *pager, Root::Catalog);
    let id = match cat.get(NEXT_ID)? {
        None => 1,
        Some(b) => u32::from_le_bytes(Reader(&b).array()?),
    };
    let next = id.checked_add(1).ok_or_else(|| Error::Corruption("table numbers exhausted".into()))?;
    cat.insert(NEXT_ID, &next.to_le_bytes())?;
    let t = Table::new(id, root, name.to_string(), columns, primary_key, pk_name);
    cat.insert(&table_key(name), &encode_table(&t))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

pub fn drop_table<P: PageWrite>(pager: &mut P, table: &Table) -> Result<()> {
    BTree::new(&mut *pager, table.tree()).destroy()?;
    BTree::new(&mut *pager, Root::Catalog).delete(&table_key(&table.name))?;
    pager.header_mut().schema_version += 1;
    Ok(())
}

/// Opisy tabel w pamięci, ważne dla jednej wersji schematu (numer w nagłówku pliku).
/// Dzięki temu zapytanie nie czyta katalogu z drzewa za każdym razem.
#[derive(Default)]
pub struct SchemaCache(RwLock<(u64, HashMap<String, Arc<Table>>)>);

impl SchemaCache {
    pub fn get(&self, version: u64, name: &str) -> Option<Arc<Table>> {
        let c = self.0.read().unwrap_or_else(|e| e.into_inner());
        if c.0 == version { c.1.get(name).cloned() } else { None }
    }

    pub fn put(&self, version: u64, table: &Arc<Table>) {
        let mut c = self.0.write().unwrap_or_else(|e| e.into_inner());
        if version < c.0 {
            return; // czytelnik ze starym snapshotem nie psuje cache nowszym
        }
        if version > c.0 {
            *c = (version, HashMap::new());
        }
        c.1.insert(table.name.clone(), table.clone());
    }
}
