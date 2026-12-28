//! `crypt()` i `gen_salt()`: skróty haseł. Sól (i liczba powtórzeń) jest na początku wyniku, więc hasło sprawdza się przez
//! `crypt('hasło', zapisany_skrót) = zapisany_skrót`.

use blowfish::Blowfish;
use zeroize::Zeroizing;

use super::super::super::routine::{self, Notice};
use super::super::super::md5::Md5;
use super::hash::{self, Hasher};
use super::{Failure, random};
use crate::error::{Error, Result, sql_err};
use crate::interrupt;

/// Alfabet większości tych formatów; bcrypt ma własny.
const ALPHABET: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const BCRYPT_ALPHABET: &[u8; 64] = b"./ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

const SHA_ROUNDS: std::ops::RangeInclusive<i64> = 1000..=999_999_999;
const SHA_DEFAULT: i64 = 5000;

fn invalid_salt() -> Error {
    sql_err("22023", "invalid salt")
}

/// `n` znaków po 6 bitów, od najmłodszych.
fn put(out: &mut Vec<u8>, mut bits: u32, n: usize) {
    for _ in 0..n {
        out.push(ALPHABET[(bits & 0x3F) as usize]);
        bits >>= 6;
    }
}

pub fn crypt(password: &str, salt: &str) -> Result<String> {
    let (password, bytes) = (password.as_bytes(), salt.as_bytes());
    let out = match salt {
        s if s.starts_with("$2a$") || s.starts_with("$2x$") => bcrypt(password, bytes)?,
        s if s.starts_with("$2$") => return Err(returned_null()),
        s if s.starts_with("$1$") => md5(password, &bytes[3..])?,
        s if s.starts_with("$5$") => sha(password, &s[3..], false)?,
        s if s.starts_with("$6$") => sha(password, &s[3..], true)?,
        s if s.starts_with('_') => extended_des(password, bytes)?,
        _ => traditional_des(password, bytes)?,
    };
    // sól liczona jest w bajtach, więc mogła zostać ucięta w środku znaku spoza ASCII
    String::from_utf8(out).map_err(|_| invalid_salt())
}

fn returned_null() -> Error {
    sql_err("39000", "crypt(3) returned NULL")
}

pub fn gen_salt(name: &str, rounds: i32) -> Result<String> {
    let bad = |f: Failure| sql_err("22023", format!("gen_salt: {}", f.text()));
    let chosen = |default: i32, allowed: std::ops::RangeInclusive<i32>| match if rounds == 0 { default } else { rounds } {
        n if allowed.contains(&n) => Ok(n as u32),
        _ => Err(bad(Failure::SaltRounds)),
    };
    // te dwa formaty mają stałą liczbę powtórzeń, więc wolno podać tylko ją
    let fixed = |n: i32| if rounds == 0 || rounds == n { Ok(()) } else { Err(bad(Failure::SaltRounds)) };
    let r: [u8; 16] = random()?;
    let mut out = Vec::new();
    match name.to_ascii_lowercase().as_str() {
        "des" => {
            fixed(25)?;
            out.extend(r[..2].iter().map(|b| ALPHABET[usize::from(b & 0x3F)]));
        }
        "md5" => {
            fixed(1000)?;
            out.extend_from_slice(b"$1$");
            for t in r[..6].chunks(3) {
                put(&mut out, u32::from_le_bytes([t[0], t[1], t[2], 0]), 4);
            }
        }
        "xdes" => {
            let n = chosen(725, 1..=0xFF_FFFF)?;
            // przy parzystej liczbie po skrócie łatwiej poznać słabe klucze DES
            if n % 2 == 0 {
                return Err(bad(Failure::SaltRounds));
            }
            out.push(b'_');
            put(&mut out, n, 4);
            put(&mut out, u32::from_le_bytes([r[0], r[1], r[2], 0]), 4);
        }
        "bf" => {
            out.extend_from_slice(format!("$2a${:02}$", chosen(6, 4..=31)?).as_bytes());
            bcrypt_encode(&r, &mut out);
        }
        sha @ ("sha256crypt" | "sha512crypt") => {
            let n = chosen(SHA_DEFAULT as i32, *SHA_ROUNDS.start() as i32..=*SHA_ROUNDS.end() as i32)?;
            out.extend_from_slice(format!("${}$rounds={n}$", if sha == "sha256crypt" { 5 } else { 6 }).as_bytes());
            out.extend(r.iter().map(|b| ALPHABET[usize::from(b & 0x3F)]));
        }
        _ => return Err(bad(Failure::SaltAlgorithm)),
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

// ---------------------------------------------------------------- bcrypt

/// Bity od najstarszych, po 6 na znak.
fn bcrypt_encode(data: &[u8], out: &mut Vec<u8>) {
    for t in data.chunks(3) {
        let bits = t.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - t.len()));
        out.extend((0..=t.len()).map(|i| BCRYPT_ALPHABET[(bits >> (18 - 6 * i) & 0x3F) as usize]));
    }
}

