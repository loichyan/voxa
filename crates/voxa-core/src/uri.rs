use crate::contracts::{Config, ConfigError};

pub fn normalize_target_uri(input: &str, cfg: &Config) -> Result<String, ConfigError> {
    let _ = (input, cfg);
    todo!("WP-core: implement SIP URI normalization")
}

pub fn canonical_peer_key(uri: &str) -> String {
    let _ = uri;
    todo!("WP-core: implement SIP URI normalization")
}
