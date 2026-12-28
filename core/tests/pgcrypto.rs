//! Rozszerzenie `pgcrypto` (0.15.0, 27d3): skróty, szyfry, `crypt()` i wiadomości OpenPGP.
//!
//! Wzorcem są opublikowane wektory testowe (RFC, FIPS), program `openssl` i próbki z GnuPG (`tests/data/pgcrypto.txt`).
//! `JADEITE_CRYPTO_ROUNDS`/`JADEITE_CRYPTO_SEED` = więcej rund psucia wiadomości i kluczy.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use jadeite::{Db, Error, Interrupt, Session, Value, collect_notices};

const MESSAGE: &str = "Zażółć\ngęślą";

fn session(db: &Db) -> Session<'_> {
    let s = db.session();
    s.execute("CREATE EXTENSION pgcrypto", &[]).unwrap();
    s
}

fn query(s: &mut Session, sql: &str, params: &[Value]) -> Result<Vec<Value>, Error> {
    let mut rows = s.query(sql, params)?;
    Ok(rows.next().unwrap()?.values().to_vec())
}

#[track_caller]
fn one(s: &mut Session, sql: &str) -> String {
    let row = query(s, sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    row.iter().map(|v| if v.is_null() { "NULL".into() } else { v.to_string() }).collect::<Vec<_>>().join("|")
}

#[track_caller]
fn fails(s: &mut Session, sql: &str, code: &str, message: &str) {
    let e = query(s, sql, &[]).map(|r| format!("{r:?}")).expect_err(sql);
    assert!(e.sqlstate() == code && e.to_string().contains(message), "{sql}: {} {e}", e.sqlstate());
}

/// Próbki z GnuPG.
fn samples() -> HashMap<&'static str, Vec<u8>> {
    let lines = include_str!("data/pgcrypto.txt").lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once(' '));
    lines.map(|(n, h)| (n, (0..h.len() / 2).map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap()).collect())).collect()
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn random(mut x: u64) -> impl FnMut(usize) -> usize {
    move |n| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % n as u64) as usize
    }
}

