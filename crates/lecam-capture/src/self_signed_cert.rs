//! Pure-Rust self-signed X.509 v3 ECDSA P-256 TLS certificate generator (zero `openssl` binary).
//!
//! Generates a standards-compliant 365-day local HTTPS certificate with `subjectAltName`
//! (`DNS:localhost`, `IP:127.0.0.1`, plus optional LAN IPv4) using `ring` (already bundled by
//! `rustls`). Keeping validity <= 365 days satisfies iOS Safari's strict 825-day TLS policy on
//! Windows, macOS, and Linux out of the box.

use std::{
    net::Ipv4Addr,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, anyhow};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};

/// Generates `(cert_pem, pkcs8_key_pem)` for a local self-signed HTTPS certificate valid for
/// `localhost`, `127.0.0.1`, and `lan_ip` (if present).
pub fn generate_self_signed_cert_pem(lan_ip: Option<Ipv4Addr>) -> Result<(String, String)> {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| anyhow!("failed generating ECDSA P-256 keypair"))?;
    let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
        .map_err(|_| anyhow!("failed loading generated ECDSA P-256 keypair"))?;

    let mut serial = [0u8; 8];
    rng.fill(&mut serial)
        .map_err(|_| anyhow!("failed generating certificate serial"))?;
    serial[0] &= 0x7F; // positive ASN.1 INTEGER
    if serial.iter().all(|&b| b == 0) {
        serial[7] = 1;
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1_735_689_600, |d| d.as_secs());
    let not_before = format_utc_time(now.saturating_sub(86_400));
    // 365-day validity complies with Apple iOS Safari's <= 825-day certificate lifetime rule.
    let not_after = format_utc_time(now + 365 * 86_400);

    // OID 1.2.840.10045.4.3.2 (ecdsa-with-SHA256)
    let sig_alg = der_seq(&der_oid(&[1, 2, 840, 10045, 4, 3, 2]));

    // Subject / Issuer: CN=LeCam Phone Link (OID 2.5.4.3)
    let cn_atv = der_seq(&concat(&[
        der_oid(&[2, 5, 4, 3]),
        der_utf8_string("LeCam Phone Link"),
    ]));
    let name = der_seq(&der_set(&cn_atv));

    let validity = der_seq(&concat(&[
        der_utc_time(&not_before),
        der_utc_time(&not_after),
    ]));

    // SubjectPublicKeyInfo: id-ecPublicKey (1.2.840.10045.2.1) + prime256v1 (1.2.840.10045.3.1.7)
    let spki_alg = der_seq(&concat(&[
        der_oid(&[1, 2, 840, 10045, 2, 1]),
        der_oid(&[1, 2, 840, 10045, 3, 1, 7]),
    ]));
    let spki = der_seq(&concat(&[
        spki_alg,
        der_bit_string(key_pair.public_key().as_ref()),
    ]));

    // Extensions: BasicConstraints, KeyUsage, ExtKeyUsage(serverAuth), SubjectAltName
    let ext_bc = der_ext(&[2, 5, 29, 19], true, &der_seq(&[])); // CA:FALSE
    let ext_ku = der_ext(
        &[2, 5, 29, 15],
        true,
        &der_bit_string_with_unused(&[0x80], 7),
    ); // digitalSignature
    let ext_eku = der_ext(
        &[2, 5, 29, 37],
        false,
        &der_seq(&der_oid(&[1, 3, 6, 1, 5, 5, 7, 3, 1])), // id-kp-serverAuth
    );

    let mut san_entries = Vec::new();
    // [2] dNSName "localhost"
    san_entries.extend_from_slice(&der_tlv(0x82, b"localhost"));
    // [7] iPAddress 127.0.0.1
    san_entries.extend_from_slice(&der_tlv(0x87, &[127, 0, 0, 1]));
    if let Some(ip) = lan_ip
        && ip != Ipv4Addr::LOCALHOST
    {
        san_entries.extend_from_slice(&der_tlv(0x87, &ip.octets()));
    }
    let ext_san = der_ext(&[2, 5, 29, 17], false, &der_seq(&san_entries));

    let extensions_seq = der_seq(&concat(&[ext_bc, ext_ku, ext_eku, ext_san]));
    let extensions_tagged = der_tlv(0xA3, &extensions_seq);

    // TBSCertificate
    let version = der_tlv(0xA0, &der_int(&[2])); // v3
    let tbs = der_seq(&concat(&[
        version,
        der_int(&serial),
        sig_alg.clone(),
        name.clone(),
        validity,
        name,
        spki,
        extensions_tagged,
    ]));

    let sig = key_pair
        .sign(&rng, &tbs)
        .map_err(|_| anyhow!("failed signing self-signed certificate"))?;

    let cert_der = der_seq(&concat(&[tbs, sig_alg, der_bit_string(sig.as_ref())]));

    let cert_pem = encode_pem("CERTIFICATE", &cert_der);
    let key_pem = encode_pem("PRIVATE KEY", pkcs8.as_ref());
    Ok((cert_pem, key_pem))
}

