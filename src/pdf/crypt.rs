//! The standard security handler, for reading: PDFs that are encrypted but
//! open without a password (the common "owner password only" kind, which
//! viewers open straight away).
//!
//! Covers RC4 with 40 to 128-bit keys (revisions 2 to 4), AES-128 (revision 4)
//! and AES-256 (revisions 5 and 6). Only the empty user password is tried.
//! Strings are decrypted as an object is parsed and streams as they are
//! read; nothing is ever written back encrypted, so edits are refused.

use super::lex::{Dict, Obj, Val};
use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use anyhow::{Result, bail};
use md5::{Digest, Md5};
use sha2::{Sha256, Sha384, Sha512};

/// The padding string of algorithm 2.
pub(super) const PAD: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08, 0x2E, 0x2E, 0x00,
    0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Method {
    None,
    Rc4,
    Aes128,
    Aes256,
}

#[derive(Debug)]
pub struct Security {
    key: Vec<u8>,
    strings: Method,
    streams: Method,
    /// The owner does not allow copying text out (permission bit 5).
    pub restricts_copy: bool,
}

pub(super) fn rc4(key: &[u8], data: &mut [u8]) {
    if key.is_empty() {
        return;
    }
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, usize::from(j));
    }
    let (mut i, mut j) = (0u8, 0u8);
    for b in data {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[usize::from(i)]);
        s.swap(usize::from(i), usize::from(j));
        *b ^= s[usize::from(s[usize::from(i)].wrapping_add(s[usize::from(j)]))];
    }
}

/// AES-CBC decryption of whole blocks (a trailing partial block is dropped).
fn cbc_decrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    enum C {
        A(aes::Aes128),
        B(aes::Aes256),
    }
    let c = match key.len() {
        16 => C::A(aes::Aes128::new_from_slice(key).ok()?),
        32 => C::B(aes::Aes256::new_from_slice(key).ok()?),
        _ => return None,
    };
    let mut prev: [u8; 16] = iv.try_into().ok()?;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.as_chunks::<16>().0 {
        let mut block = aes::Block::from(*chunk);
        match &c {
            C::A(c) => c.decrypt_block(&mut block),
            C::B(c) => c.decrypt_block(&mut block),
        }
        out.extend(block.iter().zip(prev).map(|(b, p)| b ^ p));
        prev = *chunk;
    }
    Some(out)
}

/// AES-128-CBC encryption of whole blocks, for the revision 6 hash.
fn cbc_encrypt128(key: &[u8], iv: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let c = aes::Aes128::new_from_slice(key).ok()?;
    let mut prev: [u8; 16] = iv.try_into().ok()?;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.as_chunks::<16>().0 {
        let mut block = aes::Block::from(std::array::from_fn(|i| chunk[i] ^ prev[i]));
        c.encrypt_block(&mut block);
        prev.copy_from_slice(&block);
        out.extend_from_slice(&block);
    }
    Some(out)
}

/// Algorithm 2.B: the hash of revision 6 (revision 5 is one SHA-256).
fn hash_r6(password: &[u8], salt: &[u8], revision: i64) -> Option<[u8; 32]> {
    let mut k: Vec<u8> = Sha256::new().chain_update(password).chain_update(salt).finalize().to_vec();
    if revision >= 6 {
        let mut round = 0u32;
        loop {
            let mut k1 = Vec::with_capacity(64 * (password.len() + k.len()));
            for _ in 0..64 {
                k1.extend_from_slice(password);
                k1.extend_from_slice(&k);
            }
            let e = cbc_encrypt128(&k[..16], &k[16..32], &k1)?;
            let sum: u32 = e[..16].iter().map(|&b| u32::from(b)).sum();
            k = match sum % 3 {
                0 => Sha256::digest(&e).to_vec(),
                1 => Sha384::digest(&e).to_vec(),
                _ => Sha512::digest(&e).to_vec(),
            };
            round += 1;
            if round >= 64 && u32::from(*e.last()?) <= round - 32 {
                break;
            }
            // The loop ends by chance within a few rounds of 64; a file can't steer it.
            if round > 4096 {
                return None;
            }
        }
    }
    k[..32].try_into().ok()
}