#[test]
fn digests() {
    let db = Db::memory().unwrap();
    let s = &mut session(&db);
    for (name, hex) in [
        ("md5", "900150983cd24fb0d6963f7d28e17f72"),
        ("sha1", "a9993e364706816aba3e25717850c26c9cd0d89d"),
        ("SHA224", "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7"),
        ("sha256", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
        ("sha3-256", "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"),
        ("sha512-256", "53048e2681941ef99b2e29b76b4c7dabe4c2d0c634fc6d46e0e2f13107e7af23"),
        ("rmd160", "8eb208f7e05d987a9b044a8e98c6b087f15a0bfc"),
        ("blake2s256", "508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982"),
    ] {
        assert_eq!(one(s, &format!("SELECT digest('abc', '{name}'), digest('abc'::bytea, '{name}') = digest('abc', '{name}')")), format!("\\x{hex}|true"));
    }
    assert_eq!(one(s, "SELECT digest('ż', 'sha256') = sha256('ż'::bytea), digest(repeat('x', 1000003), 'sha512') = sha512(repeat('x', 1000003)::bytea)"), "true|true");
    // RFC 4231, przypadki 2 i 6 (klucz dłuższy niż blok)
    assert_eq!(
        one(s, "SELECT hmac('what do ya want for nothing?', 'Jefe', 'sha256')"),
        "\\x5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    assert_eq!(
        one(s, "SELECT hmac('Test Using Larger Than Block-Size Key - Hash Key First'::bytea, decode(repeat('aa', 131), 'hex'), 'sha256')"),
        "\\x60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
    assert_eq!(one(s, "SELECT digest(NULL, 'md5'), hmac('a', NULL, 'md5')"), "NULL|NULL");
    fails(s, "SELECT digest('a', 'nope')", "22023", "Cannot use \"nope\": No such hash algorithm");
    fails(s, "SELECT hmac('a', 'k', 'NOPE')", "22023", "Cannot use \"nope\"");
    assert_eq!(one(s, "SELECT length(gen_random_bytes(16)), gen_random_bytes(16) <> gen_random_bytes(16), fips_mode()"), "16|true|false");
    fails(s, "SELECT gen_random_bytes(0)", "39000", "Length not in range");
    fails(s, "SELECT gen_random_bytes(1025)", "39000", "Length not in range");
}

#[test]
fn ciphers() {
    let db = Db::memory().unwrap();
    let s = &mut session(&db);
    // FIPS 197 i wektory Schneiera oraz RFC 2144
    for (cipher, key, data, result) in [
        ("aes", "000102030405060708090a0b0c0d0e0f", "00112233445566778899aabbccddeeff", "69c4e0d86a7b0430d8cdb78070b4c55a"),
        ("aes", "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f", "00112233445566778899aabbccddeeff", "8ea2b7ca516745bfeafc49904b496089"),
        ("des", "0123456789abcdef", "0123456789abcde7", "c95744256a5ed31d"),
        ("bf", "0123456789abcdef", "1111111111111111", "61f9c3802281b096"),
        ("cast5", "0123456712345678234567893456789a", "0123456789abcdef", "238b4fe5847e44b2"),
    ] {
        let sql = format!("SELECT encrypt('\\x{data}', '\\x{key}', '{cipher}-ecb/pad:none'), decrypt('\\x{result}', '\\x{key}', '{cipher}-ecb/pad:none')");
        assert_eq!(one(s, &sql), format!("\\x{result}|\\x{data}"));
    }
    // każdy szyfr i tryb, każda długość wokół granicy bloku, klucz za krótki i za długi
    for cipher in ["aes", "aes-cbc", "aes-ecb", "aes-cfb", "bf", "bf-ecb", "bf-cfb", "des", "des-ecb", "3des", "3des-ecb", "cast5", "cast5-ecb", "aes-cbc/pad:pkcs"] {
        let sql = format!(
            "SELECT bool_and(decrypt(encrypt(d, k, c), k, c) = d AND decrypt_iv(encrypt_iv(d, k, iv, c), k, iv, c) = d AND (n = 0 OR encrypt_iv(d, k, iv, c) <> encrypt(d, k, c) OR c LIKE '%ecb'))
             FROM generate_series(0, 50) n, LATERAL (SELECT substr(decode(repeat('0a1b2c3d4e', 10), 'hex'), 1, n) d, '{cipher}' c, decode(repeat('7b', 5), 'hex') k, 'inicjujący wektor'::bytea iv) x"
        );
        assert_eq!(one(s, &sql), "true", "{cipher}");
    }
    fails(s, "SELECT encrypt('abc', 'key', 'aes/pad:none')", "39000", "encrypt error: Encryption failed");
    fails(s, "SELECT decrypt('abc', 'key', 'aes')", "39000", "decrypt error: Decryption failed");
    fails(s, "SELECT decrypt(encrypt('abc', 'key', 'aes'), 'other', 'aes')", "39000", "Decryption failed");
    fails(s, "SELECT encrypt('abc', 'key', 'rc4')", "22023", "Cannot use \"rc4\": No such cipher algorithm");
    fails(s, "SELECT encrypt('abc', 'key', 'aes/pad')", "22023", "Badly formatted type");
    fails(s, "SELECT encrypt('abc', 'key', 'aes/wat:none')", "22023", "Unknown option");
}

#[test]
fn passwords() {
    let db = Db::memory().unwrap();
    let s = &mut session(&db);
    for (password, stored) in [
        ("rasmuslerdorf", "rl.3StKT.4T8M"),
        ("rasmuslerdorf", "_J9..rasmBYk8r9AiWNc"),
        ("U*U", "$2a$05$CCCCCCCCCCCCCCCCCCCCC.E5YPO9kmyuRGyh0XouQYb4YMJKvyOeW"),
        // openssl passwd
        ("zażółć", "$1$abcdefgh$kVrJYwisxOPZUS4i6DnGR."),
        ("zażółć", "$5$abcdefgh$D4YwZrvvTQuBPqt7w7OLoij/nwDzVBRX5ltyjusc/U2"),
        ("zażółć", "$6$abcdefgh$EhOrogJ7DN48SNp.yhS69guFmDVGGr07aSg3GWu3NTiSaqffqJX1b4Dulxdm34eRr8lqZiDPck79CesUT6BJn1"),
    ] {
        let r = query(s, "SELECT crypt($1, $2) = $2, crypt('x' || $1, $2) = $2", &[password.into(), stored.into()]);
        assert_eq!(r.unwrap(), [Value::Boolean(true), Value::Boolean(false)], "{stored}");
    }
    // 5000 powtórzeń to wartość domyślna; inna liczba daje inny skrót
    assert_eq!(
        one(s, "SELECT replace(a, 'rounds=5000$', '') = b, replace(c, 'rounds=5001$', '') = b FROM (SELECT crypt('x', '$5$rounds=5000$sol') a, crypt('x', '$5$sol') b, crypt('x', '$5$rounds=5001$sol') c) x"),
        "true|false"
    );
    for (kind, start, length) in [("des", "", 13), ("xdes", "_J9..", 20), ("md5", "$1$", 34), ("bf", "$2a$06$", 60), ("sha256crypt", "$5$rounds=5000$", 75), ("sha512crypt", "$6$rounds=5000$", 118)] {
        let sql = format!("SELECT starts_with(h, '{start}'), length(h), crypt('hasło', h) = h, crypt('hasło2', h) = h FROM (SELECT crypt('hasło', gen_salt('{kind}')) h OFFSET 0) x");
        // pierwsze 8 znaków to całe hasło w `des`, a `ł` ma dwa bajty: `hasło2` ma ich 7
        assert_eq!(one(s, &sql), format!("true|{length}|true|false"), "{kind}");
    }
    assert_eq!(one(s, "SELECT substr(gen_salt('bf', 10), 1, 7), gen_salt('bf') <> gen_salt('bf'), length(gen_salt('xdes', 101))"), "$2a$10$|true|9");
    fails(s, "SELECT gen_salt('foo')", "22023", "gen_salt: Unknown salt algorithm");
    fails(s, "SELECT gen_salt('bf', 3)", "22023", "gen_salt: Incorrect number of rounds");
    fails(s, "SELECT gen_salt('xdes', 100)", "22023", "gen_salt: Incorrect number of rounds");
    fails(s, "SELECT gen_salt('md5', 5)", "22023", "gen_salt: Incorrect number of rounds");
    assert_eq!(one(s, "SELECT length(gen_salt('des', 25)), length(gen_salt('md5', 1000))"), "2|11");
    fails(s, "SELECT crypt('x', '$2a$05$short')", "22023", "invalid salt");
    fails(s, "SELECT crypt('x', '')", "22023", "invalid salt");
}

#[test]
fn long_hashing_can_be_stopped() {
    let db = Db::memory().unwrap();
    let s = &mut session(&db);
    for sql in [
        "SELECT crypt('x', gen_salt('bf', 31))",
        "SELECT crypt('x', gen_salt('sha512crypt', 999999999))",
        "SELECT crypt('x', gen_salt('xdes', 16777215)) FROM generate_series(1, 1000)",
        "SELECT pgp_sym_encrypt('x', 'y', 's2k-count=65011712') FROM generate_series(1, 1000)",
    ] {
        let started = std::time::Instant::now();
        let e = Arc::new(Interrupt::default()).run(Some(Duration::from_millis(100)), || s.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>())).unwrap_err();
        assert_eq!(e.sqlstate(), "57014", "{sql}");
        assert!(started.elapsed() < Duration::from_secs(20), "{sql}: {:?}", started.elapsed());
    }
}

#[test]
fn messages_from_gnupg() {
    let db = Db::memory().unwrap();
    let s = &mut session(&db);
    let samples = samples();
    let get = |n: &str| Value::Bytea(samples[n].clone());
    let mut read = 0;
    for name in samples.keys().filter(|n| n.starts_with("sym-") && !matches!(**n, "sym-big" | "sym-bzip2")) {
        // GnuPG oznacza wiadomość jako binarną, chyba że dostanie `-t`; wtedy końce linii to CR LF
        let function = if matches!(*name, "sym-simple" | "sym-salted" | "sym-zlib") { "pgp_sym_decrypt" } else { "convert_from(pgp_sym_decrypt_bytea" };
        let end = if function.contains("bytea") { "), 'UTF8')" } else { ", 'convert-crlf=1')" };
        let r = query(s, &format!("SELECT {function}($1, 'klucz'{end}"), &[get(name)]).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(r, [Value::from(MESSAGE)], "{name}");
        let e = query(s, "SELECT pgp_sym_decrypt_bytea($1, 'inny')", &[get(name)]).unwrap_err();
        assert_eq!((e.sqlstate(), e.to_string().contains("Wrong key or corrupt data")), ("39000", true), "{name}: {e}");
        read += 1;
    }
    assert_eq!(read, 9);
    let r = query(s, "SELECT sha256(pgp_sym_decrypt($1, 'klucz', 'convert-crlf=1')::bytea)", &[get("sym-big")]).unwrap();
    assert_eq!(r, [get("big.sha256")]);
    let e = query(s, "SELECT pgp_sym_decrypt($1, 'klucz')", &[get("sym-bzip2")]).unwrap_err();
    assert!(e.to_string().contains("Unsupported compression algorithm"), "{e}");
    let e = query(s, "SELECT pgp_sym_decrypt($1, 'klucz')", &[get("sym-aes")]).unwrap_err();
    assert!(e.to_string().contains("Not text data"), "{e}");

    for (message, key, password) in [("pub-rsa", "rsa.sec", ""), ("pub-hidden", "rsa.sec", ""), ("pub-elgamal", "elgamal.sec", ""), ("pub-locked", "locked.sec", "own password")] {
        let r = query(s, "SELECT pgp_pub_decrypt($1, $2, $3, 'convert-crlf=1')", &[get(message), get(key), password.into()]);
        assert_eq!(r.unwrap_or_else(|e| panic!("{message}: {e}")), [Value::from(MESSAGE)], "{message}");
    }
    let mut failure = |sql: &str, params: &[Value], message: &str| {
        let e = query(s, sql, params).map(|r| format!("{r:?}")).unwrap_err();
        assert!(e.sqlstate() == "39000" && e.to_string().contains(message), "{sql}: {e}");
    };
    failure("SELECT pgp_pub_decrypt($1, $2)", &[get("pub-rsa"), get("elgamal.sec")], "Wrong key");
    failure("SELECT pgp_pub_decrypt($1, $2)", &[get("pub-rsa"), get("rsa.pub")], "Cannot decrypt with public key");
    failure("SELECT pgp_pub_decrypt($1, $2)", &[get("pub-locked"), get("locked.sec")], "Need password for secret key");
    failure("SELECT pgp_pub_decrypt($1, $2, 'zle')", &[get("pub-locked"), get("locked.sec")], "Wrong key or corrupt data");
    failure("SELECT pgp_pub_encrypt('x', $1)", &[get("rsa.sec")], "Refusing to encrypt with secret key");
    failure("SELECT pgp_pub_encrypt('x', 'to nie jest klucz')", &[], "");
    // numer klucza do szyfrowania, taki jak pokazuje GnuPG
    let ids = |s: &mut Session, n: &str| query(s, "SELECT pgp_key_id($1)", &[get(n)]).unwrap()[0].to_string();
    assert_eq!(["rsa.pub", "rsa.sec", "locked.pub", "elgamal.sec"].map(|n| ids(s, n)), ["7751B2149F8DAF03", "7751B2149F8DAF03", "FBE65401A6ACEF35", "405B8ADCE85550EA"]);
    assert_eq!(ids(s, "pub-hidden"), "ANYKEY");
    assert_eq!(ids(s, "sym-aes"), "SYMKEY");
}

#[test]
fn own_messages() {
    let db = Db::memory().unwrap();
    let s = &mut session(&db);
    let samples = samples();
    let get = |n: &str| Value::Bytea(samples[n].clone());
    for options in [
        "", "cipher-algo=aes256", "cipher-algo=aes192, compress-algo=1", "cipher-algo=bf,compress-algo=2,compress-level=9", "cipher-algo=3des,s2k-mode=0", "cipher-algo=cast5,s2k-mode=1",
        "sess-key=1", "sess-key=1,s2k-cipher-algo=aes256", "disable-mdc=1", "unicode-mode=1", "convert-crlf=1", "s2k-digest-algo=sha256,s2k-count=1024", "compress-algo=2,compress-level=0",
    ] {
        for length in [0, 1, 16_383, 16_384, 50_000] {
            let sql = "SELECT pgp_sym_decrypt(pgp_sym_encrypt(t, 'hasło', $2), 'hasło', 'convert-crlf=1') = t,
                pgp_sym_decrypt_bytea(pgp_sym_encrypt_bytea(t::bytea, 'hasło', $2), 'hasło') = t::bytea FROM (SELECT left(repeat($1, $3), $3) AS t OFFSET 0) x";
            let r = query(s, sql, &[MESSAGE.into(), options.into(), Value::Integer(length)]).unwrap_or_else(|e| panic!("{options}: {e}"));
            assert_eq!(r, [Value::Boolean(true), Value::Boolean(true)], "{options} {length}");
        }
    }
    for (public, secret, password) in [("rsa.pub", "rsa.sec", ""), ("elgamal.pub", "elgamal.sec", ""), ("locked.pub", "locked.sec", "own password")] {
        let sql = "SELECT pgp_pub_decrypt(pgp_pub_encrypt($1, $2, 'cipher-algo=aes256'), $3, $4), pgp_pub_decrypt_bytea(pgp_pub_encrypt_bytea($1::bytea, $2), $3, $4) = $1::bytea";
        let r = query(s, sql, &[MESSAGE.into(), get(public), get(secret), password.into()]).unwrap();
        assert_eq!(r, [Value::from(MESSAGE), Value::Boolean(true)], "{public}");
    }
    assert_eq!(one(s, "SELECT pgp_sym_encrypt('a', 'b') <> pgp_sym_encrypt('a', 'b'), pgp_sym_decrypt(NULL, 'b')"), "true|NULL");
    fails(s, "SELECT pgp_sym_encrypt('a', '')", "39000", "Illegal argument to function");
    fails(s, "SELECT pgp_sym_encrypt('a', 'b', 'cipher-algo=twofish')", "39000", "Unsupported cipher algorithm");
    fails(s, "SELECT pgp_sym_encrypt('a', 'b', 'nope=1')", "39000", "Illegal argument to function");
    fails(s, "SELECT pgp_sym_decrypt('a', 'b')", "39000", "Wrong key or corrupt data");
    let (_, notices) = collect_notices(|| one(s, "SELECT pgp_sym_decrypt(pgp_sym_encrypt('a', 'b'), 'b', 'expect-cipher-algo=aes256')"));
    assert_eq!(notices.iter().map(|n| n.message.as_str()).collect::<Vec<_>>(), ["pgp_decrypt: unexpected cipher_algo: expected 9 got 7"]);
}

#[test]
fn armor() {
    let db = Db::memory().unwrap();
    let s = &mut session(&db);
    assert_eq!(one(s, "SELECT armor('test')"), "-----BEGIN PGP MESSAGE-----\n\ndGVzdA==\n=+G7Q\n-----END PGP MESSAGE-----\n");
    assert_eq!(one(s, "SELECT bool_and(dearmor(armor(d)) = d) FROM generate_series(0, 200) n, LATERAL (SELECT substr(decode(repeat('0a1b2c', 70), 'hex'), 1, n) d) x"), "true");
    assert_eq!(one(s, "SELECT string_agg(key || '=' || value, ';') FROM pgp_armor_headers(armor('x', ARRAY['Version', 'Comment'], ARRAY['1', 'a: b']))"), "Version=1;Comment=a: b");
    assert_eq!(one(s, "SELECT (pgp_armor_headers(armor('x', '{k}', '{v}'))).value"), "v");
    assert_eq!(one(s, "SELECT count(*) FROM pgp_armor_headers(armor('x'))"), "0");
    fails(s, "SELECT dearmor('nic')", "39000", "Corrupt ascii-armor");
    fails(s, "SELECT dearmor(replace(armor('test'), 'dGVz', 'dGVa'))", "39000", "Corrupt ascii-armor");
    fails(s, "SELECT armor('x', '{a,b}', '{c}')", "2202E", "mismatched array dimensions");
    assert_eq!(
        one(s, "SELECT string_agg(parameter_name || ' ' || parameter_mode, ',' ORDER BY ordinal_position) FROM information_schema.parameters WHERE specific_name LIKE 'pgp_armor_headers%'"),
        "key OUT,value OUT"
    );
}

/// Zepsute dane dają zawsze zwykły błąd, a bez sumy kontrolnej najwyżej złą treść. Nigdy panikę ani długie liczenie.
#[test]
fn corrupted_input() {
    let db = Db::memory().unwrap();
    let s = &mut session(&db);
    let samples = samples();
    let mut names: Vec<_> = samples.keys().copied().filter(|n| *n != "big.sha256").collect();
    names.sort_unstable();
    let mut r = random(setting("JADEITE_CRYPTO_SEED", 0x9E37_79B9));
    let plain = query(s, "SELECT pgp_sym_encrypt('treść', 'klucz', 's2k-count=1024,disable-mdc=1'), pgp_sym_encrypt('treść', 'klucz', 's2k-count=1024')", &[]).unwrap();
    for _ in 0..setting("JADEITE_CRYPTO_ROUNDS", if cfg!(debug_assertions) { 300 } else { 5_000 }) {
        let name = names[r(names.len())];
        let is_key = name.contains('.');
        let mut data = samples[name].clone();
        if !is_key && r(3) > 0 {
            let Value::Bytea(b) = &plain[r(2)] else { unreachable!() };
            data.clone_from(b);
        }
        // najczęściej psuty jest początek, bo tam są nagłówki i długości
        for _ in 0..1 + r(3) {
            let near = if r(2) == 0 { data.len().min(40) } else { data.len() };
            if near == 0 {
                break;
            }
            let at = r(near);
            match r(5) {
                0 => data.truncate(at),
                1 => {
                    data.remove(at);
                }
                2 => data.insert(at, r(256) as u8),
                3 => data[at] ^= 1 << r(8),
                _ => data[at] = [0, 0xFF, 0x7F, 0x80, 0xC0, 0xE0, 0xFE][r(7)],
            }
        }
        // liczba powtórzeń przy liczeniu klucza z hasła bywa zepsuta na 65 mln, więc limit czasu jest zwykłą odpowiedzią
        let data = Value::Bytea(data);
        let (sql, params) = match (is_key, r(3)) {
            (true, 0) => ("SELECT pgp_pub_encrypt('x', $1)", vec![data]),
            (true, 1) => ("SELECT pgp_key_id($1)", vec![data]),
            (true, _) => {
                let message = ["pub-rsa", "pub-elgamal", "pub-locked"][r(3)];
                ("SELECT pgp_pub_decrypt_bytea($2, $1, 'own password')", vec![data, Value::Bytea(samples[message].clone())])
            }
            (false, 0) => ("SELECT pgp_key_id($1)", vec![data]),
            (false, 1) => ("SELECT pgp_sym_decrypt_bytea($1, 'klucz')", vec![data]),
            (false, _) => ("SELECT pgp_pub_decrypt_bytea($1, $2)", vec![data, Value::Bytea(samples["rsa.sec"].clone())]),
        };
        if let Err(e) = Arc::new(Interrupt::default()).run(Some(Duration::from_secs(2)), || query(s, sql, &params)) {
            assert!(matches!(e.sqlstate(), "39000" | "57014" | "0A000"), "{name} {sql}: {} {e} {params:?}", e.sqlstate());
        }
    }
    // tekst z pancerzem
    let whole = one(s, "SELECT armor(decode(repeat('0a1b2c', 40), 'hex'), '{k,Version}', '{v,1}')");
    for _ in 0..2_000 {
        let mut b = whole.clone().into_bytes();
        for _ in 0..1 + r(3) {
            let at = r(b.len());
            match r(3) {
                0 => b.truncate(at.max(1)),
                1 => {
                    b.remove(at.min(b.len() - 1));
                }
                _ => b[at] = b"-=\n: \rA"[r(7)],
            }
            if b.is_empty() {
                b.push(b'-');
            }
        }
        let text = Value::from(String::from_utf8(b).unwrap().as_str());
        for sql in ["SELECT dearmor($1)", "SELECT count(*) FROM pgp_armor_headers($1)"] {
            if let Err(e) = query(s, sql, std::slice::from_ref(&text)) {
                assert_eq!(e.sqlstate(), "39000", "{e} {text}");
            }
        }
    }
}

/// `gen_random_uuid()` jest wbudowane, a `pgcrypto` ma funkcję o tej samej nazwie. Zapisane wyrażenia dalej wołają wbudowaną.
#[test]
fn stored_expressions() {
    let db = Db::memory().unwrap();
    let mut s = db.session();
    s.execute("CREATE TABLE before (id uuid DEFAULT gen_random_uuid(), n int)", &[]).unwrap();
    s.execute("CREATE EXTENSION pgcrypto", &[]).unwrap();
    for sql in [
        "CREATE TABLE after (id uuid DEFAULT gen_random_uuid(), n int)",
        "INSERT INTO before (n) VALUES (1)",
        "INSERT INTO after (n) VALUES (1)",
    ] {
        s.execute(sql, &[]).unwrap();
    }
    assert_eq!(one(&mut s, "SELECT length(public.gen_random_uuid()::text), pgp_sym_decrypt(pgp_sym_encrypt('a', 'b'), 'b')"), "36|a");
    // opis funkcji musi zgadzać się z rozszerzeniem, inaczej pliku nie dałoby się otworzyć
    for sql in ["ALTER FUNCTION public.gen_random_uuid() STRICT", "ALTER FUNCTION digest(text, text) CALLED ON NULL INPUT"] {
        assert_eq!(s.execute(sql, &[]).unwrap_err().sqlstate(), "0A000", "{sql}");
    }
    s.execute("ALTER FUNCTION public.gen_random_uuid() CALLED ON NULL INPUT", &[]).unwrap();
    db.check_integrity().unwrap();
    s.execute("DROP EXTENSION pgcrypto", &[]).unwrap();
    s.execute("INSERT INTO after (n) VALUES (2)", &[]).unwrap();
    // reszta funkcji tworzy zależności jak każda inna
    s.execute("CREATE EXTENSION pgcrypto", &[]).unwrap();
    s.execute("CREATE TABLE account (name text, password text CHECK (password LIKE '$2a$%'), h bytea GENERATED ALWAYS AS (digest(name, 'sha256')) STORED)", &[]).unwrap();
    s.execute("CREATE INDEX account_name ON account (digest(lower(name), 'sha1'))", &[]).unwrap();
    s.execute("INSERT INTO account VALUES ('Anna', crypt('tajne', gen_salt('bf', 4)))", &[]).unwrap();
    assert_eq!(one(&mut s, "SELECT count(*) FROM account WHERE digest(lower(name), 'sha1') = digest('anna', 'sha1') AND password = crypt('tajne', password)"), "1");
    assert_eq!(s.execute("DROP EXTENSION pgcrypto", &[]).unwrap_err().sqlstate(), "2BP01");
    s.execute("DROP EXTENSION pgcrypto CASCADE", &[]).unwrap();
    assert_eq!(one(&mut s, "SELECT count(*) FROM account"), "1");
    db.check_integrity().unwrap();
}

/// Klucze OpenPGP z zerowym albo jednobitowym modułem MPI nie mogą wywołać paniki.
#[test]
fn degenerate_mpi_modulus_errors_cleanly() {
    let db = Db::memory().unwrap();
    let mut s = db.session();
    s.execute("CREATE EXTENSION pgcrypto", &[]).unwrap();
    let packet = |tag: u8, body: &[u8]| {
        let mut out = vec![0xC0 | tag, body.len() as u8];
        out.extend_from_slice(body);
        out
    };
    for mpi in [&[0x00, 0x00][..], &[0x00, 0x01, 0x01][..]] {
        let mut pub_body = vec![4, 0, 0, 0, 0, 1]; // v4, time=0, RSA
        pub_body.extend_from_slice(mpi); // n = 0 albo 1
        pub_body.extend_from_slice(&[0x00, 0x02, 0x03]); // e = 3
        let mut key = packet(6, &[4, 0, 0, 0, 0, 1, 0, 1, 1, 0, 2, 3]);
        key.extend_from_slice(&packet(14, &pub_body));
        let err = query(&mut s, "SELECT pgp_pub_encrypt('hello', $1)", &[Value::Bytea(key)]).unwrap_err();
        assert_eq!(err.sqlstate(), "39000", "{err}");
        let mut sec_body = pub_body.clone();
        sec_body.push(0); // plaintext
        sec_body.extend_from_slice(&[0x00, 0x01, 0x01, 0x00, 0x01, 0x01, 0x00, 0x01, 0x01, 0x00, 0x01, 0x01]);
        let sum = [0x00u8, 0x01, 0x01].repeat(4).iter().fold(0u16, |n, b| n.wrapping_add(u16::from(*b))).to_be_bytes();
        sec_body.extend_from_slice(&sum);
        let mut sec_key = packet(5, &[4, 0, 0, 0, 0, 1, 0, 1, 1, 0, 2, 3, 0, 0, 1, 1, 0, 1, 1, 0, 1, 1, 0, 1, 1, 0, 8]);
        sec_key.extend_from_slice(&packet(7, &sec_body));
        let mut msg = vec![3, 0, 0, 0, 0, 0, 0, 0, 0, 1]; // v3, anykey, RSA
        msg.extend_from_slice(&[0x00, 0x02, 0x03]);
        let msg = packet(1, &msg);
        let err = query(&mut s, "SELECT pgp_pub_decrypt_bytea($1, $2)", &[Value::Bytea(msg), Value::Bytea(sec_key)]).unwrap_err();
        assert_eq!(err.sqlstate(), "39000", "{err}");
    }
}
