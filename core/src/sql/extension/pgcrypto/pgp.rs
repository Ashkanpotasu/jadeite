//! Wiadomości OpenPGP (RFC 4880): szyfrowanie hasłem albo kluczem publicznym.
//!
//! Wiadomość to ciąg pakietów. Pierwszy mówi, skąd wziąć klucz sesji (z hasła albo z klucza prywatnego), a drugi zawiera zaszyfrowane pakiety z danymi
//! i skrótem SHA-1, który wykrywa zmiany (MDC). Danych nie wolno oddać ani opisać dokładniej, dopóki ten skrót się nie zgadza: treść błędu
//! mogłaby pomóc komuś, kto zgaduje klucz.

use std::borrow::Cow;

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZFlush, MZStatus};
use zeroize::Zeroizing;

use super::super::super::routine::{self, Notice};
use super::cipher::{self, Block, Kind, MAX_BLOCK};
use super::hash::{self, Algorithm};
use super::key::Pair;
use super::{Failure, fill, random};
use crate::btree::MAX_VALUE_SIZE;
use crate::error::{Result, sql_err};
use crate::interrupt;

/// Rodzaje pakietów.
pub mod tag {
    pub const PUBLIC_SESSION_KEY: u8 = 1;
    pub const SIGNATURE: u8 = 2;
    pub const SESSION_KEY: u8 = 3;
    pub const SECRET_KEY: u8 = 5;
    pub const PUBLIC_KEY: u8 = 6;
    pub const SECRET_SUBKEY: u8 = 7;
    pub const COMPRESSED: u8 = 8;
    pub const ENCRYPTED: u8 = 9;
    pub const MARKER: u8 = 10;
    pub const LITERAL: u8 = 11;
    pub const TRUST: u8 = 12;
    pub const USER_ID: u8 = 13;
    pub const PUBLIC_SUBKEY: u8 = 14;
    pub const USER_ATTRIBUTE: u8 = 17;
    pub const ENCRYPTED_MDC: u8 = 18;
    pub const MDC: u8 = 19;
    /// Numer do własnego użytku programów.
    pub const PRIVATE: u8 = 61;
}

/// Największy pakiet albo jego część.
const MAX_CHUNK: usize = 16 << 20;
/// Tyle ma każda część dłuższego pakietu, który piszemy (i jak jest to zapisane).
const CHUNK: usize = 1 << 14;
const CHUNK_LENGTH: u8 = 0xE0 | 14;

const SHA1: usize = 20;
/// Pakiet ze skrótem na końcu zaszyfrowanych danych: dwa bajty nagłówka i SHA-1.
const MDC_HEADER: [u8; 2] = [0xC0 | tag::MDC, SHA1 as u8];

// ---------------------------------------------------------------- czytanie pakietów

/// Długość treści pakietu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Length {
    Known(usize),
    /// Pierwsza część; za nią jest długość następnej.
    Part(usize),
    /// Do końca danych.
    Rest,
}

/// Dane czytane od początku. Koniec w złym miejscu to uszkodzona wiadomość.
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or(Failure::CorruptData)?;
        self.0 = b;
        Ok(a)
    }

    pub fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn number(&mut self, bytes: usize) -> Result<usize> {
        Ok(self.take(bytes)?.iter().fold(0, |n, b| n << 8 | usize::from(*b)))
    }

    fn length(&mut self) -> Result<Length> {
        let n = match self.byte()? {
            b @ 0..=191 => usize::from(b),
            b @ 192..=223 => ((usize::from(b) - 192) << 8) + 192 + usize::from(self.byte()?),
            255 => self.number(4)?,
            b => return checked(1 << (b & 0x1F)).map(Length::Part),
        };
        checked(n).map(Length::Known)
    }

    /// Nagłówek pakietu; `None` = koniec danych. `Length::Rest` jest dozwolone tylko przy `open_end`.
    pub fn header(&mut self, open_end: bool) -> Result<Option<(u8, Length)>> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let b = self.byte()?;
        Ok(Some(match b {
            0..=0x7F => return Err(Failure::CorruptData.into()),
            0xC0.. => (b & 0x3F, self.length()?),
            _ => (b >> 2 & 0x0F, match b & 3 {
                3 if open_end => Length::Rest,
                3 => return Err(Failure::CorruptData.into()),
                n => Length::Known(checked(self.number(1 << n)?)?),
            }),
        }))
    }

    /// Treść pakietu, najwyżej tyle, ile jest danych. Kopiowana tylko, gdy jest w kilku częściach.
    pub fn body(&mut self, length: Length) -> Result<Cow<'a, [u8]>> {
        let mut upto = |n: usize| {
            let (a, b) = self.0.split_at(n.min(self.0.len()));
            self.0 = b;
            a
        };
        let first = match length {
            Length::Known(n) => return Ok(upto(n).into()),
            Length::Rest => return Ok(upto(usize::MAX).into()),
            Length::Part(n) => upto(n),
        };
        let mut all = first.to_vec();
        loop {
            let next = self.length()?;
            let (Length::Known(n) | Length::Part(n)) = next else { return Err(Failure::Bug.into()) };
            all.extend_from_slice(self.take(n.min(self.0.len()))?);
            if let Length::Known(_) = next {
                return Ok(all.into());
            }
        }
    }
}

