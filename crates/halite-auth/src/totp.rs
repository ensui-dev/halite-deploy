//! Time-based one-time codes (RFC 6238): HMAC-SHA1, 6 digits, 30-second steps, as every
//! authenticator app supports. A code is accepted for the current step and one step
//! either side (clock drift), and never twice: callers keep the last step used.

use ring::hmac;

/// Seconds per step.
pub const STEP: u64 = 30;
/// Digits per code.
pub const DIGITS: u32 = 6;
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// A new 160-bit secret.
#[must_use]
pub fn new_secret() -> Vec<u8> {
    crate::token::random::<20>().to_vec()
}

/// RFC 4648 base32, uppercase, without padding (what authenticator apps expect).
#[must_use]
pub fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &b in bytes {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(BASE32[((acc >> bits) & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(BASE32[((acc << (5 - bits)) & 31) as usize]));
    }
    out
}

/// Decodes base32 (case-insensitive; spaces and padding ignored).
#[must_use]
pub fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 5 / 8);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        let v = u32::try_from(BASE32.iter().position(|&a| a == c.to_ascii_uppercase())?).ok()?;
        acc = (acc << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    Some(out)
}

/// The code for a given step.
#[must_use]
pub fn code_at(secret: &[u8], step: u64) -> u32 {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
    let tag = hmac::sign(&key, &step.to_be_bytes());
    let mac = tag.as_ref();
    let offset = usize::from(mac[mac.len() - 1] & 0x0f);
    let binary = u32::from_be_bytes([mac[offset] & 0x7f, mac[offset + 1], mac[offset + 2], mac[offset + 3]]);
    binary % 10u32.pow(DIGITS)
}

/// The step a code typed at `unix_time` matched, if any: the current step or one either
/// side, and only steps after `last_used` (so a code can't be replayed).
#[must_use]
pub fn verify(secret: &[u8], code: &str, unix_time: u64, last_used: Option<u64>) -> Option<u64> {
    let code = code.trim();
    if code.len() != DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let now = unix_time / STEP;
    let mut matched = None;
    for step in [now.saturating_sub(1), now, now + 1] {
        let expected = format!("{:0width$}", code_at(secret, step), width = DIGITS as usize);
        // Check every candidate, so timing doesn't reveal which step matched.
        if crate::token::equal(expected.as_bytes(), code.as_bytes())
            && last_used.is_none_or(|l| step > l)
            && matched.is_none()
        {
            matched = Some(step);
        }
    }
    matched
}

/// The `otpauth://` URI authenticator apps import (usually as a QR code).
#[must_use]
pub fn otpauth_uri(issuer: &str, account: &str, secret: &[u8]) -> String {
    let enc = |s: &str| {
        s.bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                    char::from(b).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect::<String>()
    };
    format!(
        "otpauth://totp/{}:{}?secret={}&issuer={}&algorithm=SHA1&digits={DIGITS}&period={STEP}",
        enc(issuer),
        enc(account),
        base32_encode(secret),
        enc(issuer)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 6238 appendix B (SHA-1 secret), last 6 of the 8-digit codes.
    #[test]
    fn rfc_6238_test_vectors() {
        let secret = b"12345678901234567890";
        for (time, code) in [
            (59u64, 287_082u32),
            (1_111_111_109, 81_804),
            (1_111_111_111, 50_471),
            (1_234_567_890, 5_924),
            (2_000_000_000, 279_037),
        ] {
            assert_eq!(code_at(secret, time / STEP), code, "T={time}");
        }
    }

    #[test]
    fn base32_round_trips_and_matches_rfc_4648() {
        assert_eq!(base32_encode(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32_decode("mzxw 6ytb oi==").unwrap(), b"foobar");
        let s = new_secret();
        assert_eq!(base32_decode(&base32_encode(&s)).unwrap(), s);
        assert_eq!(base32_encode(&s).len(), 32);
        assert!(base32_decode("not base32!").is_none());
    }

    #[test]
    fn codes_work_once_within_the_drift_window() {
        let secret = new_secret();
        let t = 1_700_000_000;
        let now = format!("{:06}", code_at(&secret, t / STEP));
        let used = verify(&secret, &now, t, None).unwrap();
        assert_eq!(verify(&secret, &now, t, Some(used)), None, "no replay");
        let previous = format!("{:06}", code_at(&secret, t / STEP - 1));
        assert!(verify(&secret, &previous, t, None).is_some(), "one step of drift");
        let old = format!("{:06}", code_at(&secret, t / STEP - 3));
        assert_eq!(verify(&secret, &old, t, None), None);
        assert_eq!(verify(&secret, "12345", t, None), None);
        assert_eq!(verify(&secret, "abcdef", t, None), None);
    }

    #[test]
    fn otpauth_uri_is_escaped() {
        let uri = otpauth_uri("Halite CI/CD", "mario-f", b"foobar");
        assert_eq!(
            uri,
            "otpauth://totp/Halite%20CI%2FCD:mario-f?secret=MZXW6YTBOI&issuer=Halite%20CI%2FCD&algorithm=SHA1&digits=6&period=30"
        );
    }
}
