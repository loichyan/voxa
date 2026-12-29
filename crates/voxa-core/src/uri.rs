use std::net::Ipv4Addr;

use crate::contracts::{AccountMode, Config, ConfigError};

const DEFAULT_SIP_PORT: &str = "5060";

pub fn normalize_target_uri(input: &str, cfg: &Config) -> Result<String, ConfigError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(invalid("SIP target must not be empty"));
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid(
            "SIP target must not contain whitespace or control characters",
        ));
    }

    let lowered = trimmed.to_ascii_lowercase();
    if lowered.starts_with("sips:") {
        return Err(invalid("SIPS/TLS targets are not supported"));
    }
    let (has_sip_scheme, after_scheme) = if lowered.starts_with("sip:") {
        (true, &trimmed[4..])
    } else {
        (false, trimmed)
    };
    if after_scheme.contains('?') {
        return Err(invalid("SIP target headers are not supported"));
    }

    let (core, transport_suffix) = match after_scheme.split_once(';') {
        Some((core, params)) => (core, normalize_uri_params(params)?),
        None => (after_scheme, ""),
    };
    if core.is_empty() {
        return Err(invalid("SIP URI host must not be empty"));
    }

    let base = if core.contains('@') || core.contains(':') || core.starts_with('[') {
        normalize_sip_uri(core)?
    } else if core.parse::<Ipv4Addr>().is_ok() {
        format!("sip:{core}")
    } else if has_sip_scheme && (core.contains('.') || core.eq_ignore_ascii_case("localhost")) {
        format!("sip:{}", core.to_ascii_lowercase())
    } else if cfg.account.mode == AccountMode::Registrar {
        let domain = cfg.account.domain.trim();
        if domain.is_empty() {
            return Err(invalid("registrar domain must not be empty"));
        }
        let normalized_domain = normalize_host_port(domain)?;
        format!("sip:{core}@{normalized_domain}")
    } else if has_sip_scheme && !is_all_ascii_digits(core) {
        format!("sip:{}", core.to_ascii_lowercase())
    } else {
        return Err(invalid(format!(
            "cannot use bare target '{core}' in direct mode"
        )));
    };

    Ok(format!("{base}{transport_suffix}"))
}

pub fn canonical_peer_key(uri: &str) -> String {
    let target = strip_uri_target(uri);
    if target.is_empty() {
        return String::new();
    }

    if let Some((scheme, rest)) = split_scheme(target) {
        let scheme = scheme.to_ascii_lowercase();
        let canonical = if scheme == "sip" {
            canonical_rest(rest, true)
        } else {
            canonical_rest(rest, false)
        };
        return format!("{scheme}:{canonical}");
    }
    if target.contains('@') || target.contains(':') {
        return canonical_rest(target, false);
    }
    target.to_string()
}

pub fn parse_peer_display_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let start = trimmed.find('<')?;
    let remainder = &trimmed[start + 1..];
    remainder.find('>')?;

    let prefix = trimmed[..start].trim();
    if prefix.is_empty() {
        return None;
    }

    let unescaped = if prefix.len() >= 2 && prefix.starts_with('"') && prefix.ends_with('"') {
        let inner = &prefix[1..prefix.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                out.push(chars.next().unwrap_or('\\'));
            } else {
                out.push(c);
            }
        }
        out
    } else {
        prefix.to_string()
    };

    let name = unescaped.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return None;
    }
    Some(name.to_string())
}

pub fn format_peer_address(uri: &str) -> String {
    let target = strip_uri_target(uri);
    if target.is_empty() {
        return String::new();
    }

    let rest = match split_scheme(target) {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("sip") => rest,
        _ => target,
    };

    if let Some((user, hostport)) = rest.split_once('@') {
        if !hostport.contains('@') {
            return format!("{user}@{}", format_host_port(hostport));
        }
        return rest.to_string();
    }
    format_host_port(rest)
}

