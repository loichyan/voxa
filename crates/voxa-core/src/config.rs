use std::path::{Path, PathBuf};

use crate::contracts::{Config, ConfigError, ConfigLoadOutcome};

pub fn default_config_path() -> Result<PathBuf, ConfigError> {
    todo!("WP-core: implement config persistence and validation")
}

pub fn resolve_config_path(cli_override: Option<&Path>) -> Result<PathBuf, ConfigError> {
    let _ = cli_override;
    todo!("WP-core: implement config persistence and validation")
}

pub fn validate_config(cfg: &Config) -> Result<(), ConfigError> {
    let _ = cfg;
    todo!("WP-core: implement config persistence and validation")
}

pub fn load_config(path: &Path) -> Result<ConfigLoadOutcome, ConfigError> {
    let _ = path;
    todo!("WP-core: implement config persistence and validation")
}

pub fn save_config_atomic(path: &Path, cfg: &Config) -> Result<(), ConfigError> {
    let _ = (path, cfg);
    todo!("WP-core: implement config persistence and validation")
}
