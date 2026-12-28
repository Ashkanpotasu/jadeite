//! Wiadomość OpenPGP zapisana jako tekst (RFC 4880, rozdział 6): nagłówek, `base64` i suma kontrolna.

use super::super::super::encode;
use super::super::super::types::Value;
use super::Failure;
use crate::error::{Result, sql_err};
use crate::interrupt;

type Headers = Vec<(String, String)>;

/// Suma kontrolna CRC-24.
fn crc24(data: &[u8]) -> Result<u32> {
    let mut crc = 0xB7_04CE;
    for part in data.chunks(1 << 20) {
        interrupt::check()?;
        for b in part {
            crc ^= u32::from(*b) << 16;
            for _ in 0..8 {
                crc = crc << 1 ^ if crc & 0x80_0000 != 0 { 0x186_4CFB } else { 0 };
            }
        }
    }
    Ok(crc & 0xFF_FFFF)
}

pub fn encode(data: &[u8], headers: &[(String, String)]) -> Result<String> {
    let mut out = String::from("-----BEGIN PGP MESSAGE-----\n");
    for (k, v) in headers {
        out.extend([k, ": ", v, "\n"]);
    }
    out.push('\n');
    out.push_str(&encode::encode(data, "base64")?);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push('=');
    out.push_str(&encode::encode(&crc24(data)?.to_be_bytes()[1..], "base64")?);
    out.push_str("\n-----END PGP MESSAGE-----\n");
    Ok(out)
}

/// Nagłówki podane w SQL jako dwie tablice: nazwy i wartości.
pub fn header_list(keys: &Value, values: &Value) -> Result<Headers> {
    let (Value::Array(keys), Value::Array(values)) = (keys, values) else { return Ok(Vec::new()) };
    if keys.dims().len() > 1 || keys.dims().len() != values.dims().len() {
        return Err(sql_err("2202E", "wrong number of array subscripts"));
    }
    if keys.elements().len() != values.elements().len() {
        return Err(sql_err("2202E", "mismatched array dimensions"));
    }
    let read = |v: &Value, what: &str| {
        let s = v.as_str().ok_or_else(|| sql_err("22004", format!("null value not allowed for header {what}")))?;
        let refused = |why: &str| Err(sql_err("22023", format!("header {what} must not contain {why}")));
        match s {
            s if !s.is_ascii() => refused("non-ASCII characters"),
            s if what == "key" && s.contains(": ") => refused("\": \""),
            s if s.contains('\n') => refused("newlines"),
            s => Ok(s.to_string()),
        }
    };
    keys.elements().iter().zip(values.elements()).map(|(k, v)| Ok((read(k, "key")?, read(v, "value")?))).collect()
}

/// Miejsce linii `-----BEGIN ...-----` albo `-----END ...-----`: początek i to, co za nią.
fn find_line(text: &[u8], from: usize, start: &[u8]) -> Option<(usize, usize)> {
    let mut at = from;
    loop {
        at += text.get(at..)?.windows(start.len()).position(|w| w == start)?;
        // tylko na początku linii
        if at == from || text[at - 1] == b'\n' {
            break;
        }
        at += start.len();
    }
    let mut end = at + start.len();
    end += text[end..].iter().position(|b| *b == b'-' || *b < b' ')?;
    if !text[end..].starts_with(b"-----") {
        return None;
    }
    end += 5;
    let line_end: &[u8] = match &text[end..] {
        [] => b"",
        [b'\r', b'\n', ..] => b"\r\n",
        [b'\r', ..] => b"\r",
        [b'\n', ..] => b"\n",
        _ => return None,
    };
    Some((at, end + line_end.len()))
}

/// Części tekstu: linie nagłówków i to, co za nimi (dane z sumą kontrolną).
fn parts(text: &[u8]) -> Option<(&[u8], &[u8])> {
    let (_, start) = find_line(text, 0, b"-----BEGIN")?;
    let (end, _) = find_line(text, start, b"-----END")?;
    let mut p = start;
    while p < end && !matches!(text[p], b'\n' | b'\r') {
        p += text[p..end].iter().position(|b| *b == b'\n')? + 1;
    }
    Some((&text[start..p], &text[p..end]))
}

fn base64(data: &[u8]) -> Option<Vec<u8>> {
    encode::plain_base64(std::str::from_utf8(data).ok()?)
}

pub fn decode(text: &str) -> Result<Vec<u8>> {
    let read = || {
        let (_, body) = parts(text.as_bytes())?;
        let at = body.iter().rposition(|b| *b == b'=')?;
        let sum = base64(body.get(at + 1..at + 5)?).filter(|s| s.len() == 3)?;
        // znak przed sumą to koniec linii
        Some((base64(&body[..at.checked_sub(1)?])?, u32::from_be_bytes([0, sum[0], sum[1], sum[2]])))
    };
    let (data, sum) = read().ok_or(Failure::CorruptArmor)?;
    if crc24(&data)? != sum {
        return Err(Failure::CorruptArmor.into());
    }
    Ok(data)
}

pub fn headers(text: &str) -> Result<Headers> {
    let (lines, _) = parts(text.as_bytes()).ok_or(Failure::CorruptArmor)?;
    let lines = std::str::from_utf8(lines).map_err(|_| Failure::CorruptArmor)?;
    let pair = |line: &str| line.split_once(": ").map(|(k, v)| (k.to_string(), v.to_string()));
    lines.lines().map(|l| pair(l).ok_or_else(|| Failure::CorruptArmor.into())).collect()
}
