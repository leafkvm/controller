// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Tiered token authentication.
//!
//! Deliberately not a user database: three passwords in
//! `SystemConfig.passwords` (bcrypt), one per privilege tier. Logging in
//! with a password mints a persistent access token of that password's
//! tier; every API request then presents the token. Issued tokens are
//! stored SHA-256-hashed in `<config-dir>/tokens.jsonl` — one ProtoJSON
//! `AccessToken` per line, so minting appends a line and revoking drops
//! one — and the plaintext exists only in the login response.
//!
//! A connection outlives the request that authenticated it, so each token
//! also carries a [`CancellationToken`] that [`revoke`] cancels: every
//! long-lived connection watches the one [`verify`] handed it and ends
//! when its token is revoked.
//!
//! Second grant path: POST /api/auth/manual parks until the on-device
//! screen GUI approves the request with a button press (manual_auth.rs);
//! approval calls [`mint`] directly, no password involved.

pub(crate) mod login_limit;
pub mod manual_auth;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use color_eyre::eyre::{self, WrapErr as _};
use enum_stringify::EnumStringify;
use leafkvm_common::proto;
use sha2::Digest as _;
use tokio_util::sync::CancellationToken;

use crate::config;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, EnumStringify)]
#[enum_stringify(case = "snake")]
pub enum Tier {
    /// Observe only.
    ReadOnly,
    /// Control the target machine (input, media, power) but not the
    /// device itself — cannot change any property.
    Control,
    /// Full control, including device settings.
    Full,
}

impl Tier {
    /// Least privileged first.
    pub const ALL: [Tier; 3] = [Tier::ReadOnly, Tier::Control, Tier::Full];

    pub fn allows(self, required: Tier) -> bool {
        self >= required
    }
}

/// The `(leafkvm.tier)` option on the protocol's oneof arms.
impl From<proto::Tier> for Tier {
    fn from(tier: proto::Tier) -> Self {
        match tier {
            proto::Tier::ReadOnly => Tier::ReadOnly,
            proto::Tier::Control => Tier::Control,
            proto::Tier::Full => Tier::Full,
        }
    }
}

struct Store {
    tokens: Mutex<Vec<Issued>>,
    path: PathBuf,
}

struct Issued {
    token: proto::AccessToken,
    revoked: CancellationToken,
}

impl From<proto::AccessToken> for Issued {
    fn from(token: proto::AccessToken) -> Self {
        Self {
            token,
            revoked: CancellationToken::new(),
        }
    }
}

static STORE: OnceLock<Store> = OnceLock::new();

fn store() -> &'static Store {
    STORE
        .get()
        .expect("auth::init must be called before the token store is used")
}

/// Load issued tokens from `path` and install the process-wide store.
/// Must be called once, after `config::init`.
pub fn init(path: PathBuf) -> eyre::Result<()> {
    let tokens = match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text, &path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e).wrap_err_with(|| format!("failed to read {}", path.display())),
    };
    let store = Store {
        tokens: Mutex::new(tokens),
        path,
    };
    if STORE.set(store).is_err() {
        return Err(eyre::eyre!("auth::init called twice"));
    }
    Ok(())
}

/// One ProtoJSON `AccessToken` per line, blank lines ignored. A line that
/// does not parse is skipped with a warning rather than failing startup:
/// an append cut short by a power loss damages only the last line, and one
/// lost token beats refusing every one. That also makes the file editable
/// by hand — deleting a line revokes exactly that token.
fn parse(text: &str, path: &Path) -> Vec<Issued> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .filter_map(
            |(i, line)| match serde_json::from_str::<proto::AccessToken>(line) {
                Ok(token) => Some(token.into()),
                Err(e) => {
                    tracing::warn!("skipping {}:{}: {e}", path.display(), i + 1);
                    None
                }
            },
        )
        .collect()
}

/// Exchange a password for a persistent access token. None = wrong
/// password. bcrypt takes ~100 ms by design — call from spawn_blocking.
pub fn login(password: &str, name: &str) -> Option<(String, Tier)> {
    let tier = check_password(password)?;
    Some((mint(tier, name), tier))
}

/// Whether any tier has a password set, i.e. whether password login can
/// succeed at all. False on a freshly flashed device, where the screen-GUI
/// grant is the only way in.
pub fn password_configured() -> bool {
    config::read()
        .system
        .as_ref()
        .and_then(|s| s.passwords.as_ref())
        .is_some_and(|p| !p.bcrypt_hashes.is_empty())
}

/// Set or replace `tier`'s login password. bcrypt takes ~100 ms by
/// design — call from spawn_blocking. The hash lives in the config
/// store, so persistence and the auth_passwords_state broadcast both
/// follow from `config::edit`.
pub fn set_password(tier: Tier, password: &str) -> eyre::Result<()> {
    let hash = bcrypt::hash(password, bcrypt::DEFAULT_COST).wrap_err("bcrypt failed")?;
    config::edit(|c| {
        c.system
            .get_or_insert_default()
            .passwords
            .get_or_insert_default()
            .bcrypt_hashes
            .insert(tier.to_string(), hash);
    });
    Ok(())
}

