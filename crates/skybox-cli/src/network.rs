//! Session network policy: validated config/resolution, canonical
//! representation, and rootless pasta argv construction.
//!
//! `open` keeps the existing pasta VM SSH loopback range mapping. `host-only`
//! emits IPv4-only, loopback-bound outbound, DNS/ICMP/UDP-disabled pasta
//! options plus one `-T,<port>` per explicitly allowed host-loopback TCP port,
//! and deliberately omits the VM SSH range.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkMode {
    Open,
    HostOnly,
}

impl NetworkMode {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "open" => Ok(Self::Open),
            "host-only" => Ok(Self::HostOnly),
            other => Err(format!(
                "unknown network mode `{other}` — use `open` or `host-only`"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::HostOnly => "host-only",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkPolicy {
    mode: NetworkMode,
    host_loopback_ports: Vec<u16>,
}

impl Default for NetworkPolicy {
    fn default() -> Self {
        Self::open()
    }
}

impl NetworkPolicy {
    pub fn open() -> Self {
        Self {
            mode: NetworkMode::Open,
            host_loopback_ports: Vec::new(),
        }
    }

    /// Canonical policy: `open` always has an empty port list; ports must be
    /// nonzero, unique, and in `1..=65535`.
    pub fn canonical(mode: NetworkMode, ports: Vec<u16>) -> Result<Self, String> {
        let mut seen = BTreeSet::new();
        for &port in &ports {
            if port == 0 {
                return Err("host loopback port 0 is out of range 1..=65535".to_owned());
            }
            if !seen.insert(port) {
                return Err(format!("duplicate host loopback port {port}"));
            }
        }
        let host_loopback_ports = if mode == NetworkMode::Open {
            Vec::new()
        } else {
            ports
        };
        Ok(Self {
            mode,
            host_loopback_ports,
        })
    }

    pub fn mode(&self) -> NetworkMode {
        self.mode
    }

    pub fn host_loopback_ports(&self) -> &[u16] {
        &self.host_loopback_ports
    }

    pub fn is_host_only(&self) -> bool {
        self.mode == NetworkMode::HostOnly
    }

    /// Parse the `network` and `host_loopback_ports` config fields. Missing
    /// fields use the defaults; explicit `null` or wrong types are refused.
    pub fn parse_config_fields(
        network_value: Option<&Value>,
        ports_value: Option<&Value>,
    ) -> Result<Self, String> {
        let mode = match network_value {
            None => NetworkMode::Open,
            Some(Value::String(value)) => NetworkMode::parse(value)?,
            Some(Value::Null) | Some(_) => {
                return Err("`network` must be a string (`open` or `host-only`)".to_owned())
            }
        };
        let mut ports = Vec::new();
        match ports_value {
            None => {}
            Some(Value::Array(entries)) => {
                for entry in entries {
                    let Some(number) = entry.as_i64() else {
                        return Err(
                            "`host_loopback_ports` entries must be integers between 1 and 65535"
                                .to_owned(),
                        );
                    };
                    if !(1..=65535).contains(&number) {
                        return Err(format!(
                            "host loopback port {number} is out of range 1..=65535"
                        ));
                    }
                    ports.push(number as u16);
                }
            }
            Some(Value::Null) | Some(_) => {
                return Err("`host_loopback_ports` must be an array".to_owned())
            }
        }
        Self::canonical(mode, ports)
    }

    /// Resolve launch flags against the configured policy. This is the single
    /// resolution path used by normal launches and `skybox opencode` one-offs.
    pub fn resolve(
        configured: &NetworkPolicy,
        mode_override: Option<&OsStr>,
        host_port_overrides: &[OsString],
    ) -> Result<Self, String> {
        let mode = match mode_override {
            None => configured.mode(),
            Some(value) => match value.to_str() {
                Some(text) if !text.is_empty() => NetworkMode::parse(text)?,
                _ => {
                    return Err(
                        "`--network` requires a UTF-8 mode (`open` or `host-only`)".to_owned()
                    )
                }
            },
        };
        let explicit_ports = !host_port_overrides.is_empty();
        let mut ports = Vec::new();
        if explicit_ports {
            for value in host_port_overrides {
                let Some(text) = value.to_str() else {
                    return Err("`--host-port` requires a UTF-8 integer port".to_owned());
                };
                ports.push(parse_host_port_text(text)?);
            }
        } else {
            ports.extend_from_slice(configured.host_loopback_ports());
        }
        if mode == NetworkMode::Open && explicit_ports {
            return Err(
                "`--host-port` requires `host-only` network mode (effective mode is `open`)"
                    .to_owned(),
            );
        }
        Self::canonical(mode, ports)
    }

    /// Rootless pasta argument for this policy. `open` maps only the given VM
    /// SSH loopback range; `host-only` forwards only the policy's ports.
    pub fn args(&self, vm_range: (u16, u16)) -> String {
        match self.mode {
            NetworkMode::Open => open_network_arg(vm_range.0, vm_range.1),
            NetworkMode::HostOnly => host_only_network_arg(&self.host_loopback_ports),
        }
    }
}

pub fn parse_host_port_text(text: &str) -> Result<u16, String> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!(
            "invalid host port `{text}` — must be an integer in 1..=65535"
        ));
    }
    let port: u32 = text
        .parse()
        .map_err(|_| format!("invalid host port `{text}` — must be an integer in 1..=65535"))?;
    if port == 0 || port > u16::MAX as u32 {
        return Err(format!("host port `{text}` is out of range 1..=65535"));
    }
    Ok(port as u16)
}

