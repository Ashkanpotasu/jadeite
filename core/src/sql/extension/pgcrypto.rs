//! `pgcrypto` (27d3): skróty, szyfry, skróty haseł i wiadomości OpenPGP.
//!
//! Funkcje, kody i treść błędów są jak w PostgreSQL. Skróty i szyfry blokowe pochodzą z crate-ów RustCrypto, a formaty zbudowane na nich
//! (tryby szyfrowania, `crypt()`, pakiety OpenPGP) są napisane tutaj.

mod armor;
mod cipher;
mod crypt;
mod hash;
mod key;
mod pgp;

use super::super::ast::Volatility;
use super::super::exec::copy::utf8;
use super::super::expr;
use super::super::types::{ArrayType, DataType, Value};
use super::{Call, Def, Eval, Output, Rows, int, text};
use crate::error::{Error, Result, sql_err};
use cipher::Spec;

const TEXT: DataType = DataType::Text;
const BYTES: DataType = DataType::Bytea;
const LIST: DataType = DataType::Array(ArrayType::TEXT);

type Pure = fn(&[Value]) -> Result<Value>;

const fn function(id: &'static str, name: &'static str, symbol: &'static str, args: &'static [(&'static str, DataType)], result: DataType, eval: Pure) -> Def {
    Def { symbol, ..Def::new(id, name, args, result, eval) }
}

const fn volatile(d: Def) -> Def {
    Def { volatility: Volatility::Volatile, ..d }
}

pub const FUNCTIONS: &[Def] = &[
    function("digest", "digest", "pg_digest", &[("", TEXT), ("", TEXT)], BYTES, digest),
    function("digest_bytea", "digest", "pg_digest", &[("", BYTES), ("", TEXT)], BYTES, digest),
    function("hmac", "hmac", "pg_hmac", &[("", TEXT), ("", TEXT), ("", TEXT)], BYTES, hmac),
    function("hmac_bytea", "hmac", "pg_hmac", &[("", BYTES), ("", BYTES), ("", TEXT)], BYTES, hmac),
    function("crypt", "crypt", "pg_crypt", &[("", TEXT), ("", TEXT)], TEXT, |v| crypt::crypt(text(v, 0), text(v, 1)).map(Value::Text)),
    volatile(function("gen_salt", "gen_salt", "pg_gen_salt", &[("", TEXT)], TEXT, |v| crypt::gen_salt(text(v, 0), 0).map(Value::Text))),
    volatile(function("gen_salt_rounds", "gen_salt", "pg_gen_salt_rounds", &[("", TEXT), ("", DataType::Integer)], TEXT, |v| {
        crypt::gen_salt(text(v, 0), int(v, 1)).map(Value::Text)
    })),
    function("encrypt", "encrypt", "pg_encrypt", &[("", BYTES), ("", BYTES), ("", TEXT)], BYTES, |v| {
        shown("encrypt", Spec::parse(text(v, 2))?.encrypt(bytes(v, 0), bytes(v, 1), &[])?)
    }),
    function("decrypt", "decrypt", "pg_decrypt", &[("", BYTES), ("", BYTES), ("", TEXT)], BYTES, |v| {
        shown("decrypt", Spec::parse(text(v, 2))?.decrypt(bytes(v, 0), bytes(v, 1), &[])?)
    }),
    function("encrypt_iv", "encrypt_iv", "pg_encrypt_iv", &[("", BYTES), ("", BYTES), ("", BYTES), ("", TEXT)], BYTES, |v| {
        shown("encrypt_iv", Spec::parse(text(v, 3))?.encrypt(bytes(v, 0), bytes(v, 1), bytes(v, 2))?)
    }),
    function("decrypt_iv", "decrypt_iv", "pg_decrypt_iv", &[("", BYTES), ("", BYTES), ("", BYTES), ("", TEXT)], BYTES, |v| {
        shown("decrypt_iv", Spec::parse(text(v, 3))?.decrypt(bytes(v, 0), bytes(v, 1), bytes(v, 2))?)
    }),
    volatile(function("gen_random_bytes", "gen_random_bytes", "pg_random_bytes", &[("", DataType::Integer)], BYTES, random_bytes)),
    Def { strict: false, ..volatile(function("gen_random_uuid", "gen_random_uuid", "pg_random_uuid", &[], DataType::Uuid, |_| expr::random_uuid().map(Value::Uuid))) },
    volatile(function("pgp_sym_encrypt", "pgp_sym_encrypt", "pgp_sym_encrypt_text", &[("", TEXT), ("", TEXT)], BYTES, |v| sym_encrypt(v, true))),
    volatile(function("pgp_sym_encrypt_options", "pgp_sym_encrypt", "pgp_sym_encrypt_text", &[("", TEXT), ("", TEXT), ("", TEXT)], BYTES, |v| sym_encrypt(v, true))),
    volatile(function("pgp_sym_encrypt_bytea", "pgp_sym_encrypt_bytea", "pgp_sym_encrypt_bytea", &[("", BYTES), ("", TEXT)], BYTES, |v| sym_encrypt(v, false))),
    volatile(function(
        "pgp_sym_encrypt_bytea_options",
        "pgp_sym_encrypt_bytea",
        "pgp_sym_encrypt_bytea",
        &[("", BYTES), ("", TEXT), ("", TEXT)],
        BYTES,
        |v| sym_encrypt(v, false),
    )),
    function("pgp_sym_decrypt", "pgp_sym_decrypt", "pgp_sym_decrypt_text", &[("", BYTES), ("", TEXT)], TEXT, |v| sym_decrypt(v, true)),
    function("pgp_sym_decrypt_options", "pgp_sym_decrypt", "pgp_sym_decrypt_text", &[("", BYTES), ("", TEXT), ("", TEXT)], TEXT, |v| sym_decrypt(v, true)),
    function("pgp_sym_decrypt_bytea", "pgp_sym_decrypt_bytea", "pgp_sym_decrypt_bytea", &[("", BYTES), ("", TEXT)], BYTES, |v| sym_decrypt(v, false)),
    function(
        "pgp_sym_decrypt_bytea_options",
        "pgp_sym_decrypt_bytea",
        "pgp_sym_decrypt_bytea",
        &[("", BYTES), ("", TEXT), ("", TEXT)],
        BYTES,
        |v| sym_decrypt(v, false),
    ),
    volatile(function("pgp_pub_encrypt", "pgp_pub_encrypt", "pgp_pub_encrypt_text", &[("", TEXT), ("", BYTES)], BYTES, |v| pub_encrypt(v, true))),
    volatile(function("pgp_pub_encrypt_options", "pgp_pub_encrypt", "pgp_pub_encrypt_text", &[("", TEXT), ("", BYTES), ("", TEXT)], BYTES, |v| pub_encrypt(v, true))),
    volatile(function("pgp_pub_encrypt_bytea", "pgp_pub_encrypt_bytea", "pgp_pub_encrypt_bytea", &[("", BYTES), ("", BYTES)], BYTES, |v| pub_encrypt(v, false))),
    volatile(function(
        "pgp_pub_encrypt_bytea_options",
        "pgp_pub_encrypt_bytea",
        "pgp_pub_encrypt_bytea",
        &[("", BYTES), ("", BYTES), ("", TEXT)],
        BYTES,
        |v| pub_encrypt(v, false),
    )),
    function("pgp_pub_decrypt", "pgp_pub_decrypt", "pgp_pub_decrypt_text", &[("", BYTES), ("", BYTES)], TEXT, |v| pub_decrypt(v, true)),
    function("pgp_pub_decrypt_password", "pgp_pub_decrypt", "pgp_pub_decrypt_text", &[("", BYTES), ("", BYTES), ("", TEXT)], TEXT, |v| pub_decrypt(v, true)),
    function(
        "pgp_pub_decrypt_options",
        "pgp_pub_decrypt",
        "pgp_pub_decrypt_text",
        &[("", BYTES), ("", BYTES), ("", TEXT), ("", TEXT)],
        TEXT,
        |v| pub_decrypt(v, true),
    ),
    function("pgp_pub_decrypt_bytea", "pgp_pub_decrypt_bytea", "pgp_pub_decrypt_bytea", &[("", BYTES), ("", BYTES)], BYTES, |v| pub_decrypt(v, false)),
    function(
        "pgp_pub_decrypt_bytea_password",
        "pgp_pub_decrypt_bytea",
        "pgp_pub_decrypt_bytea",
        &[("", BYTES), ("", BYTES), ("", TEXT)],
        BYTES,
        |v| pub_decrypt(v, false),
    ),
    function(
        "pgp_pub_decrypt_bytea_options",
        "pgp_pub_decrypt_bytea",
        "pgp_pub_decrypt_bytea",
        &[("", BYTES), ("", BYTES), ("", TEXT), ("", TEXT)],
        BYTES,
        |v| pub_decrypt(v, false),
    ),
    function("pgp_key_id", "pgp_key_id", "pgp_key_id_w", &[("", BYTES)], TEXT, |v| key::key_id(bytes(v, 0)).map(Value::Text)),
    function("armor", "armor", "pg_armor", &[("", BYTES)], TEXT, |v| armor::encode(bytes(v, 0), &[]).map(Value::Text)),
    function("armor_headers", "armor", "pg_armor", &[("", BYTES), ("", LIST), ("", LIST)], TEXT, |v| {
        armor::encode(bytes(v, 0), &armor::header_list(&v[1], &v[2])?).map(Value::Text)
    }),
    function("dearmor", "dearmor", "pg_dearmor", &[("", TEXT)], BYTES, |v| armor::decode(text(v, 0)).map(Value::Bytea)),
    Def {
        id: "pgp_armor_headers",
        name: "pgp_armor_headers",
        args: &[("", TEXT)],
        result: Output::Columns(&[("key", TEXT), ("value", TEXT)]),
        volatility: Volatility::Immutable,
        symbol: "pgp_armor_headers",
        strict: true,
        eval: Eval::Rows(armor_headers),
    },
    // PostgreSQL pyta o to bibliotekę OpenSSL, a tej tu nie ma
    volatile(function("fips_mode", "fips_mode", "pg_check_fipsmode", &[], DataType::Boolean, |_| Ok(Value::Boolean(false)))),
];

/// Powody błędów z treścią taką jak w PostgreSQL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    NoHash,
    NoCipher,
    BadOption,
    BadFormat,
    CipherInit,
    Encrypt,
    Decrypt,
    SaltAlgorithm,
    SaltRounds,
    Argument,
    CorruptData,
    CorruptArmor,
    Compression,
    Cipher,
    Digest,
    NotText,
    Packet,
    Math,
    SessionKey,
    KeyAlgorithm,
    WrongKey,
    ManyKeys,
    ManySubkeys,
    ExpectPublic,
    ExpectSecret,
    KeyVersion,
    CorruptKey,
    NoKey,
    NeedPassword,
    S2kMode,
    Bug,
}

impl Failure {
    fn text(self) -> &'static str {
        match self {
            Failure::NoHash => "No such hash algorithm",
            Failure::NoCipher => "No such cipher algorithm",
            Failure::BadOption => "Unknown option",
            Failure::BadFormat => "Badly formatted type",
            Failure::CipherInit => "Cipher cannot be initialized",
            Failure::Encrypt => "Encryption failed",
            Failure::Decrypt => "Decryption failed",
            Failure::SaltAlgorithm => "Unknown salt algorithm",
            Failure::SaltRounds => "Incorrect number of rounds",
            Failure::Argument => "Illegal argument to function",
            Failure::CorruptData => "Wrong key or corrupt data",
            Failure::CorruptArmor => "Corrupt ascii-armor",
            Failure::Compression => "Unsupported compression algorithm",
            Failure::Cipher => "Unsupported cipher algorithm",
            Failure::Digest => "Unsupported digest algorithm",
            Failure::NotText => "Not text data",
            Failure::Packet => "Unexpected packet in key data",
            Failure::Math => "Math operation failed",
            Failure::SessionKey => "Session key too big",
            Failure::KeyAlgorithm => "Unknown public-key encryption algorithm",
            Failure::WrongKey => "Wrong key",
            Failure::ManyKeys => "Several keys given - pgcrypto does not handle keyring",
            Failure::ManySubkeys => "Several subkeys not supported",
            Failure::ExpectPublic => "Refusing to encrypt with secret key",
            Failure::ExpectSecret => "Cannot decrypt with public key",
            Failure::KeyVersion => "Only V4 key packets are supported",
            Failure::CorruptKey => "Corrupt key packet",
            Failure::NoKey => "No encryption key found",
            Failure::NeedPassword => "Need password for secret key",
            Failure::S2kMode => "Bad S2K mode",
            Failure::Bug => "pgcrypto bug",
        }
    }
}

