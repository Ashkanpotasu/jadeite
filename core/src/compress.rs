//! Kompresja dużych wartości (LZ4 – bardzo szybki, choć nie najmocniejszy).
//!
//! Wartość dzielimy na bloki po [`BLOCK`] bajtów i każdy kompresujemy osobno:
//! ```text
//! blok: [długość u32][bajty]   najwyższy bit długości = blok niezmieniony (nie dał się skompresować)
//! ```
//! Niezależne bloki pozwolą kiedyś czytać i pisać duże wartości strumieniowo (bez całości
//! w pamięci), a dane mieszane (np. ZIP z nagłówkiem tekstowym) tracą najwyżej 4 B na blok.
//! Długość całej wartości po rozpakowaniu jest zapisana w liściu.

use crate::btree::MAX_VALUE_SIZE;
use crate::error::{Error, Result};
use crate::page::{get_u32, put_u32};

/// Rozmiar bloku przed kompresją.
pub const BLOCK: usize = 256 * 1024;
const STORED: u32 = 1 << 31;
/// Próbka sprawdzana przed kompresją dużego bloku: gdy jej początek się nie kompresuje
/// (dane już skompresowane, zaszyfrowane, losowe), cały blok idzie bez zmian. Kompresja
/// 64 KiB takich danych na próżno kosztowała ok. 9% czasu zapisu.
const PROBE: usize = 4096;

/// Kompresuje wartość. `None`, gdy nic by to nie dało.
pub fn pack(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut scratch = vec![0u8; lz4_flex::block::get_maximum_output_size(raw.len().min(BLOCK))];
    for chunk in raw.chunks(BLOCK) {
        let hopeless = chunk.len() > 4 * PROBE && {
            let n = lz4_flex::block::compress_into(&chunk[..PROBE], &mut scratch).ok()?;
            n > PROBE - PROBE / 32
        };
        let n = if hopeless { chunk.len() } else { lz4_flex::block::compress_into(chunk, &mut scratch).ok()? };
        let at = out.len();
        out.extend_from_slice(&[0; 4]);
        if n < chunk.len() {
            put_u32(&mut out[at..], 0, n as u32);
            out.extend_from_slice(&scratch[..n]);
        } else {
            put_u32(&mut out[at..], 0, STORED | chunk.len() as u32);
            out.extend_from_slice(chunk);
        }
    }
    (out.len() < raw.len()).then_some(out)
}

/// Rozpakowuje wartość o długości `raw_len`. Uszkodzone dane dają błąd, nigdy panikę,
/// a absurdalna długość nie wymusi dużej alokacji.
pub fn unpack(packed: &[u8], raw_len: u32) -> Result<Vec<u8>> {
    let corrupt = |what: &str| Error::Corruption(format!("compressed value: {what}"));
    let raw_len = raw_len as usize;
    // LZ4 zmniejsza dane najwyżej ok. 255 razy
    if raw_len > MAX_VALUE_SIZE || raw_len > packed.len().saturating_mul(256) {
        return Err(corrupt("impossible length"));
    }
    let mut out = vec![0u8; raw_len];
    let (mut at, mut done) = (0, 0);
    while done < raw_len {
        let expected = (raw_len - done).min(BLOCK);
        let header = packed.get(at..at + 4).ok_or_else(|| corrupt("truncated"))?;
        let len = get_u32(header, 0);
        let size = (len & !STORED) as usize;
        let data = packed.get(at + 4..at + 4 + size).ok_or_else(|| corrupt("truncated"))?;
        let target = &mut out[done..done + expected];
        if len & STORED != 0 {
            if size != expected {
                return Err(corrupt("wrong block length"));
            }
            target.copy_from_slice(data);
        } else if !matches!(lz4_flex::block::decompress_into(data, target), Ok(n) if n == expected) {
            return Err(corrupt("invalid block"));
        }
        at += 4 + size;
        done += expected;
    }
    if at != packed.len() {
        return Err(corrupt("trailing bytes"));
    }
    Ok(out)
}

/// Strumieniowy dekoder wartości skompresowanej blokami po [`BLOCK`] (256 KiB).
/// Trzyma w pamięci co najwyżej jeden rozpakowany i jeden skompresowany blok.
#[allow(dead_code)]
pub struct StreamDecoder<R> {
    src: R,
    raw_len: usize,
    done: usize,
    buf: Vec<u8>,
    scratch: Vec<u8>,
    pos: usize,
    end: usize,
}

#[allow(dead_code)]
impl<R: crate::overflow::ChunkRead> StreamDecoder<R> {
    pub(crate) fn new(src: R, packed_len: usize, raw_len: u32) -> Result<Self> {
        let raw_len = raw_len as usize;
        if raw_len > MAX_VALUE_SIZE || raw_len > packed_len.saturating_mul(256) {
            return Err(Error::Corruption("compressed value: impossible length".into()));
        }
        Ok(StreamDecoder {
            src,
            raw_len,
            done: 0,
            buf: Vec::new(),
            scratch: Vec::new(),
            pos: 0,
            end: 0,
        })
    }

