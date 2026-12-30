//! A small DER writer for the software authenticator's test certificates.

pub fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = body.len();
    if n < 0x80 {
        out.push(n as u8);
    } else if n < 0x100 {
        out.extend_from_slice(&[0x81, n as u8]);
    } else {
        out.extend_from_slice(&[0x82, (n >> 8) as u8, n as u8]);
    }
    out.extend_from_slice(body);
    out
}

pub fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

pub fn set(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x31, &parts.concat())
}

pub fn int(v: u64) -> Vec<u8> {
    let mut b: Vec<u8> = v.to_be_bytes().to_vec();
    while b.len() > 1 && b[0] == 0 && b[1] & 0x80 == 0 {
        b.remove(0);
    }
    if b[0] & 0x80 != 0 {
        b.insert(0, 0);
    }
    tlv(0x02, &b)
}

pub fn oid(dotted: &str) -> Vec<u8> {
    let arcs: Vec<u64> = dotted.split('.').map(|a| a.parse().unwrap()).collect();
    let mut body = vec![(arcs[0] * 40 + arcs[1]) as u8];
    for &a in &arcs[2..] {
        let mut chunk = vec![(a & 0x7f) as u8];
        let mut v = a >> 7;
        while v > 0 {
            chunk.insert(0, (v & 0x7f) as u8 | 0x80);
            v >>= 7;
        }
        body.extend(chunk);
    }
    tlv(0x06, &body)
}

pub fn utf8(s: &str) -> Vec<u8> {
    tlv(0x0c, s.as_bytes())
}

pub fn bits(b: &[u8]) -> Vec<u8> {
    let mut body = vec![0u8];
    body.extend_from_slice(b);
    tlv(0x03, &body)
}

pub fn octets(b: &[u8]) -> Vec<u8> {
    tlv(0x04, b)
}

pub fn boolean(v: bool) -> Vec<u8> {
    tlv(0x01, &[if v { 0xff } else { 0 }])
}

pub fn explicit(n: u8, body: &[u8]) -> Vec<u8> {
    tlv(0xa0 | n, body)
}

/// A Name of (attribute OID, UTF8 value) pairs, one per RDN.
pub fn name(attrs: &[(&str, &str)]) -> Vec<u8> {
    seq(&attrs
        .iter()
        .map(|(o, v)| set(&[seq(&[oid(o), utf8(v)])]))
        .collect::<Vec<_>>())
}

/// An extension: OID, critical flag, value.
pub fn ext(o: &str, critical: bool, value: &[u8]) -> Vec<u8> {
    let mut parts = vec![oid(o)];
    if critical {
        parts.push(boolean(true));
    }
    parts.push(octets(value));
    seq(&parts)
}

pub const ECDSA_SHA256: &str = "1.2.840.10045.4.3.2";

/// A P-256 SubjectPublicKeyInfo for an uncompressed point.
pub fn spki_p256(point: &[u8]) -> Vec<u8> {
    seq(&[
        seq(&[oid("1.2.840.10045.2.1"), oid("1.2.840.10045.3.1.7")]),
        bits(point),
    ])
}

/// The to-be-signed part of a certificate.
pub fn tbs(serial: u64, issuer: &[u8], subject: &[u8], spki: &[u8], exts: &[Vec<u8>]) -> Vec<u8> {
    let validity = seq(&[tlv(0x17, b"200101000000Z"), tlv(0x18, b"99991231235959Z")]);
    let mut parts = vec![
        explicit(0, &int(2)),
        int(serial),
        seq(&[oid(ECDSA_SHA256)]),
        issuer.to_vec(),
        validity,
        subject.to_vec(),
        spki.to_vec(),
    ];
    if !exts.is_empty() {
        parts.push(explicit(3, &seq(exts)));
    }
    seq(&parts)
}

/// A certificate from its TBS and the issuer's signature over it.
pub fn cert(tbs: &[u8], sig: &[u8]) -> Vec<u8> {
    seq(&[tbs.to_vec(), seq(&[oid(ECDSA_SHA256)]), bits(sig)])
}
