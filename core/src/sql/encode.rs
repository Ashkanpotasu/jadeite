//! `encode(bytea, format)` i `decode(tekst, format)` jak w PostgreSQL: `hex`, `base64`, `base64url`, `base32hex`, `escape`.
//! Zgodność CI w `data/postgres/encode.sql`.

use super::types::{parse_escape, parse_hex};
use crate::error::{Error, Result, sql_err};

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const BASE32HEX: &[u8; 32] = b"0123456789ABCDEFGHIJKLMNOPQRSTUV";
/// Tyle znaków ma wiersz w `base64` (potem znak nowej linii, jak w MIME).
const LINE: usize = 76;

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Hex,
    Base64,
    Base64Url,
    Base32Hex,
    Escape,
}

impl Format {
    fn find(name: &str) -> Result<Format> {
        Ok(match name.to_ascii_lowercase().as_str() {
            "hex" => Format::Hex,
            "base64" => Format::Base64,
            "base64url" => Format::Base64Url,
            "base32hex" => Format::Base32Hex,
            "escape" => Format::Escape,
            _ => return Err(sql_err("22023", format!("unrecognized encoding: \"{name}\""))),
        })
    }
}

pub fn encode(data: &[u8], format: &str) -> Result<String> {
    Ok(match Format::find(format)? {
        Format::Hex => {
            let digit = |n: u8| char::from(b"0123456789abcdef"[n as usize]);
            data.iter().flat_map(|b| [digit(b >> 4), digit(b & 15)]).collect()
        }
        Format::Base64 => {
            let mut out = String::with_capacity(data.len() * 4 / 3 + data.len() / 57 + 4);
            for line in data.chunks(LINE / 4 * 3) {
                digits(line, 6, 4, BASE64, true, &mut out);
                // także za ostatnim wierszem, jeśli jest pełny (jak w PostgreSQL)
                if line.len() == LINE / 4 * 3 {
                    out.push('\n');
                }
            }
            out
        }
        Format::Base64Url => {
            let mut out = String::with_capacity(data.len() * 4 / 3 + 4);
            digits(data, 6, 4, BASE64, false, &mut out);
            out.replace('+', "-").replace('/', "_")
        }
        Format::Base32Hex => {
            let mut out = String::with_capacity(data.len() * 8 / 5 + 8);
            digits(data, 5, 8, BASE32HEX, true, &mut out);
            out
        }
        Format::Escape => {
            let mut out = String::with_capacity(data.len());
            for &b in data {
                match b {
                    b'\\' => out.push_str("\\\\"),
                    0 | 128.. => out.push_str(&format!("\\{b:03o}")),
                    _ => out.push(b.into()),
                }
            }
            out
        }
    })
}

/// Zapisuje bajty po `bits` bitów na znak; `pad` dopełnia znakami `=` do wielokrotności `group`.
fn digits(data: &[u8], bits: u32, group: usize, alphabet: &[u8], pad: bool, out: &mut String) {
    let mask = (1u32 << bits) - 1;
    let (mut buf, mut have, mut count) = (0u32, 0, 0usize);
    for &b in data {
        buf = buf << 8 | u32::from(b);
        have += 8;
        while have >= bits {
            have -= bits;
            out.push(alphabet[(buf >> have & mask) as usize].into());
            count += 1;
        }
        buf &= (1 << have) - 1;
    }
    if have > 0 {
        out.push(alphabet[(buf << (bits - have) & mask) as usize].into());
        count += 1;
    }
    while pad && !count.is_multiple_of(group) {
        out.push('=');
        count += 1;
    }
}

pub fn decode(text: &str, format: &str) -> Result<Vec<u8>> {
    match Format::find(format)? {
        Format::Hex => parse_hex(text),
        Format::Escape => parse_escape(text),
        Format::Base64 => base64(text, false),
        Format::Base64Url => base64(text, true),
        Format::Base32Hex => base32(text),
    }
}

/// Zwykłe `base64`, bez opisu błędu.
pub fn plain_base64(text: &str) -> Option<Vec<u8>> {
    base64(text, false).ok()
}