/// 16 bajtów soli z 22 znaków; `None` = znak spoza alfabetu.
fn bcrypt_salt(text: &[u8]) -> Option<[u8; 16]> {
    let mut bits = 0u128;
    for (i, c) in text.iter().enumerate() {
        let n = BCRYPT_ALPHABET.iter().position(|a| a == c)? as u128;
        // ostatni znak niesie tylko 2 bity
        bits = if i < 21 { bits << 6 | n } else { bits << 2 | n >> 4 };
    }
    Some(bits.to_be_bytes())
}

fn bcrypt(password: &[u8], setting: &[u8]) -> Result<Vec<u8>> {
    let setting = setting.get(..29).ok_or_else(invalid_salt)?;
    let cost = match setting[4..7] {
        [tens @ b'0'..=b'3', ones @ b'0'..=b'9', b'$'] => u32::from(tens - b'0') * 10 + u32::from(ones - b'0'),
        _ => return Err(invalid_salt()),
    };
    let salt = bcrypt_salt(&setting[7..]).filter(|_| (4..=31).contains(&cost)).ok_or_else(invalid_salt)?;
    // klucz to hasło z zerem na końcu, powtarzane do 72 bajtów
    let cycle = password.iter().copied().chain([0]).cycle();
    let mut key = Zeroizing::new(cycle.take(72).collect::<Vec<u8>>());
    if setting[2] == b'x' {
        // `$2x$` odtwarza stary błąd: bajt od 128 był liczbą ujemną, więc zasłaniał poprzednie bajty słowa
        for word in key.chunks_mut(4) {
            let n = word.iter().fold(0u32, |n, b| n << 8 | *b as i8 as u32);
            word.copy_from_slice(&n.to_be_bytes());
        }
    }
    let mut state = Blowfish::bc_init_state();
    state.salted_expand_key(&salt, &key);
    for _ in 0..1u64 << cost {
        interrupt::check()?;
        state.bc_expand_key(&key);
        state.bc_expand_key(&salt);
    }
    let mut hash = Vec::with_capacity(24);
    for pair in b"OrpheanBeholderScryDoubt".chunks(8) {
        let word = |i: usize| u32::from_be_bytes([pair[i], pair[i + 1], pair[i + 2], pair[i + 3]]);
        let words = (0..64).fold([word(0), word(4)], |w, _| state.bc_encrypt(w));
        hash.extend(words.iter().flat_map(|w| w.to_be_bytes()));
    }
    let mut out = setting[..7].to_vec();
    bcrypt_encode(&salt, &mut out);
    // format zapisuje 23 z 24 bajtów
    bcrypt_encode(&hash[..23], &mut out);
    Ok(out)
}

// ---------------------------------------------------------------- md5crypt

fn md5(password: &[u8], salt: &[u8]) -> Result<Vec<u8>> {
    let salt = salt.split(|b| *b == b'$').next().unwrap_or_default();
    let salt = &salt[..salt.len().min(8)];
    let mut h = Md5::default();
    let mut join = |parts: &[&[u8]]| {
        parts.iter().for_each(|p| h.update(p));
        h.finish()
    };
    let mixed = join(&[password, salt, password]);
    let repeated: Vec<u8> = mixed.iter().copied().cycle().take(password.len()).collect();
    // za każdy bit długości hasła: zero albo pierwszy znak hasła
    let mut odd = Vec::new();
    let mut n = password.len();
    while n > 0 {
        odd.push(if n & 1 == 1 { 0 } else { password[0] });
        n >>= 1;
    }
    let mut last = join(&[password, b"$1$", salt, &repeated, &odd]);
    for i in 0..1000 {
        interrupt::check()?;
        let (first, second): (&[u8], &[u8]) = if i % 2 == 1 { (password, &last) } else { (&last, password) };
        let next = join(&[first, if i % 3 != 0 { salt } else { b"" }, if i % 7 != 0 { password } else { b"" }, second]);
        last = next;
    }
    let mut out = [b"$1$", salt, b"$"].concat();
    for [a, b, c] in [[0, 6, 12], [1, 7, 13], [2, 8, 14], [3, 9, 15], [4, 10, 5]] {
        put(&mut out, u32::from_be_bytes([0, last[a], last[b], last[c]]), 4);
    }
    put(&mut out, u32::from(last[11]), 2);
    Ok(out)
}

