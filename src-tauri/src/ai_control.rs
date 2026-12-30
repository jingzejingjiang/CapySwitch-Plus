#![allow(dead_code)]
//! Local-only, token-free AI/agent control surface contract.
//!
//! Designed so external AI agents, MCP bridges, or local CLI scripts can query
//! account health/quota, trigger safe adapter-verified switching, and verify
//! dual-root isolation without ever seeing raw tokens, cookies, or DPAPI secrets.

use crate::adapter::{AdapterRegistry, ManagedInstance};
use crate::isolation::{verify_dual_roots, DualRootConfig, DualRootReport};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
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
            data,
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

/// Strictly enforces loopback-only binding (`127.0.0.1:<port>` or `[::1]:<port>`).
pub fn is_loopback_bind(addr: &str) -> bool {
    addr.parse::<SocketAddr>()
        .map(|sa| sa.ip().is_loopback())
        .unwrap_or(false)
}

/// Constant-time verification of a local control token against its stored SHA-256 hex.
pub fn verify_control_token(expected_sha256_hex: &str, provided: Option<&str>) -> bool {
    let Some(raw) = provided else {
        return false;
    };
    let expected = expected_sha256_hex.trim();
    if expected.len() != 64 || raw.is_empty() {
        return false;
    }
    let actual = format!("{:x}", Sha256::digest(raw.as_bytes()));
    if actual.len() != expected.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in actual
        .bytes()
        .zip(expected.to_ascii_lowercase().bytes())
    {
        diff |= a ^ b;
    }
    diff == 0
}

