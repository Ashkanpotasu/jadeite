//! Skompresowane listy kluczy wierszy (*posting lists*) w indeksach GIN (0.16.0, krok 28c, format 32).
//!
//! Dla nowych indeksów GIN (`ix.compact == true`) zamiast powtarzać `[term][klucz wiersza]` w każdym wpisie,
//! kolejne klucze wierszy tego samego termu są pakowane w porcje (*chunks*) leżące w całości w liściu B+drzewa:
//! - klucz B+drzewa: `[numer_części?][term][k0]` (`k0` = pierwszy klucz wiersza w porcji);
//! - wartość B+drzewa:
//!   - pusta (`&[]`) — singleton zawierający tylko `[k0]` (0 B narzutu dla rzadkich termów);
//!   - `[1][count: varint][delta_1: varint]...[delta_count: varint]` — delta-varint dla stałych kluczy 4 B (`u32` BE)
//!     albo 8 B (`u64` BE), gdzie `delta_i = val_i - val_{i-1} - 1`;
//!   - `[2][count: varint]([shared: varint][suf_len: varint][suf_bytes])*count` — front-coding dla dowolnych kluczy
//!     (złożonych, `TEXT`, `UUID` itd.).
//!
//! Starsze indeksy GIN (`ix.compact == false`, format ≤ 31) działają bez zmian do czasu `REINDEX`.

use std::ops::Bound as Range;

use super::term_len;
use crate::btree::{BTree, MAX_KEY_SIZE, Root, Scan, prefix_end};
use crate::error::{Error, Result};
use crate::page::PageId;
use crate::pager::{NoLog, PageRead, PageWrite};
use crate::sql::catalog::{Index, Table};
use crate::sql::spill::EntryStream;

const MODE_DELTA: u8 = 1;
const MODE_PREFIX: u8 = 2;

/// Docelowy maksymalny rozmiar wartości porcji (zawsze inline pod `btree::INLINE_LIMIT = 1000`).
const CHUNK_TARGET: usize = 700;
const INLINE_CAP: usize = 960;

#[inline]
fn max_val(btree_key_len: usize) -> usize {
    INLINE_CAP.saturating_sub(btree_key_len).min(CHUNK_TARGET)
}

fn corrupt(msg: &str) -> Error {
    Error::Corruption(format!("malformed GIN posting list: {msg}"))
}

