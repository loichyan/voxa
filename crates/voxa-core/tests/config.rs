use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tempfile::tempdir;
use voxa_core::config::{
    contacts_path_for_config, load_config, load_contacts, resolve_config_path, save_config_atomic,
    save_contacts_atomic, validate_config,
};
use voxa_core::{
    AccountConfig, Config, ConfigError, ConfigLoadOutcome, ContactEntry, MediaConfig, NatConfig,
    SipTransport,
};

fn registrar_config() -> Config {
    Config {
        display_name: "Alice".to_string(),
        bind_port: 5062,
        transport: SipTransport::Tcp,
        account: AccountConfig::registrar("pbx.example.com", "alice", "secret"),
        media: MediaConfig {
            null_audio: true,
            colorbar_video: false,
            video_enabled: false,
        },
        nat: NatConfig {
            ice_enabled: true,
            stun_server: Some("stun.example.com:3478".to_string()),
        },
    }
}

#[test]
fn resolve_config_path_honors_cli_override() {
    let override_path = Path::new("/tmp/voxa-custom-config.toml");
    assert_eq!(
        resolve_config_path(Some(override_path)).unwrap(),
        override_path
    );
}

#[test]
fn missing_config_requests_onboarding() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let outcome = load_config(&path).unwrap();
    match outcome {
        ConfigLoadOutcome::NeedsOnboarding { target_path } => assert_eq!(target_path, path),
        ConfigLoadOutcome::Loaded(_) => panic!("missing file must trigger onboarding"),
    }
}

#[test]
fn save_and_load_roundtrip_sets_private_permissions() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("nested").join("config.toml");
    let cfg = registrar_config();

    save_config_atomic(&path, &cfg).unwrap();
    #[cfg(unix)]
    {
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(
        load_config(&path).unwrap(),
        ConfigLoadOutcome::Loaded(cfg.clone())
    );

    #[cfg(unix)]
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    save_config_atomic(&path, &cfg).unwrap();
    #[cfg(unix)]
    {
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let entries: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries.len(), 1);
}

#[test]
fn malformed_toml_returns_parse_and_preserves_file() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = b"display_name = [not valid\n";
    fs::write(&path, original).unwrap();

    let error = load_config(&path).unwrap_err();
    assert!(matches!(error, ConfigError::Parse { .. }));
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn invalid_configuration_values_return_validation() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");

    let invalid_configs = vec![
        Config {
            display_name: "   ".to_string(),
            ..Config::default()
        },
        Config {
            display_name: "Alice\r\nBad".to_string(),
            ..Config::default()
        },
        Config {
            bind_port: 0,
            ..Config::default()
        },
        Config {
            account: AccountConfig::registrar(" ", "alice", "secret"),
            ..Config::default()
        },
        Config {
            account: AccountConfig::registrar("pbx.example.com", " ", "secret"),
            ..Config::default()
        },
        Config {
            account: AccountConfig::registrar("pbx.example.com", "alice", "\t"),
            ..Config::default()
        },
        Config {
            account: AccountConfig::registrar("sip:pbx.example.com", "alice", "secret"),
            ..Config::default()
        },
        Config {
            account: AccountConfig::registrar("pbx example.com", "alice", "secret"),
            ..Config::default()
        },
        Config {
            account: AccountConfig::registrar("pbx.example.com;transport=tcp", "alice", "secret"),
            ..Config::default()
        },
        Config {
            nat: NatConfig {
                ice_enabled: false,
                stun_server: Some("stun.example.com".to_string()),
            },
            ..Config::default()
        },
        Config {
            nat: NatConfig {
                ice_enabled: false,
                stun_server: Some("stun.example.com:0".to_string()),
            },
            ..Config::default()
        },
        Config {
            nat: NatConfig {
                ice_enabled: false,
                stun_server: Some("stun.example.com:65536".to_string()),
            },
            ..Config::default()
        },
        Config {
            nat: NatConfig {
                ice_enabled: false,
                stun_server: Some("bad host:3478".to_string()),
            },
            ..Config::default()
        },
        Config {
            nat: NatConfig {
                ice_enabled: false,
                stun_server: Some(":3478".to_string()),
            },
            ..Config::default()
        },
        Config {
            nat: NatConfig {
                ice_enabled: false,
                stun_server: Some("stun:stun.l.google.com:19302".to_string()),
            },
            ..Config::default()
        },
        Config {
            nat: NatConfig {
                ice_enabled: false,
                stun_server: Some("stuns:stun.example.com:5349".to_string()),
            },
            ..Config::default()
        },
    ];

    for cfg in invalid_configs {
        let error = save_config_atomic(&path, &cfg).unwrap_err();
        assert!(matches!(error, ConfigError::Validation(_)));
        assert!(!path.exists());
    }
}

