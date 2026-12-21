use crate::contracts::{AccountConfig, Config, ConfigError};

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
    if lowered.starts_with("sip:") {
        return normalize_sip_uri(&trimmed[4..]);
    }
    if trimmed.contains('@') || trimmed.contains(':') {
        return normalize_sip_uri(trimmed);
    }

    match &cfg.account {
        AccountConfig::Registrar { domain, .. } => {
            let domain = domain.trim().to_ascii_lowercase();
            if domain.is_empty() {
                return Err(invalid("registrar domain must not be empty"));
            }
            Ok(format!("sip:{trimmed}@{domain}"))
        }
        AccountConfig::Direct => Err(invalid(format!(
            "cannot use bare target '{trimmed}' in direct mode"
        ))),
    }
}

pub fn canonical_peer_key(uri: &str) -> String {
    let trimmed = uri.trim();
    let target = extract_angle_content(trimmed).trim();
    let target = match target.find([';', '?']) {
        Some(index) => target[..index].trim(),
        None => target,
    };
    if target.is_empty() {
        return String::new();
    }

    if let Some((scheme, rest)) = split_scheme(target) {
        return format!("{}:{}", scheme.to_ascii_lowercase(), canonical_rest(rest));
    }
    if target.contains('@') || target.contains(':') {
        return canonical_rest(target);
    }
    target.to_string()
}

fn invalid(message: impl Into<String>) -> ConfigError {
    ConfigError::Validation(message.into())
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
        return Ok(format!("[{host}]:{port}"));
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
    if host.is_empty() || has_space_or_control(host) || host.contains(['[', ']']) {
        return Err(invalid("SIP URI host is invalid"));
    }

    let host = host.to_ascii_lowercase();
    match port {
        Some(port) => {
            validate_port(port)?;
            Ok(format!("{host}:{port}"))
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

fn canonical_rest(rest: &str) -> String {
    if let Some((user, hostport)) = rest.split_once('@') {
        if !hostport.contains('@') {
            return format!("{user}@{}", canonical_host_port(hostport));
        }
        return rest.to_string();
    }
    canonical_host_port(rest)
}

fn canonical_host_port(hostport: &str) -> String {
    if let Some(rest) = hostport.strip_prefix('[') {
        if let Some(close_index) = rest.find(']') {
            let host = rest[..close_index].to_ascii_lowercase();
            let after_host = &rest[close_index + 1..];
            if let Some(port) = after_host.strip_prefix(':') {
                return format!("[{host}]:{port}");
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
            format!("{}:{port}", host.to_ascii_lowercase())
        }
        _ => hostport.to_ascii_lowercase(),
    }
}
