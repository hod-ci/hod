//! The name a connection asks for, from its first bytes: the TLS SNI of a
//! ClientHello, or an HTTP request's `Host`.

/// What the first bytes say so far.
#[derive(Debug, PartialEq, Eq)]
pub enum Peek {
    /// More bytes are needed.
    More,
    /// The name it asks for.
    Name(String),
    /// It names none: TLS without SNI (an IP literal, or ECH's outer name
    /// missing), or not TLS or HTTP at all.
    NoName,
}

/// The SNI of a TLS ClientHello at the start of `buf`.
pub fn sni(buf: &[u8]) -> Peek {
    // Record: type 22 (handshake), version, length.
    if buf.len() < 5 {
        return Peek::More;
    }
    if buf[0] != 22 {
        return Peek::NoName;
    }
    let len = usize::from(u16::from_be_bytes([buf[3], buf[4]]));
    if buf.len() < 5 + len {
        return Peek::More;
    }
    let name = (|| {
        // Handshake: type 1 (ClientHello), 3-byte length, version, random.
        let mut r = Reader(&buf[5..5 + len]);
        (r.u8()? == 1).then_some(())?;
        r.skip(3 + 2 + 32)?;
        let session = usize::from(r.u8()?);
        r.skip(session)?;
        let suites = usize::from(r.u16()?);
        r.skip(suites)?;
        let compression = usize::from(r.u8()?);
        r.skip(compression)?;
        let ext_len = usize::from(r.u16()?);
        let mut ext = Reader(r.take(ext_len)?);
        while !ext.0.is_empty() {
            let ty = ext.u16()?;
            let len = usize::from(ext.u16()?);
            let data = ext.take(len)?;
            if ty != 0 {
                continue;
            }
            // server_name: list length, then (type 0 = host_name, length, name).
            let mut sn = Reader(data);
            sn.u16()?;
            while !sn.0.is_empty() {
                let kind = sn.u8()?;
                let n = usize::from(sn.u16()?);
                let host = sn.take(n)?;
                if kind == 0 {
                    return std::str::from_utf8(host).ok().map(str::to_string);
                }
            }
        }
        None
    })();
    name.map_or(Peek::NoName, Peek::Name)
}

/// The `Host` of an HTTP/1 request at the start of `buf`, its port left
/// out.
pub fn host(buf: &[u8]) -> Peek {
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if buf.len() >= 16 * 1024 {
            Peek::NoName
        } else {
            Peek::More
        };
    };
    let Ok(head) = std::str::from_utf8(&buf[..end]) else {
        return Peek::NoName;
    };
    for line in head.split("\r\n").skip(1) {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("host")
        {
            let v = v.trim();
            let name = match v.rsplit_once(':') {
                Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => h,
                _ => v,
            };
            return Peek::Name(name.to_string());
        }
    }
    Peek::NoName
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        self.take(n).map(|_| ())
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal ClientHello with `name` as its SNI.
    fn hello(name: Option<&str>) -> Vec<u8> {
        let mut ext = Vec::new();
        if let Some(n) = name {
            let n = n.as_bytes();
            let mut sn = Vec::new();
            sn.extend((u16::try_from(n.len()).unwrap() + 3).to_be_bytes());
            sn.push(0);
            sn.extend(u16::try_from(n.len()).unwrap().to_be_bytes());
            sn.extend(n);
            ext.extend(0u16.to_be_bytes());
            ext.extend(u16::try_from(sn.len()).unwrap().to_be_bytes());
            ext.extend(sn);
        }
        let mut body = vec![3, 3];
        body.extend([0u8; 32]);
        body.push(0); // session id
        body.extend(2u16.to_be_bytes());
        body.extend([0x13, 0x01]);
        body.extend([1, 0]); // compression
        body.extend(u16::try_from(ext.len()).unwrap().to_be_bytes());
        body.extend(ext);
        let mut hs = vec![1];
        hs.extend(&u32::try_from(body.len()).unwrap().to_be_bytes()[1..]);
        hs.extend(body);
        let mut rec = vec![22, 3, 1];
        rec.extend(u16::try_from(hs.len()).unwrap().to_be_bytes());
        rec.extend(hs);
        rec
    }

    #[test]
    fn reads_the_sni() {
        let h = hello(Some("registry.npmjs.org"));
        assert_eq!(sni(&h), Peek::Name("registry.npmjs.org".into()));
        assert_eq!(sni(&h[..h.len() - 1]), Peek::More);
        assert_eq!(sni(&hello(None)), Peek::NoName);
        assert_eq!(sni(b"GET / HTTP/1.1\r\n"), Peek::NoName);
        // A whole record whose handshake isn't a ClientHello (here a
        // ServerHello), or is too short for one.
        let mut server = h.clone();
        server[5] = 2;
        assert_eq!(sni(&server), Peek::NoName);
        assert_eq!(sni(&[22, 3, 1, 0, 4, 1, 0, 0, 0]), Peek::NoName);
    }

    #[test]
    fn reads_the_host() {
        assert_eq!(
            host(b"GET / HTTP/1.1\r\nHost: a.test:8080\r\nX: y\r\n\r\n"),
            Peek::Name("a.test".into())
        );
        assert_eq!(
            host(b"GET / HTTP/1.1\r\nhost:b.test\r\n\r\n"),
            Peek::Name("b.test".into())
        );
        assert_eq!(host(b"GET / HTTP/1.1\r\n"), Peek::More);
        assert_eq!(host(b"GET / HTTP/1.0\r\n\r\n"), Peek::NoName);
    }
}
