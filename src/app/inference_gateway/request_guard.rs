//! Fail closed at the HTTP boundary, before reading bodies or resolving secrets.
//! Native clients may omit Origin. Browser callers must name this exact origin.
use super::{normalize_api_path, path_protocol, RequestHead};
use std::collections::HashMap;
use std::net::SocketAddr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rejection {
    Malformed,
    HeaderTooLarge,
    Host,
    Origin,
    Method,
    MediaType,
    LengthRequired,
    TransferEncoding,
    Expectation,
}

impl Rejection {
    pub(super) fn status(self) -> u16 {
        match self {
            Self::Malformed | Self::TransferEncoding => 400,
            Self::Host | Self::Origin => 403,
            Self::Method => 405,
            Self::LengthRequired => 411,
            Self::MediaType => 415,
            Self::Expectation => 417,
            Self::HeaderTooLarge => 431,
        }
    }

    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Malformed => "himind_gateway_invalid_request",
            Self::HeaderTooLarge => "himind_gateway_headers_too_large",
            Self::Host => "himind_gateway_invalid_host",
            Self::Origin => "himind_gateway_origin_forbidden",
            Self::Method => "himind_gateway_method_not_allowed",
            Self::MediaType => "himind_gateway_json_required",
            Self::LengthRequired => "himind_gateway_content_length_required",
            Self::TransferEncoding => "himind_gateway_transfer_encoding_unsupported",
            Self::Expectation => "himind_gateway_expectation_unsupported",
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Malformed => "请求格式无效，未调用上游。",
            Self::HeaderTooLarge => "请求头超过本机网关上限，未调用上游。",
            Self::Host => "请求 Host 与本机网关不符，未调用上游。",
            Self::Origin => "不允许此浏览器来源访问本机推理网关。",
            Self::Method => "此入口不支持该请求方法。",
            Self::MediaType => "推理请求须使用 application/json。",
            Self::LengthRequired => "推理请求须提供有效的 Content-Length。",
            Self::TransferEncoding => "本机网关不接受分块请求体。",
            Self::Expectation => "本机网关只接受 100-continue 请求预期。",
        }
    }
}

fn token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

pub(super) fn parse_head(text: &str) -> Option<RequestHead> {
    let mut lines = text.split("\r\n");
    let mut parts = lines.next()?.split(' ');
    let method = parts.next()?;
    let target = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some()
        || method.is_empty()
        || !method.bytes().all(token_byte)
        || !matches!(version, "HTTP/1.1" | "HTTP/1.0")
        || !target.starts_with('/')
        || target.starts_with("//")
        || target
            .bytes()
            .any(|byte| byte <= b' ' || byte == 127 || byte == b'\\')
        || target.contains('#')
    {
        return None;
    }
    let mut headers = HashMap::<String, String>::new();
    for line in lines {
        let (name, value) = line.split_once(':')?;
        if name.is_empty()
            || !name.bytes().all(token_byte)
            || value
                .bytes()
                .any(|byte| (byte < 32 && byte != b'\t') || byte == 127)
        {
            return None;
        }
        let name = name.to_ascii_lowercase();
        let value = value.trim_matches([' ', '\t']);
        if let Some(previous) = headers.get_mut(&name) {
            // Never collapse competing security or framing authorities.
            if matches!(
                name.as_str(),
                "host"
                    | "origin"
                    | "authorization"
                    | "x-api-key"
                    | "content-type"
                    | "content-length"
                    | "transfer-encoding"
                    | "expect"
                    | "sec-fetch-site"
                    | "sec-fetch-mode"
            ) {
                return None;
            }
            previous.push_str(", ");
            previous.push_str(value);
        } else {
            headers.insert(name, value.to_string());
        }
    }
    Some(RequestHead {
        method: method.to_string(),
        path: target.split('?').next()?.to_string(),
        headers,
    })
}

