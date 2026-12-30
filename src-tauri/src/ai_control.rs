#![allow(dead_code)]
//! Local-only, token-free AI/agent control surface contract.
//!
//! Designed so external AI agents, MCP bridges, or local CLI scripts can query
//! account health/quota, trigger safe adapter-verified switching, and verify
//! dual-root isolation without ever seeing raw tokens, cookies, or DPAPI secrets.

use crate::adapter::{AdapterRegistry, ManagedInstance};
use crate::isolation::{verify_dual_roots, DualRootConfig, DualRootReport};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ControlRequest {
    ListAccounts {
        adapter_id: Option<String>,
    },
    GetQuota {
        instance_id: Option<String>,
    },
    GetStatus,
    SwitchAccount {
        adapter_id: String,
        instance_id: String,
    },
    VerifyState {
        instance_id: String,
        codex_home: PathBuf,
        electron_user_data: PathBuf,
        expected_auth_sha256: Option<String>,
    },
}

impl ControlRequest {
    pub fn op_name(&self) -> &'static str {
        match self {
            Self::ListAccounts { .. } => "list_accounts",
            Self::GetQuota { .. } => "get_quota",
            Self::GetStatus => "get_status",
            Self::SwitchAccount { .. } => "switch_account",
            Self::VerifyState { .. } => "verify_state",
        }
    }

    pub fn is_mutating(&self) -> bool {
        matches!(self, Self::SwitchAccount { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SafeAccountSummary {
    pub id: String,
    pub label: String,
    pub adapter_id: String,
    pub tier: Option<String>,
    pub active: bool,
    pub healthy: bool,
    pub quota_remaining_pct: Option<f64>,
    pub reset_at: Option<String>,
    pub dual_root_verified: bool,
}

impl From<ManagedInstance> for SafeAccountSummary {
    fn from(m: ManagedInstance) -> Self {
        Self {
            id: m.id,
            label: m.label,
            adapter_id: m.adapter_id,
            tier: m.tier,
            active: m.active,
            healthy: m.healthy,
            quota_remaining_pct: m.quota_remaining_pct,
            reset_at: m.reset_at,
            dual_root_verified: m.dual_root_verified,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlResponse {
    pub ok: bool,
    pub op: String,
    pub code: Option<String>,
    pub message: String,
    pub data: Value,
}

impl ControlResponse {
    fn ok(op: &str, data: Value) -> Self {
        Self {
            ok: true,
            op: op.to_owned(),
            code: None,
            message: "ok".to_owned(),
            data: sanitize_json_value(&data),
        }
    }

    fn err(op: &str, code: &str, message: &str) -> Self {
        Self {
            ok: false,
            op: op.to_owned(),
            code: Some(code.to_owned()),
            message: message.to_owned(),
            data: Value::Null,
        }
    }
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Strictly enforces loopback-only binding (`127.0.0.1:<nonzero-port>` or `[::1]:<nonzero-port>`).
/// Rejects `0.0.0.0`, `::`, IPv4-mapped IPv6 (`::ffff:...`), `127.0.0.2`, `localhost`, port `0`,
/// whitespace, and malformed addresses.
pub fn is_loopback_bind(addr: &str) -> bool {
    if addr.is_empty() || addr != addr.trim() {
        return false;
    }
    let Ok(sa) = addr.parse::<SocketAddr>() else {
        return false;
    };
    if sa.port() == 0 {
        return false;
    }
    match sa.ip() {
        IpAddr::V4(v4) => v4 == Ipv4Addr::LOCALHOST,
        IpAddr::V6(v6) => v6 == Ipv6Addr::LOCALHOST,
    }
}

/// Constant-time verification of a local control token against its stored SHA-256 hex digest.
/// Rejects missing, empty, whitespace-only, or whitespace-padded tokens and invalid hex hashes.
pub fn verify_control_token(expected_sha256_hex: &str, provided: Option<&str>) -> bool {
    let Some(raw) = provided else {
        return false;
    };
    if raw.is_empty() || raw.trim().is_empty() || raw != raw.trim() {
        return false;
    }
    let expected = expected_sha256_hex.trim();
    if !is_valid_sha256_hex(expected) {
        return false;
    }
    let actual = format!("{:x}", Sha256::digest(raw.as_bytes()));
    let actual_bytes = actual.as_bytes();
    let expected_bytes = expected.as_bytes();
    if actual_bytes.len() != 64 || expected_bytes.len() != 64 {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in actual_bytes.iter().zip(expected_bytes.iter()) {
        diff |= *a ^ b.to_ascii_lowercase();
    }
    diff == 0
}

fn normalize_key(key: &str) -> String {
    key.bytes()
        .filter(|b| !matches!(b, b'_' | b'-') && !b.is_ascii_whitespace())
        .map(|b| b.to_ascii_lowercase() as char)
        .collect()
}

fn is_sensitive_key(key: &str) -> bool {
    let norm = normalize_key(key);
    if matches!(
        norm.as_str(),
        "token" | "session" | "pwd" | "authheader" | "cookie" | "cookies" | "setcookie"
    ) {
        return true;
    }
    const SENSITIVE_SUBSTRINGS: &[&str] = &[
        "accesstoken",
        "refreshtoken",
        "idtoken",
        "sessiontoken",
        "sessionid",
        "apikey",
        "authorization",
        "bearer",
        "cookie",
        "dpapi",
        "secret",
        "password",
        "passwd",
        "privatekey",
        "credential",
    ];
    SENSITIVE_SUBSTRINGS.iter().any(|pat| norm.contains(pat))
}

/// Recursively strips sensitive keys from arbitrary JSON objects and arrays.
pub fn sanitize_json_value(raw: &Value) -> Value {
    match raw {
        Value::Object(map) => {
            let mut clean = Map::new();
            for (k, v) in map {
                if is_sensitive_key(k) {
                    continue;
                }
                clean.insert(k.clone(), sanitize_json_value(v));
            }
            Value::Object(clean)
        }
        Value::Array(items) => Value::Array(items.iter().map(sanitize_json_value).collect()),
        other => other.clone(),
    }
}

/// Allowlist sanitizer that drops any credential/token/cookie/password field.
pub fn sanitize_account_value(raw: &Value) -> SafeAccountSummary {
    let s = |primary: &str, fallback: &str| {
        raw.get(primary)
            .or_else(|| raw.get(fallback))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    };
    let b = |primary: &str, fallback: &str| {
        raw.get(primary)
            .or_else(|| raw.get(fallback))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    let quota_remaining_pct = raw
        .get("quotaRemainingPct")
        .or_else(|| raw.get("quota_remaining_pct"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());

    SafeAccountSummary {
        id: raw
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        label: raw
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("unnamed")
            .to_owned(),
        adapter_id: s("adapterId", "adapter_id").unwrap_or_else(|| "codex".to_owned()),
        tier: raw
            .get("tier")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        active: b("active", "active"),
        healthy: b("healthy", "healthy"),
        quota_remaining_pct,
        reset_at: s("resetAt", "reset_at"),
        dual_root_verified: b("dualRootVerified", "dual_root_verified"),
    }
}

pub fn dispatch_control(
    req: &ControlRequest,
    registry: &AdapterRegistry,
    requires_token_for_mutation: bool,
    authorized_mutation: bool,
) -> ControlResponse {
    if req.is_mutating() && requires_token_for_mutation && !authorized_mutation {
        return ControlResponse::err(
            req.op_name(),
            "UNAUTHORIZED",
            "local control token required for mutating operation.",
        );
    }

    match req {
        ControlRequest::ListAccounts { adapter_id } => {
            let items: Vec<ManagedInstance> = match adapter_id {
                Some(id) => match registry.get(id) {
                    Some(a) => match a.list_instances() {
                        Ok(v) => v,
                        Err(e) => return ControlResponse::err("list_accounts", e.code, &e.message),
                    },
                    None => {
                        return ControlResponse::err(
                            "list_accounts",
                            "ADAPTER_NOT_FOUND",
                            "requested adapter is not registered.",
                        );
                    }
                },
                None => match registry.list_all_instances() {
                    Ok(v) => v,
                    Err(e) => return ControlResponse::err("list_accounts", e.code, &e.message),
                },
            };
            let safe: Vec<SafeAccountSummary> = items.into_iter().map(Into::into).collect();
            ControlResponse::ok("list_accounts", json!({ "accounts": safe }))
        }
        ControlRequest::GetQuota { instance_id } => {
            let all = match registry.list_all_instances() {
                Ok(v) => v,
                Err(e) => return ControlResponse::err("get_quota", e.code, &e.message),
            };
            let filtered: Vec<SafeAccountSummary> = all
                .into_iter()
                .filter(|m| instance_id.as_deref().is_none_or(|id| m.id == id))
                .map(Into::into)
                .collect();
            ControlResponse::ok("get_quota", json!({ "quotas": filtered }))
        }
        ControlRequest::GetStatus => {
            let descriptors = registry.descriptors();
            let all = match registry.list_all_instances() {
                Ok(v) => v,
                Err(e) => return ControlResponse::err("get_status", e.code, &e.message),
            };
            let active = all
                .iter()
                .find(|m| m.active)
                .map(|m| SafeAccountSummary::from(m.clone()));
            ControlResponse::ok(
                "get_status",
                json!({
                    "adapters": descriptors,
                    "instanceCount": all.len(),
                    "active": active
                }),
            )
        }
        ControlRequest::SwitchAccount {
            adapter_id,
            instance_id,
        } => {
            if adapter_id.trim().is_empty() || instance_id.trim().is_empty() {
                return ControlResponse::err(
                    "switch_account",
                    "INVALID_ARGUMENT",
                    "adapter_id and instance_id must be non-empty.",
                );
            }
            let Some(adapter) = registry.get(adapter_id) else {
                return ControlResponse::err(
                    "switch_account",
                    "ADAPTER_NOT_FOUND",
                    "requested adapter is not registered.",
                );
            };
            let outcome = match adapter.launch_instance(instance_id) {
                Ok(o) => o,
                Err(e) => return ControlResponse::err("switch_account", e.code, &e.message),
            };
            let verified = match adapter.verify_instance(instance_id) {
                Ok(v) => v,
                Err(e) => return ControlResponse::err("switch_account", e.code, &e.message),
            };
            let raw_data = json!({ "launch": outcome, "verify": verified });
            ControlResponse {
                ok: outcome.ok && verified.ok && verified.verified,
                op: "switch_account".to_owned(),
                code: verified.code.clone().or_else(|| outcome.code.clone()),
                message: verified.message.clone(),
                data: sanitize_json_value(&raw_data),
            }
        }
        ControlRequest::VerifyState {
            instance_id,
            codex_home,
            electron_user_data,
            expected_auth_sha256,
        } => {
            let report: DualRootReport = verify_dual_roots(
                &DualRootConfig {
                    instance_id: instance_id.clone(),
                    codex_home: codex_home.clone(),
                    electron_user_data: electron_user_data.clone(),
                    expected_auth_sha256: expected_auth_sha256.clone(),
                    max_stale_secs: Some(300),
                },
                SystemTime::now(),
            );
            let data = sanitize_json_value(&serde_json::to_value(report).unwrap_or(Value::Null));
            ControlResponse {
                ok: data.get("ok").and_then(Value::as_bool).unwrap_or(false),
                op: "verify_state".to_owned(),
                code: data
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                message: if data.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                    "dual roots verified".to_owned()
                } else {
                    "dual root verification failed".to_owned()
                },
                data,
            }
        }
    }
}

/// Strictly parses headless CLI invocations and returns structured JSON errors on invalid input.
/// Returns `None` when `--ai-control` is not present (normal GUI launch).
pub fn parse_control_args_strict(
    args: &[String],
) -> Option<std::result::Result<ControlRequest, ControlResponse>> {
    let positions: Vec<usize> = args
        .iter()
        .enumerate()
        .filter_map(|(i, a)| (a == "--ai-control").then_some(i))
        .collect();
    if positions.is_empty() {
        return None;
    }
    if positions.len() > 1 {
        return Some(Err(ControlResponse::err(
            "unknown",
            "DUPLICATE_FLAG",
            "flag --ai-control may only be specified once.",
        )));
    }
    let idx = positions[0];
    let Some(op_raw) = args.get(idx + 1) else {
        return Some(Err(ControlResponse::err(
            "unknown",
            "MISSING_OPERATION",
            "missing operation after --ai-control.",
        )));
    };
    let op = op_raw.as_str();
    if op.trim().is_empty() || op.starts_with("--") {
        return Some(Err(ControlResponse::err(
            "unknown",
            "MISSING_OPERATION",
            "missing operation after --ai-control.",
        )));
    }

    let mut flags: BTreeMap<&str, String> = BTreeMap::new();
    let mut saw_json = false;
    let rest = &args[idx + 2..];
    let mut i = 0usize;
    while i < rest.len() {
        let token = rest[i].as_str();
        match token {
            "--json" => {
                if saw_json {
                    return Some(Err(ControlResponse::err(
                        op,
                        "DUPLICATE_FLAG",
                        "flag --json may only be specified once.",
                    )));
                }
                saw_json = true;
                i += 1;
            }
            "--adapter"
            | "--instance"
            | "--codex-home"
            | "--electron-dir"
            | "--expected-auth-sha256" => {
                if flags.contains_key(token) {
                    return Some(Err(ControlResponse::err(
                        op,
                        "DUPLICATE_FLAG",
                        &format!("duplicate flag: {token}"),
                    )));
                }
                let Some(val) = rest.get(i + 1) else {
                    return Some(Err(ControlResponse::err(
                        op,
                        "MISSING_FLAG_VALUE",
                        &format!("missing value for flag: {token}"),
                    )));
                };
                if val.starts_with("--") {
                    return Some(Err(ControlResponse::err(
                        op,
                        "MISSING_FLAG_VALUE",
                        &format!("missing value for flag: {token}"),
                    )));
                }
                if val.trim().is_empty() {
                    return Some(Err(ControlResponse::err(
                        op,
                        "INVALID_FLAG_VALUE",
                        &format!("value for flag {token} must be non-empty."),
                    )));
                }
                flags.insert(token, val.clone());
                i += 2;
            }
            other if other.starts_with("--") => {
                return Some(Err(ControlResponse::err(
                    op,
                    "UNKNOWN_FLAG",
                    &format!("unknown flag: {other}"),
                )));
            }
            other => {
                return Some(Err(ControlResponse::err(
                    op,
                    "UNEXPECTED_ARG",
                    &format!("unexpected positional argument: {other}"),
                )));
            }
        }
    }

    let req_flag = |name: &str| -> std::result::Result<String, ControlResponse> {
        flags.get(name).cloned().ok_or_else(|| {
            ControlResponse::err(
                op,
                "MISSING_REQUIRED_FLAG",
                &format!("missing required flag: {name}"),
            )
        })
    };

    let parsed = match op {
        "list_accounts" => Ok(ControlRequest::ListAccounts {
            adapter_id: flags.get("--adapter").cloned(),
        }),
        "get_quota" => Ok(ControlRequest::GetQuota {
            instance_id: flags.get("--instance").cloned(),
        }),
        "get_status" => Ok(ControlRequest::GetStatus),
        "switch_account" => (|| {
            let adapter_id = req_flag("--adapter")?;
            let instance_id = req_flag("--instance")?;
            Ok(ControlRequest::SwitchAccount {
                adapter_id,
                instance_id,
            })
        })(),
        "verify_state" => (|| {
            let instance_id = req_flag("--instance")?;
            let codex_home = PathBuf::from(req_flag("--codex-home")?);
            let electron_user_data = PathBuf::from(req_flag("--electron-dir")?);
            let expected_auth_sha256 = flags.get("--expected-auth-sha256").cloned();
            if let Some(ref hash) = expected_auth_sha256 {
                if !is_valid_sha256_hex(hash.trim()) {
                    return Err(ControlResponse::err(
                        op,
                        "INVALID_FLAG_VALUE",
                        "--expected-auth-sha256 must be a 64-character hex string.",
                    ));
                }
            }
            Ok(ControlRequest::VerifyState {
                instance_id,
                codex_home,
                electron_user_data,
                expected_auth_sha256,
            })
        })(),
        _ => Err(ControlResponse::err(
            op,
            "UNKNOWN_OPERATION",
            &format!("unknown --ai-control operation: {op}"),
        )),
    };
    Some(parsed)
}

/// Parses headless CLI invocations such as:
/// `--ai-control list_accounts --json`
/// `--ai-control get_status --json`
/// `--ai-control switch_account --adapter codex --instance acc-1 --json`
pub fn parse_control_args(args: &[String]) -> Option<ControlRequest> {
    parse_control_args_strict(args).and_then(std::result::Result::ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{AdapterDescriptor, AdapterOutcome, ToolAdapter};
    use crate::error::Result;
    use std::sync::Arc;

    struct StubAdapter;

    impl ToolAdapter for StubAdapter {
        fn descriptor(&self) -> AdapterDescriptor {
            AdapterDescriptor {
                id: "codex".to_owned(),
                display_name: "Codex".to_owned(),
                item_noun: "account".to_owned(),
                supports_isolation: true,
                supports_quota: true,
                version: "1.0.0".to_owned(),
            }
        }
        fn doctor(&self) -> Result<AdapterOutcome> {
            Ok(AdapterOutcome::ok("ready", "ok", true))
        }
        fn list_instances(&self) -> Result<Vec<ManagedInstance>> {
            Ok(vec![ManagedInstance {
                id: "acc-1".to_owned(),
                label: "Primary Plus".to_owned(),
                adapter_id: "codex".to_owned(),
                active: true,
                healthy: true,
                auth_present: true,
                tier: Some("plus".to_owned()),
                quota_remaining_pct: Some(88.0),
                reset_at: Some("2026-12-30T18:00:00Z".to_owned()),
                dual_root_verified: true,
            }])
        }
        fn verify_instance(&self, _instance_id: &str) -> Result<AdapterOutcome> {
            Ok(AdapterOutcome::ok("verified", "dual roots verified", true))
        }
        fn prepare_instance(&self, _instance_id: &str, _label: &str) -> Result<AdapterOutcome> {
            Ok(AdapterOutcome::ok("prepared", "ok", false))
        }
        fn launch_instance(&self, _instance_id: &str) -> Result<AdapterOutcome> {
            Ok(AdapterOutcome::ok("started", "ok", true).with_data(json!({
                "ok": true,
                "nested": {
                    "accessToken": "LEAK_ME",
                    "session_id": "LEAK_SESSION",
                    "note": "safe-note"
                }
            })))
        }
        fn stop_instance(&self, _instance_id: &str) -> Result<AdapterOutcome> {
            Ok(AdapterOutcome::ok("stopped", "ok", false))
        }
        fn remove_instance(&self, _instance_id: &str) -> Result<AdapterOutcome> {
            Ok(AdapterOutcome::ok("removed", "ok", false))
        }
    }

    fn svec(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn loopback_bind_rejects_non_loopback_and_edge_cases() {
        assert!(is_loopback_bind("127.0.0.1:17890"));
        assert!(is_loopback_bind("[::1]:17890"));
        assert!(is_loopback_bind("127.0.0.1:1"));
        assert!(is_loopback_bind("[::1]:65535"));

        // Non-loopback, wildcard, mapped, hostname, ephemeral port, whitespace
        assert!(!is_loopback_bind("0.0.0.0:17890"));
        assert!(!is_loopback_bind("[::]:17890"));
        assert!(!is_loopback_bind("::1:17890"));
        assert!(!is_loopback_bind("[::ffff:127.0.0.1]:17890"));
        assert!(!is_loopback_bind("[::ffff:0.0.0.0]:17890"));
        assert!(!is_loopback_bind("127.0.0.2:17890"));
        assert!(!is_loopback_bind("192.168.1.5:17890"));
        assert!(!is_loopback_bind("localhost:17890"));
        assert!(!is_loopback_bind("127.0.0.1:0"));
        assert!(!is_loopback_bind("[::1]:0"));
        assert!(!is_loopback_bind("127.0.0.1:65536"));
        assert!(!is_loopback_bind("127.0.0.1"));
        assert!(!is_loopback_bind("127.0.0.1:"));
        assert!(!is_loopback_bind(" 127.0.0.1:17890"));
        assert!(!is_loopback_bind("127.0.0.1:17890 "));
        assert!(!is_loopback_bind(""));
    }

    #[test]
    fn control_token_verification_is_strict() {
        let secret = "local-secret-demo-value";
        let expected_hash = format!("{:x}", Sha256::digest(secret.as_bytes()));
        let expected_upper = expected_hash.to_ascii_uppercase();
        assert!(verify_control_token(&expected_hash, Some(secret)));
        assert!(verify_control_token(&expected_upper, Some(secret)));
        assert!(!verify_control_token(&expected_hash, Some("wrong")));
        assert!(!verify_control_token(&expected_hash, Some("")));
        assert!(!verify_control_token(&expected_hash, Some("   ")));
        assert!(!verify_control_token(&expected_hash, Some("\t\n")));
        assert!(!verify_control_token(
            &expected_hash,
            Some(" local-secret-demo-value ")
        ));
        assert!(!verify_control_token(&expected_hash, None));
        assert!(!verify_control_token("not-a-hash", Some(secret)));
        assert!(!verify_control_token(&"z".repeat(64), Some(secret)));
    }

    #[test]
    fn sanitizer_strips_raw_and_nested_secret_fields() {
        let dirty = json!({
            "id": "acc-1",
            "label": "Work",
            "adapterId": "codex",
            "tier": "plus",
            "active": true,
            "healthy": true,
            "authPresent": true,
            "quotaRemainingPct": 50.0,
            "dualRootVerified": true,
            "accessToken": "SECRET_ACCESS",
            "refresh_token": "SECRET_REFRESH",
            "id_token": "SECRET_ID",
            "Cookie": "SECRET_COOKIE",
            "set-cookie": "SECRET_SET_COOKIE",
            "Authorization": "SECRET_AUTH",
            "api_key": "SECRET_API_KEY",
            "dpapi": "SECRET_DPAPI",
            "client_secret": "SECRET_CLIENT",
            "password": "SECRET_PASSWORD",
            "session": "SECRET_SESSION",
            "nested": {
                "Bearer": "SECRET_BEARER",
                "private_key": "SECRET_KEY",
                "safeField": "keep-me"
            },
            "items": [
                { "accessToken": "SECRET_ARR_TOKEN", "name": "item-1" }
            ]
        });

        let safe = sanitize_account_value(&dirty);
        let serialized = serde_json::to_string(&safe).unwrap();
        assert!(!serialized.contains("SECRET_"));

        let recursive = sanitize_json_value(&dirty);
        let rec_str = serde_json::to_string(&recursive).unwrap();
        assert!(!rec_str.contains("SECRET_"));
        assert!(rec_str.contains("authPresent"));
        assert!(rec_str.contains("keep-me"));
        assert!(rec_str.contains("item-1"));
    }

    #[test]
    fn mutation_requires_token_and_read_only_does_not() {
        let mut reg = AdapterRegistry::new();
        reg.register(Arc::new(StubAdapter)).unwrap();

        let list_req = ControlRequest::ListAccounts { adapter_id: None };
        assert!(!list_req.is_mutating());
        let list_resp = dispatch_control(&list_req, &reg, true, false);
        assert!(list_resp.ok);

        let switch_req = ControlRequest::SwitchAccount {
            adapter_id: "codex".to_owned(),
            instance_id: "acc-1".to_owned(),
        };
        assert!(switch_req.is_mutating());
        let denied = dispatch_control(&switch_req, &reg, true, false);
        assert!(!denied.ok);
        assert_eq!(denied.code.as_deref(), Some("UNAUTHORIZED"));

        let allowed = dispatch_control(&switch_req, &reg, true, true);
        assert!(allowed.ok);
        let serialized = serde_json::to_string(&allowed).unwrap();
        assert!(!serialized.contains("LEAK_"));
        assert!(serialized.contains("safe-note"));

        let blank_req = ControlRequest::SwitchAccount {
            adapter_id: " ".to_owned(),
            instance_id: "acc-1".to_owned(),
        };
        let invalid = dispatch_control(&blank_req, &reg, true, true);
        assert!(!invalid.ok);
        assert_eq!(invalid.code.as_deref(), Some("INVALID_ARGUMENT"));
    }

    #[test]
    fn parse_cli_control_args_strict_handles_edge_cases() {
        assert_eq!(parse_control_args_strict(&svec(&["capyswitch-plus"])), None);

        let ok_args = svec(&[
            "capyswitch-plus",
            "--ai-control",
            "switch_account",
            "--adapter",
            "codex",
            "--instance",
            "acc-1",
            "--json",
        ]);
        assert_eq!(
            parse_control_args(&ok_args),
            Some(ControlRequest::SwitchAccount {
                adapter_id: "codex".to_owned(),
                instance_id: "acc-1".to_owned(),
            })
        );

        let cases: &[(&[&str], &str)] = &[
            (
                &[
                    "app",
                    "--ai-control",
                    "list_accounts",
                    "--ai-control",
                    "get_status",
                ],
                "DUPLICATE_FLAG",
            ),
            (&["app", "--ai-control"], "MISSING_OPERATION"),
            (&["app", "--ai-control", "--json"], "MISSING_OPERATION"),
            (
                &["app", "--ai-control", "drop_db", "--json"],
                "UNKNOWN_OPERATION",
            ),
            (
                &[
                    "app",
                    "--ai-control",
                    "list_accounts",
                    "--adapter",
                    "a",
                    "--adapter",
                    "b",
                ],
                "DUPLICATE_FLAG",
            ),
            (
                &["app", "--ai-control", "list_accounts", "--adapter"],
                "MISSING_FLAG_VALUE",
            ),
            (
                &[
                    "app",
                    "--ai-control",
                    "switch_account",
                    "--adapter",
                    "--instance",
                    "acc-1",
                ],
                "MISSING_FLAG_VALUE",
            ),
            (
                &["app", "--ai-control", "list_accounts", "--adapter", "   "],
                "INVALID_FLAG_VALUE",
            ),
            (
                &[
                    "app",
                    "--ai-control",
                    "switch_account",
                    "--adapter",
                    "codex",
                ],
                "MISSING_REQUIRED_FLAG",
            ),
            (
                &["app", "--ai-control", "get_status", "--bogus"],
                "UNKNOWN_FLAG",
            ),
            (
                &["app", "--ai-control", "get_status", "extra"],
                "UNEXPECTED_ARG",
            ),
            (
                &[
                    "app",
                    "--ai-control",
                    "verify_state",
                    "--instance",
                    "acc-1",
                    "--codex-home",
                    "/tmp/a",
                    "--electron-dir",
                    "/tmp/b",
                    "--expected-auth-sha256",
                    "bad-hex",
                ],
                "INVALID_FLAG_VALUE",
            ),
        ];

        for (args, expected_code) in cases {
            let err = parse_control_args_strict(&svec(args))
                .expect("should return Some")
                .expect_err("should fail");
            assert!(!err.ok);
            assert_eq!(err.code.as_deref(), Some(*expected_code), "args={args:?}");
            let json_str = serde_json::to_string(&err).unwrap();
            assert!(json_str.contains(expected_code));
        }
    }
}