fn invalid(c: char, name: &str) -> Error {
    sql_err("22023", format!("invalid symbol \"{c}\" found while decoding {name} sequence"))
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

/// Przebieg jak `pg_base64_decode`: czwórki znaków, odstępy pomijane, `=` tylko jako trzeci lub czwarty znak czwórki.
fn base64(text: &str, url: bool) -> Result<Vec<u8>> {
    let name = if url { "base64url" } else { "base64" };
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 3);
    let (mut buf, mut pos, mut end) = (0u32, 0, 0);
    for c in text.chars().filter(|c| !is_space(*c)) {
        if url && end != 0 && c != '=' {
            return Err(invalid(c, name)); // `base64url` kończy się na dopełnieniu
        }
        let digit = match c {
            '=' => {
                if end == 0 || url && pos == 0 {
                    end = match pos {
                        2 => 1,
                        3 => 2,
                        _ => return Err(sql_err("22023", format!("unexpected \"=\" while decoding {name} sequence"))),
                    };
                }
                0
            }
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32 + 26,
            '0'..='9' => c as u32 - '0' as u32 + 52,
            '+' => 62, // `base64url` przyjmuje też znaki zwykłego `base64`, jak w PostgreSQL
            '/' => 63,
            '-' if url => 62,
            '_' if url => 63,
            _ => return Err(invalid(c, name)),
        };
        buf = buf << 6 | digit;
        pos += 1;
        if pos == 4 {
            let bytes = [(buf >> 16) as u8, (buf >> 8) as u8, buf as u8];
            out.extend(&bytes[..if end == 0 { 3 } else { end }]);
            (buf, pos) = (0, 0);
        }
    }
    match pos {
        0 => {}
        // base64url zwykle nie ma dopełnienia
        2 if url && end == 0 => out.push((buf >> 4) as u8),
        3 if url && end == 0 => out.extend([(buf >> 10) as u8, (buf >> 2) as u8]),
        _ => {
            let hint = "Input data is missing padding, is truncated, or is otherwise corrupted.";
            return Err(sql_err("22023", format!("invalid {name} end sequence")).with_hint(hint));
        }
    }
    Ok(out)
}

fn base32(text: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 8 * 5 + 5);
    let (mut buf, mut have, mut padded, mut pos) = (0u32, 0u32, false, 0);
    for c in text.chars().filter(|c| !is_space(*c)) {
        if c == '=' {
            // dopełnienie tylko tam, gdzie kończy się cały bajt
            if if padded { pos == 0 } else { !matches!(pos, 2 | 4 | 5 | 7) } {
                return Err(sql_err("22023", "unexpected \"=\" while decoding base32hex sequence"));
            }
            padded = true;
            pos = (pos + 1) % 8;
            continue;
        }
        let digit = match c {
            '0'..='9' => c as u32 - '0' as u32,
            'A'..='V' => c as u32 - 'A' as u32 + 10,
            'a'..='v' => c as u32 - 'a' as u32 + 10,
            _ => return Err(invalid(c, "base32hex")),
        };
        if padded {
            return Err(invalid(c, "base32hex"));
        }
        pos = (pos + 1) % 8;
        buf = buf << 5 | digit;
        have += 5;
        if have >= 8 {
            have -= 8;
            out.push((buf >> have) as u8);
            buf &= (1 << have) - 1;
        }
    }
    // niepełna końcówka jest pomijana bez błędu, jak w PostgreSQL
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_format_round_trips() {
        let data: Vec<u8> = (0..=255).chain(0..60).collect();
        for n in 0..data.len() {
            for format in ["hex", "BASE64", "base64url", "base32hex", "escape"] {
                let text = encode(&data[..n], format).unwrap();
                assert_eq!(decode(&text, format).unwrap(), &data[..n], "{format} {n}");
                assert!(format == "escape" || text.lines().all(|l| format != "BASE64" || l.len() <= LINE));
            }
        }
        assert_eq!(encode(b"foobar", "base32hex").unwrap(), "CPNMUOJ1E8======"); // RFC 4648
        assert_eq!(encode(b"fooba", "base64").unwrap(), "Zm9vYmE=");
    }
}
