// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! wpa_supplicant / hostapd printf-style string escaping.
//!
//! Both daemons print binary-safe strings (SSIDs, identities) with C
//! `printf_encode` and accept them back as `P"..."` literals. Encoding here
//! targets config files; decoding handles the daemons' control responses.

use std::fmt::Write as _;

use serde::{Deserialize, Deserializer};

pub fn deserialize_wpa_config_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let s = String::deserialize(deserializer)?;
    Ok(String::from_utf8_lossy(&wpa_config_decode(&s)).to_string())
}

/// Encode the contents of a hostapd/wpa_supplicant P"..." config literal.
/// Hex-escape quotes/hashes because the file reader counts quotes without
/// recognizing backslash-escaped quotes when stripping comments.
pub fn wpa_config_encode(data: &[u8]) -> String {
    let mut encoded = String::with_capacity(data.len());
    for &byte in data {
        match byte {
            b'"' => encoded.push_str("\\x22"),
            b'#' => encoded.push_str("\\x23"),
            b'\\' => encoded.push_str("\\\\"),
            0o33 => encoded.push_str("\\e"),
            b'\n' => encoded.push_str("\\n"),
            b'\r' => encoded.push_str("\\r"),
            b'\t' => encoded.push_str("\\t"),
            32..=126 => encoded.push(byte as char),
            _ => write!(&mut encoded, "\\x{byte:02x}").unwrap(),
        }
    }
    encoded
}

/// Best-effort inverse of C `printf_encode`: unknown escapes decode to the
/// escaped character, malformed `\x`/octal sequences fall back to their
/// literal bytes (matching C behavior) rather than failing.
pub fn wpa_config_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch != '\\' {
            if ch.is_ascii() {
                out.push(ch as u8);
            } else {
                let mut buf = [0; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
            continue;
        }
        match chars.peek().copied() {
            Some('\\') => {
                chars.next();
                out.push(b'\\');
            }
            Some('"') => {
                chars.next();
                out.push(b'"');
            }
            Some('n') => {
                chars.next();
                out.push(b'\n');
            }
            Some('r') => {
                chars.next();
                out.push(b'\r');
            }
            Some('t') => {
                chars.next();
                out.push(b'\t');
            }
            Some('e') => {
                chars.next();
                out.push(0o33);
            }
            Some('x') => {
                chars.next();
                let d1 = chars.peek().filter(|c| c.is_ascii_hexdigit()).copied();
                let d1 = d1.inspect(|_| {
                    chars.next();
                });
                let d2 = chars.peek().filter(|c| c.is_ascii_hexdigit()).copied();
                let d2 = d2.inspect(|_| {
                    chars.next();
                });
                match (d1, d2) {
                    (Some(c1), Some(c2)) => {
                        let val = (c1.to_digit(16).unwrap() * 16 + c2.to_digit(16).unwrap()) as u8;
                        out.push(val);
                    }
                    (d1, _) => {
                        out.push(b'\\');
                        out.push(b'x');
                        if let Some(c1) = d1 {
                            out.push(c1 as u8);
                        }
                    }
                }
            }
            Some(o @ '0'..='7') => {
                chars.next();
                let mut val = o.to_digit(8).unwrap();
                for _ in 0..2 {
                    let Some(d) = chars.peek().and_then(|c| c.to_digit(8)) else {
                        break;
                    };
                    chars.next();
                    val = val * 8 + d;
                }
                out.push((val & 0xFF) as u8);
            }
            Some(other) => {
                chars.next();
                out.push(other as u8);
            }
            None => out.push(b'\\'),
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let cases: &[&[u8]] = &[
            b"plain-ssid",
            b"with space",
            b"quote\"back\\slash",
            b"quote\"#hash\\\"#",
            b"\xe4\xbd\xa0\xe5\xa5\xbd", // UTF-8
            b"\x01\x02\xff",
            b"tab\tnl\ncr\resc\x1b",
        ];
        for &case in cases {
            assert_eq!(wpa_config_decode(&wpa_config_encode(case)), case);
        }
    }
}