// ---------------------------------------------------------------- sha256crypt i sha512crypt

/// Liczba powtórzeń z `rounds=N$`; poza zakresem jest poprawiana, jak w oryginalnym opisie algorytmu.
fn sha_rounds(text: &str) -> Result<i64> {
    let digits = text.trim_ascii_start();
    let n = match digits.strip_prefix('+').unwrap_or(digits) {
        "" => 0,
        d if d.bytes().all(|b| b.is_ascii_digit()) => d.parse::<i64>().unwrap_or(i64::MAX).min(i32::MAX.into()),
        _ if digits.strip_prefix('-').is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())) => digits.parse().unwrap_or(0),
        _ => return Err(sql_err("42601", "could not parse salt options")),
    };
    let used = n.clamp(*SHA_ROUNDS.start(), *SHA_ROUNDS.end());
    if used != n {
        let what = if n > used { "exceeds maximum supported value" } else { "is below supported value" };
        let message = format!("rounds={n} {what} ({used}), using {used} instead");
        routine::emit_notice(Notice { code: "22003", message, detail: None, hint: None });
    }
    Ok(used)
}

/// Opis algorytmu: <https://www.akkadia.org/drepper/SHA-crypt.txt>.
fn sha(password: &[u8], setting: &str, long: bool) -> Result<Vec<u8>> {
    let (rounds, rest) = match setting.strip_prefix("rounds=") {
        Some(s) => {
            let (n, rest) = s.split_once('$').ok_or_else(|| sql_err("42601", "could not parse salt options"))?;
            (Some(sha_rounds(n)?), rest)
        }
        None => (None, setting),
    };
    if !rest.is_empty() {
        if rest.contains("$5$") || rest.contains("$6$") {
            return Err(sql_err("XX000", "bogus magic byte found in salt string"));
        }
        if rest.contains("rounds=") {
            return Err(sql_err("XX000", "invalid rounds option specified in salt string"));
        }
    }
    let mut salt = Vec::new();
    for (i, c) in rest.char_indices().take_while(|(i, _)| *i < 16) {
        match c {
            '$' if !salt.is_empty() => break,
            '$' => {}
            c if c.is_ascii() && ALPHABET.contains(&(c as u8)) => salt.push(rest.as_bytes()[i]),
            c => return Err(sql_err("22023", format!("invalid character in salt string: \"{c}\""))),
        }
    }
    // jak w PostgreSQL: gdy sól zaczyna się od `$`, w dwóch miejscach liczy się razem z nim
    let raw = &rest.as_bytes()[..salt.len()];

    let mut h = (hash::find(if long { "sha512" } else { "sha256" }).ok_or_else(invalid_salt)?.start)();
    let join = |h: &mut dyn Hasher, parts: &[&[u8]]| {
        parts.iter().for_each(|p| h.update(p));
        h.finish()
    };
    let cycle = |hash: &[u8], n: usize| hash.iter().copied().cycle().take(n).collect::<Vec<u8>>();
    let b = join(&mut *h, &[password, raw, password]);
    h.update(password);
    h.update(&salt);
    h.update(&cycle(&b, password.len()));
    let mut n = password.len();
    while n > 0 {
        h.update(if n & 1 == 1 { &b } else { password });
        n >>= 1;
    }
    let mut last = h.finish();
    for _ in 0..password.len() {
        interrupt::check()?;
        h.update(password);
    }
    let p = Zeroizing::new(cycle(&h.finish(), password.len()));
    for _ in 0..16 + u32::from(last[0]) {
        h.update(raw);
    }
    let s = cycle(&h.finish(), salt.len());
    for i in 0..rounds.unwrap_or(SHA_DEFAULT) {
        interrupt::check()?;
        let (first, second): (&[u8], &[u8]) = if i % 2 == 1 { (&p, &last) } else { (&last, &p) };
        let next = join(&mut *h, &[first, if i % 3 != 0 { &s } else { b"" }, if i % 7 != 0 { &p } else { b"" }, second]);
        last = next;
    }

    let mut out = if long { b"$6$".to_vec() } else { b"$5$".to_vec() };
    if let Some(n) = rounds {
        out.extend_from_slice(format!("rounds={n}$").as_bytes());
    }
    out.extend_from_slice(&salt);
    out.push(b'$');
    // bajty skrótu są zapisywane trójkami w ustalonej, przeplecionej kolejności
    let triple = |[a, b, c]: [usize; 3]| u32::from_be_bytes([0, last[a], last[b], last[c]]);
    if long {
        let mut at = [0, 21, 42];
        for _ in 0..21 {
            put(&mut out, triple(at), 4);
            at = [at[1] + 1, at[2] + 1, at[0] + 1];
        }
        put(&mut out, u32::from(last[63]), 2);
    } else {
        let mut at = [0, 10, 20];
        for _ in 0..10 {
            put(&mut out, triple(at), 4);
            at = [at[2] + 1, at[0] + 1, at[1] + 1];
        }
        put(&mut out, u32::from_be_bytes([0, 0, last[31], last[30]]), 3);
    }
    Ok(out)
}

