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
    // Open access may have been turned off without its tokens going (a
    // power loss in between, a config edited by hand).
    if !config::read().auth_settings.is_some_and(|a| a.open_access) {
        revoke_open_access_tokens();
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

// ---- Sign-in policy (the auth_settings property + passwords) ----------------
//
// Open access grants everything. Otherwise either way that is on works,
// like a phone's unlock methods: approval (a person at the device screen
// picks the tier) and passwords (a password grants its tier at once; on
// while any tier has one). See AuthSettings in system.proto.

/// How web sign-in gets a token now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignIn {
    pub open_access: bool,
    /// Requests without a password wait for approval on the screen.
    pub approval: bool,
    /// Some tier has a password.
    pub password: bool,
}

impl SignIn {
    /// Nobody can sign in from the web.
    pub fn none_enabled(&self) -> bool {
        !self.open_access && !self.approval && !self.password
    }
}

pub fn sign_in() -> SignIn {
    sign_in_of(&config::read())
}

pub fn sign_in_of(config: &proto::DeviceConfig) -> SignIn {
    let settings = config.auth_settings.unwrap_or_default();
    SignIn {
        open_access: settings.open_access,
        approval: !settings.approval_off,
        password: !tiers_with_password(config).is_empty(),
    }
}

fn tiers_with_password(config: &proto::DeviceConfig) -> Vec<Tier> {
    let passwords = config.system.as_ref().and_then(|s| s.passwords.as_ref());
    Tier::ALL
        .into_iter()
        .filter(|t| passwords.is_some_and(|p| p.bcrypt_hashes.contains_key(&t.to_string())))
        .collect()
}

