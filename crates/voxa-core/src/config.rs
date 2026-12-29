use std::collections::HashSet;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::contracts::{AccountMode, Config, ConfigError, ConfigLoadOutcome, ContactEntry};
use crate::uri::canonical_peer_key;

#[derive(Debug, Default, Serialize, Deserialize)]
struct ContactsFile {
    #[serde(default)]
    contacts: Vec<ContactEntry>,
}

#[cfg(target_os = "windows")]
pub fn default_config_path() -> Result<PathBuf, ConfigError> {
    if let Some(appdata) = env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(appdata);
        if base.is_absolute() {
            return Ok(base.join("voxa").join("config.toml"));
        }
    }

    if let Some(profile) = env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(profile)
            .join(".config")
            .join("voxa")
            .join("config.toml"));
    }

    Err(ConfigError::Validation(
        "cannot determine config path: neither APPDATA nor USERPROFILE is set".to_string(),
    ))
}

#[cfg(target_os = "macos")]
pub fn default_config_path() -> Result<PathBuf, ConfigError> {
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(xdg);
        if base.is_absolute() {
            return Ok(base.join("voxa").join("config.toml"));
        }
    }

    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("voxa")
            .join("config.toml"));
    }

    Err(ConfigError::Validation(
        "cannot determine config path: neither absolute XDG_CONFIG_HOME nor HOME is set"
            .to_string(),
    ))
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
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

pub fn default_display_name() -> String {
    #[cfg(target_os = "windows")]
    let vars = ["USERNAME", "USER"];
    #[cfg(not(target_os = "windows"))]
    let vars = ["USER", "LOGNAME"];

    for var in vars {
        if let Ok(value) = env::var(var) {
            let trimmed = value.trim();
            if !trimmed.is_empty() && !trimmed.chars().any(char::is_control) {
                return trimmed.to_string();
            }
        }
    }

    "voxa-user".to_string()
}

pub fn onboarding_default_config() -> Config {
    Config {
        display_name: default_display_name(),
        ..Config::default()
    }
}

pub fn resolve_config_path(cli_override: Option<&Path>) -> Result<PathBuf, ConfigError> {
    match cli_override {
        Some(path) => Ok(path.to_path_buf()),
        None => default_config_path(),
    }
}

pub fn contacts_path_for_config(config_path: &Path) -> PathBuf {
    let parent = config_path.parent().unwrap_or_else(|| Path::new(""));
    if config_path.file_name() == Some(OsStr::new("config.toml")) {
        return parent.join("contacts.toml");
    }
    match config_path.file_stem().and_then(OsStr::to_str) {
        Some(stem) if !stem.is_empty() => parent.join(format!("{stem}.contacts.toml")),
        _ => parent.join("contacts.toml"),
    }
}

pub fn validate_config(cfg: &Config) -> Result<(), ConfigError> {
    if cfg.display_name.trim().is_empty() {
        return Err(ConfigError::Validation(
            "display_name must not be empty".to_string(),
        ));
    }
    if cfg.display_name.chars().any(char::is_control) {
        return Err(ConfigError::Validation(
            "display_name must not contain control characters".to_string(),
        ));
    }
    if cfg.bind_port == 0 {
        return Err(ConfigError::Validation(
            "bind_port must be between 1 and 65535".to_string(),
        ));
    }

    if cfg.account.mode == AccountMode::Registrar {
        let domain = &cfg.account.domain;
        let username = &cfg.account.username;
        let password = &cfg.account.password;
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
        if domain
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == ';')
        {
            return Err(ConfigError::Validation(
                "registrar domain must not contain whitespace, control characters, or ';'"
                    .to_string(),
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
    write_atomic_private(path, ".voxa-config.", &serialized)
}

pub fn load_contacts(path: &Path) -> Result<Vec<ContactEntry>, ConfigError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            return Ok(Vec::new());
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
        message: format!("contacts file is not valid UTF-8: {error}"),
    })?;
    let parsed: ContactsFile = toml::from_str(&text).map_err(|error| ConfigError::Parse {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;

    let mut seen = HashSet::new();
    let mut contacts = Vec::new();
    for entry in parsed.contacts {
        let uri = canonical_peer_key(&entry.uri);
        if uri.is_empty() || !seen.insert(uri.clone()) {
            continue;
        }
        let name = entry
            .name
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty() && !value.chars().any(char::is_control));
        contacts.push(ContactEntry { uri, name });
    }
    Ok(contacts)
}

pub fn save_contacts_atomic(path: &Path, contacts: &[ContactEntry]) -> Result<(), ConfigError> {
    let file = ContactsFile {
        contacts: contacts.to_vec(),
    };
    let serialized = toml::to_string_pretty(&file).map_err(|error| ConfigError::Parse {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    write_atomic_private(path, ".voxa-contacts.", &serialized)
}

fn write_atomic_private(path: &Path, temp_prefix: &str, contents: &str) -> Result<(), ConfigError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    let mut temp = tempfile::Builder::new()
        .prefix(temp_prefix)
        .suffix(".tmp")
        .tempfile_in(parent)
        .map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;

    let write_result = (|| -> io::Result<()> {
        temp.write_all(contents.as_bytes())?;
        #[cfg(unix)]
        {
            let file = temp.as_file();
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            let mode = file.metadata()?.permissions().mode() & 0o777;
            if mode != 0o600 {
                return Err(io::Error::other(format!(
                    "temporary file permissions are {mode:o}, expected 600"
                )));
            }
        }
        temp.as_file().sync_all()
    })();

    if let Err(source) = write_result {
        return Err(ConfigError::Io {
            path: path.to_path_buf(),
            source,
        });
    }

    temp.persist(path).map_err(|err| ConfigError::Io {
        path: path.to_path_buf(),
        source: err.error,
    })?;

    Ok(())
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
