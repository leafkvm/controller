// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The TLS material behind the HTTPS listener: two PEM files per source in
//! the config directory. None of it is part of the config message or the
//! property system, and none of it is ever sent to clients.
//!
//!   - CUSTOM: the pair uploaded by the set_tls_certificate request
//!     (`tls_cert.pem` / `tls_key.pem`).
//!   - SELF_SIGNED: a pair generated here on first use and kept
//!     (`tls_self_signed_cert.pem` / `tls_self_signed_key.pem`), so the
//!     fingerprint a browser was told to trust survives a reboot. It is
//!     reissued when it no longer names the device's hostname (a rename,
//!     or the config card moved to another board).
//!
//! The two sources never share a file, and only the SELF_SIGNED pair is
//! ever written without a client asking: the CUSTOM pair has one writer,
//! [`set`].
//!
//! `DeviceConfig.tls.mode` picks between them; [`material`] resolves the
//! mode to the bytes the listener should be serving right now.

use std::sync::LazyLock;

use color_eyre::eyre::{self, WrapErr as _};
use leafkvm_common::proto;
use openssl::asn1::Asn1Time;
use openssl::bn::{BigNum, MsbOption};
use openssl::hash::MessageDigest;
use openssl::pkey::PKey;
use openssl::rsa::Rsa;
use openssl::x509::extension::{BasicConstraints, KeyUsage, SubjectAlternativeName};
use openssl::x509::{X509NameBuilder, X509};
use tokio::sync::watch;
use tracing::{error, info, warn};

/// Bumped whenever the stored custom pair changes. The HTTPS listener
/// watches it and reloads without dropping the port; the TLS *mode* is a
/// config field, so a mode change arrives on the config watch instead.
static CHANGED: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::channel(0).0);

pub fn subscribe() -> watch::Receiver<u64> {
    CHANGED.subscribe()
}

/// Whether a custom pair is stored. Gates setting tls mode = CUSTOM.
pub fn present() -> bool {
    crate::config::tls_cert_path().is_file() && crate::config::tls_key_path().is_file()
}

pub fn set(certificate: &str, private_key: &str) -> eyre::Result<()> {
    validate(certificate, private_key)?;
    crate::config::atomic_write(&crate::config::tls_cert_path(), certificate.as_bytes())
        .wrap_err("failed to store certificate")?;
    crate::config::atomic_write(&crate::config::tls_key_path(), private_key.as_bytes())
        .wrap_err("failed to store private key")?;
    CHANGED.send_modify(|generation| *generation += 1);
    Ok(())
}

/// Parse the pair with the TLS stack and check that the key belongs to the
/// certificate, so a pair that would break the HTTPS listener is refused at
/// upload time rather than at the next bind.
fn validate(certificate: &str, private_key: &str) -> eyre::Result<()> {
    let cert = X509::from_pem(certificate.as_bytes())
        .wrap_err("certificate is not a valid PEM certificate")?;
    let key = PKey::private_key_from_pem(private_key.as_bytes())
        .wrap_err("private key is not a valid PEM private key")?;
    let cert_key = cert
        .public_key()
        .wrap_err("certificate has no usable public key")?;
    if !cert_key.public_eq(&key) {
        return Err(eyre::eyre!(
            "the private key does not match the certificate"
        ));
    }
    Ok(())
}

pub fn load() -> eyre::Result<Option<(String, String)>> {
    let (cert_path, key_path) = (
        crate::config::tls_cert_path(),
        crate::config::tls_key_path(),
    );
    if !cert_path.is_file() || !key_path.is_file() {
        return Ok(None);
    }
    let cert = std::fs::read_to_string(&cert_path)
        .wrap_err_with(|| format!("failed to read {}", cert_path.display()))?;
    let key = std::fs::read_to_string(&key_path)
        .wrap_err_with(|| format!("failed to read {}", key_path.display()))?;
    Ok(Some((cert, key)))
}

/// Whether the mode leaves HTTPS on: what the sign-in page can know without
/// reading the files. A failed self-signed setup still counts as on.
pub fn https_enabled() -> bool {
    let mode = crate::config::read().tls.as_ref().map_or(0, |tls| tls.mode);
    match proto::TlsMode::try_from(mode).unwrap_or(proto::TlsMode::Disabled) {
        proto::TlsMode::Disabled => false,
        proto::TlsMode::Custom => present(),
        proto::TlsMode::SelfSigned => true,
    }
}

/// The PEM pair the HTTPS listener should be serving right now, or None
/// when TLS is off — either because the mode says so, or because the
/// configured source has nothing usable, which is logged here and leaves
/// the listener down rather than taking the daemon with it.
///
/// Blocking: reads files and, on the first SELF_SIGNED use, generates an
/// RSA key. Call it off the async workers.
pub fn material() -> Option<(Vec<u8>, Vec<u8>)> {
    let mode = crate::config::read().tls.as_ref().map_or(0, |tls| tls.mode);
    match proto::TlsMode::try_from(mode).unwrap_or(proto::TlsMode::Disabled) {
        proto::TlsMode::Disabled => None,
        proto::TlsMode::Custom => match load() {
            Ok(Some((cert, key))) => Some((cert.into_bytes(), key.into_bytes())),
            Ok(None) => {
                warn!("TLS mode is CUSTOM but no certificate is stored; HTTPS stays down");
                None
            }
            Err(e) => {
                error!("failed to read the custom TLS pair: {e:#}");
                None
            }
        },
        proto::TlsMode::SelfSigned => self_signed()
            .inspect_err(|e| error!("failed to obtain a self-signed certificate: {e:#}"))
            .ok(),
    }
}