fn local_authority(value: &str) -> Option<url::Url> {
    if value.is_empty()
        || value.bytes().any(|byte| byte <= b' ' || byte == 127)
        || value.contains(['/', '\\', '@', '?', '#', '%', ','])
    {
        return None;
    }
    let parsed = url::Url::parse(&format!("http://{value}/")).ok()?;
    let local = match parsed.host()? {
        url::Host::Domain(host) => host.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    (local && parsed.port_or_known_default()? != 0).then_some(parsed)
}

pub(super) fn validate(head: &RequestHead, local: SocketAddr) -> Result<(), Rejection> {
    let raw_host = head.headers.get("host").ok_or(Rejection::Host)?;
    let host = local_authority(raw_host).ok_or(Rejection::Host)?;
    // Some existing native HTTP clients omit the port in Host. An explicitly
    // supplied port must match. Browser origins always match the actual port.
    let explicit_port = if raw_host.starts_with('[') {
        raw_host
            .split_once(']')
            .is_some_and(|(_, suffix)| !suffix.is_empty())
    } else {
        raw_host.contains(':')
    };
    if explicit_port && host.port_or_known_default() != Some(local.port()) {
        return Err(Rejection::Host);
    }
    if let Some(origin) = head.headers.get("origin") {
        let origin = origin.strip_prefix("http://").ok_or(Rejection::Origin)?;
        let origin = local_authority(origin).ok_or(Rejection::Origin)?;
        if origin.host() != host.host() || origin.port_or_known_default() != Some(local.port()) {
            return Err(Rejection::Origin);
        }
    }
    if head
        .headers
        .get("sec-fetch-site")
        .is_some_and(|site| !matches!(site.as_str(), "same-origin" | "none"))
        || head
            .headers
            .get("sec-fetch-mode")
            .is_some_and(|mode| matches!(mode.as_str(), "navigate" | "no-cors"))
    {
        return Err(Rejection::Origin);
    }
    if normalize_api_path(&head.path) == "/models" {
        if head.method != "GET" {
            return Err(Rejection::Method);
        }
    } else if path_protocol(&head.path).is_some() {
        if head.method != "POST" {
            return Err(Rejection::Method);
        }
        let media_type = head
            .headers
            .get("content-type")
            .and_then(|value| value.split(';').next())
            .map(str::trim);
        if !media_type.is_some_and(|value| value.eq_ignore_ascii_case("application/json")) {
            return Err(Rejection::MediaType);
        }
        if !head.headers.contains_key("content-length") {
            return Err(Rejection::LengthRequired);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(extra: &str) -> Result<(), Rejection> {
        let raw = format!("POST /v1/responses HTTP/1.1\r\nhost: localhost:18150\r\ncontent-type: application/json; charset=utf-8\r\ncontent-length: 2{extra}");
        validate(
            &parse_head(&raw).unwrap(),
            "127.0.0.1:18150".parse().unwrap(),
        )
    }

    #[test]
    fn browser_origin_requires_the_exact_gateway_authority() {
        assert!(check("").is_ok());
        assert!(check("\r\norigin: http://localhost:18150").is_ok());
        for origin in [
            "null",
            "http://localhost:3000",
            "http://127.0.0.1:18150",
            "http://localhost.evil:18150",
            "http://localhost:18150/",
            "https://localhost:18150",
            "http://localhost:18150?secret=fixture",
            "http://localhost:18150@evil",
        ] {
            assert_eq!(
                check(&format!("\r\norigin: {origin}")),
                Err(Rejection::Origin)
            );
        }
    }

    #[test]
    fn fetch_metadata_and_simple_posts_do_not_bypass_origin_checks() {
        for header in [
            "sec-fetch-site: cross-site",
            "sec-fetch-site: same-site",
            "sec-fetch-mode: no-cors",
            "sec-fetch-mode: navigate",
        ] {
            assert_eq!(check(&format!("\r\n{header}")), Err(Rejection::Origin));
        }
        assert!(check("\r\nsec-fetch-site: same-origin\r\nsec-fetch-mode: cors").is_ok());
    }

    #[test]
    fn duplicate_sensitive_headers_and_ambiguous_request_lines_are_rejected() {
        for name in [
            "host",
            "origin",
            "authorization",
            "x-api-key",
            "content-type",
            "content-length",
            "transfer-encoding",
            "expect",
            "sec-fetch-site",
            "sec-fetch-mode",
        ] {
            assert!(parse_head(&format!(
                "POST /v1/responses HTTP/1.1\r\n{name}: a\r\n{name}: b"
            ))
            .is_none());
        }
        for line in [
            "POST http://localhost/v1/responses HTTP/1.1",
            "POST //localhost/v1/responses HTTP/1.1",
            "POST /v1/responses HTTP/2",
            "POST /v1/responses HTTP/1.1 extra",
            "POST  /v1/responses HTTP/1.1",
            "POST /v1\\responses HTTP/1.1",
        ] {
            assert!(parse_head(line).is_none());
        }
        for header in [
            " Host: localhost",
            "Host : localhost",
            "X-A: one\ntwo",
            "broken",
            "X-A: one\0two",
        ] {
            assert!(parse_head(&format!("POST /v1/responses HTTP/1.1\r\n{header}")).is_none());
        }
    }

    #[test]
    fn local_host_validation_has_no_dns_or_suffix_exceptions() {
        for host in [
            "localhost",
            "LOCALHOST:18150",
            "127.0.0.1:18150",
            "[::1]:18150",
        ] {
            assert!(local_authority(host).is_some(), "{host}");
        }
        for host in [
            "evil.test",
            "evil.localhost:18150",
            "localhost.evil",
            "localhost:0",
            "localhost/",
            "localhost@evil",
            "localhost:18150,evil",
            "localhost%00.evil",
            "127.0.0.1:18150?secret=fixture",
        ] {
            assert!(local_authority(host).is_none(), "{host}");
        }
    }
}