fn method(enc: &Dict, which: &str, v: i64) -> Result<Method> {
    if v < 4 {
        return Ok(Method::Rc4);
    }
    let name = enc.get(which).and_then(Obj::name).unwrap_or(b"Identity");
    if name == b"Identity" {
        return Ok(Method::None);
    }
    let cfm = enc
        .get("CF")
        .and_then(Obj::dict)
        .and_then(|cf| cf.get(&String::from_utf8_lossy(name)))
        .and_then(Obj::dict)
        .and_then(|f| f.get("CFM"))
        .and_then(Obj::name);
    Ok(match cfm {
        Some(b"V2") => Method::Rc4,
        Some(b"AESV2") => Method::Aes128,
        Some(b"AESV3") => Method::Aes256,
        Some(b"None") | None => Method::None,
        Some(other) => bail!("PDF is encrypted with a method filecrew doesn't read ({})", String::from_utf8_lossy(other)),
    })
}

impl Security {
    /// Read the `/Encrypt` dictionary (its values direct, as writers leave
    /// them) and derive the file key for the empty user password.
    pub fn open(enc: &Dict, id0: &[u8]) -> Result<Security> {
        if enc.get("Filter").and_then(Obj::name) != Some(b"Standard") {
            bail!("PDF is encrypted with a security handler filecrew doesn't read (not the standard one)");
        }
        let v = enc.get("V").and_then(Obj::int).unwrap_or(0);
        let r = enc.get("R").and_then(Obj::int).unwrap_or(0);
        if !matches!(v, 1 | 2 | 4 | 5) || !(2..=6).contains(&r) {
            bail!("PDF is encrypted with a scheme filecrew doesn't read (V {v}, R {r})");
        }
        let (Some(o), Some(u)) = (enc.get("O").and_then(Obj::string), enc.get("U").and_then(Obj::string)) else {
            bail!("damaged PDF: the encryption dictionary has no /O and /U");
        };
        let p = enc.get("P").and_then(Obj::int).unwrap_or(0) as u32;
        let needs_password = || anyhow::anyhow!("PDF needs a password to open; filecrew can't read it");
        let key = if r >= 5 {
            if u.len() < 48 {
                bail!("damaged PDF: the encryption dictionary's /U is too short");
            }
            let ue = enc.get("UE").and_then(Obj::string).filter(|e| e.len() >= 32);
            let Some(ue) = ue else { bail!("damaged PDF: the encryption dictionary has no /UE") };
            if hash_r6(b"", &u[32..40], r).as_ref().map(|h| &h[..]) != Some(&u[..32]) {
                return Err(needs_password());
            }
            let ik = hash_r6(b"", &u[40..48], r).ok_or_else(needs_password)?;
            cbc_decrypt(&ik, &[0; 16], &ue[..32]).ok_or_else(needs_password)?
        } else {
            let bits = if r == 2 { 40 } else { enc.get("Length").and_then(Obj::int).unwrap_or(40) };
            if !(40..=128).contains(&bits) || bits % 8 != 0 {
                bail!("damaged PDF: the encryption key length ({bits} bits) is not one the format allows");
            }
            let n = (bits / 8) as usize;
            if o.len() < 32 || u.len() < 32 {
                bail!("damaged PDF: the encryption dictionary's /O or /U is too short");
            }
            let encrypt_meta = enc.get("EncryptMetadata").is_none_or(|m| !matches!(m.val, Val::Bool(false)));
            let mut h = Md5::new().chain_update(PAD).chain_update(&o[..32]).chain_update(p.to_le_bytes()).chain_update(id0);
            if r >= 4 && !encrypt_meta {
                h.update([0xFF; 4]);
            }
            let mut key = h.finalize().to_vec();
            if r >= 3 {
                for _ in 0..50 {
                    key = Md5::digest(&key[..n]).to_vec();
                }
            }
            key.truncate(n);
            // Check it: the key must reproduce /U (algorithms 4 and 5).
            let ok = if r == 2 {
                let mut t = PAD;
                rc4(&key, &mut t);
                t[..] == u[..32]
            } else {
                let mut t = Md5::new().chain_update(PAD).chain_update(id0).finalize().to_vec();
                for i in 0..20u8 {
                    let k: Vec<u8> = key.iter().map(|b| b ^ i).collect();
                    rc4(&k, &mut t);
                }
                t[..16] == u[..16]
            };
            if !ok {
                return Err(needs_password());
            }
            key
        };
        Ok(Security {
            key,
            strings: method(enc, "StrF", v)?,
            streams: method(enc, "StmF", v)?,
            restricts_copy: p & 16 == 0,
        })
    }

