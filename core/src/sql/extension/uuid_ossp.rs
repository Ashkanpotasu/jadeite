//! Rozszerzenie `uuid-ossp` (0.15.0, 27d1): identyfikatory UUID w wersjach 1, 3, 4 i 5.

use std::time::{SystemTime, UNIX_EPOCH};

use sha1::{Digest, Sha1};

use super::super::ast::Volatility;
use super::super::types::{DataType, Value};
use super::super::{expr, md5};
use super::{Def, text};
use crate::error::Result;
use crate::sync::Mutex;

const UUID: DataType = DataType::Uuid;
const NAMED: &[(&str, DataType)] = &[("namespace", UUID), ("name", DataType::Text)];

const fn volatile(name: &'static str, eval: fn(&[Value]) -> Result<Value>) -> Def {
    Def { volatility: Volatility::Volatile, ..Def::new(name, name, &[], UUID, eval) }
}

pub const FUNCTIONS: &[Def] = &[
    Def::new("uuid_nil", "uuid_nil", &[], UUID, |_| Ok(Value::Uuid([0; 16]))),
    Def::new("uuid_ns_dns", "uuid_ns_dns", &[], UUID, |_| Ok(namespace(0x10))),
    Def::new("uuid_ns_url", "uuid_ns_url", &[], UUID, |_| Ok(namespace(0x11))),
    Def::new("uuid_ns_oid", "uuid_ns_oid", &[], UUID, |_| Ok(namespace(0x12))),
    Def::new("uuid_ns_x500", "uuid_ns_x500", &[], UUID, |_| Ok(namespace(0x14))),
    volatile("uuid_generate_v1", |_| by_time(false)),
    volatile("uuid_generate_v1mc", |_| by_time(true)),
    Def::new("uuid_generate_v3", "uuid_generate_v3", NAMED, UUID, |v| Ok(by_name(3, md5::digest(&seed(v))))),
    volatile("uuid_generate_v4", |_| expr::random_uuid().map(Value::Uuid)),
    Def::new("uuid_generate_v5", "uuid_generate_v5", NAMED, UUID, |v| {
        let hash = Sha1::digest(seed(v));
        Ok(by_name(5, std::array::from_fn(|i| hash[i])))
    }),
];

/// Przestrzenie nazw z RFC 9562 różnią się jednym bajtem.
fn namespace(kind: u8) -> Value {
    Value::Uuid([0x6b, 0xa7, 0xb8, kind, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8])
}

fn seed(v: &[Value]) -> Vec<u8> {
    let space = if let Value::Uuid(u) = &v[0] { &u[..] } else { &[] };
    [space, text(v, 1).as_bytes()].concat()
}

fn by_name(version: u8, mut u: [u8; 16]) -> Value {
    mark(&mut u, version);
    Value::Uuid(u)
}

fn mark(u: &mut [u8; 16], version: u8) {
    u[6] = u[6] & 0x0F | version << 4;
    u[8] = u[8] & 0x3F | 0x80;
}

/// Stan generatora wersji 1, wspólny dla procesu.
struct Clock {
    /// Ostatni wydany czas: następny jest zawsze późniejszy, więc identyfikatory się nie powtarzają.
    last: u64,
    /// Bajty 8–15: numer serii i węzeł.
    tail: [u8; 8],
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);

/// Wersja 1: czas co 100 ns od 15 października 1582 i węzeł. Zamiast adresu karty sieciowej węzeł jest losowy, na co pozwala RFC 9562 (ma wtedy
/// ustawiony bit grupowy), więc identyfikator nie zdradza komputera. `fresh` = nowy węzeł za każdym razem.
fn by_time(fresh: bool) -> Result<Value> {
    const START: u64 = 0x01B2_1DD2_1381_4000;
    let now = START + SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| (d.as_nanos() / 100) as u64);
    let random: [u8; 16] = expr::random_uuid()?;
    let node = |r: &[u8; 16]| {
        let mut tail: [u8; 8] = std::array::from_fn(|i| r[8 + i]);
        tail[2] |= 0x03;
        tail
    };
    let mut clock = CLOCK.lock().unwrap_or_else(|e| e.into_inner());
    let c = clock.get_or_insert_with(|| Clock { last: 0, tail: node(&random) });
    c.last = now.max(c.last + 1);
    let (time, mut tail) = (c.last.to_be_bytes(), c.tail);
    drop(clock);
    if fresh {
        tail[2..].copy_from_slice(&node(&random)[2..]);
    }
    let mut u = [0; 16];
    u[..4].copy_from_slice(&time[4..]);
    u[4..6].copy_from_slice(&time[2..4]);
    u[6..8].copy_from_slice(&time[..2]);
    u[8..].copy_from_slice(&tail);
    mark(&mut u, 1);
    Ok(Value::Uuid(u))
}