pub fn peer_uri_user(uri: &str) -> Option<&str> {
    let target = strip_uri_target(uri);
    if target.is_empty() {
        return None;
    }

    let rest = match split_scheme(target) {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("sip") => rest,
        Some(_) => return None,
        None => target,
    };

    let (user, hostport) = rest.split_once('@')?;
    if user.is_empty() || hostport.contains('@') {
        return None;
    }
    Some(user)
}

fn invalid(message: impl Into<String>) -> ConfigError {
    ConfigError::Validation(message.into())
}

fn normalize_uri_params(params: &str) -> Result<&'static str, ConfigError> {
    if params.is_empty() {
        return Err(invalid("SIP URI parameter must not be empty"));
    }
    let mut transport: Option<&'static str> = None;
    for part in params.split(';') {
        if part.is_empty() {
            return Err(invalid("SIP URI parameter must not be empty"));
        }
        let Some((key, value)) = part.split_once('=') else {
            return Err(invalid(format!("unsupported SIP URI parameter '{part}'")));
        };
        if !key.eq_ignore_ascii_case("transport") {
            return Err(invalid(format!("unsupported SIP URI parameter '{key}'")));
        }
        if transport.is_some() {
            return Err(invalid("duplicate SIP URI transport parameter"));
        }
        transport = Some(if value.eq_ignore_ascii_case("tcp") {
            ";transport=tcp"
        } else if value.eq_ignore_ascii_case("udp") {
            ";transport=udp"
        } else {
            return Err(invalid(format!(
                "unsupported SIP transport '{value}' (expected tcp or udp)"
            )));
        });
    }
    Ok(transport.unwrap_or(""))
}

fn is_all_ascii_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn normalize_sip_uri(rest: &str) -> Result<String, ConfigError> {
    if rest.is_empty() {
        return Err(invalid("SIP URI host must not be empty"));
    }

    let (user, hostport) = match rest.find('@') {
        Some(index) => {
            let (user, remainder) = rest.split_at(index);
            let hostport = &remainder[1..];
            if user.is_empty() {
                return Err(invalid("SIP URI user must not be empty"));
            }
            if hostport.contains('@') {
                return Err(invalid("SIP URI contains multiple '@' separators"));
            }
            (Some(user), hostport)
        }
        None => (None, rest),
    };

    let hostport = normalize_host_port(hostport)?;
    Ok(match user {
        Some(user) => format!("sip:{user}@{hostport}"),
        None => format!("sip:{hostport}"),
    })
}

fn normalize_host_port(hostport: &str) -> Result<String, ConfigError> {
    if hostport.is_empty() {
        return Err(invalid("SIP URI host must not be empty"));
    }

    if let Some(rest) = hostport.strip_prefix('[') {
        let Some(close_index) = rest.find(']') else {
            return Err(invalid("SIP URI IPv6 host is unterminated"));
        };
        let host = &rest[..close_index];
        let after_host = &rest[close_index + 1..];
        if host.is_empty() || has_space_or_control(host) {
            return Err(invalid("SIP URI host is invalid"));
        }
        let host = host.to_ascii_lowercase();
        if after_host.is_empty() {
            return Ok(format!("[{host}]"));
        }
        let Some(port) = after_host.strip_prefix(':') else {
            return Err(invalid("SIP URI has trailing data after IPv6 host"));
        };
        validate_port(port)?;
        return if port == DEFAULT_SIP_PORT {
            Ok(format!("[{host}]"))
        } else {
            Ok(format!("[{host}]:{port}"))
        };
    }

    let (host, port) = match hostport.find(':') {
        Some(index) => {
            let (host, remainder) = hostport.split_at(index);
            let port = &remainder[1..];
            if port.contains(':') {
                return Err(invalid("SIP URI has multiple ':' characters in host:port"));
            }
            (host, Some(port))
        }
        None => (hostport, None),
    };
    if host.is_empty()
        || has_space_or_control(host)
        || host.contains(['[', ']'])
        || is_all_ascii_digits(host)
    {
        return Err(invalid("SIP URI host is invalid"));
    }

    let host = host.to_ascii_lowercase();
    match port {
        Some(port) => {
            validate_port(port)?;
            if port == DEFAULT_SIP_PORT {
                Ok(host)
            } else {
                Ok(format!("{host}:{port}"))
            }
        }
        None => Ok(host),
    }
}