// ---------------------------------------------------------------- DES

/// Wartość znaku soli, także dla znaków spoza alfabetu.
fn des_digit(c: u8) -> u32 {
    match c {
        b'a'..=b'z' => u32::from(c - b'a') + 38,
        b'A'..=b'Z' => u32::from(c - b'A') + 12,
        b'.'..=b'9' => u32::from(c - b'.'),
        _ => 0,
    }
}

/// 64 bity skrótu jako 11 znaków, od najstarszych.
fn des_encode(hash: u64, out: &mut Vec<u8>) {
    let bits = u128::from(hash) << 2;
    out.extend((0..11).map(|i| ALPHABET[(bits >> (60 - 6 * i) & 0x3F) as usize]));
}

/// Z każdego znaku hasła klucz bierze 7 bitów.
fn des_key(password: &[u8]) -> [u8; 8] {
    std::array::from_fn(|i| password.get(i).map_or(0, |b| b << 1))
}

fn traditional_des(password: &[u8], setting: &[u8]) -> Result<Vec<u8>> {
    let salt = setting.get(..2).ok_or_else(invalid_salt)?;
    let hash = Des::new(des_key(password)).run(0, des_digit(salt[1]) << 6 | des_digit(salt[0]), 25)?;
    let mut out = salt.to_vec();
    des_encode(hash, &mut out);
    Ok(out)
}

fn extended_des(password: &[u8], setting: &[u8]) -> Result<Vec<u8>> {
    let setting = setting.get(..9).ok_or_else(invalid_salt)?;
    let number = |s: &[u8]| s.iter().rev().fold(0, |n, c| n << 6 | des_digit(*c));
    let (count, salt) = (number(&setting[1..5]), number(&setting[5..9]));
    let mut key = des_key(password);
    for part in password.chunks(8).skip(1) {
        interrupt::check()?;
        key = Des::new(key).run(u64::from_be_bytes(key), 0, 1)?.to_be_bytes();
        key.iter_mut().zip(part).for_each(|(k, b)| *k ^= b << 1);
    }
    if count == 0 {
        return Err(returned_null());
    }
    let mut out = setting.to_vec();
    des_encode(Des::new(key).run(0, salt, count)?, &mut out);
    Ok(out)
}

/// DES (FIPS 46-3) z solą, która zamienia miejscami część bitów w każdej rundzie. Tego wariantu nie ma w crate `des`.
struct Des {
    /// Klucze rund: po dwie połowy z 24 bitów.
    keys: [[u32; 2]; 16],
}

impl Des {
    fn new(key: [u8; 8]) -> Des {
        let k = permute(u64::from_be_bytes(key), 64, &KEY_CHOICE_1);
        let (mut c, mut d) = ((k >> 28) as u32, (k & 0xFFF_FFFF) as u32);
        let rotate = |x: u32, n: u32| (x << n | x >> (28 - n)) & 0xFFF_FFFF;
        let keys = std::array::from_fn(|i| {
            let n = if matches!(i, 0 | 1 | 8 | 15) { 1 } else { 2 };
            (c, d) = (rotate(c, n), rotate(d, n));
            let k = permute(u64::from(c) << 28 | u64::from(d), 56, &KEY_CHOICE_2);
            [(k >> 24) as u32, (k & 0xFF_FFFF) as u32]
        });
        Des { keys }
    }