/// Remove `tier`'s login password, disabling password login for that
/// tier. Idempotent. Tokens the password already minted stay valid.
pub fn delete_password(tier: Tier) {
    config::edit(|c| {
        if let Some(passwords) = c.system.as_mut().and_then(|s| s.passwords.as_mut()) {
            passwords.bcrypt_hashes.remove(&tier.to_string());
        }
    });
}

/// Tier of a presented token, if it is one we issued, and the signal that
/// it has since been revoked. Both come from one look at the store, so a
/// token revoked at any point after this returns cancels the signal.
pub fn verify(token: &str) -> Option<(Tier, CancellationToken)> {
    let hash = sha256_hex(token);
    let tokens = store().tokens.lock().unwrap();
    let issued = tokens.iter().find(|t| t.token.token_sha256 == hash)?;
    let tier = issued.token.tier.parse().ok()?;
    Some((tier, issued.revoked.clone()))
}

/// Most privileged tier whose password matches; an unset password disables
/// that tier's login.
fn check_password(password: &str) -> Option<Tier> {
    // Never accept an empty password, even against a hash of "".
    if password.is_empty() {
        return None;
    }
    let passwords = config::read()
        .system
        .as_ref()
        .and_then(|s| s.passwords.clone())
        .unwrap_or_default();
    for tier in Tier::ALL.into_iter().rev() {
        if let Some(hash) = passwords.bcrypt_hashes.get(&tier.to_string()) {
            if bcrypt::verify(password, hash).unwrap_or(false) {
                return Some(tier);
            }
        }
    }
    None
}

const MAX_NAME_CHARS: usize = 64;

/// The client-chosen token name as shown on the device screen and stored
/// with the token: control characters (newlines included) become spaces,
/// so a name cannot fake extra lines on the approval dialog, and it is cut
/// to [`MAX_NAME_CHARS`].
pub fn clean_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_NAME_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Issue and persist a token (~190 bits CSPRNG; only its SHA-256 is stored).
/// Appends one line; write failures are logged, not propagated.
pub fn mint(tier: Tier, name: &str) -> String {
    const CHARSET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let token = format!("lk1_{}", leafkvm_common::utils::random_string(32, CHARSET));
    let created_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);

    let entry = proto::AccessToken {
        token_sha256: sha256_hex(&token),
        tier: tier.to_string(),
        name: clean_name(name),
        created_unix_ms,
    };

    let store = store();
    let mut tokens = store.tokens.lock().unwrap();
    if let Err(e) = config::append_line(&store.path, &line(&entry)) {
        tracing::error!("failed to append to token store: {e}");
    }
    tokens.push(entry.into());
    token
}

/// Revoke a token by its stored SHA-256, cancelling active connections and
/// rewriting the store. Returns false if unknown; write failures are logged.
pub fn revoke(token_sha256: &str) -> bool {
    let store = store();
    let mut tokens = store.tokens.lock().unwrap();
    let Some(index) = tokens
        .iter()
        .position(|t| t.token.token_sha256 == token_sha256)
    else {
        return false;
    };
    tokens.remove(index).revoked.cancel();
    let text: String = tokens.iter().map(|t| line(&t.token) + "\n").collect();
    if let Err(e) = config::atomic_write(&store.path, text.as_bytes()) {
        tracing::error!("failed to rewrite token store: {e}");
    }
    true
}

/// One token as its single-line ProtoJSON record — never pretty-printed:
/// a line is a record.
fn line(token: &proto::AccessToken) -> String {
    serde_json::to_string(token).expect("AccessToken serializes")
}

/// A token in its stored form: lowercase hex SHA-256. The plaintext is
/// never kept, so this is how a connection remembers which token it is
/// holding (see `Caller::token_sha256`).
pub fn sha256_hex(token: &str) -> String {
    hex::encode(sha2::Sha256::digest(token.as_bytes()))
}

#[cfg(test)]
mod clean_name_tests {
    use super::clean_name;

    #[test]
    fn replaces_control_characters_and_trims() {
        assert_eq!(clean_name("  laptop\nfirefox\t "), "laptop firefox");
        assert_eq!(clean_name("a\u{1b}[2Jb"), "a [2Jb");
        assert_eq!(clean_name(""), "");
    }

    #[test]
    fn cuts_to_the_limit_in_characters() {
        assert_eq!(clean_name(&"x".repeat(1 << 20)).len(), 64);
        assert_eq!(clean_name(&"ü".repeat(100)).chars().count(), 64);
    }
}