pub fn open_network_arg(start: u16, max: u16) -> String {
    format!("--network=pasta:-T,{start}-{max}")
}

pub fn host_only_network_arg(ports: &[u16]) -> String {
    let mut arg =
        String::from("--network=pasta:--ipv4-only,-o,127.0.0.1,-D,none,--no-icmp,--no-udp");
    for port in ports {
        arg.push_str(&format!(",-T,{port}"));
    }
    arg
}

/// Remove the explicit `network` key from a config document, refusing when it
/// is not explicitly configured.
pub fn unset_config_network(document: &mut Value) -> Result<(), String> {
    let object = document
        .as_object_mut()
        .ok_or_else(|| "config document must be a JSON object".to_owned())?;
    if !object.get("network").is_some_and(Value::is_string) {
        return Err(
            "no explicit global network mode is configured (`network` is unset)".to_owned(),
        );
    }
    object.remove("network");
    Ok(())
}

/// Insert a validated explicit `network` value into a config document.
pub fn set_config_network(document: &mut Value, mode: &str) -> Result<(), String> {
    let mode = NetworkMode::parse(mode)?;
    let object = document
        .as_object_mut()
        .ok_or_else(|| "config document must be a JSON object".to_owned())?;
    object.insert(
        "network".to_owned(),
        Value::String(mode.as_str().to_owned()),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn open_and_host_only_args_are_canonical() {
        let open = NetworkPolicy::open();
        assert_eq!(open.mode(), NetworkMode::Open);
        assert!(open.host_loopback_ports().is_empty());
        assert_eq!(open.args((4097, 4197)), "--network=pasta:-T,4097-4197");

        let host_only = NetworkPolicy::canonical(NetworkMode::HostOnly, vec![11434, 8080]).unwrap();
        assert_eq!(
            host_only.args((4097, 4197)),
            "--network=pasta:--ipv4-only,-o,127.0.0.1,-D,none,--no-icmp,--no-udp,-T,11434,-T,8080"
        );
        let arg = host_only.args((4097, 4197));
        assert!(!arg.contains("4097-4197"));
        assert!(!arg.contains("--network=host"));
        assert!(!arg.contains("--map-host-loopback"));
        assert!(!arg.contains("--map-gw"));
        assert_eq!(
            NetworkPolicy::canonical(NetworkMode::HostOnly, Vec::new())
                .unwrap()
                .args((4097, 4197)),
            "--network=pasta:--ipv4-only,-o,127.0.0.1,-D,none,--no-icmp,--no-udp"
        );
    }

    #[test]
    fn open_canonicalizes_away_ports_but_still_rejects_duplicates_and_zero() {
        assert!(NetworkPolicy::canonical(NetworkMode::Open, vec![11434])
            .unwrap()
            .host_loopback_ports()
            .is_empty());
        assert!(
            NetworkPolicy::canonical(NetworkMode::Open, vec![11434, 11434])
                .unwrap_err()
                .contains("duplicate")
        );
        assert!(NetworkPolicy::canonical(NetworkMode::HostOnly, vec![0])
            .unwrap_err()
            .contains("out of range"));
    }

    #[test]
    fn config_fields_parse_defaults_and_reject_invalid_shapes() {
        assert_eq!(
            NetworkPolicy::parse_config_fields(None, None).unwrap(),
            NetworkPolicy::open()
        );
        let policy = NetworkPolicy::parse_config_fields(
            Some(&json!("host-only")),
            Some(&json!([11434, 8080])),
        )
        .unwrap();
        assert_eq!(policy.mode(), NetworkMode::HostOnly);
        assert_eq!(policy.host_loopback_ports(), &[11434, 8080]);

        let cases = [
            (Some(&json!("lan")), None, "unknown network mode `lan`"),
            (Some(&json!(null)), None, "must be a string"),
            (Some(&json!(true)), None, "must be a string"),
            (None, Some(&json!("11434")), "must be an array"),
            (None, Some(&json!(null)), "must be an array"),
            (None, Some(&json!([0])), "out of range"),
            (None, Some(&json!([65536])), "out of range"),
            (None, Some(&json!([-1])), "out of range"),
            (None, Some(&json!([1.5])), "integer"),
            (None, Some(&json!(["11434"])), "integer"),
            (
                Some(&json!("host-only")),
                Some(&json!([11434, 11434])),
                "duplicate host loopback port 11434",
            ),
        ];
        for (network, ports, needle) in cases {
            let error = NetworkPolicy::parse_config_fields(network, ports).unwrap_err();
            assert!(error.contains(needle), "{network:?}/{ports:?}: {error}");
        }
    }

    #[test]
    fn resolve_uses_configured_policy_and_overrides_canonically() {
        let default = NetworkPolicy::open();
        assert_eq!(
            NetworkPolicy::resolve(&default, None, &[]).unwrap(),
            NetworkPolicy::open()
        );

        let flags_ports = vec![OsString::from("11434"), OsString::from("8080")];
        let policy =
            NetworkPolicy::resolve(&default, Some(OsStr::new("host-only")), &flags_ports).unwrap();
        assert_eq!(policy.mode(), NetworkMode::HostOnly);
        assert_eq!(policy.host_loopback_ports(), &[11434, 8080]);

        let configured = NetworkPolicy::parse_config_fields(
            Some(&json!("host-only")),
            Some(&json!([11434, 11435])),
        )
        .unwrap();
        assert_eq!(
            NetworkPolicy::resolve(&configured, None, &[])
                .unwrap()
                .host_loopback_ports(),
            &[11434, 11435]
        );
        assert_eq!(
            NetworkPolicy::resolve(&configured, None, &[OsString::from("9999")])
                .unwrap()
                .host_loopback_ports(),
            &[9999]
        );
        assert!(
            NetworkPolicy::resolve(&configured, Some(OsStr::new("open")), &[])
                .unwrap()
                .host_loopback_ports()
                .is_empty()
        );

        let open_with_ports =
            NetworkPolicy::parse_config_fields(Some(&json!("open")), Some(&json!([11434])))
                .unwrap();
        assert!(open_with_ports.host_loopback_ports().is_empty());
        let error =
            NetworkPolicy::resolve(&open_with_ports, None, &[OsString::from("11434")]).unwrap_err();
        assert!(error.contains("requires `host-only`"), "{error}");

        for bad in [
            (Some(OsStr::new("lan")), Vec::new()),
            (Some(OsStr::new("")), Vec::new()),
            (Some(OsStr::new("host-only")), vec![OsString::from("0")]),
            (Some(OsStr::new("host-only")), vec![OsString::from("65536")]),
            (Some(OsStr::new("host-only")), vec![OsString::from("abc")]),
            (Some(OsStr::new("host-only")), vec![OsString::from("1.5")]),
            (
                Some(OsStr::new("host-only")),
                vec![OsString::from("11434"), OsString::from("11434")],
            ),
        ] {
            assert!(
                NetworkPolicy::resolve(&default, bad.0, &bad.1).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn host_port_text_requires_plain_integer_in_range() {
        assert_eq!(parse_host_port_text("11434").unwrap(), 11434);
        for bad in ["", "0", "65536", "abc", "1.5", "+1", " 1"] {
            assert!(parse_host_port_text(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn config_document_network_mutation_validates_and_unset_refuses_missing() {
        let mut document = json!({});
        set_config_network(&mut document, "host-only").unwrap();
        assert_eq!(document["network"], "host-only");
        assert!(set_config_network(&mut document, "lan").is_err());
        unset_config_network(&mut document).unwrap();
        assert!(document.get("network").is_none());
        assert!(unset_config_network(&mut document)
            .unwrap_err()
            .contains("no explicit global network mode"));
        let mut null_document = json!({"network": null});
        assert!(unset_config_network(&mut null_document)
            .unwrap_err()
            .contains("no explicit global network mode"));
    }
}
