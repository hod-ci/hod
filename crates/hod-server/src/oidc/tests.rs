use super::*;

/// DER for `SEQUENCE { INTEGER n, INTEGER e }`, the way PKCS#1 writes it:
/// a zero byte in front of an integer whose top bit is set.
fn pkcs1(n: &[u8], e: &[u8]) -> Vec<u8> {
    fn int(v: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        if v[0] & 0x80 != 0 {
            body.push(0);
        }
        body.extend_from_slice(v);
        tlv(0x02, &body)
    }
    fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = u16::try_from(body.len()).unwrap().to_be_bytes();
        match body.len() {
            0..0x80 => out.push(len[1]),
            0x80..0x100 => out.extend([0x81, len[1]]),
            _ => out.extend([0x82, len[0], len[1]]),
        }
        out.extend_from_slice(body);
        out
    }
    let mut seq = int(n);
    seq.extend(int(e));
    tlv(0x30, &seq)
}

/// RFC 7638, section 3.1: the example key and its thumbprint.
#[test]
fn the_kid_is_the_rfc_7638_thumbprint() {
    let n = "0vx7agoebGcQSuuPiLJXZptN9nndrQmbXEps2aiAFbWhM78LhWx4cbbfAAtVT86zwu1RK7aPFFxuhDR1L6tSoc_\
BJECPebWKRXjBZCiFV4n3oknjhMstn64tZ_2W-5JsGY4Hc5n9yBXArwl93lqt7_RN5w6Cf0h4QyQ5v-65YGjQR0_FDW2\
QvzqY368QQMicAtaSqzs8KJZgnYb9c7d0zgdAZHzu6qMQvRL5hajrn1n91CbOpbISD08qNLyrdkt-bFTWhAI4vMQFh6W\
eZu0fM4lFd2NcRwr3XPksINHaQ-G_xBniIqbw0Ls1jF44-csFCur-kEgU8awapJzKnqDKgw";
    let der = pkcs1(
        &URL_SAFE_NO_PAD.decode(n).unwrap(),
        &URL_SAFE_NO_PAD.decode("AQAB").unwrap(),
    );
    let jwk = jwk(&der).unwrap();
    assert_eq!(jwk["kid"], "NzbLsXh8uDCcd-6MNwXF4W_7noWXFZAfHkxZsRGC9Xs");
    assert_eq!(jwk["n"], n, "the modulus loses PKCS#1's sign byte");
    assert_eq!(jwk["e"], "AQAB");
    assert_eq!(jwk["kty"], "RSA");
    assert_eq!(jwk["use"], "sig");
    assert_eq!(jwk["alg"], "RS256");
}

#[test]
fn a_jwk_holds_no_private_member() {
    let pair = KeyPair::generate(KeySize::Rsa2048).unwrap();
    let jwk = jwk(pair.public_key().as_ref()).unwrap();
    let members: Vec<&String> = jwk.as_object().unwrap().keys().collect();
    assert_eq!(members.len(), 6, "{members:?}");
    for private in ["d", "p", "q", "dp", "dq", "qi", "oth", "k"] {
        assert!(jwk.get(private).is_none(), "{private}");
    }
    let n = URL_SAFE_NO_PAD.decode(jwk["n"].as_str().unwrap()).unwrap();
    assert_eq!(n.len(), 256, "2048 bits, no leading zero byte");
    assert_ne!(n[0], 0);
}

#[test]
fn malformed_public_keys_are_refused() {
    let good = pkcs1(&[0xc0, 1, 2], &[1, 0, 1]);
    assert!(rsa_public_parts(&good).is_some());
    for bad in [
        Vec::new(),
        vec![0x30],
        vec![0x30, 0x05, 0x02],
        // Trailing bytes after the sequence.
        [good.as_slice(), &[0]].concat(),
        // A negative modulus.
        vec![0x30, 0x06, 0x02, 0x01, 0x80, 0x02, 0x01, 0x03],
        // A length longer than the input.
        vec![0x30, 0x84, 0xff, 0xff, 0xff, 0xff],
    ] {
        assert!(rsa_public_parts(&bad).is_none(), "{bad:?}");
    }
}
