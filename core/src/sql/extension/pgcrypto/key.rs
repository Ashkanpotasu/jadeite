//! Klucze OpenPGP: czytanie, identyfikator i szyfrowanie klucza sesji (RSA i ElGamal).

use crypto_bigint::modular::{BoxedMontyForm, BoxedMontyParams};
use crypto_bigint::{BoxedUint, Odd};
use zeroize::Zeroizing;

use super::pgp::{Cfb, Reader, S2k, block_size, sha1, tag};
use super::{Failure, fill};
use crate::error::{Result, sql_err};

const RSA: u8 = 1;
const RSA_ENCRYPT: u8 = 2;
const RSA_SIGN: u8 = 3;
const ELGAMAL: u8 = 16;
const DSA: u8 = 17;

/// Dłuższy klucz zająłby procesor na minuty; GnuPG tworzy najwyżej 4096 bitów.
const MAX_BITS: u32 = 16_384;

/// Liczba w zapisie OpenPGP: długość w bitach i bajty od najstarszego.
struct Mpi {
    bits: u16,
    bytes: Zeroizing<Vec<u8>>,
}

impl Mpi {
    fn read(r: &mut Reader) -> Result<Mpi> {
        let bits = u16::from_be_bytes([r.byte()?, r.byte()?]);
        Ok(Mpi { bits, bytes: Zeroizing::new(r.take(usize::from(bits).div_ceil(8))?.to_vec()) })
    }

    fn list(r: &mut Reader, n: usize) -> Result<Vec<Mpi>> {
        (0..n).map(|_| Mpi::read(r)).collect()
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.bits.to_be_bytes());
        out.extend_from_slice(&self.bytes);
    }

    fn number(&self) -> BoxedUint {
        if self.bytes.is_empty() { BoxedUint::zero() } else { BoxedUint::from_be_slice_vartime(&self.bytes) }
    }

    fn of(n: &BoxedUint) -> Mpi {
        let bytes = n.to_be_bytes();
        let bytes = Zeroizing::new(bytes[bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len())..].to_vec());
        Mpi { bits: bytes.first().map_or(0, |b| bytes.len() * 8 - b.leading_zeros() as usize) as u16, bytes }
    }
}

fn joined(list: &[Mpi]) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::new());
    list.iter().for_each(|m| m.write(&mut out));
    out
}

// ---------------------------------------------------------------- arytmetyka

/// Działania modulo; czas potęgowania nie zależy od wykładnika.
struct Modulus(BoxedMontyParams);

impl Modulus {
    fn new(m: &Mpi) -> Result<Modulus> {
        let n = m.number();
        if n.bit_width_vartime() < 2 {
            return Err(Failure::Math.into());
        }
        if n.bit_width_vartime() > MAX_BITS {
            return Err(sql_err("0A000", format!("keys longer than {MAX_BITS} bits are not supported")));
        }
        // moduł RSA i liczba pierwsza ElGamala są nieparzyste
        let odd: Odd<BoxedUint> = n.into_odd().into_option().ok_or(Failure::Math)?;
        Ok(Modulus(BoxedMontyParams::new(odd)))
    }

    fn value(&self, n: &Mpi) -> BoxedMontyForm {
        let modulus = self.0.modulus().as_nz_ref();
        BoxedMontyForm::new(n.number().rem_vartime(modulus), &self.0)
    }

    fn power(&self, base: &Mpi, exponent: &Mpi) -> Result<BoxedMontyForm> {
        // dłuższego wykładnika żaden prawdziwy klucz nie ma
        if u32::from(exponent.bits) > MAX_BITS {
            return Err(Failure::Math.into());
        }
        Ok(self.value(base).pow(&exponent.number()))
    }
}

// ---------------------------------------------------------------- klucz

/// Klucz do szyfrowania; bez `secret` tylko publiczny.
pub struct Pair {
    algorithm: u8,
    id: [u8; 8],
    /// RSA: n, e; ElGamal: p, g, y.
    public: Vec<Mpi>,
    /// RSA: d, p, q, u; ElGamal: x.
    secret: Vec<Mpi>,
}

impl Pair {
    fn read_public(r: &mut Reader) -> Result<Pair> {
        if r.byte()? != 4 {
            return Err(Failure::KeyVersion.into());
        }
        let time = r.take(4)?;
        let algorithm = r.byte()?;
        let count = match algorithm {
            RSA | RSA_ENCRYPT | RSA_SIGN => 2,
            ELGAMAL => 3,
            DSA => 4,
            _ => return Err(Failure::KeyAlgorithm.into()),
        };
        let public = Mpi::list(r, count)?;
        let numbers = joined(&public);
        let length = (6 + numbers.len()) as u16;
        let hash = sha1(&[&[0x99], &length.to_be_bytes()[..], &[4], time, &[algorithm], &numbers].concat())?;
        let mut id = [0; 8];
        id.copy_from_slice(&hash[12..]);
        Ok(Pair { algorithm, id, public, secret: Vec::new() })
    }