#[test]
fn validate_config_accepts_bracketed_ipv6_and_trimmed_stun() {
    let cfg = Config {
        nat: NatConfig {
            ice_enabled: true,
            stun_server: Some("  [2001:db8::1]:3478  ".to_string()),
        },
        ..Config::default()
    };
    validate_config(&cfg).unwrap();
}

#[test]
fn load_config_rejects_semantically_invalid_file() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = r#"
display_name = "alice"
bind_port = 0

[account]
mode = "direct"

[media]
null_audio = false
colorbar_video = false
video_enabled = true

[nat]
ice_enabled = false
"#;
    fs::write(&path, original).unwrap();
    let error = load_config(&path).unwrap_err();
    assert!(matches!(error, ConfigError::Validation(_)));
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn legacy_config_defaults_transport_and_direct_preserves_registrar_fields() {
    let dir = tempdir().unwrap();
    let legacy_path = dir.path().join("legacy.toml");
    fs::write(
        &legacy_path,
        r#"
display_name = "alice"
bind_port = 5061

[account]
mode = "direct"

[media]
null_audio = false
colorbar_video = false
video_enabled = true

[nat]
ice_enabled = false
"#,
    )
    .unwrap();
    let loaded = match load_config(&legacy_path).unwrap() {
        ConfigLoadOutcome::Loaded(cfg) => cfg,
        ConfigLoadOutcome::NeedsOnboarding { .. } => panic!("expected loaded config"),
    };
    assert_eq!(loaded.transport, SipTransport::Auto);
    assert!(!loaded.account.is_registrar());

    let preserved = Config {
        account: AccountConfig {
            mode: voxa_core::AccountMode::Direct,
            domain: "pbx.example.com".to_string(),
            username: "1001".to_string(),
            password: "secret".to_string(),
        },
        ..Config::default()
    };
    let roundtrip_path = dir.path().join("preserved.toml");
    save_config_atomic(&roundtrip_path, &preserved).unwrap();
    assert_eq!(
        load_config(&roundtrip_path).unwrap(),
        ConfigLoadOutcome::Loaded(preserved)
    );
}

#[test]
fn contacts_path_and_roundtrip_preserve_permissions_and_dedup() {
    assert_eq!(
        contacts_path_for_config(Path::new("/tmp/voxa/config.toml")),
        Path::new("/tmp/voxa/contacts.toml")
    );
    assert_eq!(
        contacts_path_for_config(Path::new("/tmp/voxa/alice.toml")),
        Path::new("/tmp/voxa/alice.contacts.toml")
    );

    let dir = tempdir().unwrap();
    let path = dir.path().join("contacts.toml");
    assert!(load_contacts(&path).unwrap().is_empty());

    let entries = vec![
        ContactEntry {
            uri: "sip:1002@PBX".to_string(),
            name: Some("  Bob  ".to_string()),
        },
        ContactEntry {
            uri: "sip:1002@pbx:5060;transport=tcp".to_string(),
            name: Some("Dup".to_string()),
        },
        ContactEntry {
            uri: "sip:172.30.0.10:5062".to_string(),
            name: Some("Bad\nName".to_string()),
        },
    ];
    save_contacts_atomic(&path, &entries).unwrap();
    #[cfg(unix)]
    {
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    assert_eq!(
        load_contacts(&path).unwrap(),
        vec![
            ContactEntry {
                uri: "sip:1002@pbx:5060".to_string(),
                name: Some("Bob".to_string()),
            },
            ContactEntry {
                uri: "sip:172.30.0.10:5062".to_string(),
                name: None,
            },
        ]
    );
}