    fn decrypt(&self, how: Method, num: u32, generation: u16, data: &[u8]) -> Vec<u8> {
        let object_key = |aes: bool| {
            let mut h = Md5::new().chain_update(&self.key).chain_update(&num.to_le_bytes()[..3]).chain_update(generation.to_le_bytes());
            if aes {
                h.update(b"sAlT");
            }
            let mut k = h.finalize().to_vec();
            k.truncate((self.key.len() + 5).min(16));
            k
        };
        match how {
            Method::None => data.to_vec(),
            Method::Rc4 => {
                let mut out = data.to_vec();
                rc4(&object_key(false), &mut out);
                out
            }
            Method::Aes128 | Method::Aes256 => {
                let key = if how == Method::Aes128 { object_key(true) } else { self.key.clone() };
                let Some((iv, body)) = data.split_at_checked(16) else { return Vec::new() };
                let mut out = cbc_decrypt(&key, iv, body).unwrap_or_default();
                // PKCS#5 padding: the last byte says how many bytes to drop.
                if let Some(&pad) = out.last()
                    && (1..=16).contains(&pad)
                    && usize::from(pad) <= out.len()
                {
                    out.truncate(out.len() - usize::from(pad));
                }
                out
            }
        }
    }

    /// Decrypt every string in an object that was written out in the file.
    pub fn strings(&self, num: u32, generation: u16, o: &mut Obj) {
        if self.strings == Method::None {
            return;
        }
        match &mut o.val {
            Val::Str(s) => *s = self.decrypt(self.strings, num, generation, s),
            Val::Array(a) => a.iter_mut().for_each(|x| self.strings(num, generation, x)),
            Val::Dict(d) => d.entries.iter_mut().chain(d.dups.iter_mut()).for_each(|e| self.strings(num, generation, &mut e.val)),
            _ => {}
        }
    }

    /// A stream's data, decrypted. Cross-reference streams are never encrypted.
    pub fn stream(&self, num: u32, generation: u16, dict: &Dict, raw: &[u8]) -> Vec<u8> {
        if dict.get("Type").and_then(Obj::name) == Some(b"XRef") {
            return raw.to_vec();
        }
        self.decrypt(self.streams, num, generation, raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives_match_their_test_vectors() {
        // RC4, key "Key", plaintext "Plaintext".
        let mut d = *b"Plaintext";
        rc4(b"Key", &mut d);
        assert_eq!(d, [0xBB, 0xF3, 0x16, 0xE8, 0xD9, 0x40, 0xAF, 0x0A, 0xD3]);
        // AES-128-CBC, NIST SP 800-38A F.2.1, first block; and back.
        let key: Vec<u8> = (0..16).map(|i| [0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c][i]).collect();
        let iv: Vec<u8> = (0..16).collect();
        let plain = [0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17, 0x2a];
        let c = cbc_encrypt128(&key, &iv, &plain).unwrap();
        assert_eq!(c, [0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9, 0x19, 0x7d]);
        assert_eq!(cbc_decrypt(&key, &iv, &c).unwrap(), plain);
        assert!(cbc_decrypt(&key[..5], &iv, &c).is_none());
    }
}
