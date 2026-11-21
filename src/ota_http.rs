//! URL and HTTP response framing for device-initiated firmware downloads.

use heapless::String;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Url,
    Http,
}

/// Owns its strings so the transport receive buffer can be released.
#[derive(Debug)]
pub struct Request {
    pub host: String<128>,
    pub path: String<384>,
    pub port: u16,
    pub tls: bool,
}

impl Request {
    pub fn parse(payload: &[u8], allow_http: bool) -> Result<Self, Error> {
        let url = core::str::from_utf8(payload).map_err(|_| Error::Url)?;
        let (tls, rest, default_port) = if let Some(rest) = url.strip_prefix("https://") {
            (true, rest, 443)
        } else if allow_http {
            (false, url.strip_prefix("http://").ok_or(Error::Url)?, 80)
        } else {
            return Err(Error::Url);
        };
        let (authority, path) = rest.split_once('/').ok_or(Error::Url)?;
        if authority.is_empty()
            || url.bytes().any(|b| b <= 0x20 || b >= 0x7f)
            || url.contains(['@', '#', '\\'])
        {
            return Err(Error::Url);
        }
        // An IPv6 literal is bracketed (RFC 3986 §3.2.2); `host` keeps it bare.
        let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
            let (host, rest) = rest.split_once(']').ok_or(Error::Url)?;
            host.parse::<core::net::Ipv6Addr>()
                .map_err(|_| Error::Url)?;
            match rest {
                "" => (host, default_port),
                _ => {
                    let port = rest.strip_prefix(':').ok_or(Error::Url)?;
                    (host, port.parse::<u16>().map_err(|_| Error::Url)?)
                }
            }
        } else {
            let (host, port) = match authority.split_once(':') {
                Some((host, port)) => (host, port.parse::<u16>().map_err(|_| Error::Url)?),
                None => (authority, default_port),
            };
            if host.is_empty()
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
            {
                return Err(Error::Url);
            }
            (host, port)
        };
        if port == 0 {
            return Err(Error::Url);
        }
        let mut request = Self {
            host: String::try_from(host).map_err(|_| Error::Url)?,
            path: String::new(),
            port,
            tls,
        };
        request.path.push('/').map_err(|_| Error::Url)?;
        request.path.push_str(path).map_err(|_| Error::Url)?;
        Ok(request)
    }
}

/// Validate a complete HTTP header block. Bodies with ambiguous framing fail closed.
pub fn content_length(bytes: &[u8]) -> Result<u32, Error> {
    let text = core::str::from_utf8(bytes).map_err(|_| Error::Http)?;
    let text = text.strip_suffix("\r\n\r\n").ok_or(Error::Http)?;
    let mut lines = text.split("\r\n");
    let status = lines.next().ok_or(Error::Http)?;
    if !(status.starts_with("HTTP/1.1 200 ") || status.starts_with("HTTP/1.0 200 ")) {
        return Err(Error::Http);
    }
    let mut length = None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(Error::Http)?;
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.bytes().any(|b| b < 0x20 && b != b'\t')
        {
            return Err(Error::Http);
        }
        if name.eq_ignore_ascii_case("content-length") {
            let value = value.trim();
            if length.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::Http);
            }
            length = Some(value.parse::<u32>().map_err(|_| Error::Http)?);
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            || (name.eq_ignore_ascii_case("content-encoding")
                && !value.trim().eq_ignore_ascii_case("identity"))
        {
            return Err(Error::Http);
        }
    }
    length.filter(|size| *size != 0).ok_or(Error::Http)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_command_is_a_single_url() {
        let request = Request::parse(b"https://[fd00::1]:8443/fw.bin", false).unwrap();
        assert_eq!(request.host, "fd00::1");
        assert_eq!(request.path, "/fw.bin");
        assert_eq!(request.port, 8443);
        for input in [
            b"http://host/fw.bin".as_slice(),
            b"https://host/fw.bin\r\n",
            b"https://user@host/fw.bin",
            b"https://host/fw.bin#fragment",
            br#"{"url":"https://host/fw.bin"}"#,
        ] {
            assert!(Request::parse(input, false).is_err());
        }
    }

    #[test]
    fn only_unambiguous_bounded_bodies_are_accepted() {
        assert_eq!(
            content_length(b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\n\r\n"),
            Ok(4096)
        );
        for headers in [
            "Content-Length: 0",
            "Content-Length: 4\r\nContent-Length: 4",
            "Content-Length: 4\r\nTransfer-Encoding: chunked",
            "Content-Length: 4\r\nContent-Encoding: gzip",
            "Content-Length: 4294967296",
            "Connection: close",
        ] {
            let response = std::format!("HTTP/1.1 200 OK\r\n{headers}\r\n\r\n");
            assert_eq!(content_length(response.as_bytes()), Err(Error::Http));
        }
    }
}