    fn read_secret(r: &mut Reader, password: Option<&[u8]>) -> Result<Pair> {
        /// Jak klucz jest zapisany: jawnie albo zaszyfrowany, z sumą kontrolną lub z SHA-1.
        const PLAIN: u8 = 0;
        const WITH_SHA1: u8 = 254;
        const WITH_SUM: u8 = 255;
        let mut pair = Pair::read_public(r)?;
        let kind = r.byte()?;
        let data = match kind {
            PLAIN => Zeroizing::new(r.0.to_vec()),
            WITH_SHA1 | WITH_SUM => {
                let password = password.ok_or(Failure::NeedPassword)?;
                let cipher = r.byte()?;
                let key = S2k::read(r)?.key(password, cipher)?;
                let iv = r.take(block_size(cipher).ok_or(Failure::Cipher)?)?;
                let mut data = Zeroizing::new(r.0.to_vec());
                Cfb::new(cipher, &key, iv, false)?.decrypt(&mut data)?;
                data
            }
            _ => return Err(Failure::CorruptKey.into()),
        };
        let mut r = Reader(&data);
        pair.secret = Mpi::list(&mut r, if matches!(pair.algorithm, ELGAMAL | DSA) { 1 } else { 4 })?;
        let numbers = joined(&pair.secret);
        let good = if kind == WITH_SHA1 {
            r.take(20)? == sha1(&numbers)?
        } else {
            let sum = numbers.iter().fold(0u16, |n, b| n.wrapping_add(u16::from(*b)));
            r.take(2)? == sum.to_be_bytes()
        };
        if !good {
            return Err(Failure::CorruptKey.into());
        }
        if !r.0.is_empty() {
            return Err(Failure::CorruptData.into());
        }
        Ok(pair)
    }

    fn can_encrypt(&self) -> bool {
        matches!(self.algorithm, RSA | RSA_ENCRYPT | ELGAMAL)
    }

    /// Treść pakietu z kluczem sesji zaszyfrowanym tym kluczem.
    pub fn wrap(&self, cipher: u8, session: &[u8]) -> Result<Vec<u8>> {
        let sum = session.iter().map(|b| u16::from(*b)).sum::<u16>();
        let secret = Zeroizing::new([&[cipher], session, &sum.to_be_bytes()].concat());
        // 02, co najmniej 8 losowych bajtów różnych od zera, 00 i klucz; razem o bajt krócej niż moduł
        let zeros = self.public[0].bytes.len().checked_sub(3 + secret.len()).filter(|n| *n >= 8).ok_or(Failure::Bug)?;
        let mut m = Zeroizing::new(vec![0; zeros + 1]);
        while let Some(at) = m[1..].iter().position(|b| *b == 0) {
            fill(&mut m[1 + at..])?;
        }
        m[0] = 2;
        m.push(0);
        m.extend_from_slice(&secret);
        let m = Mpi { bits: (m.len() * 8 - 6) as u16, bytes: m };

        let modulus = Modulus::new(&self.public[0])?;
        let mut out = vec![3];
        out.extend_from_slice(&self.id);
        out.push(self.algorithm);
        if self.algorithm == ELGAMAL {
            let k = random_exponent(self.public[0].number().bit_width_vartime())?;
            Mpi::of(&modulus.power(&self.public[1], &k)?.retrieve()).write(&mut out);
            Mpi::of(&modulus.power(&self.public[2], &k)?.mul(&modulus.value(&m)).retrieve()).write(&mut out);
        } else {
            Mpi::of(&modulus.power(&m, &self.public[1])?.retrieve()).write(&mut out);
        }
        Ok(out)
    }

    /// Klucz sesji z pakietu: numer szyfru i bajty.
    pub fn unwrap(&self, packet: &[u8]) -> Result<(u8, Zeroizing<Vec<u8>>)> {
        let mut r = Reader(packet);
        if r.byte()? != 3 {
            return Err(Failure::CorruptData.into());
        }
        let id = r.take(8)?;
        // same zera = nadawca nie zdradza, czyj to klucz
        if id != [0; 8] && id != self.id {
            return Err(Failure::WrongKey.into());
        }
        let algorithm = r.byte()?;
        if !matches!(algorithm, RSA | RSA_ENCRYPT | ELGAMAL) {
            return Err(Failure::KeyAlgorithm.into());
        }
        if (algorithm == ELGAMAL) != (self.algorithm == ELGAMAL) {
            return Err(Failure::WrongKey.into());
        }
        let numbers = Mpi::list(&mut r, if algorithm == ELGAMAL { 2 } else { 1 })?;
        let secret = self.secret.first().ok_or(Failure::Bug)?;
        let modulus = Modulus::new(&self.public[0])?;
        let shared = modulus.power(&numbers[0], secret)?;
        let m = match numbers.get(1) {
            Some(c2) => shared.invert().into_option().ok_or(Failure::Math)?.mul(&modulus.value(c2)),
            None => shared,
        };
        let m = Mpi::of(&m.retrieve()).bytes;

        let zero = m.iter().position(|b| *b == 0).filter(|at| m[0] == 2 && *at > 8).ok_or(Failure::WrongKey)?;
        let (cipher, rest) = m[zero + 1..].split_first().ok_or(Failure::WrongKey)?;
        let (session, sum) = rest.split_last_chunk::<2>().ok_or(Failure::WrongKey)?;
        if session.iter().fold(0u16, |n, b| n.wrapping_add(u16::from(*b))).to_be_bytes() != *sum {
            return Err(Failure::WrongKey.into());
        }
        if session.len() > 32 {
            return Err(Failure::SessionKey.into());
        }
        if !r.0.is_empty() {
            return Err(Failure::CorruptData.into());
        }
        Ok((*cipher, Zeroizing::new(session.to_vec())))
    }
}

