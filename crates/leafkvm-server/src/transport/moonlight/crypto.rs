// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenSSL-backed cryptography and certificate helpers for the Moonlight host.

use std::path::Path;

use color_eyre::eyre::{self, WrapErr as _};
use openssl::asn1::Asn1Time;
use openssl::bn::{BigNum, MsbOption};
use openssl::hash::MessageDigest;
use openssl::pkey::PKey;
use openssl::rsa::Rsa;
use openssl::sign::{Signer, Verifier};
use openssl::symm::{Cipher, Crypter, Mode};
use openssl::x509::extension::{BasicConstraints, KeyUsage};
use openssl::x509::{X509NameBuilder, X509Ref, X509};
use sha2::{Digest as _, Sha256};
use tracing::info;

/// Load or generate the persistent Moonlight host certificate and private key
/// under `<dir>/cert.pem` and `<dir>/key.pem`.
pub(crate) fn ensure_host_cert(dir: &Path) -> eyre::Result<(String, String)> {
    std::fs::create_dir_all(dir)
        .wrap_err_with(|| format!("failed to create moonlight dir {}", dir.display()))?;
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    if let (Ok(cert), Ok(key)) = (
        std::fs::read_to_string(&cert_path),
        std::fs::read_to_string(&key_path),
    ) {
        if X509::from_pem(cert.as_bytes()).is_ok()
            && PKey::private_key_from_pem(key.as_bytes()).is_ok()
        {
            return Ok((cert, key));
        }
    }

    info!("generating persistent 2048-bit RSA certificate for Moonlight host");
    let rsa = Rsa::generate(2048)?;
    let pkey = PKey::from_rsa(rsa)?;

    let mut builder = X509::builder()?;
    builder.set_version(2)?;

    let mut serial = BigNum::new()?;
    serial.rand(128, MsbOption::MAYBE_ZERO, false)?;
    let serial = serial.to_asn1_integer()?;
    builder.set_serial_number(&serial)?;

    let not_before = Asn1Time::days_from_now(0)?;
    let not_after = Asn1Time::days_from_now(3650)?;
    builder.set_not_before(&not_before)?;
    builder.set_not_after(&not_after)?;

    let mut name = X509NameBuilder::new()?;
    name.append_entry_by_text("CN", "NVIDIA GameStream Client")?;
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
    builder.sign(&pkey, MessageDigest::sha256())?;
    let cert = builder.build();

    let cert_pem = String::from_utf8(cert.to_pem()?)?;
    let key_pem = String::from_utf8(pkey.private_key_to_pem_pkcs8()?)?;

    crate::config::atomic_write(&cert_path, cert_pem.as_bytes())
        .wrap_err("failed to persist moonlight cert.pem")?;
    crate::config::atomic_write(&key_path, key_pem.as_bytes())
        .wrap_err("failed to persist moonlight key.pem")?;

    Ok((cert_pem, key_pem))
}

/// Deterministic UUID v4-formatted host ID derived from a device-unique seed.
pub(crate) fn deterministic_uuid(seed: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"leafkvm-moonlight-host-id:");
    h.update(seed.as_bytes());
    let digest = h.finalize();
    let mut b = [0u8; 16];
    b.copy_from_slice(&digest[..16]);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        b[0], b[1], b[2], b[3],
        b[4], b[5],
        b[6], b[7],
        b[8], b[9],
        b[10], b[11], b[12], b[13], b[14], b[15],
    )
}

pub(crate) fn aes_encrypt_ecb(data: &[u8], key: &[u8; 16]) -> Result<Vec<u8>, String> {
    if !data.len().is_multiple_of(16) {
        return Err(format!(
            "AES-ECB input length {} is not a multiple of 16",
            data.len()
        ));
    }
    let mut crypter = Crypter::new(Cipher::aes_128_ecb(), Mode::Encrypt, key, None)
        .map_err(|e| format!("openssl aes-128-ecb init: {e}"))?;
    crypter.pad(false);
    let mut out = vec![0u8; data.len() + 16];
    let mut count = crypter
        .update(data, &mut out)
        .map_err(|e| format!("openssl aes-128-ecb update: {e}"))?;
    count += crypter
        .finalize(&mut out[count..])
        .map_err(|e| format!("openssl aes-128-ecb finalize: {e}"))?;
    out.truncate(count);
    Ok(out)
}

