// SPDX-License-Identifier: AGPL-3.0-or-later
//! Clock, random tokens and token hashing.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rgs_protocol::Sha256Hex;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Source of the current time (Unix seconds). Tests use [`ManualClock`].
pub trait Clock: Send + Sync {
    fn now(&self) -> i64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> i64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX)).unwrap_or(0)
    }
}

#[derive(Clone, Default)]
pub struct ManualClock(Arc<AtomicI64>);

impl ManualClock {
    pub fn new(start: i64) -> Self {
        ManualClock(Arc::new(AtomicI64::new(start)))
    }
    pub fn advance(&self, secs: i64) {
        self.0.fetch_add(secs, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

pub const DAY: i64 = 86_400;

/// Fills `buf` from the OS CSPRNG.
pub fn random_bytes(buf: &mut [u8]) -> std::io::Result<()> {
    getrandom::getrandom(buf).map_err(|e| std::io::Error::other(format!("OS random source failed: {e}")))
}

/// 256-bit random token, URL-safe base64.
pub fn random_token() -> std::io::Result<String> {
    let mut b = [0u8; 32];
    random_bytes(&mut b)?;
    Ok(URL_SAFE_NO_PAD.encode(b))
}

/// 128-bit random id, hex.
pub fn random_id() -> std::io::Result<String> {
    let mut b = [0u8; 16];
    random_bytes(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Tokens are stored only as their SHA-256, so a leaked database does not leak live credentials.
pub fn token_hash(token: &str) -> String {
    Sha256Hex::of_bytes(token.as_bytes()).to_string()
}

/// Alphabet without look-alikes (no 0/O, 1/I/L).
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// 8-character pairing code, displayed as `ABCD-EFGH` (~39.6 bits).
pub fn pairing_code() -> std::io::Result<String> {
    let mut out = String::with_capacity(9);
    let mut i = 0;
    while i < 8 {
        let mut b = [0u8; 1];
        random_bytes(&mut b)?;
        // Rejection sampling keeps the distribution uniform.
        let limit = (256 / CODE_ALPHABET.len() * CODE_ALPHABET.len()) as u8;
        if b[0] >= limit {
            continue;
        }
        if i == 4 {
            out.push('-');
        }
        out.push(char::from(CODE_ALPHABET[usize::from(b[0]) % CODE_ALPHABET.len()]));
        i += 1;
    }
    Ok(out)
}

/// Canonical form of a typed code: upper case, separators and spaces removed.
pub fn normalize_code(input: &str) -> String {
    input.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_format() {
        for _ in 0..100 {
            let c = pairing_code().unwrap();
            assert_eq!(c.len(), 9);
            assert_eq!(&c[4..5], "-");
            assert!(normalize_code(&c).bytes().all(|b| CODE_ALPHABET.contains(&b)));
        }
        assert_eq!(normalize_code(" abcd-efgh "), "ABCDEFGH");
    }

    #[test]
    fn tokens_are_unique_and_hashed() {
        let a = random_token().unwrap();
        let b = random_token().unwrap();
        assert_ne!(a, b);
        assert_eq!(token_hash(&a).len(), 64);
        assert_ne!(token_hash(&a), a);
    }
}