/// Losowy wykładnik ElGamala: wystarcza dużo krótszy niż moduł, tak jak w GnuPG.
fn random_exponent(bits: u32) -> Result<Mpi> {
    let n = if bits <= 5120 { bits / 10 + 160 } else { (bits / 8 + 200) * 3 / 2 };
    let mut bytes = Zeroizing::new(vec![0; n.div_ceil(8) as usize]);
    fill(&mut bytes)?;
    let top = (n - 1) % 8;
    bytes[0] = bytes[0] & ((1 << top) - 1) | 1 << top;
    Ok(Mpi { bits: n as u16, bytes })
}

/// Klucz do szyfrowania z pliku z kluczem. Musi być jeden: baza nie zgaduje, którego użyć.
pub fn read(data: &[u8], password: Option<&[u8]>, secret: bool) -> Result<Pair> {
    let mut r = Reader(data);
    let (mut main, mut found) = (false, None);
    while let Some((tag, length)) = r.header(false)? {
        let body = r.body(length)?;
        let mut inside = Reader(&body);
        let pair = match tag {
            // klucz główny służy do podpisów
            tag::PUBLIC_KEY | tag::SECRET_KEY if main => return Err(Failure::ManyKeys.into()),
            tag::PUBLIC_KEY | tag::SECRET_KEY => {
                main = true;
                continue;
            }
            tag::PUBLIC_SUBKEY if secret => return Err(Failure::ExpectSecret.into()),
            tag::PUBLIC_SUBKEY => Pair::read_public(&mut inside)?,
            tag::SECRET_SUBKEY if !secret => return Err(Failure::ExpectPublic.into()),
            tag::SECRET_SUBKEY => Pair::read_secret(&mut inside, password)?,
            tag::SIGNATURE | tag::MARKER | tag::TRUST | tag::USER_ID | tag::USER_ATTRIBUTE | tag::PRIVATE => continue,
            _ => return Err(Failure::Packet.into()),
        };
        if pair.can_encrypt() && found.replace(pair).is_some() {
            return Err(Failure::ManySubkeys.into());
        }
    }
    found.ok_or_else(|| Failure::NoKey.into())
}

/// `pgp_key_id`: identyfikator klucza z pliku z kluczem albo z wiadomości.
pub fn key_id(data: &[u8]) -> Result<String> {
    let mut r = Reader(data);
    let mut main = false;
    let (mut keys, mut messages, mut passwords) = (0, 0, 0);
    let mut id = [0; 8];
    while let Some((tag, length)) = r.header(false)? {
        // dane są już za wszystkimi kluczami, a mogą być długie
        if matches!(tag, tag::ENCRYPTED | tag::ENCRYPTED_MDC) {
            break;
        }
        let body = r.body(length)?;
        let mut inside = Reader(&body);
        match tag {
            tag::PUBLIC_KEY | tag::SECRET_KEY if main => return Err(Failure::ManyKeys.into()),
            tag::PUBLIC_KEY | tag::SECRET_KEY => main = true,
            tag::PUBLIC_SUBKEY | tag::SECRET_SUBKEY => {
                let pair = Pair::read_public(&mut inside)?;
                if pair.can_encrypt() {
                    id = pair.id;
                    keys += 1;
                }
            }
            tag::PUBLIC_SESSION_KEY => {
                messages += 1;
                if inside.byte()? != 3 {
                    return Err(Failure::CorruptData.into());
                }
                id.copy_from_slice(inside.take(8)?);
            }
            tag::SESSION_KEY => passwords += 1,
            tag::SIGNATURE | tag::MARKER | tag::TRUST | tag::USER_ID | tag::USER_ATTRIBUTE | tag::PRIVATE => {}
            _ => return Err(Failure::CorruptData.into()),
        }
    }
    if keys > 1 || messages > 1 {
        return Err(Failure::ManyKeys.into());
    }
    if keys + messages == 2 {
        return Err(Failure::CorruptData.into());
    }
    Ok(match (keys + messages, passwords) {
        (1, _) if id == [0; 8] => "ANYKEY".into(),
        (1, _) => id.iter().map(|b| format!("{b:02X}")).collect(),
        (_, 1..) => "SYMKEY".into(),
        _ => return Err(Failure::NoKey.into()),
    })
}