/// Dzięki temu w kodzie OpenPGP wystarcza `?`.
impl From<Failure> for Error {
    fn from(f: Failure) -> Error {
        sql_err("39000", f.text())
    }
}

fn bad_name(name: &str, why: Failure) -> Error {
    sql_err("22023", format!("Cannot use \"{name}\": {}", why.text()))
}

/// Nazwa algorytmu małymi literami, najwyżej 63 bajty, jak identyfikator.
fn plain_name(name: &str) -> String {
    let mut n = name.to_ascii_lowercase();
    n.truncate(n.floor_char_boundary(63));
    n
}

fn shown(what: &str, r: std::result::Result<Vec<u8>, Failure>) -> Result<Value> {
    r.map(Value::Bytea).map_err(|f| sql_err("39000", format!("{what} error: {}", f.text())))
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0; N];
    fill(&mut b)?;
    Ok(b)
}

fn fill(b: &mut [u8]) -> Result<()> {
    getrandom::fill(b).map_err(|e| Error::Io(std::io::Error::other(e.to_string())))
}

/// Argument `bytea` albo bajty tekstu.
fn bytes(v: &[Value], i: usize) -> &[u8] {
    if let Value::Bytea(b) = &v[i] { b } else { text(v, i).as_bytes() }
}

fn digest(v: &[Value]) -> Result<Value> {
    hash::digest(hash::named(text(v, 1))?, bytes(v, 0)).map(Value::Bytea)
}