fn checked(n: usize) -> Result<usize> {
    if n <= MAX_CHUNK { Ok(n) } else { Err(Failure::CorruptData.into()) }
}

// ---------------------------------------------------------------- pisanie pakietów

fn put_length(out: &mut Vec<u8>, n: usize) {
    match n {
        0..=191 => out.push(n as u8),
        192..=8383 => out.extend([((n - 192) >> 8) as u8 + 192, (n - 192) as u8]),
        _ => {
            out.push(255);
            out.extend_from_slice(&(n as u32).to_be_bytes());
        }
    }
}

fn put_packet(out: &mut Vec<u8>, tag: u8, body: &[u8]) {
    out.push(0xC0 | tag);
    let (parts, last) = body.as_chunks::<CHUNK>();
    for p in parts {
        out.push(CHUNK_LENGTH);
        out.extend_from_slice(p);
    }
    put_length(out, last.len());
    out.extend_from_slice(last);
}

// ---------------------------------------------------------------- algorytmy

struct Symmetric {
    names: &'static [&'static str],
    code: u8,
    /// `None` = szyfr znany OpenPGP, ale nie nam.
    kind: Option<Kind>,
    key: usize,
    block: usize,
}

const fn symmetric(names: &'static [&'static str], code: u8, kind: Option<Kind>, key: usize, block: usize) -> Symmetric {
    Symmetric { names, code, kind, key, block }
}

const CIPHERS: [Symmetric; 7] = [
    symmetric(&["3des"], 2, Some(Kind::TripleDes), 24, 8),
    symmetric(&["cast5"], 3, Some(Kind::Cast5), 16, 8),
    symmetric(&["bf", "blowfish"], 4, Some(Kind::Blowfish), 16, 8),
    symmetric(&["aes", "aes128"], 7, Some(Kind::Aes), 16, 16),
    symmetric(&["aes192"], 8, Some(Kind::Aes), 24, 16),
    symmetric(&["aes256"], 9, Some(Kind::Aes), 32, 16),
    symmetric(&["twofish"], 10, None, 32, 16),
];

fn symmetric_by_code(code: u8) -> Option<&'static Symmetric> {
    CIPHERS.iter().find(|c| c.code == code)
}

pub fn block_size(code: u8) -> Option<usize> {
    symmetric_by_code(code).map(|c| c.block)
}

/// Długość klucza; `None` = nieznany szyfr.
fn key_size(code: u8) -> Option<usize> {
    symmetric_by_code(code).map(|c| c.key)
}

const DIGESTS: [(&str, u8); 7] = [("md5", 1), ("sha1", 2), ("sha-1", 2), ("ripemd160", 3), ("sha256", 8), ("sha384", 9), ("sha512", 10)];

fn digest_by_code(code: u8) -> Result<&'static Algorithm> {
    let name = DIGESTS.iter().find(|d| d.1 == code).map(|d| d.0);
    Ok(name.and_then(hash::find).ok_or(Failure::CorruptData)?)
}

// ---------------------------------------------------------------- CFB