pub(crate) fn aes_decrypt_ecb(data: &[u8], key: &[u8; 16]) -> Result<Vec<u8>, String> {
    if !data.len().is_multiple_of(16) {
        return Err(format!(
            "AES-ECB input length {} is not a multiple of 16",
            data.len()
        ));
    }
    let mut crypter = Crypter::new(Cipher::aes_128_ecb(), Mode::Decrypt, key, None)
        .map_err(|e| format!("openssl aes-128-ecb init: {e}"))?;
    crypter.pad(false);
    let mut out = vec![0u8; data.len() + 16];
    let mut count = crypter
        .update(data, &mut out)
        .map_err(|e| format!("openssl aes-128-ecb update: {e}"))?;
    count += crypter
        .finalize(&mut out[count..])
        .map_err(|e| format!("openssl aes-128-ecb finalize: {e}"))?;
    out.truncate(count);
    Ok(out)
}

/// Encrypt `data` in-place with AES-128-GCM and return the 16-byte authentication tag.
pub(crate) fn aes_gcm_encrypt_in_place_detached(
    key: &[u8; 16],
    iv: &[u8; 12],
    data: &mut [u8],
) -> Result<[u8; 16], String> {
    let mut tag = [0u8; 16];
    let ct = openssl::symm::encrypt_aead(Cipher::aes_128_gcm(), key, Some(iv), b"", data, &mut tag)
        .map_err(|e| format!("openssl aes-128-gcm encrypt: {e}"))?;
    data.copy_from_slice(&ct);
    Ok(tag)
}

/// Encrypt `data` with AES-128-CBC (PKCS#7 padded) — used for Moonlight audio encryption.
#[allow(dead_code)]
pub(crate) fn aes_cbc_encrypt(
    data: &[u8],
    key: &[u8; 16],
    iv: &[u8; 16],
) -> Result<Vec<u8>, String> {
    openssl::symm::encrypt(Cipher::aes_128_cbc(), key, Some(iv), data)
        .map_err(|e| format!("openssl aes-128-cbc encrypt: {e}"))
}

pub(crate) fn rsa_sign_sha256(data: &[u8], key_pem: &str) -> Result<Vec<u8>, String> {
    let pkey = PKey::private_key_from_pem(key_pem.as_bytes())
        .map_err(|e| format!("parse private key PEM: {e}"))?;
    let mut signer = Signer::new(MessageDigest::sha256(), &pkey)
        .map_err(|e| format!("create RSA signer: {e}"))?;
    signer
        .update(data)
        .map_err(|e| format!("RSA signer update: {e}"))?;
    signer
        .sign_to_vec()
        .map_err(|e| format!("RSA sign_to_vec: {e}"))
}

pub(crate) fn rsa_verify_sha256(
    cert_pem: &str,
    data: &[u8],
    signature: &[u8],
) -> Result<(), String> {
    let cert =
        X509::from_pem(cert_pem.as_bytes()).map_err(|e| format!("parse client cert PEM: {e}"))?;
    let pubkey = cert
        .public_key()
        .map_err(|e| format!("extract client public key: {e}"))?;
    let mut verifier = Verifier::new(MessageDigest::sha256(), &pubkey)
        .map_err(|e| format!("create RSA verifier: {e}"))?;
    verifier
        .update(data)
        .map_err(|e| format!("RSA verifier update: {e}"))?;
    let ok = verifier
        .verify(signature)
        .map_err(|e| format!("RSA verify: {e}"))?;
    if ok {
        Ok(())
    } else {
        Err("client RSA signature verification failed".to_string())
    }
}

pub(crate) fn extract_cert_signature(cert_pem: &str) -> Result<Vec<u8>, String> {
    let cert = X509::from_pem(cert_pem.as_bytes()).map_err(|e| format!("parse cert PEM: {e}"))?;
    Ok(cert.signature().as_slice().to_vec())
}

pub(crate) fn cert_pem_fingerprint(cert_pem: &str) -> Option<String> {
    let cert = X509::from_pem(cert_pem.as_bytes()).ok()?;
    x509_fingerprint(&cert).ok()
}

pub(crate) fn x509_fingerprint(cert: &X509Ref) -> Result<String, String> {
    let digest = cert
        .digest(MessageDigest::sha256())
        .map_err(|e| format!("x509 digest: {e}"))?;
    Ok(hex::encode(digest.as_ref()))
}

/// Decrypt AES-128-GCM ciphertext with a detached 16-byte tag (Moonlight control channel).
pub(crate) fn aes_gcm_decrypt_detached(
    key: &[u8; 16],
    iv: &[u8; 12],
    tag: &[u8; 16],
    ciphertext: &[u8],
) -> Result<Vec<u8>, String> {
    openssl::symm::decrypt_aead(Cipher::aes_128_gcm(), key, Some(iv), b"", ciphertext, tag)
        .map_err(|e| format!("openssl aes-128-gcm decrypt: {e}"))
}