fn hmac(v: &[Value]) -> Result<Value> {
    hash::hmac(hash::named(text(v, 2))?, bytes(v, 1), bytes(v, 0)).map(Value::Bytea)
}

fn random_bytes(v: &[Value]) -> Result<Value> {
    let n = usize::try_from(int(v, 0)).ok().filter(|n| (1..=1024).contains(n)).ok_or_else(|| sql_err("39000", "Length not in range"))?;
    let mut b = vec![0; n];
    fill(&mut b)?;
    Ok(Value::Bytea(b))
}

fn armor_headers(_: &mut Call, v: &[Value]) -> Result<Rows> {
    Ok(armor::headers(text(v, 0))?.into_iter().map(|(k, x)| vec![Value::Text(k), Value::Text(x)]).collect())
}

/// Opcje podane jako argument `i`, jeśli jest.
fn options(v: &[Value], i: usize) -> Result<pgp::Options> {
    pgp::Options::parse(if i < v.len() { text(v, i) } else { "" })
}

fn password(v: &[Value], i: usize) -> Result<pgp::Key<'_>> {
    match bytes(v, i) {
        [] => Err(Failure::Argument.into()),
        p => Ok(pgp::Key::Password(p)),
    }
}

fn decrypted(data: Vec<u8>, is_text: bool) -> Result<Value> {
    if !is_text {
        return Ok(Value::Bytea(data));
    }
    utf8(&data)?;
    Ok(Value::Text(String::from_utf8(data).unwrap_or_default()))
}

fn sym_encrypt(v: &[Value], is_text: bool) -> Result<Value> {
    options(v, 2)?.encrypt(bytes(v, 0), is_text, &password(v, 1)?).map(Value::Bytea)
}

fn sym_decrypt(v: &[Value], is_text: bool) -> Result<Value> {
    decrypted(options(v, 2)?.decrypt(bytes(v, 0), is_text, &password(v, 1)?)?, is_text)
}

fn pub_encrypt(v: &[Value], is_text: bool) -> Result<Value> {
    let options = options(v, 2)?;
    options.encrypt(bytes(v, 0), is_text, &pgp::Key::Pair(key::read(bytes(v, 1), None, false)?)).map(Value::Bytea)
}

fn pub_decrypt(v: &[Value], is_text: bool) -> Result<Value> {
    let options = options(v, 3)?;
    let password = (v.len() > 2).then(|| bytes(v, 2));
    decrypted(options.decrypt(bytes(v, 0), is_text, &pgp::Key::Pair(key::read(bytes(v, 1), password, true)?))?, is_text)
}