    /// Szyfruje blok `count` razy.
    fn run(&self, block: u64, salt: u32, count: u32) -> Result<u64> {
        // bit 0 soli zamienia najstarsze bity obu połówek
        let swapped = salt.reverse_bits() >> 8;
        let b = permute(block, 64, &INITIAL);
        let (mut l, mut r) = ((b >> 32) as u32, b as u32);
        for i in 0..count {
            if i % 1024 == 0 {
                interrupt::check()?;
            }
            for key in &self.keys {
                (l, r) = (r, l ^ round(r, swapped, *key));
            }
            (l, r) = (r, l);
        }
        // permutacja końcowa jest odwrotnością początkowej
        let b = u64::from(l) << 32 | u64::from(r);
        Ok(INITIAL.iter().enumerate().fold(0, |n, (to, from)| n | (b >> (63 - to) & 1) << (64 - from)))
    }
}

fn round(r: u32, swapped: u32, key: [u32; 2]) -> u32 {
    // 8 grup po 6 bitów, zachodzących na siebie o bit z każdej strony
    let group = |i: u32| r.rotate_left(4 * i + 31) >> 26;
    let half = |from: u32| (from..from + 4).fold(0, |n, i| n << 6 | group(i));
    let (left, right) = (half(0), half(4));
    let change = (left ^ right) & swapped;
    let halves = [left ^ change ^ key[0], right ^ change ^ key[1]];
    (0..8).fold(0, |n, i| n | SUBSTITUTION[i][(halves[i / 4] >> (18 - 6 * (i % 4)) & 0x3F) as usize])
}

/// Bity `value` (o szerokości `width`, numerowane od 1 od najstarszego) w kolejności z tabeli.
const fn permute(value: u64, width: u32, table: &[u8]) -> u64 {
    let (mut out, mut i) = (0, 0);
    while i < table.len() {
        out = out << 1 | value >> (width - table[i] as u32) & 1;
        i += 1;
    }
    out
}

/// Tabele S razem z permutacją P: wynik jednej grupy bitów od razu na swoich miejscach.
static SUBSTITUTION: [[u32; 64]; 8] = {
    let mut out = [[0; 64]; 8];
    let mut i = 0;
    while i < 512 {
        let (table, v) = (i / 64, i % 64);
        let (row, column) = (v >> 4 & 2 | v & 1, v >> 1 & 15);
        let nibble = S[table][row * 16 + column] as u64;
        out[table][v] = permute(nibble << (28 - 4 * table), 32, &ROUND) as u32;
        i += 1;
    }
    out
};

const INITIAL: [u8; 64] = [
    58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6, 64, 56, 48, 40, 32, 24, 16, 8, //
    57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3, 61, 53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
];
const ROUND: [u8; 32] = [16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9, 19, 13, 30, 6, 22, 11, 4, 25];
const KEY_CHOICE_1: [u8; 56] = [
    57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3, 60, 52, 44, 36, //
    63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29, 21, 13, 5, 28, 20, 12, 4,
];
const KEY_CHOICE_2: [u8; 48] = [
    14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2, //
    41, 52, 31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
];
#[rustfmt::skip]
const S: [[u8; 64]; 8] = [
    [14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8,
     4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13],
    [15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1, 10, 6, 9, 11, 5,
     0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9],
    [10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1,
     13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12],
    [7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9,
     10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 1, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14],
    [2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6,
     4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3],
    [12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8,
     9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13],
    [4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6,
     1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12],
    [13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2,
     7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11],
];

#[cfg(test)]
mod tests {
    use des::cipher::{BlockCipherEncrypt, KeyInit};

    /// Bez soli to zwykły DES, więc musi dawać to samo co crate `des`.
    #[test]
    fn own_des_matches_the_crate() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..500 {
            let mut next = || {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x
            };
            let (key, block) = (next().to_be_bytes(), next());
            let mut want = block.to_be_bytes().into();
            des::Des::new(&key.into()).encrypt_block(&mut want);
            assert_eq!(super::Des::new(key).run(block, 0, 1).unwrap(), u64::from_be_bytes(want.into()));
        }
    }
}