    pub fn len(&self) -> usize {
        self.raw_len
    }

    fn read_exact_src(src: &mut R, dst: &mut [u8]) -> Result<bool> {
        let mut off = 0;
        while off < dst.len() {
            let n = src.read_chunk(&mut dst[off..])?;
            if n == 0 {
                return if off == 0 {
                    Ok(false)
                } else {
                    Err(Error::Corruption("compressed value: truncated".into()))
                };
            }
            off += n;
        }
        Ok(true)
    }

    fn fill_block(&mut self) -> Result<bool> {
        if self.pos < self.end {
            return Ok(true);
        }
        if self.done >= self.raw_len {
            let mut extra = [0u8; 1];
            if self.src.read_chunk(&mut extra)? != 0 {
                return Err(Error::Corruption("compressed value: trailing bytes".into()));
            }
            return Ok(false);
        }
        let corrupt = |what: &str| Error::Corruption(format!("compressed value: {what}"));
        let expected = (self.raw_len - self.done).min(BLOCK);
        let mut hdr = [0u8; 4];
        if !Self::read_exact_src(&mut self.src, &mut hdr)? {
            return Err(corrupt("truncated"));
        }
        let len = get_u32(&hdr, 0);
        let size = (len & !STORED) as usize;
        if len & STORED != 0 {
            if size != expected {
                return Err(corrupt("wrong block length"));
            }
            self.buf.resize(expected, 0);
            if !Self::read_exact_src(&mut self.src, &mut self.buf[..expected])? {
                return Err(corrupt("truncated"));
            }
        } else {
            let max_in = lz4_flex::block::get_maximum_output_size(expected);
            if size > max_in {
                return Err(corrupt("invalid block"));
            }
            self.scratch.resize(size, 0);
            if !Self::read_exact_src(&mut self.src, &mut self.scratch[..size])? {
                return Err(corrupt("truncated"));
            }
            self.buf.resize(expected, 0);
            if !matches!(lz4_flex::block::decompress_into(&self.scratch[..size], &mut self.buf[..expected]), Ok(n) if n == expected) {
                return Err(corrupt("invalid block"));
            }
        }
        self.done += expected;
        self.pos = 0;
        self.end = expected;
        Ok(true)
    }