#[inline]
fn put_varint(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push((n as u8) | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

#[inline]
fn get_varint(data: &[u8], pos: &mut usize) -> Result<u64> {
    let mut n = 0u64;
    let mut shift = 0u32;
    loop {
        let &b = data.get(*pos).ok_or_else(|| corrupt("truncated varint"))?;
        *pos += 1;
        if shift == 63 && b > 1 {
            return Err(corrupt("varint overflow"));
        }
        n |= u64::from(b & 0x7F) << shift;
        if b < 0x80 {
            return Ok(n);
        }
        shift += 7;
        if shift > 63 {
            return Err(corrupt("varint too long"));
        }
    }
}

/// Liczba **dodatkowych** kluczy wierszy w wartości porcji (bez `k0`), bez rozpakowywania.
/// Całkowita liczba wierszy w porcji to `1 + posting_count(val)?`.
pub(crate) fn posting_count(val: &[u8]) -> Result<usize> {
    if val.is_empty() {
        return Ok(0);
    }
    let mode = val[0];
    if mode != MODE_DELTA && mode != MODE_PREFIX {
        return Err(corrupt("unknown chunk mode"));
    }
    let mut pos = 1usize;
    let count = get_varint(val, &mut pos)?;
    let count = usize::try_from(count).map_err(|_| corrupt("posting count overflow"))?;
    if count == 0 {
        return Err(corrupt("zero posting count"));
    }
    let min_per_entry = if mode == MODE_PREFIX { 2 } else { 1 };
    if count > (val.len() - pos) / min_per_entry {
        return Err(corrupt("posting count exceeds chunk length"));
    }
    Ok(count)
}

#[inline]
fn as_fixed_u64(key: &[u8]) -> Option<u64> {
    match key.len() {
        4 => Some(u64::from(u32::from_be_bytes([key[0], key[1], key[2], key[3]]))),
        8 => Some(u64::from_be_bytes([key[0], key[1], key[2], key[3], key[4], key[5], key[6], key[7]])),
        _ => None,
    }
}

/// Koduje **posortowane, różne** klucze wierszy (włącznie z `k0`) do wartości porcji (bez `k0`).
pub(crate) fn encode_chunk(keys: &[Vec<u8>]) -> Vec<u8> {
    debug_assert!(!keys.is_empty());
    if keys.len() == 1 {
        return Vec::new();
    }
    let count = keys.len() - 1;
    let k0_len = keys[0].len();
    if (k0_len == 4 || k0_len == 8) && keys.iter().all(|k| k.len() == k0_len) {
        let mut out = Vec::with_capacity(2 + count * 2);
        out.push(MODE_DELTA);
        put_varint(&mut out, count as u64);
        let mut prev = as_fixed_u64(&keys[0]).expect("len checked");
        for k in &keys[1..] {
            let cur = as_fixed_u64(k).expect("len checked");
            debug_assert!(cur > prev, "posting list keys must be strictly ascending");
            let delta = cur - prev - 1;
            put_varint(&mut out, delta);
            prev = cur;
        }
        return out;
    }
    let mut out = Vec::with_capacity(2 + count * 8);
    out.push(MODE_PREFIX);
    put_varint(&mut out, count as u64);
    for pair in keys.windows(2) {
        let (prev, cur) = (&pair[0], &pair[1]);
        debug_assert!(cur > prev, "posting list keys must be strictly ascending");
        let shared = prev.iter().zip(cur.iter()).take_while(|(a, b)| a == b).count();
        let suf = &cur[shared..];
        put_varint(&mut out, shared as u64);
        put_varint(&mut out, suf.len() as u64);
        out.extend_from_slice(suf);
    }
    out
}

/// Dopisuje `k0` oraz wszystkie zakodowane klucze z `val` do `out`, sprawdzając porządek i brak śmieci na końcu.
pub(crate) fn decode_chunk(k0: &[u8], val: &[u8], out: &mut Vec<Vec<u8>>) -> Result<()> {
    if k0.len() > MAX_KEY_SIZE {
        return Err(corrupt("row key exceeds maximum size"));
    }
    out.push(k0.to_vec());
    if val.is_empty() {
        return Ok(());
    }
    let mode = val[0];
    if mode != MODE_DELTA && mode != MODE_PREFIX {
        return Err(corrupt("unknown chunk mode"));
    }
    let mut pos = 1usize;
    let count = usize::try_from(get_varint(val, &mut pos)?).map_err(|_| corrupt("posting count overflow"))?;
    if count == 0 {
        return Err(corrupt("zero posting count"));
    }
    let min_per_entry = if mode == MODE_PREFIX { 2 } else { 1 };
    if count > (val.len() - pos) / min_per_entry {
        return Err(corrupt("posting count exceeds chunk length"));
    }
    out.reserve(count);
    match mode {
        MODE_DELTA => {
            let width = k0.len();
            let mut prev = as_fixed_u64(k0).ok_or_else(|| corrupt("delta mode requires 4- or 8-byte key"))?;
            for _ in 0..count {
                let delta = get_varint(val, &mut pos)?;
                let next = prev.checked_add(1).and_then(|x| x.checked_add(delta)).ok_or_else(|| corrupt("delta overflow"))?;
                if width == 4 {
                    let v = u32::try_from(next).map_err(|_| corrupt("u32 delta overflow"))?;
                    out.push(v.to_be_bytes().to_vec());
                } else {
                    out.push(next.to_be_bytes().to_vec());
                }
                prev = next;
            }
        }
        MODE_PREFIX => {
            for _ in 0..count {
                let shared = usize::try_from(get_varint(val, &mut pos)?).map_err(|_| corrupt("shared prefix overflow"))?;
                let suf_len = usize::try_from(get_varint(val, &mut pos)?).map_err(|_| corrupt("suffix length overflow"))?;
                let prev = out.last().expect("k0 pushed");
                if shared > prev.len() {
                    return Err(corrupt("shared prefix exceeds previous key"));
                }
                let total = shared.checked_add(suf_len).filter(|&n| n <= MAX_KEY_SIZE).ok_or_else(|| corrupt("decoded key too long"))?;
                let end = pos.checked_add(suf_len).ok_or_else(|| corrupt("truncated suffix"))?;
                let suf = val.get(pos..end).ok_or_else(|| corrupt("truncated suffix"))?;
                pos = end;
                let mut key = Vec::with_capacity(total);
                key.extend_from_slice(&prev[..shared]);
                key.extend_from_slice(suf);
                if key.as_slice() <= prev.as_slice() {
                    return Err(corrupt("keys out of order"));
                }
                out.push(key);
            }
        }
        _ => return Err(corrupt("unknown chunk mode")),
    }
    if pos != val.len() {
        return Err(corrupt("trailing bytes in posting chunk"));
    }
    Ok(())
}

fn make_btree_key(term: &[u8], row_key: &[u8]) -> Vec<u8> {
    let mut k = Vec::with_capacity(term.len() + row_key.len());
    k.extend_from_slice(term);
    k.extend_from_slice(row_key);
    k
}

/// Wstawia `(term, row_key)` do skompresowanego indeksu GIN i zapisuje logiczną zmianę do dziennika brudnopisu.
pub(crate) fn insert_posting<P: PageWrite>(p: &mut P, root: PageId, term: &[u8], row_key: &[u8]) -> Result<()> {
    if insert_posting_raw(&mut NoLog(p), root, term, row_key)? {
        p.note_gin(root, term, row_key, true);
    }
    Ok(())
}

/// Wstawia `(term, row_key)` bez dopisywania do dziennika brudnopisu (używane przez `draft::Log::replay` i `NoLog`).
/// Zwraca `true`, gdy wpis został naprawdę dodany.
pub(crate) fn insert_posting_raw<P: PageWrite>(p: &mut P, root: PageId, term: &[u8], row_key: &[u8]) -> Result<bool> {
    let full = make_btree_key(term, row_key);
    let prev = Scan::new(Root::Fixed(root), Range::Included(term.to_vec()), Range::Included(full.clone()))
        .reversed()
        .next(p)
        .transpose()?;
    if let Some((chunk_key, chunk_val)) = prev {
        if chunk_key.len() < term.len() || !chunk_key.starts_with(term) {
            return Err(corrupt("chunk key outside term range"));
        }
        let k0 = &chunk_key[term.len()..];
        if k0 > row_key {
            return Err(corrupt("chunk key order violation"));
        }
        let mut keys = Vec::new();
        decode_chunk(k0, &chunk_val, &mut keys)?;
        let pos = match keys.binary_search_by(|k| k.as_slice().cmp(row_key)) {
            Ok(_) => return Ok(false),
            Err(i) => i,
        };
        let old_len = keys.len();
        keys.insert(pos, row_key.to_vec());
        let encoded = encode_chunk(&keys);
        let limit = max_val(chunk_key.len());
        if encoded.len() <= limit {
            BTree::new(&mut *p, Root::Fixed(root)).insert(&chunk_key, &encoded)?;
            return Ok(true);
        }
        // Dopisanie na końcu (np. rosnące ID): zostawiamy pełną porcję bez zmian (100/0).
        if pos == old_len {
            BTree::new(&mut *p, Root::Fixed(root)).insert(&full, &[])?;
            return Ok(true);
        }
        // Wstawienie w środku: podział 50/50 (dla 2 przerośniętych kluczy daje dwa singletony).
        let mid = keys.len() / 2;
        let left = &keys[..mid];
        let right = &keys[mid..];
        let left_val = encode_chunk(left);
        let right_key = make_btree_key(term, &right[0]);
        let right_val = encode_chunk(right);
        let mut tree = BTree::new(&mut *p, Root::Fixed(root));
        tree.insert(&chunk_key, &left_val)?;
        tree.insert(&right_key, &right_val)?;
        return Ok(true);
    }
    // `row_key` jest mniejszy od wszystkich istniejących porcji tego termu: spróbuj dołączyć na początek pierwszej.
    let next = Scan::new(Root::Fixed(root), Range::Included(term.to_vec()), prefix_end(term))
        .next(p)
        .transpose()?;
    if let Some((first_key, first_val)) = next {
        if first_key.len() < term.len() || !first_key.starts_with(term) {
            return Err(corrupt("chunk key outside term range"));
        }
        let k0 = &first_key[term.len()..];
        if k0 <= row_key {
            return Err(corrupt("chunk key order violation"));
        }
        let mut keys = Vec::with_capacity(1);
        keys.push(row_key.to_vec());
        decode_chunk(k0, &first_val, &mut keys)?;
        let encoded = encode_chunk(&keys);
        if encoded.len() <= max_val(full.len()) {
            let mut tree = BTree::new(&mut *p, Root::Fixed(root));
            tree.delete(&first_key)?;
            tree.insert(&full, &encoded)?;
            return Ok(true);
        }
    }
    BTree::new(&mut *p, Root::Fixed(root)).insert(&full, &[])?;
    Ok(true)
}

/// Usuwa `(term, row_key)` ze skompresowanego indeksu GIN i zapisuje logiczną zmianę do dziennika brudnopisu.
pub(crate) fn delete_posting<P: PageWrite>(p: &mut P, root: PageId, term: &[u8], row_key: &[u8]) -> Result<bool> {
    let removed = delete_posting_raw(&mut NoLog(p), root, term, row_key)?;
    if removed {
        p.note_gin(root, term, row_key, false);
    }
    Ok(removed)
}

/// Usuwa `(term, row_key)` bez dopisywania do dziennika brudnopisu.
pub(crate) fn delete_posting_raw<P: PageWrite>(p: &mut P, root: PageId, term: &[u8], row_key: &[u8]) -> Result<bool> {
    let full = make_btree_key(term, row_key);
    let prev = Scan::new(Root::Fixed(root), Range::Included(term.to_vec()), Range::Included(full))
        .reversed()
        .next(p)
        .transpose()?;
    let Some((chunk_key, chunk_val)) = prev else { return Ok(false) };
    if chunk_key.len() < term.len() || !chunk_key.starts_with(term) {
        return Err(corrupt("chunk key outside term range"));
    }
    let k0 = &chunk_key[term.len()..];
    let mut keys = Vec::new();
    decode_chunk(k0, &chunk_val, &mut keys)?;
    let Ok(pos) = keys.binary_search_by(|k| k.as_slice().cmp(row_key)) else { return Ok(false) };
    keys.remove(pos);
    let mut tree = BTree::new(&mut *p, Root::Fixed(root));
    if keys.is_empty() {
        tree.delete(&chunk_key)?;
    } else if pos == 0 {
        let new_key = make_btree_key(term, &keys[0]);
        let new_val = encode_chunk(&keys);
        tree.delete(&chunk_key)?;
        tree.insert(&new_key, &new_val)?;
    } else {
        let new_val = encode_chunk(&keys);
        tree.insert(&chunk_key, &new_val)?;
    }
    Ok(true)
}

/// Zapisuje posortowane pary `(term, row_key)` z [`EntryStream`] do gęstych porcji w B+drzewie.
pub(crate) fn build_compact<P: PageWrite>(p: &mut P, root: PageId, entries: &mut EntryStream) -> Result<()> {
    build_compact_filtered(p, root, entries, &std::collections::HashSet::new())
}

/// Jak [`build_compact`], z pominięciem wierszy z `skip_keys` (dla `CREATE INDEX CONCURRENTLY`).
pub(crate) fn build_compact_filtered<P: PageWrite>(
    p: &mut P,
    root: PageId,
    entries: &mut EntryStream,
    skip_keys: &std::collections::HashSet<Vec<u8>>,
) -> Result<()> {
    let mut tree = BTree::new(&mut *p, Root::Fixed(root));
    let mut cur_term: Vec<u8> = Vec::new();
    let mut chunk: Vec<Vec<u8>> = Vec::new();
    let flush = |tree: &mut BTree<&mut P>, term: &[u8], chunk: &mut Vec<Vec<u8>>| -> Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        let key = make_btree_key(term, &chunk[0]);
        let val = encode_chunk(chunk);
        if !tree.insert_new(&key, &val)? {
            return Err(corrupt("duplicate posting chunk key during build"));
        }
        chunk.clear();
        Ok(())
    };
    while let Some((term, row_key, _)) = entries.next_entry()? {
        if skip_keys.contains(&row_key) {
            continue;
        }
        if term != cur_term {
            flush(&mut tree, &cur_term, &mut chunk)?;
            cur_term = term;
        }
        if chunk.last().is_some_and(|last| last.as_slice() == row_key.as_slice()) {
            continue;
        }
        if !chunk.is_empty() {
            let limit = max_val(cur_term.len() + chunk[0].len());
            chunk.push(row_key);
            if encode_chunk(&chunk).len() > limit {
                let overflow_key = chunk.pop().expect("pushed");
                flush(&mut tree, &cur_term, &mut chunk)?;
                chunk.push(overflow_key);
            }
        } else {
            chunk.push(row_key);
        }
    }
    flush(&mut tree, &cur_term, &mut chunk)?;
    Ok(())
}

/// Scala sąsiednie rzadkie porcje tego samego termu (np. po masowym `DELETE`), potem pakuje strony B+drzewa (`VACUUM`).
pub(crate) fn compact<P: PageWrite>(p: &mut P, ix: &Index) -> Result<bool> {
    p.note_unlogged(true);
    let skip = usize::from(ix.gin.len() > 1);
    let mut ops: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    let mut prev_term: Option<Vec<u8>> = None;
    let mut prev_key: Vec<u8> = Vec::new();
    let mut prev_keys: Vec<Vec<u8>> = Vec::new();
    let mut prev_dirty = false;
    let mut cur_keys: Vec<Vec<u8>> = Vec::new();
    let mut scan = Scan::new(Root::Fixed(ix.root), Range::Unbounded, Range::Unbounded);
    while let Some(item) = scan.next(p) {
        let (k, v) = item?;
        let tlen = k.get(skip..).and_then(term_len).ok_or_else(|| corrupt("bad term in chunk key"))?;
        let term = &k[..skip + tlen];
        let k0 = &k[skip + tlen..];
        cur_keys.clear();
        decode_chunk(k0, &v, &mut cur_keys)?;
        let merged = if prev_term.as_deref() == Some(term) {
            if prev_keys.last().is_some_and(|last| last.as_slice() >= k0) {
                return Err(corrupt("overlapping posting chunks"));
            }
            let limit = max_val(prev_key.len());
            let mut combined = Vec::with_capacity(prev_keys.len() + cur_keys.len());
            combined.extend(prev_keys.iter().cloned());
            combined.extend(cur_keys.iter().cloned());
            let enc = encode_chunk(&combined);
            if enc.len() <= limit {
                ops.push((k.clone(), None));
                prev_keys = combined;
                prev_dirty = true;
                true
            } else {
                false
            }
        } else {
            false
        };
        if !merged {
            if prev_dirty {
                ops.push((prev_key.clone(), Some(encode_chunk(&prev_keys))));
            }
            prev_term = Some(term.to_vec());
            prev_key = k;
            prev_keys = cur_keys.clone();
            prev_dirty = false;
        }
    }
    if prev_dirty {
        ops.push((prev_key, Some(encode_chunk(&prev_keys))));
    }
    let changed = !ops.is_empty();
    let mut tree = BTree::new(&mut *p, Root::Fixed(ix.root));
    for (k, val) in ops {
        match val {
            None => {
                tree.delete(&k)?;
            }
            Some(v) => {
                tree.insert(&k, &v)?;
            }
        }
    }
    let packed = tree.compact()?;
    Ok(changed || packed)
}

/// Sprawdza spójność skompresowanego indeksu GIN względem par `(term, row_key)` wyliczonych z tabeli.
pub(crate) fn check(mut pager: &mut dyn PageRead, t: &Table, ix: &Index, mut expected: Vec<(Vec<u8>, Vec<u8>)>) -> Result<()> {
    let broken = || Error::Corruption(format!("index \"{}\" does not match table \"{}\"", ix.name, t.name));
    expected.sort_unstable();
    let skip = usize::from(ix.gin.len() > 1);
    let mut scan = Scan::new(Root::Fixed(ix.root), Range::Unbounded, Range::Unbounded);
    let mut found = 0usize;
    let mut prev_term: Option<Vec<u8>> = None;
    let mut prev_last: Vec<u8> = Vec::new();
    let mut keys: Vec<Vec<u8>> = Vec::new();
    while let Some(item) = scan.next(&mut pager) {
        let (k, v) = item?;
        let tlen = k.get(skip..).and_then(term_len).ok_or_else(broken)?;
        let term = &k[..skip + tlen];
        let k0 = &k[skip + tlen..];
        if prev_term.as_deref() == Some(term) && prev_last.as_slice() >= k0 {
            return Err(broken());
        }
        keys.clear();
        decode_chunk(k0, &v, &mut keys)?;
        for rk in &keys {
            match expected.get(found) {
                Some((et, erk)) if et.as_slice() == term && erk.as_slice() == rk.as_slice() => found += 1,
                _ => return Err(broken()),
            }
        }
        prev_last = keys.last().expect("chunk non-empty").clone();
        prev_term = Some(term.to_vec());
    }
    if found != expected.len() {
        return Err(broken());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;
    use crate::sql::gin::Ops;

    #[test]
    fn encode_decode_delta_prefix_and_corruption() {
        // singleton
        let s = vec![42u32.to_be_bytes().to_vec()];
        assert!(encode_chunk(&s).is_empty());
        assert_eq!(posting_count(&[]).unwrap(), 0);
        let mut out = Vec::new();
        decode_chunk(&s[0], &[], &mut out).unwrap();
        assert_eq!(out, s);

        // u32 delta-varint
        let u32_keys: Vec<Vec<u8>> = (100u32..300).step_by(3).map(|x| x.to_be_bytes().to_vec()).collect();
        let enc = encode_chunk(&u32_keys);
        assert_eq!(enc[0], MODE_DELTA);
        assert_eq!(posting_count(&enc).unwrap(), u32_keys.len() - 1);
        out.clear();
        decode_chunk(&u32_keys[0], &enc, &mut out).unwrap();
        assert_eq!(out, u32_keys);

        // u64 delta-varint
        let u64_keys: Vec<Vec<u8>> = [0u64, 1, 2, 1000, u64::MAX / 2, u64::MAX].iter().map(|x| x.to_be_bytes().to_vec()).collect();
        let enc = encode_chunk(&u64_keys);
        assert_eq!(enc[0], MODE_DELTA);
        out.clear();
        decode_chunk(&u64_keys[0], &enc, &mut out).unwrap();
        assert_eq!(out, u64_keys);

        // front-coding (TEXT / composite)
        let text_keys: Vec<Vec<u8>> = (0..30).map(|i| format!("tenant-alpha:item-{i:04}").into_bytes()).collect();
        let enc = encode_chunk(&text_keys);
        assert_eq!(enc[0], MODE_PREFIX);
        assert_eq!(posting_count(&enc).unwrap(), text_keys.len() - 1);
        out.clear();
        decode_chunk(&text_keys[0], &enc, &mut out).unwrap();
        assert_eq!(out, text_keys);

        // uszkodzone dane nie mogą panikować
        assert!(posting_count(&[9]).is_err());
        assert!(posting_count(&[MODE_DELTA, 0]).is_err());
        assert!(decode_chunk(&[1, 2, 3], &[MODE_DELTA, 1, 0], &mut Vec::new()).is_err());
        assert!(decode_chunk(&[0, 0, 0, 1], &[MODE_DELTA, 1, 0, 0xFF], &mut Vec::new()).is_err());
        assert!(decode_chunk(&b"abc"[..], &[MODE_PREFIX, 1, 9, 0], &mut Vec::new()).is_err());
        assert!(decode_chunk(&b"abc"[..], &[MODE_PREFIX, 1, 3, 0], &mut Vec::new()).is_err()); // równe, nie rosnące
        assert!(decode_chunk(&u32::MAX.to_be_bytes(), &[MODE_DELTA, 1, 0], &mut Vec::new()).is_err()); // overflow
        // ogromny licznik (u64::MAX i 1 << 50) nie może wywołać OOM ani przepełnienia
        let mut huge = vec![MODE_DELTA];
        put_varint(&mut huge, u64::MAX);
        assert!(posting_count(&huge).is_err());
        assert!(decode_chunk(&0u32.to_be_bytes(), &huge, &mut Vec::new()).is_err());
        let mut huge2 = vec![MODE_PREFIX];
        put_varint(&mut huge2, 1u64 << 50);
        assert!(posting_count(&huge2).is_err());
        assert!(decode_chunk(&b"a"[..], &huge2, &mut Vec::new()).is_err());
        // nakładające się porcje w compact() -> Error::Corruption zamiast paniki
        let db = Db::memory().unwrap();
        let mut w = db.pager.begin().unwrap();
        let root = BTree::create(&mut w).unwrap();
        let term = b"\x01t\x00\x00";
        let mut tree = BTree::new(&mut w, Root::Fixed(root));
        tree.insert(&make_btree_key(term, &10u32.to_be_bytes()), &encode_chunk(&[10u32.to_be_bytes().to_vec(), 20u32.to_be_bytes().to_vec()])).unwrap();
        tree.insert(&make_btree_key(term, &15u32.to_be_bytes()), &encode_chunk(&[15u32.to_be_bytes().to_vec(), 25u32.to_be_bytes().to_vec()])).unwrap();
        let mut ix = Index::plain("ix".into(), false, false, vec![0]).with_gin(vec![Ops::TsVector]);
        ix.root = root;
        assert!(matches!(compact(&mut w, &ix), Err(Error::Corruption(_))));
    }

    #[test]
    fn insert_split_prepend_delete_and_compact() {
        let db = Db::memory().unwrap();
        let mut w = db.pager.begin().unwrap();
        let root = BTree::create(&mut w).unwrap();
        let term = b"\x01kot\x00\x00";

        // Wstawianie z końca, środka i początku (wymusza podziały 100/0 i 50/50 oraz dołączenie na początku).
        let mut expected = Vec::new();
        for i in (0..1200u32).step_by(2) {
            let k = i.to_be_bytes().to_vec();
            insert_posting_raw(&mut w, root, term, &k).unwrap();
            expected.push(k);
        }
        // Duplikat ignorowany.
        assert!(!insert_posting_raw(&mut w, root, term, &4u32.to_be_bytes()).unwrap());
        // Środek i początek.
        for i in (1..1200u32).step_by(2) {
            let k = i.to_be_bytes().to_vec();
            insert_posting_raw(&mut w, root, term, &k).unwrap();
            expected.push(k);
        }
        expected.sort();

        // Sprawdź zawartość i usunięcie co drugiego klucza.
        let mut pairs: Vec<(Vec<u8>, Vec<u8>)> = expected.iter().map(|k| (term.to_vec(), k.clone())).collect();
        let tbl = Table::new(1, 0, "t".into(), vec![], vec![], "t_pkey".into(), vec![], vec![]);
        let ix = Index::plain("ix".into(), false, false, vec![0]).with_gin(vec![Ops::TsVector]);
        let mut ix = ix;
        ix.root = root;
        check(&mut w, &tbl, &ix, pairs.clone()).unwrap();

        let chunks_before = BTree::new(&mut w, Root::Fixed(root)).pages().unwrap();
        for i in (0..1200u32).filter(|i| i % 5 != 0) {
            let k = i.to_be_bytes().to_vec();
            assert!(delete_posting_raw(&mut w, root, term, &k).unwrap());
        }
        assert!(!delete_posting_raw(&mut w, root, term, &9999u32.to_be_bytes()).unwrap());
        pairs.retain(|(_, k)| u32::from_be_bytes(k.as_slice().try_into().unwrap()) % 5 == 0);
        check(&mut w, &tbl, &ix, pairs.clone()).unwrap();

        compact(&mut w, &ix).unwrap();
        check(&mut w, &tbl, &ix, pairs).unwrap();
        let chunks_after = BTree::new(&mut w, Root::Fixed(root)).pages().unwrap();
        assert!(chunks_after <= chunks_before);
    }
}
