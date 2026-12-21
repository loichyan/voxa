use voxa_core::uri::{canonical_peer_key, normalize_target_uri};
use voxa_core::{AccountConfig, Config, ConfigError};

fn config(registrar: bool) -> Config {
    let account = if registrar {
        AccountConfig::Registrar {
            domain: "Example.COM".to_string(),
            username: "alice".to_string(),
            password: "secret".to_string(),
        }
    } else {
        AccountConfig::Direct
    };
    Config {
        account,
        ..Config::default()
    }
}

#[test]
fn normalize_target_uri_accepts_and_canonicalizes_targets() {
    let cases: &[(&str, bool, &str)] = &[
        ("sip:Alice@PBX:5060", false, "sip:Alice@pbx:5060"),
        ("SIP:Alice@PBX:5060", false, "sip:Alice@pbx:5060"),
        ("Alice@PBX:5060", false, "sip:Alice@pbx:5060"),
        ("PBX:5060", false, "sip:pbx:5060"),
        ("PBX:5060", true, "sip:pbx:5060"),
        ("sip:PBX", false, "sip:pbx"),
        (
            "sip:alice@[2001:DB8::1]:5060",
            false,
            "sip:alice@[2001:db8::1]:5060",
        ),
        ("  sip:Bob@Host  ", false, "sip:Bob@host"),
        ("sip:USER@Host:1", false, "sip:USER@host:1"),
        ("sip:USER@Host:65535", false, "sip:USER@host:65535"),
        ("1001", true, "sip:1001@example.com"),
        ("Alice", true, "sip:Alice@example.com"),
        ("sip:1001@PBX", true, "sip:1001@pbx"),
    ];

    for &(input, registrar, expected) in cases {
        let cfg = config(registrar);
        assert_eq!(
            normalize_target_uri(input, &cfg).unwrap(),
            expected,
            "input={input:?}, registrar={registrar}"
        );
    }
}

#[test]
fn normalize_target_uri_rejects_invalid_targets() {
    let invalid = [
        "",
        "   ",
        "sips:alice@pbx",
        "SIPS:Alice@PBX",
        "sip:alice@pbx:0",
        "sip:alice@pbx:65536",
        "sip:alice@pbx:abc",
        "sip:alice@pbx:",
        "sip:",
        "sip:@pbx",
        "sip:alice@@pbx",
        "sip:alice@pbx extra",
        "sip:alice@pbx\t:5060",
        "sip:alice@pbx\u{0007}",
        "sip:alice@2001:db8::1:5060",
        "sip:alice@[2001:db8::1",
        "sip:alice@[2001:db8::1]x",
        "sip:alice@[::1]:",
    ];

    for input in invalid {
        let direct = normalize_target_uri(input, &config(false));
        assert!(
            matches!(direct, Err(ConfigError::Validation(_))),
            "direct input={input:?} returned {direct:?}"
        );
        let registrar = normalize_target_uri(input, &config(true));
        assert!(
            matches!(registrar, Err(ConfigError::Validation(_))),
            "registrar input={input:?} returned {registrar:?}"
        );
    }

    let bare_direct = normalize_target_uri("1001", &config(false));
    assert!(matches!(bare_direct, Err(ConfigError::Validation(_))));
}

#[test]
fn canonical_peer_key_strips_wrappers_and_normalizes_host() {
    let cases = [
        ("\"Alice\" <sip:1001@PBX:5060;ob>", "sip:1001@pbx:5060"),
        ("\"Alice\" <sip:Alice@PBX:5060;ob>", "sip:Alice@pbx:5060"),
        ("sip:Alice@PBX:5060;transport=udp?X=1", "sip:Alice@pbx:5060"),
        ("SIP:ALICE@PBX:5060?header=1", "sip:ALICE@pbx:5060"),
        ("<sip:Bob@PBX:5060>?header=1", "sip:Bob@pbx:5060"),
        (" sip:Bob@PBX ", "sip:Bob@pbx"),
        (
            "sip:alice@[2001:DB8::1]:5060;ob",
            "sip:alice@[2001:db8::1]:5060",
        ),
        ("Alice@PBX:5060", "Alice@pbx:5060"),
    ];

    for (input, expected) in cases {
        assert_eq!(canonical_peer_key(input), expected, "input={input:?}");
    }
}