/// Why a change to the sign-in settings is refused.
#[derive(Debug)]
pub struct PolicyError(pub &'static str);

impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// Checks new auth_settings against the current config: approval does not
/// change while open access is (or turns) on.
pub fn check_auth_settings(
    config: &proto::DeviceConfig,
    new: &proto::AuthSettings,
) -> Result<(), PolicyError> {
    let old = config.auth_settings.unwrap_or_default();
    if (old.open_access || new.open_access) && new.approval_off != old.approval_off {
        return Err(PolicyError(
            "approval cannot change while open access is on",
        ));
    }
    Ok(())
}

/// Passwords stay as they are while open access is on.
fn check_password_change(config: &proto::DeviceConfig) -> Result<(), PolicyError> {
    if config.auth_settings.is_some_and(|a| a.open_access) {
        return Err(PolicyError(
            "turn off open access before changing passwords",
        ));
    }
    Ok(())
}

/// Set or replace `tier`'s login password. bcrypt takes ~100 ms by
/// design — call from spawn_blocking. The hash lives in the config
/// store, so persistence and the auth_passwords_state broadcast both
/// follow from `config::edit`.
pub fn set_password(tier: Tier, password: &str) -> eyre::Result<Result<(), PolicyError>> {
    if let Err(e) = check_password_change(&config::read()) {
        return Ok(Err(e));
    }
    let hash = bcrypt::hash(password, bcrypt::DEFAULT_COST).wrap_err("bcrypt failed")?;
    let mut outcome = Ok(());
    config::edit(|c| {
        // Checked again under the store's lock: it may have changed while
        // hashing.
        outcome = check_password_change(c);
        if outcome.is_ok() {
            c.system
                .get_or_insert_default()
                .passwords
                .get_or_insert_default()
                .bcrypt_hashes
                .insert(tier.to_string(), hash);
        }
    });
    Ok(outcome)
}

/// Remove `tier`'s login password, disabling password login for that
/// tier. Idempotent. Tokens the password already minted stay valid.
/// Refused under open access.
pub fn delete_password(tier: Tier) -> Result<(), PolicyError> {
    let mut outcome = Ok(());
    config::edit(|c| {
        outcome = check_password_change(c);
        if outcome.is_err() {
            return;
        }
        if let Some(passwords) = c.system.as_mut().and_then(|s| s.passwords.as_mut()) {
            passwords.bcrypt_hashes.remove(&tier.to_string());
        }
    });
    outcome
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
/// that tier's login. bcrypt takes ~100 ms by design — call from
/// spawn_blocking.
pub fn check_password(password: &str) -> Option<Tier> {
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
/// `method` is how it was granted: open access's tokens are revoked again
/// when that is turned off.
pub fn mint(tier: Tier, name: &str, method: proto::LoginMethod) -> String {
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
        login_method: method.into(),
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
    revoke_where(|t| t.token_sha256 == token_sha256) > 0
}

/// Revokes every token open access granted (it was turned off): their
/// sessions end at once. Returns how many there were.
pub fn revoke_open_access_tokens() -> usize {
    let revoked = revoke_where(|t| t.login_method() == proto::LoginMethod::OpenAccess);
    if revoked > 0 {
        tracing::info!("open access off: revoked the {revoked} token(s) it granted");
    }
    revoked
}

/// Removes the matching tokens, ends their sessions, and rewrites the store
/// when any matched.
fn revoke_where(matches: impl Fn(&proto::AccessToken) -> bool) -> usize {
    let store = store();
    let mut tokens = store.tokens.lock().unwrap();
    let before = tokens.len();
    tokens.retain(|t| {
        let keep = !matches(&t.token);
        if !keep {
            t.revoked.cancel();
        }
        keep
    });
    let revoked = before - tokens.len();
    if revoked > 0 {
        let text: String = tokens.iter().map(|t| line(&t.token) + "\n").collect();
        if let Err(e) = config::atomic_write(&store.path, text.as_bytes()) {
            tracing::error!("failed to rewrite token store: {e}");
        }
    }
    revoked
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

#[cfg(test)]
mod token_tests {
    use super::*;
    use proto::LoginMethod;

    /// The only test that installs the process-wide store.
    #[test]
    fn login_method_is_stored_and_open_access_tokens_revoked() {
        let path = std::env::temp_dir().join(format!("lk-tokens-{}.jsonl", std::process::id()));
        // As released versions wrote them: no login method.
        let old = sha256_hex("lk1_old");
        std::fs::write(
            &path,
            format!("{{\"token_sha256\":\"{old}\",\"tier\":\"full\",\"name\":\"old\"}}\n"),
        )
        .unwrap();
        let tokens = parse(&std::fs::read_to_string(&path).unwrap(), &path);
        assert!(STORE
            .set(Store {
                tokens: Mutex::new(tokens),
                path: path.clone(),
            })
            .is_ok());

        let hash = |method| sha256_hex(&mint(Tier::Full, "test", method));
        hash(LoginMethod::OpenAccess);
        let approval = hash(LoginMethod::Approval);
        let password = hash(LoginMethod::Password);

        assert_eq!(revoke_open_access_tokens(), 1);
        // What a restart reads back.
        let left = parse(&std::fs::read_to_string(&path).unwrap(), &path);
        std::fs::remove_file(&path).unwrap();
        let left: Vec<_> = left
            .iter()
            .map(|t| (t.token.token_sha256.clone(), t.token.login_method()))
            .collect();
        assert_eq!(
            left,
            [
                (old, LoginMethod::Unspecified),
                (approval, LoginMethod::Approval),
                (password, LoginMethod::Password),
            ]
        );
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    fn config(passwords: &[&str], settings: proto::AuthSettings) -> proto::DeviceConfig {
        proto::DeviceConfig {
            system: Some(proto::SystemConfig {
                passwords: Some(proto::AuthPasswords {
                    bcrypt_hashes: passwords
                        .iter()
                        .map(|t| (t.to_string(), "hash".to_string()))
                        .collect(),
                }),
                ..Default::default()
            }),
            auth_settings: Some(settings),
            ..Default::default()
        }
    }

    fn settings(open_access: bool, approval_off: bool) -> proto::AuthSettings {
        proto::AuthSettings {
            open_access,
            approval_off,
        }
    }

    #[test]
    fn every_method_can_be_off() {
        let approval = config(&[], settings(false, false));
        assert!(check_auth_settings(&approval, &settings(false, true)).is_ok());
        assert!(!sign_in_of(&approval).none_enabled());
        assert!(sign_in_of(&config(&[], settings(false, true))).none_enabled());
        assert!(!sign_in_of(&config(&["control"], settings(false, true))).none_enabled());
        assert!(!sign_in_of(&config(&[], settings(true, true))).none_enabled());
    }

    #[test]
    fn approval_stays_under_open_access() {
        let on = config(&["full"], settings(true, false));
        assert!(check_auth_settings(&on, &settings(true, true)).is_err());
        // Turning open access off brings back the approval set before.
        assert!(check_auth_settings(&on, &settings(false, false)).is_ok());
        let off = config(&["full"], settings(false, false));
        assert!(check_auth_settings(&off, &settings(true, true)).is_err());
        assert!(check_auth_settings(&off, &settings(true, false)).is_ok());
    }

    #[test]
    fn passwords_stay_under_open_access() {
        assert!(check_password_change(&config(&[], settings(true, false))).is_err());
        assert!(check_password_change(&config(&[], settings(false, false))).is_ok());
    }
}