/// The persisted self-signed pair, generating and storing it on first use.
/// Both files must be readable or the pair is reissued — half a pair is no
/// pair — and so is a pair issued for another hostname.
fn self_signed() -> eyre::Result<(Vec<u8>, Vec<u8>)> {
    let cert_path = crate::config::tls_self_signed_cert_path();
    let key_path = crate::config::tls_self_signed_key_path();
    let hostname = crate::config::hostname(crate::config::read().network.as_ref());
    if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
        if names_host(&cert, &hostname) {
            return Ok((cert, key));
        }
        info!("the stored self-signed TLS certificate is not for {hostname}");
    }

    info!("generating a self-signed TLS certificate for {hostname}");
    let (cert, key) = generate_self_signed(&hostname)?;
    // Persisting is best-effort: an unwritable config dir costs a new
    // fingerprint on every boot, not HTTPS.
    let stored = crate::config::atomic_write(&cert_path, &cert)
        .and_then(|()| crate::config::atomic_write(&key_path, &key));
    if let Err(e) = stored {
        warn!("failed to store the self-signed pair, it will be reissued next boot: {e}");
    }
    Ok((cert, key))
}

fn names_host(cert_pem: &[u8], hostname: &str) -> bool {
    X509::from_pem(cert_pem)
        .ok()
        .and_then(|cert| cert.subject_alt_names())
        .is_some_and(|names| names.iter().any(|name| name.dnsname() == Some(hostname)))
}

/// A 10-year self-signed RSA certificate for this device.
///
/// The SANs cover the loopback and the device's hostname (which is also
/// how mDNS names it); [`self_signed`] reissues the pair when that changes.
fn generate_self_signed(hostname: &str) -> eyre::Result<(Vec<u8>, Vec<u8>)> {
    let rsa = Rsa::generate(2048)?;
    let pkey = PKey::from_rsa(rsa)?;

    let mut builder = X509::builder()?;
    builder.set_version(2)?; // X.509 v3 (0-indexed)

    let mut serial = BigNum::new()?;
    serial.rand(128, MsbOption::MAYBE_ZERO, false)?;
    let serial = serial.to_asn1_integer()?;
    builder.set_serial_number(&serial)?;

    let not_before = Asn1Time::days_from_now(0)?;
    let not_after = Asn1Time::days_from_now(3650)?;
    builder.set_not_before(&not_before)?;
    builder.set_not_after(&not_after)?;

    let mut name = X509NameBuilder::new()?;
    name.append_entry_by_text("O", "LeafKVM")?;
    name.append_entry_by_text("CN", hostname)?;
    let name = name.build();
    builder.set_subject_name(&name)?;
    builder.set_issuer_name(&name)?;

    builder.set_pubkey(&pkey)?;
    builder.append_extension(BasicConstraints::new().critical().ca().build()?)?;
    builder.append_extension(
        KeyUsage::new()
            .digital_signature()
            .key_encipherment()
            .key_cert_sign()
            .build()?,
    )?;
    // Required by every current browser — a certificate with only a CN is
    // rejected outright.
    builder.append_extension(
        SubjectAlternativeName::new()
            .dns("localhost")
            .dns(hostname)
            .dns(&format!("{hostname}.local"))
            .ip("127.0.0.1")
            .build(&builder.x509v3_context(None, None))?,
    )?;

    builder.sign(&pkey, MessageDigest::sha256())?;
    let certificate = builder.build();

    Ok((certificate.to_pem()?, pkey.private_key_to_pem_pkcs8()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_accepts_a_matching_pair_and_rejects_the_rest() {
        let (cert, key) = generate_self_signed("leafkvm-test").unwrap();
        let (_, other_key) = generate_self_signed("leafkvm-test").unwrap();
        let cert = String::from_utf8(cert).unwrap();
        let key = String::from_utf8(key).unwrap();
        let other_key = String::from_utf8(other_key).unwrap();

        validate(&cert, &key).unwrap();
        assert!(validate(&cert, &other_key).is_err());
        assert!(validate("-----BEGIN CERTIFICATE----- nope", &key).is_err());
    }

    #[test]
    fn names_host_reads_the_generated_sans() {
        let (cert, _) = generate_self_signed("leafkvm-test").unwrap();
        assert!(names_host(&cert, "leafkvm-test"));
        assert!(!names_host(&cert, "leafkvm-other"));
        assert!(!names_host(b"not a certificate", "leafkvm-test"));
    }

    /// axum-server has to accept what we generate, or HTTPS comes up only
    /// to fail at the first handshake.
    #[test]
    fn generated_pair_loads_into_the_tls_stack() {
        let (cert, key) = generate_self_signed("leafkvm-test").unwrap();
        axum_server::tls_openssl::OpenSSLConfig::from_pem(&cert, &key).unwrap();
    }
}
