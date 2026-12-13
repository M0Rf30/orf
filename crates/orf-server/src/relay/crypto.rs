// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! How an agent and its controller prove they share a secret, the way slskd does it: the
//! credential for a token is `Base62(HMAC-SHA256(PBKDF2(secret, agent name), token))`.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

const CHARSET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// PBKDF2 with HMAC-SHA256, the 1000 rounds slskd uses, giving 32 bytes (one block).
fn pbkdf2_key(password: &[u8], salt: &[u8]) -> [u8; 32] {
    const ROUNDS: u32 = 1000;
    let mac = |data: &[&[u8]]| -> [u8; 32] {
        // HMAC takes a key of any length.
        let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(password) else {
            return [0; 32];
        };
        for part in data {
            mac.update(part);
        }
        mac.finalize().into_bytes().into()
    };
    let mut block = mac(&[salt, &1_u32.to_be_bytes()]);
    let mut key = block;
    for _ in 1..ROUNDS {
        block = mac(&[&block]);
        for (out, byte) in key.iter_mut().zip(block) {
            *out ^= byte;
        }
    }
    key
}

/// The bytes as a number in base 62, the way slskd's `ToBase62` writes it: most significant
/// digit first, and a zero byte in front stays a `0` in front (all but a lone one).
#[must_use]
pub fn base62(bytes: &[u8]) -> String {
    let leading = bytes
        .iter()
        .take_while(|byte| **byte == 0)
        .count()
        .min(bytes.len().saturating_sub(1));
    let mut number = bytes.to_vec();
    let mut digits = Vec::new();
    while !number.is_empty() {
        let mut quotient = Vec::with_capacity(number.len());
        let mut remainder = 0_u32;
        for byte in &number {
            let accumulator = u32::from(*byte) + remainder * 256;
            let digit = accumulator / 62;
            remainder = accumulator % 62;
            if !quotient.is_empty() || digit > 0 {
                quotient.push(u8::try_from(digit).unwrap_or(u8::MAX));
            }
        }
        digits.push(char::from(
            CHARSET
                .get(usize::try_from(remainder).unwrap_or(0))
                .copied()
                .unwrap_or(b'0'),
        ));
        number = quotient;
    }
    let mut out = "0".repeat(leading);
    out.extend(digits.iter().rev());
    out
}

/// What an agent answers to `token`: proof that it knows `secret`.
#[must_use]
pub fn credential(secret: &str, agent: &str, token: &str) -> String {
    let key = pbkdf2_key(secret.as_bytes(), agent.as_bytes());
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(&key) else {
        return String::new();
    };
    mac.update(token.as_bytes());
    base62(&mac.finalize().into_bytes())
}

/// Whether `given` is the credential of `agent` for `token`; the time it takes does not tell
/// how much of it was right.
#[must_use]
pub fn verify(secret: &str, agent: &str, token: &str, given: &str) -> bool {
    let expected = credential(secret, agent, token);
    bool::from(expected.as_bytes().ct_eq(given.as_bytes()))
}

/// A random challenge: 32 bytes in base 62.
#[must_use]
pub fn challenge() -> String {
    let mut bytes = [0_u8; 32];
    // The system's randomness is there or the process cannot do much anyway.
    if getrandom::fill(&mut bytes).is_err() {
        return uuid::Uuid::new_v4().simple().to_string();
    }
    base62(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base62_counts_in_62s_and_keeps_a_leading_zero_byte() {
        assert_eq!(base62(&[0]), "0");
        assert_eq!(base62(&[61]), "z");
        assert_eq!(base62(&[1, 0]), "48"); // 256 = 4 * 62 + 8
        assert_eq!(base62(&[0, 1, 0]), "048");
        assert_eq!(base62(&[0, 0]), "00");
        assert_eq!(base62(b""), "");
    }

    #[test]
    fn pbkdf2_matches_the_published_hmac_sha256_vector() {
        // The same key as Python's hashlib.pbkdf2_hmac('sha256', b'password', b'salt', 1000).
        let key = pbkdf2_key(b"password", b"salt");
        let hex: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            hex,
            "632c2812e46d4604102ba7618e9d6d7d2f8128f6266b4a03264d2a0460b7dcb3"
        );
    }

    #[test]
    fn a_credential_is_checked_against_secret_agent_and_token() {
        let given = credential("0123456789abcdef", "attic", "token");
        assert!(verify("0123456789abcdef", "attic", "token", &given));
        assert!(!verify("0123456789abcdef", "attic", "other", &given));
        assert!(!verify("0123456789abcdef", "cellar", "token", &given));
        assert!(!verify("fedcba9876543210", "attic", "token", &given));
        assert!(!verify("0123456789abcdef", "attic", "token", ""));
    }

    #[test]
    fn challenges_are_not_repeated() {
        assert_ne!(challenge(), challenge());
    }
}