/// CFB w odmianie OpenPGP. Bez MDC po pierwszym bloku i dwóch powtórzonych bajtach szyfr zaczyna nowy blok (`resync`).
pub struct Cfb {
    cipher: Box<dyn Block>,
    size: usize,
    /// Ostatni zaszyfrowany blok.
    last: [u8; MAX_BLOCK],
    /// `last` po przejściu przez szyfr; z tym łączy się dane.
    mask: [u8; MAX_BLOCK],
    pos: usize,
    blocks: u8,
    resync: bool,
}

impl Cfb {
    pub fn new(code: u8, key: &[u8], iv: &[u8], resync: bool) -> Result<Cfb> {
        let found = symmetric_by_code(code).ok_or(Failure::CorruptData)?;
        // klucz z cudzej wiadomości może mieć długość, której ten szyfr nie zna
        if key.len() != found.key {
            return Err(Failure::CorruptData.into());
        }
        let cipher = cipher::with_key(found.kind.ok_or(Failure::Cipher)?, key)?;
        let mut last = [0; MAX_BLOCK];
        last[..iv.len()].copy_from_slice(iv);
        Ok(Cfb { size: cipher.size(), cipher, last, mask: [0; MAX_BLOCK], pos: 0, blocks: 0, resync })
    }

    fn run(&mut self, data: &mut [u8], decrypt: bool) -> Result<()> {
        for part in data.chunks_mut(1 << 18) {
            interrupt::check()?;
            let mut rest = part;
            while !rest.is_empty() {
                if self.pos == 0 {
                    self.mask = self.last;
                    self.cipher.encrypt(&mut self.mask[..self.size]);
                    self.blocks = self.blocks.saturating_add(1);
                }
                let short = self.resync && self.blocks == 2;
                let end = if short { 2 } else { self.size };
                let (now, later) = rest.split_at_mut((end - self.pos).min(rest.len()));
                let masks = &self.mask[self.pos..];
                let last = &mut self.last[self.pos..];
                for ((b, m), l) in now.iter_mut().zip(masks).zip(last) {
                    let other = *b ^ m;
                    *l = if decrypt { *b } else { other };
                    *b = other;
                }
                self.pos += now.len();
                rest = later;
                if self.pos == end {
                    self.pos = 0;
                    if short {
                        self.last[..self.size].rotate_left(2);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn encrypt(&mut self, data: &mut [u8]) -> Result<()> {
        self.run(data, false)
    }

    pub fn decrypt(&mut self, data: &mut [u8]) -> Result<()> {
        self.run(data, true)
    }
}

// ---------------------------------------------------------------- klucz z hasła

/// Jak z hasła powstaje klucz: zwykły skrót (0), skrót z solą (1) albo z solą i powtarzaniem (3).
pub struct S2k {
    mode: u8,
    digest: u8,
    salt: [u8; 8],
    count: u8,
}

const SIMPLE: u8 = 0;
const SALTED: u8 = 1;
const ITERATED: u8 = 3;
const COUNTS: std::ops::RangeInclusive<i32> = 1024..=65_011_712;

/// Liczba bajtów do przeliczenia zapisana w jednym bajcie.
fn decode_count(c: u8) -> i32 {
    (16 + i32::from(c & 15)) << ((c >> 4) + 6)
}

impl S2k {
    fn create(mode: u8, digest: u8, count: Option<i32>) -> Result<S2k> {
        let [count_seed]: [u8; 1] = random()?;
        let count = match count {
            None => 96 + (count_seed & 0x1F),
            Some(n) => (0..=255).find(|c| decode_count(*c) >= n).unwrap_or(255),
        };
        Ok(S2k { mode, digest, salt: random()?, count })
    }

    pub fn read(r: &mut Reader) -> Result<S2k> {
        let (mode, digest) = (r.byte()?, r.byte()?);
        let mut s = S2k { mode, digest, salt: [0; 8], count: 0 };
        match mode {
            SIMPLE => {}
            SALTED | ITERATED => {
                s.salt.copy_from_slice(r.take(8)?);
                if mode == ITERATED {
                    s.count = r.byte()?;
                }
            }
            _ => return Err(Failure::S2kMode.into()),
        }
        Ok(s)
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend([self.mode, self.digest]);
        if self.mode != SIMPLE {
            out.extend_from_slice(&self.salt);
        }
        if self.mode == ITERATED {
            out.push(self.count);
        }
    }

    pub fn key(&self, password: &[u8], cipher: u8) -> Result<Zeroizing<Vec<u8>>> {
        let size = key_size(cipher).ok_or(Failure::Cipher)?;
        let digest = digest_by_code(self.digest)?;
        let salt: &[u8] = if self.mode == SIMPLE { b"" } else { &self.salt };
        let input = Zeroizing::new([salt, password].concat());
        let total = if self.mode == ITERATED { input.len().max(decode_count(self.count) as usize) } else { input.len() };
        // powtórzone wejście, żeby skrót dostawał większe kawałki; całkowita liczba powtórzeń, więc można je sklejać
        let block = if input.is_empty() { input } else { Zeroizing::new(input.repeat((1usize << 14).div_ceil(input.len()))) };
        let mut key = Zeroizing::new(Vec::with_capacity(size + 64));
        let mut h = (digest.start)();
        let mut zeros = 0;
        while key.len() < size {
            // każdy następny kawałek klucza to skrót z jednym zerem więcej na początku
            h.update(&vec![0; zeros]);
            zeros += 1;
            let mut left = total;
            while left > 0 {
                interrupt::check()?;
                let n = left.min(block.len());
                h.update(&block[..n]);
                left -= n;
            }
            key.extend_from_slice(&h.finish());
        }
        key.truncate(size);
        Ok(key)
    }
}

// ---------------------------------------------------------------- opcje

/// Ustawienia, które można podać jako opcję, a przy odczycie także sprawdzić (`expect-...`).
const CIPHER: usize = 0;
const MODE: usize = 1;
const COUNT: usize = 2;
const DIGEST: usize = 3;
const SESSION_KEY: usize = 4;
const KEY_CIPHER: usize = 5;
const NO_MDC: usize = 6;
const COMPRESSION: usize = 7;
const UNICODE: usize = 8;
const SHOWN: [&str; 9] = ["cipher_algo", "s2k_mode", "s2k_count", "s2k_digest_algo", "use_sess_key", "s2k_cipher_algo", "disable_mdc", "compress_algo", "unicode_mode"];

/// `-1` = nie podano.
type Settings = [i32; 9];

pub struct Options {
    now: Settings,
    expected: Option<Settings>,
    crlf: bool,
    level: u8,
}

/// Skąd wziąć klucz sesji.
pub enum Key<'a> {
    Password(&'a [u8]),
    Pair(Pair),
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n')
}

/// Następne słowo; `=` i `,` są osobnymi słowami.
fn word<'a>(s: &mut &'a str) -> &'a str {
    let start = s.trim_start_matches(is_space);
    let end = match start.chars().next() {
        Some('=' | ',') => 1,
        _ => start.find(|c| is_space(c) || matches!(c, '=' | ',')).unwrap_or(start.len()),
    };
    let (word, rest) = start.split_at(end);
    *s = rest.trim_start_matches(is_space);
    word
}

impl Options {
    /// `nazwa=wartość, nazwa=wartość`.
    pub fn parse(list: &str) -> Result<Options> {
        let mut o = Options { now: [7, i32::from(ITERATED), -1, 2, 0, -1, 0, 0, 0], expected: None, crlf: false, level: 6 };
        let list = list.to_ascii_lowercase();
        let mut rest = list.as_str();
        while !rest.is_empty() {
            let name = word(&mut rest);
            rest = rest.strip_prefix('=').ok_or(Failure::Argument)?;
            let value = word(&mut rest);
            if !rest.is_empty() {
                rest = rest.strip_prefix(',').ok_or(Failure::Argument)?;
            }
            if name.is_empty() || value.is_empty() {
                return Err(Failure::Argument.into());
            }
            o.set(name, value)?;
        }
        Ok(o)
    }

    fn set(&mut self, name: &str, value: &str) -> Result<()> {
        let number = |allowed: std::ops::RangeInclusive<i32>| match value.parse() {
            Ok(n) if allowed.contains(&n) => Ok(n),
            _ => Err(Failure::Argument),
        };
        let cipher = || CIPHERS.iter().find(|c| c.names.contains(&value)).map(|c| i32::from(c.code)).ok_or(Failure::Cipher);
        let digest = || DIGESTS.iter().find(|d| d.0 == value).map(|d| i32::from(d.1)).ok_or(Failure::Digest);
        let (is_expected, plain) = name.strip_prefix("expect-").map_or((false, name), |n| (true, n));
        let (at, n) = match plain {
            "cipher-algo" => (CIPHER, cipher()),
            "s2k-cipher-algo" => (KEY_CIPHER, cipher()),
            "s2k-digest-algo" => (DIGEST, digest()),
            "s2k-mode" => (MODE, number(0..=3)),
            "s2k-count" => (COUNT, number(COUNTS)),
            "sess-key" => (SESSION_KEY, number(0..=1)),
            "disable-mdc" => (NO_MDC, number(0..=1)),
            "compress-algo" => (COMPRESSION, number(0..=3)),
            "unicode-mode" => (UNICODE, number(0..=1)),
            // reszta nie ma odmiany `expect-`
            _ if is_expected => return Err(Failure::Argument.into()),
            "compress-level" => {
                self.level = number(0..=9)? as u8;
                return Ok(());
            }
            "convert-crlf" => {
                self.crlf = number(0..=1)? == 1;
                return Ok(());
            }
            // pierwsze: czytanie wiadomości zepsutych przez stary błąd pgcrypto z OpenSSL (nasz szyfr nigdy nie zawodzi), drugie: opis dla autorów
            "ignore-cipher-failure" | "debug" => return Ok(number(0..=1).map(drop)?),
            _ => return Err(Failure::Argument.into()),
        };
        if is_expected {
            // nieznana nazwa szyfru znaczy tu „nie sprawdzaj”
            let n = if matches!(at, CIPHER | KEY_CIPHER | DIGEST) { n.unwrap_or(-1) } else { n? };
            self.expected.get_or_insert([-1; 9])[at] = n;
            return Ok(());
        }
        let n = n?;
        if at == MODE && n == 2 || at == COUNT && self.now[MODE] != i32::from(ITERATED) {
            return Err(Failure::Argument.into());
        }
        self.now[at] = n;
        Ok(())
    }

    /// Ostrzeżenia o ustawieniach wiadomości innych niż oczekiwane.
    fn check_expected(&self) {
        let Some(expected) = &self.expected else { return };
        for (i, want) in expected.iter().enumerate() {
            let got = self.now[i];
            if *want >= 0 && *want != got && (i != KEY_CIPHER || self.now[SESSION_KEY] == 1) {
                let message = format!("pgp_decrypt: unexpected {}: expected {want} got {got}", SHOWN[i]);
                routine::emit_notice(Notice { code: "00000", message, detail: None, hint: None });
            }
        }
    }

    // ------------------------------------------------------------ szyfrowanie

    pub fn encrypt(&self, data: &[u8], is_text: bool, key: &Key) -> Result<Vec<u8>> {
        let code = |i: usize| self.now[i] as u8;
        let cipher = code(CIPHER);
        let size = key_size(cipher).ok_or(Failure::Cipher)?;
        let mut session = Zeroizing::new(vec![0; size]);
        let mut out = Vec::with_capacity(data.len() + 512);
        match key {
            Key::Password(p) => {
                let count = Some(self.now[COUNT]).filter(|n| *n >= 0);
                let s2k = S2k::create(code(MODE), code(DIGEST), count)?;
                // klucz z hasła jest kluczem wiadomości albo tylko szyfruje osobny, losowy; tylko wtedy może mieć inny szyfr
                let separate = self.now[SESSION_KEY] == 1;
                let key_cipher = if separate && self.now[KEY_CIPHER] >= 0 { code(KEY_CIPHER) } else { cipher };
                let own = s2k.key(p, key_cipher)?;
                let mut body = vec![4, key_cipher];
                s2k.write(&mut body);
                if separate {
                    fill(&mut session)?;
                    let mut wrapped = [&[cipher], session.as_slice()].concat();
                    Cfb::new(key_cipher, &own, &[], false)?.encrypt(&mut wrapped)?;
                    body.append(&mut wrapped);
                } else {
                    session = own;
                }
                out.push(0xC0 | tag::SESSION_KEY);
                put_length(&mut out, body.len());
                out.append(&mut body);
            }
            Key::Pair(k) => {
                fill(&mut session)?;
                put_packet(&mut out, tag::PUBLIC_SESSION_KEY, &k.wrap(cipher, &session)?);
            }
        }

        let block = block_size(cipher).ok_or(Failure::Cipher)?;
        let mdc = self.now[NO_MDC] == 0;
        let mut plain = Zeroizing::new(if mdc { vec![1] } else { Vec::new() });
        let start = plain.len();
        // losowy blok i powtórzone dwa ostatnie bajty: po nich widać zły klucz
        plain.resize(start + block, 0);
        fill(&mut plain[start..])?;
        plain.extend_from_within(start + block - 2..);
        let literal = self.literal(data, is_text)?;
        if self.now[COMPRESSION] > 0 && self.level > 0 {
            put_packet(&mut plain, tag::COMPRESSED, &compress(code(COMPRESSION), self.level, &literal)?);
        } else {
            plain.extend_from_slice(&literal);
        }
        if mdc {
            plain.extend_from_slice(&MDC_HEADER);
            let sum = sha1(&plain[start..])?;
            plain.extend_from_slice(&sum);
        }
        Cfb::new(cipher, &session, &[], !mdc)?.encrypt(&mut plain[start..])?;
        put_packet(&mut out, if mdc { tag::ENCRYPTED_MDC } else { tag::ENCRYPTED }, &plain);
        Ok(out)
    }

    /// Pakiet z danymi: rodzaj, pusta nazwa pliku, czas i treść.
    fn literal(&self, data: &[u8], is_text: bool) -> Result<Zeroizing<Vec<u8>>> {
        let kind = match is_text {
            true if self.now[UNICODE] == 1 => b'u',
            true => b't',
            false => b'b',
        };
        let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32);
        let mut body = Zeroizing::new(Vec::with_capacity(data.len() + 6));
        body.extend([kind, 0]);
        body.extend_from_slice(&time.to_be_bytes());
        if is_text && self.crlf {
            for line in data.split_inclusive(|b| *b == b'\n') {
                match line.strip_suffix(b"\n") {
                    Some(l) => body.extend(l.iter().chain(b"\r\n")),
                    None => body.extend_from_slice(line),
                }
            }
        } else {
            body.extend_from_slice(data);
        }
        interrupt::check()?;
        let mut out = Zeroizing::new(Vec::with_capacity(body.len() + 16));
        put_packet(&mut out, tag::LITERAL, &body);
        Ok(out)
    }

    // ------------------------------------------------------------ odszyfrowanie

    pub fn decrypt(mut self, data: &[u8], is_text: bool, key: &Key) -> Result<Vec<u8>> {
        let result = self.read_message(data, is_text, key);
        self.check_expected();
        let m = result?;
        match m {
            // te dwa błędy dopiero teraz, gdy wiadomo, że klucz jest dobry
            Message { unsupported: true, .. } => Err(Failure::Compression.into()),
            Message { binary: true, .. } => Err(Failure::NotText.into()),
            Message { data, .. } => Ok(data),
        }
    }

    fn read_message(&mut self, data: &[u8], is_text: bool, key: &Key) -> Result<Message> {
        let corrupt = || Err(Failure::CorruptData.into());
        let mut r = Reader(data);
        let mut session: Option<(u8, Zeroizing<Vec<u8>>)> = None;
        let mut found: Option<Message> = None;
        while let Some((tag, length)) = r.header(false)? {
            let body = r.body(length)?;
            match tag {
                tag::MARKER => {}
                tag::PUBLIC_SESSION_KEY => {
                    // hasło nie otworzy wiadomości zaszyfrowanej kluczem
                    let Key::Pair(pair) = key else { return Err(Failure::Bug.into()) };
                    session = Some(pair.unwrap(&body)?);
                    self.now[CIPHER] = session.as_ref().map_or(0, |s| s.0.into());
                }
                tag::SESSION_KEY if session.is_none() => session = Some(self.session_key(&body, key)?),
                tag::ENCRYPTED | tag::ENCRYPTED_MDC if found.is_none() => {
                    let Some((cipher, key)) = &session else { return corrupt() };
                    self.now[NO_MDC] = i32::from(tag == tag::ENCRYPTED);
                    found = Some(self.encrypted(&body, tag == tag::ENCRYPTED_MDC, *cipher, key, is_text)?);
                }
                _ => return corrupt(),
            }
        }
        found.filter(|m| !m.bad_prefix).ok_or_else(|| Failure::CorruptData.into())
    }

    /// Pakiet, który mówi, jak z hasła zrobić klucz sesji.
    fn session_key(&mut self, body: &[u8], key: &Key) -> Result<(u8, Zeroizing<Vec<u8>>)> {
        let mut r = Reader(body);
        let (version, cipher) = (r.byte()?, r.byte()?);
        if version != 4 {
            return Err(Failure::CorruptData.into());
        }
        self.now[KEY_CIPHER] = cipher.into();
        let s2k = S2k::read(&mut r)?;
        (self.now[MODE], self.now[DIGEST], self.now[COUNT]) = (s2k.mode.into(), s2k.digest.into(), decode_count(s2k.count));
        // klucz prywatny nie otworzy wiadomości zaszyfrowanej hasłem, ale o tym powie dopiero jej treść
        let password = if let Key::Password(p) = key { *p } else { b"" };
        let own = s2k.key(password, cipher)?;
        self.now[SESSION_KEY] = i32::from(!r.0.is_empty());
        let (cipher, session) = match r.0.len() {
            0 => (cipher, own),
            17..=33 => {
                let mut wrapped = Zeroizing::new(r.0.to_vec());
                Cfb::new(cipher, &own, &[], false)?.decrypt(&mut wrapped)?;
                if key_size(wrapped[0]) != Some(wrapped.len() - 1) {
                    return Err(Failure::CorruptData.into());
                }
                (wrapped[0], Zeroizing::new(wrapped[1..].to_vec()))
            }
            _ => return Err(Failure::CorruptData.into()),
        };
        self.now[CIPHER] = cipher.into();
        Ok((cipher, session))
    }

    fn encrypted(&mut self, body: &[u8], mdc: bool, cipher: u8, key: &[u8], is_text: bool) -> Result<Message> {
        let mut r = Reader(body);
        if mdc && r.byte()? != 1 {
            return Err(Failure::CorruptData.into());
        }
        let mut plain = Zeroizing::new(r.0.to_vec());
        Cfb::new(cipher, key, &[], !mdc)?.decrypt(&mut plain)?;
        let block = block_size(cipher).ok_or(Failure::CorruptData)?;
        let mut r = Reader(&plain);
        let prefix = r.take(block + 2)?;
        let bad_prefix = prefix[block - 2..block] != prefix[block..];
        let mut m = Message { bad_prefix, ..Message::default() };
        self.packets(&mut m, r.0, true, mdc.then_some(&plain), is_text)?;
        Ok(m)
    }

    /// Pakiety z danymi. `whole` = całe odszyfrowane dane, gdy na ich końcu musi być skrót.
    fn packets(&mut self, m: &mut Message, data: &[u8], compressed: bool, whole: Option<&[u8]>, is_text: bool) -> Result<()> {
        let corrupt = || Err(Failure::CorruptData.into());
        let mut r = Reader(data);
        let (mut has_data, mut verified) = (false, false);
        while let Some((tag, length)) = r.header(true)? {
            // skrót musi być ostatni
            if verified {
                return corrupt();
            }
            let mut body = match whole {
                // pakiet bez podanej długości kończy się tuż przed skrótem
                Some(whole) if length == Length::Rest => {
                    let (body, sum) = r.0.split_last_chunk::<{ SHA1 + 2 }>().ok_or(Failure::CorruptData)?;
                    if sum[..2] != MDC_HEADER || sha1(&whole[..whole.len() - SHA1])? != sum[2..] {
                        return corrupt();
                    }
                    (verified, r.0) = (true, &[]);
                    body.into()
                }
                _ => r.body(length)?,
            };
            match tag {
                tag::LITERAL => {
                    has_data = true;
                    self.read_literal(m, &body, is_text)?;
                }
                // skompresowane dane muszą być same
                tag::COMPRESSED if compressed && !has_data => {
                    has_data = true;
                    let (kind, rest) = body.split_first().ok_or(Failure::CorruptData)?;
                    self.now[COMPRESSION] = i32::from(*kind);
                    match kind {
                        0 => self.packets(m, rest, false, None, is_text)?,
                        1 | 2 => {
                            let inner = decompress(rest, *kind == 2)?;
                            self.packets(m, &inner, false, None, is_text)?;
                        }
                        3 => m.unsupported = true,
                        _ => return corrupt(),
                    }
                }
                tag::MDC if !verified => {
                    let Some(whole) = whole.filter(|_| length == Length::Known(SHA1) && body.len() == SHA1) else { return corrupt() };
                    if sha1(&whole[..whole.len() - r.0.len() - SHA1])? != body[..] {
                        return corrupt();
                    }
                    verified = true;
                }
                _ => return corrupt(),
            }
            if let Cow::Owned(b) = &mut body {
                zeroize::Zeroize::zeroize(b);
            }
        }
        if !has_data || whole.is_some() && !verified { corrupt() } else { Ok(()) }
    }

    fn read_literal(&mut self, m: &mut Message, body: &[u8], is_text: bool) -> Result<()> {
        let mut r = Reader(body);
        let (kind, name) = (r.byte()?, r.byte()?);
        r.take(usize::from(name))?;
        r.take(4)?; // czas
        m.binary |= is_text && !matches!(kind, b't' | b'u');
        self.now[UNICODE] = i32::from(kind == b'u');
        if !(is_text && self.crlf) {
            m.data.extend_from_slice(r.0);
            return Ok(());
        }
        let mut rest = r.0;
        while let Some(at) = rest.windows(2).position(|w| w == b"\r\n") {
            m.data.extend_from_slice(&rest[..at]);
            m.data.push(b'\n');
            rest = &rest[at + 2..];
        }
        m.data.extend_from_slice(rest);
        Ok(())
    }
}

#[derive(Default)]
struct Message {
    data: Vec<u8>,
    bad_prefix: bool,
    /// Kompresja, której nie znamy (bzip2).
    unsupported: bool,
    /// Dane binarne, choć funkcja miała oddać tekst.
    binary: bool,
}

pub fn sha1(data: &[u8]) -> Result<Vec<u8>> {
    hash::digest(digest_by_code(2)?, data)
}

// ---------------------------------------------------------------- kompresja

/// `1` = ZIP (sam strumień deflate), `2` = ZLIB.
fn compress(kind: u8, level: u8, data: &[u8]) -> Result<Vec<u8>> {
    interrupt::check()?;
    let mut out = match kind {
        1 => miniz_oxide::deflate::compress_to_vec(data, level),
        2 => miniz_oxide::deflate::compress_to_vec_zlib(data, level),
        _ => return Err(Failure::Compression.into()),
    };
    out.insert(0, kind);
    Ok(out)
}

fn decompress(mut data: &[u8], zlib: bool) -> Result<Zeroizing<Vec<u8>>> {
    let mut state = InflateState::new_boxed(if zlib { DataFormat::Zlib } else { DataFormat::Raw });
    let mut out = Zeroizing::new(Vec::new());
    let mut buf = Zeroizing::new(vec![0; 1 << 16]);
    loop {
        interrupt::check()?;
        let r = inflate(&mut state, data, &mut buf, MZFlush::None);
        data = &data[r.bytes_consumed..];
        out.extend_from_slice(&buf[..r.bytes_written]);
        // mała wiadomość może się rozwinąć w ogromną
        if out.len() > MAX_VALUE_SIZE {
            return Err(sql_err("54000", "decompressed message is too long"));
        }
        match r.status {
            Ok(MZStatus::StreamEnd) if data.is_empty() => return Ok(out),
            Ok(MZStatus::Ok) if r.bytes_consumed + r.bytes_written > 0 => {}
            _ => return Err(Failure::CorruptData.into()),
        }
    }
}
