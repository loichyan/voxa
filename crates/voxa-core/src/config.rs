use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::contracts::{AccountConfig, Config, ConfigError, ConfigLoadOutcome};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn default_config_path() -> Result<PathBuf, ConfigError> {
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(xdg);
        if base.is_absolute() {
            return Ok(base.join("voxa").join("config.toml"));
        }
    }

    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home)
            .join(".config")
            .join("voxa")
            .join("config.toml"));
    }

    Err(ConfigError::Validation(
        "cannot determine config path: neither absolute XDG_CONFIG_HOME nor HOME is set"
            .to_string(),
    ))
}

pub fn resolve_config_path(cli_override: Option<&Path>) -> Result<PathBuf, ConfigError> {
    match cli_override {
        Some(path) => Ok(path.to_path_buf()),
        None => default_config_path(),
    }
}

pub fn validate_config(cfg: &Config) -> Result<(), ConfigError> {
    if cfg.display_name.trim().is_empty() {
        return Err(ConfigError::Validation(
            "display_name must not be empty".to_string(),
        ));
    }
    if cfg.bind_port == 0 {
        return Err(ConfigError::Validation(
            "bind_port must be between 1 and 65535".to_string(),
        ));
    }

    if let AccountConfig::Registrar {
        domain,
        username,
        password,
    } = &cfg.account
    {
        if domain.trim().is_empty() {
            return Err(ConfigError::Validation(
                "registrar domain must not be empty".to_string(),
            ));
        }
        if username.trim().is_empty() {
            return Err(ConfigError::Validation(
                "registrar username must not be empty".to_string(),
            ));
        }
        if password.trim().is_empty() {
            return Err(ConfigError::Validation(
                "registrar password must not be empty".to_string(),
            ));
        }
        if domain.chars().any(char::is_whitespace) {
            return Err(ConfigError::Validation(
                "registrar domain must not contain whitespace".to_string(),
            ));
        }
        let lowered = domain.to_ascii_lowercase();
        if lowered.starts_with("sip:") || lowered.starts_with("sips:") || domain.contains("://") {
            return Err(ConfigError::Validation(
                "registrar domain must not include a scheme prefix".to_string(),
            ));
        }
    }

    if let Some(stun_server) = &cfg.nat.stun_server {
        validate_stun_server(stun_server)?;
    }

    Ok(())
}

pub fn load_config(path: &Path) -> Result<ConfigLoadOutcome, ConfigError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            return Ok(ConfigLoadOutcome::NeedsOnboarding {
                target_path: path.to_path_buf(),
            });
        }
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    let text = String::from_utf8(bytes).map_err(|error| ConfigError::Parse {
        path: path.to_path_buf(),
        message: format!("configuration is not valid UTF-8: {error}"),
    })?;
    let cfg: Config = toml::from_str(&text).map_err(|error| ConfigError::Parse {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    validate_config(&cfg)?;
    Ok(ConfigLoadOutcome::Loaded(cfg))
}

pub fn save_config_atomic(path: &Path, cfg: &Config) -> Result<(), ConfigError> {
    validate_config(cfg)?;
    let serialized = toml::to_string_pretty(cfg).map_err(|error| ConfigError::Parse {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    let (temp_path, mut file) = create_temp_file(parent).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    let write_result = (|| -> io::Result<()> {
        file.write_all(serialized.as_bytes())?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        let mode = file.metadata()?.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(io::Error::other(format!(
                "temporary config permissions are {mode:o}, expected 600"
            )));
        }
        file.sync_all()
    })();
    drop(file);

    if let Err(source) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(ConfigError::Io {
            path: path.to_path_buf(),
            source,
        });
    }

    if let Err(source) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(ConfigError::Io {
            path: path.to_path_buf(),
            source,
        });
    }

    Ok(())
}

fn create_temp_file(parent: &Path) -> io::Result<(PathBuf, fs::File)> {
    let pid = std::process::id();
    loop {
        let sequence = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(".voxa-config.{pid}.{sequence}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp_path)
        {
            Ok(file) => return Ok((temp_path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

fn validate_stun_server(stun_server: &str) -> Result<(), ConfigError> {
    let trimmed = stun_server.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::Validation(
            "nat.stun_server must not be empty".to_string(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("stun:") || lower.starts_with("stuns:") || trimmed.contains("://") {
        return Err(ConfigError::Validation(
            "nat.stun_server must use host:port without a scheme prefix".to_string(),
        ));
    }

    let (host, port) = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some(close_index) = rest.find(']') else {
            return Err(ConfigError::Validation(
                "nat.stun_server has an unterminated IPv6 host".to_string(),
            ));
        };
        let host = &rest[..close_index];
        let after_host = &rest[close_index + 1..];
        let Some(port) = after_host.strip_prefix(':') else {
            return Err(ConfigError::Validation(
                "nat.stun_server must include a port".to_string(),
            ));
        };
        (host, port)
    } else {
        let Some((host, port)) = trimmed.rsplit_once(':') else {
            return Err(ConfigError::Validation(
                "nat.stun_server must use host:port".to_string(),
            ));
        };
        if host.contains('[') || host.contains(']') {
            return Err(ConfigError::Validation(
                "nat.stun_server host is malformed".to_string(),
            ));
        }
        (host, port)
    };

    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return Err(ConfigError::Validation(
            "nat.stun_server host must be non-empty and contain no whitespace".to_string(),
        ));
    }
    validate_port(port, "nat.stun_server")?;

    if !trimmed.starts_with('[') && host.contains(':') {
        return Err(ConfigError::Validation(
            "nat.stun_server IPv6 hosts must be bracketed".to_string(),
        ));
    }

    Ok(())
}

fn validate_port(port: &str, field: &str) -> Result<(), ConfigError> {
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ConfigError::Validation(format!(
            "{field} port must be a number in 1..=65535"
        )));
    }
    match port.parse::<u16>() {
        Ok(value) if value >= 1 => Ok(()),
        _ => Err(ConfigError::Validation(format!(
            "{field} port must be in 1..=65535"
        ))),
    }
}