fn encode_pem(label: &str, der: &[u8]) -> String {
    let b64 = B64.encode(der);
    let mut out = String::with_capacity(b64.len() + 96);
    out.push_str("-----BEGIN ");
    out.push_str(label);
    out.push_str("-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str("-----END ");
    out.push_str(label);
    out.push_str("-----\n");
    out
}

fn concat(parts: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = parts.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

fn der_tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len() + 6);
    out.push(tag);
    let len = value.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xFFFF {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xFF) as u8);
    } else {
        out.push(0x83);
        out.push((len >> 16) as u8);
        out.push(((len >> 8) & 0xFF) as u8);
        out.push((len & 0xFF) as u8);
    }
    out.extend_from_slice(value);
    out
}

fn der_seq(body: &[u8]) -> Vec<u8> {
    der_tlv(0x30, body)
}

fn der_set(body: &[u8]) -> Vec<u8> {
    der_tlv(0x31, body)
}

fn der_int(bytes: &[u8]) -> Vec<u8> {
    let mut i = 0;
    while i + 1 < bytes.len() && bytes[i] == 0 {
        i += 1;
    }
    let slice = &bytes[i..];
    if slice[0] & 0x80 != 0 {
        let mut padded = Vec::with_capacity(slice.len() + 1);
        padded.push(0);
        padded.extend_from_slice(slice);
        der_tlv(0x02, &padded)
    } else {
        der_tlv(0x02, slice)
    }
}

fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    der_bit_string_with_unused(bytes, 0)
}

fn der_bit_string_with_unused(bytes: &[u8], unused_bits: u8) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 1);
    body.push(unused_bits);
    body.extend_from_slice(bytes);
    der_tlv(0x03, &body)
}

fn der_utf8_string(s: &str) -> Vec<u8> {
    der_tlv(0x0C, s.as_bytes())
}

fn der_utc_time(s: &str) -> Vec<u8> {
    der_tlv(0x17, s.as_bytes())
}

fn der_oid(arcs: &[u32]) -> Vec<u8> {
    let mut body = Vec::new();
    body.push((arcs[0] * 40 + arcs[1]) as u8);
    for &arc in &arcs[2..] {
        let mut v = arc;
        let mut enc = [0u8; 5];
        let mut n = 0usize;
        enc[0] = (v & 0x7F) as u8;
        v >>= 7;
        n += 1;
        while v > 0 {
            enc[n] = ((v & 0x7F) as u8) | 0x80;
            v >>= 7;
            n += 1;
        }
        for b in enc[..n].iter().rev() {
            body.push(*b);
        }
    }
    der_tlv(0x06, &body)
}

fn der_ext(oid: &[u32], critical: bool, value_der: &[u8]) -> Vec<u8> {
    let mut parts = vec![der_oid(oid)];
    if critical {
        parts.push(der_tlv(0x01, &[0xFF]));
    }
    parts.push(der_tlv(0x04, value_der));
    der_seq(&concat(&parts))
}

fn format_utc_time(unix_secs: u64) -> String {
    let day_secs = (unix_secs % 86_400) as u32;
    let hour = day_secs / 3600;
    let min = (day_secs % 3600) / 60;
    let sec = day_secs % 60;

    let z = (unix_secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + i64::from(m <= 2)) % 100;
    format!("{year:02}{m:02}{d:02}{hour:02}{min:02}{sec:02}Z")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

    use super::*;

    #[test]
    #[allow(deprecated)]
    fn generates_valid_rustls_self_signed_cert_without_openssl() {
        let (cert_pem, key_pem) =
            generate_self_signed_cert_pem(Some(Ipv4Addr::new(192, 168, 1, 50)))
                .expect("generate pure-rust cert");

        let cert = CertificateDer::from_pem_slice(cert_pem.as_bytes()).expect("parse cert pem");
        let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).expect("parse key pem");
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .expect("rustls accepts generated ECDSA P-256 cert + key");
        assert!(cfg.alpn_protocols.is_empty());
    }
}