fn validate_port(port: &str) -> Result<(), ConfigError> {
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid("SIP URI port must be a number in 1..=65535"));
    }
    match port.parse::<u16>() {
        Ok(value) if value >= 1 => Ok(()),
        _ => Err(invalid("SIP URI port must be in 1..=65535")),
    }
}

fn has_space_or_control(value: &str) -> bool {
    value.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn strip_uri_target(uri: &str) -> &str {
    let target = extract_angle_content(uri.trim()).trim();
    match target.find([';', '?']) {
        Some(index) => target[..index].trim(),
        None => target,
    }
}

fn extract_angle_content(input: &str) -> &str {
    let Some(start) = input.find('<') else {
        return input;
    };
    let remainder = &input[start + 1..];
    let Some(length) = remainder.find('>') else {
        return input;
    };
    &remainder[..length]
}

fn split_scheme(value: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = value.split_once(':')?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    if rest.is_empty() {
        return None;
    }
    Some((scheme, rest))
}

fn canonical_rest(rest: &str, default_sip_port: bool) -> String {
    if let Some((user, hostport)) = rest.split_once('@') {
        if !hostport.contains('@') {
            return format!("{user}@{}", canonical_host_port(hostport, default_sip_port));
        }
        return rest.to_string();
    }
    canonical_host_port(rest, default_sip_port)
}

fn canonical_host_port(hostport: &str, default_sip_port: bool) -> String {
    if let Some(rest) = hostport.strip_prefix('[') {
        if let Some(close_index) = rest.find(']') {
            let host = rest[..close_index].to_ascii_lowercase();
            let after_host = &rest[close_index + 1..];
            if let Some(port) = after_host.strip_prefix(':') {
                return format!("[{host}]:{port}");
            }
            if after_host.is_empty() {
                return if default_sip_port {
                    format!("[{host}]:{DEFAULT_SIP_PORT}")
                } else {
                    format!("[{host}]")
                };
            }
        }
        return hostport.to_ascii_lowercase();
    }

    match hostport.rsplit_once(':') {
        Some((host, port))
            if !host.contains(':')
                && !port.is_empty()
                && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            format!("{}:{port}", host.to_ascii_lowercase())
        }
        _ => {
            let host = hostport.to_ascii_lowercase();
            if default_sip_port {
                format!("{host}:{DEFAULT_SIP_PORT}")
            } else {
                host
            }
        }
    }
}

fn format_host_port(hostport: &str) -> String {
    if let Some(rest) = hostport.strip_prefix('[') {
        if let Some(close_index) = rest.find(']') {
            let host = rest[..close_index].to_ascii_lowercase();
            let after_host = &rest[close_index + 1..];
            if let Some(port) = after_host.strip_prefix(':') {
                return if port == DEFAULT_SIP_PORT {
                    format!("[{host}]")
                } else {
                    format!("[{host}]:{port}")
                };
            }
            if after_host.is_empty() {
                return format!("[{host}]");
            }
        }
        return hostport.to_ascii_lowercase();
    }

    match hostport.rsplit_once(':') {
        Some((host, port))
            if !host.contains(':')
                && !port.is_empty()
                && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            let host = host.to_ascii_lowercase();
            if port == DEFAULT_SIP_PORT {
                host
            } else {
                format!("{host}:{port}")
            }
        }
        _ => hostport.to_ascii_lowercase(),
    }
}