/// Allowlist sanitizer that drops any credential/token/cookie/password field.
pub fn sanitize_account_value(raw: &Value) -> SafeAccountSummary {
    let s = |k: &str| raw.get(k).and_then(Value::as_str).map(ToOwned::to_owned);
    SafeAccountSummary {
        id: s("id").unwrap_or_default(),
        label: s("label").unwrap_or_else(|| "unnamed".to_owned()),
        adapter_id: s("adapterId").unwrap_or_else(|| "codex".to_owned()),
        tier: s("tier"),
        active: raw.get("active").and_then(Value::as_bool).unwrap_or(false),
        healthy: raw.get("healthy").and_then(Value::as_bool).unwrap_or(false),
        quota_remaining_pct: raw.get("quotaRemainingPct").and_then(Value::as_f64),
        reset_at: s("resetAt"),
        dual_root_verified: raw
            .get("dualRootVerified")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

pub fn dispatch_control(
    req: &ControlRequest,
    registry: &AdapterRegistry,
    requires_token_for_mutation: bool,
    authorized_mutation: bool,
) -> ControlResponse {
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
            if requires_token_for_mutation && !authorized_mutation {
                return ControlResponse::err(
                    "switch_account",
                    "UNAUTHORIZED",
                    "local control token required for mutating operation.",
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
            ControlResponse {
                ok: outcome.ok && verified.ok && verified.verified,
                op: "switch_account".to_owned(),
                code: verified.code.clone().or(outcome.code.clone()),
                message: verified.message.clone(),
                data: json!({ "launch": outcome, "verify": verified }),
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
            ControlResponse {
                ok: report.ok,
                op: "verify_state".to_owned(),
                code: report.reason.clone(),
                message: if report.ok {
                    "dual roots verified".to_owned()
                } else {
                    "dual root verification failed".to_owned()
                },
                data: serde_json::to_value(report).unwrap_or(Value::Null),
            }
        }
    }
}

/// Parses headless CLI invocations such as:
/// `--ai-control list_accounts --json`
/// `--ai-control get_status --json`
/// `--ai-control switch_account --adapter codex --instance acc-1 --json`
pub fn parse_control_args(args: &[String]) -> Option<ControlRequest> {
    let idx = args.iter().position(|a| a == "--ai-control")?;
    let op = args.get(idx + 1)?.as_str();
    let flag = |name: &str| -> Option<String> {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    match op {
        "list_accounts" => Some(ControlRequest::ListAccounts {
            adapter_id: flag("--adapter"),
        }),
        "get_quota" => Some(ControlRequest::GetQuota {
            instance_id: flag("--instance"),
        }),
        "get_status" => Some(ControlRequest::GetStatus),
        "switch_account" => Some(ControlRequest::SwitchAccount {
            adapter_id: flag("--adapter")?,
            instance_id: flag("--instance")?,
        }),
        "verify_state" => Some(ControlRequest::VerifyState {
            instance_id: flag("--instance")?,
            codex_home: PathBuf::from(flag("--codex-home")?),
            electron_user_data: PathBuf::from(flag("--electron-dir")?),
            expected_auth_sha256: flag("--expected-auth-sha256"),
        }),
        _ => None,
    }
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
            Ok(AdapterOutcome::ok("started", "ok", true))
        }
        fn stop_instance(&self, _instance_id: &str) -> Result<AdapterOutcome> {
            Ok(AdapterOutcome::ok("stopped", "ok", false))
        }
        fn remove_instance(&self, _instance_id: &str) -> Result<AdapterOutcome> {
            Ok(AdapterOutcome::ok("removed", "ok", false))
        }
    }

    #[test]
    fn loopback_bind_rejects_non_loopback_addresses() {
        assert!(is_loopback_bind("127.0.0.1:17890"));
        assert!(is_loopback_bind("[::1]:17890"));
        assert!(!is_loopback_bind("0.0.0.0:17890"));
        assert!(!is_loopback_bind("192.168.1.5:17890"));
        assert!(!is_loopback_bind("localhost:17890"));
    }

    #[test]
    fn control_token_verification_is_strict() {
        let secret = "local-secret-demo-value";
        let expected_hash = format!("{:x}", Sha256::digest(secret.as_bytes()));
        assert!(verify_control_token(&expected_hash, Some(secret)));
        assert!(!verify_control_token(&expected_hash, Some("wrong")));
        assert!(!verify_control_token(&expected_hash, None));
    }

    #[test]
    fn sanitizer_strips_raw_secret_fields() {
        let dirty = json!({
            "id": "acc-1",
            "label": "Work",
            "adapterId": "codex",
            "tier": "plus",
            "active": true,
            "healthy": true,
            "quotaRemainingPct": 50.0,
            "dualRootVerified": true,
            "accessToken": "SECRET_TOKEN",
            "refreshToken": "SECRET_REFRESH",
            "cookie": "SECRET_COOKIE",
            "password": "SECRET_PASSWORD"
        });
        let safe = sanitize_account_value(&dirty);
        let serialized = serde_json::to_string(&safe).unwrap();
        assert!(!serialized.contains("SECRET_"));
    }

    #[test]
    fn mutation_requires_token_when_enabled() {
        let mut reg = AdapterRegistry::new();
        reg.register(Arc::new(StubAdapter)).unwrap();
        let req = ControlRequest::SwitchAccount {
            adapter_id: "codex".to_owned(),
            instance_id: "acc-1".to_owned(),
        };
        let denied = dispatch_control(&req, &reg, true, false);
        assert!(!denied.ok);
        assert_eq!(denied.code.as_deref(), Some("UNAUTHORIZED"));

        let allowed = dispatch_control(&req, &reg, true, true);
        assert!(allowed.ok);
    }

    #[test]
    fn parse_cli_control_args_works() {
        let args: Vec<String> = [
            "capyswitch-plus",
            "--ai-control",
            "switch_account",
            "--adapter",
            "codex",
            "--instance",
            "acc-1",
            "--json",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        assert_eq!(
            parse_control_args(&args),
            Some(ControlRequest::SwitchAccount {
                adapter_id: "codex".to_owned(),
                instance_id: "acc-1".to_owned(),
            })
        );
    }
}