    pub fn read_chunk(&mut self, dst: &mut [u8]) -> Result<usize> {
        if dst.is_empty() || !self.fill_block()? {
            return Ok(0);
        }
        let n = (self.end - self.pos).min(dst.len());
        dst[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Kompresuje strumień blokami po [`BLOCK`] (256 KiB) i przekazuje gotowe bloki do `emit`.
/// Zwraca łączną liczbę wysłanych bajtów.
#[allow(dead_code)]
pub fn pack_chunked(
    src: &mut dyn std::io::Read,
    total_len: usize,
    mut emit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<usize> {
    let mut left = total_len;
    let mut plain = vec![0u8; total_len.min(BLOCK)];
    let mut scratch = vec![0u8; lz4_flex::block::get_maximum_output_size(plain.len())];
    let mut emitted = 0usize;
    while left > 0 {
        let want = left.min(BLOCK);
        let buf = &mut plain[..want];
        let mut got = 0;
        while got < want {
            match src.read(&mut buf[got..]) {
                Ok(0) => {
                    return Err(Error::Io(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "stream ended before declared length",
                    )));
                }
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::Io(e)),
            }
        }
        left -= want;
        let hopeless = want > 4 * PROBE && match lz4_flex::block::compress_into(&buf[..PROBE], &mut scratch) {
            Ok(n) => n > PROBE - PROBE / 32,
            Err(_) => true,
        };
        let mut hdr = [0u8; 4];
        let compressed = if hopeless {
            None
        } else {
            lz4_flex::block::compress_into(buf, &mut scratch).ok().filter(|&n| n < want)
        };
        match compressed {
            Some(n) => {
                put_u32(&mut hdr, 0, n as u32);
                emit(&hdr)?;
                emit(&scratch[..n])?;
                emitted += 4 + n;
            }
            None => {
                put_u32(&mut hdr, 0, STORED | want as u32);
                emit(&hdr)?;
                emit(buf)?;
                emitted += 4 + want;
            }
        }
    }
    Ok(emitted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(len: usize, mut seed: u64) -> Vec<u8> {
        (0..len)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect()
    }

    #[test]
    fn roundtrip_and_incompressible_data() {
        let text: Vec<u8> = b"{\"name\": \"Ala\", \"tags\": [\"a\", \"b\"]} ".repeat(30_000);
        let mixed: Vec<u8> = [noise(BLOCK + 10, 1), text[..BLOCK].to_vec(), noise(999, 2)].concat();
        for raw in [&text[..], &mixed[..], &text[..BLOCK], &text[..BLOCK + 1], &text[..100]] {
            let packed = pack(raw).unwrap();
            assert!(packed.len() < raw.len());
            assert_eq!(unpack(&packed, raw.len() as u32).unwrap(), raw);
        }
        assert_eq!(pack(&noise(5000, 3)), None);
        assert_eq!(pack(&noise(3 * BLOCK, 4)), None);
        // próbka z początku bloku decyduje: blok zaczynający się od szumu idzie bez kompresji
        let noisy_start = [noise(2 * PROBE, 6), text[..100_000].to_vec()].concat();
        assert_eq!(pack(&noisy_start), None);
        // ...ale następny blok (tu sam tekst) jest kompresowany osobno
        let two = [noisy_start, text[..BLOCK].to_vec()].concat();
        let packed = pack(&two).unwrap();
        assert!(packed.len() < 4 + BLOCK + (two.len() - BLOCK) / 10, "{}", packed.len());
        assert_eq!(unpack(&packed, two.len() as u32).unwrap(), two);
    }

    #[test]
    fn corrupted_data_never_panics() {
        let raw: Vec<u8> = [noise(BLOCK, 5), b"abcabcabc".repeat(40_000)].concat();
        let packed = pack(&raw).unwrap();
        let mut seed = 99u64;
        for round in 0..20_000 {
            let mut bad = packed.clone();
            let (n, len) = match round % 4 {
                0 => (raw.len() as u32, bad.len()),
                1 => (raw.len() as u32 + 1 + (round as u32 % 300_000), bad.len()),
                2 => (raw.len() as u32 - 1 - (round as u32 % 300_000), bad.len()),
                _ => (raw.len() as u32, round % bad.len()),
            };
            bad.truncate(len);
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            if round % 4 == 0 {
                for i in 0..4 {
                    let pos = (seed >> (16 * i)) as usize % bad.len();
                    bad[pos] = (seed >> (8 * i)) as u8;
                }
            }
            let _ = unpack(&bad, n);
        }
        // spreparowane bloki: niezmieniony blok o złej długości, za długi blok LZ4
        let stored = |len: u32, data: &[u8]| [&(STORED | len).to_le_bytes()[..], data].concat();
        for (stream, n) in [
            (stored(5, b"abcde"), 4),
            (stored(5, b"abcde"), 6),
            (stored(BLOCK as u32 + 1, &vec![0; BLOCK + 1]), BLOCK as u32 + 1),
            ([&stored(3, b"abc")[..], &stored(3, b"abc")].concat(), 6),
        ] {
            assert!(matches!(unpack(&stream, n), Err(Error::Corruption(_))), "{n}");
        }
        assert_eq!(unpack(&stored(5, b"abcde"), 5).unwrap(), b"abcde");
        for n in [0, raw.len() as u32 - 1, raw.len() as u32 + 1, u32::MAX] {
            assert!(matches!(unpack(&packed, n), Err(Error::Corruption(_))), "length {n}");
        }
    }

    #[test]
    fn stream_encoder_and_decoder_roundtrip() {
        let text: Vec<u8> = b"{\"name\": \"Ala\", \"tags\": [\"a\", \"b\"]} ".repeat(30_000);
        let mixed: Vec<u8> = [noise(BLOCK + 10, 1), text[..BLOCK].to_vec(), noise(999, 2)].concat();
        for raw in [&text[..], &mixed[..], &noise(2 * BLOCK + 50, 9)[..]] {
            let mut packed = Vec::new();
            let mut cur = std::io::Cursor::new(raw);
            let plen = pack_chunked(&mut cur, raw.len(), |b| {
                packed.extend_from_slice(b);
                Ok(())
            })
            .unwrap();
            assert_eq!(plen, packed.len());
            assert_eq!(unpack(&packed, raw.len() as u32).unwrap(), raw);

            let mut dec = StreamDecoder::new(&packed[..], packed.len(), raw.len() as u32).unwrap();
            let mut out = Vec::new();
            let mut buf = [0u8; 4099];
            loop {
                let n = dec.read_chunk(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
            assert_eq!(out, raw);
        }
        // dopisane bajty za końcem strumienia
        let mut packed = pack(&text).unwrap();
        packed.push(0);
        let mut dec = StreamDecoder::new(&packed[..], packed.len(), text.len() as u32).unwrap();
        let mut buf = [0u8; 65_536];
        let mut saw_err = false;
        loop {
            match dec.read_chunk(&mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(Error::Corruption(_)) => {
                    saw_err = true;
                    break;
                }
                Err(e) => panic!("unexpected error: {e:?}"),
            }
        }
        assert!(saw_err, "expected trailing bytes error");
    }
}
