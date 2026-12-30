#![allow(dead_code)]
//! Unified, provider-agnostic adapter contract for multi-tool account management.
//!
//! Architecture pattern adapted from MIT-licensed `bloodarea/MindMux`
//! (Copyright (c) 2026 MultiOpen contributors) — `doctor/list/prepare/launch/stop/remove`
//! contract translated into native Rust traits with zero Python bridge.

use crate::error::{Fail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterAction {
    Doctor,
    List,
    Prepare,
    Launch,
    Stop,
    Remove,
    Quota,
    Verify,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterDescriptor {
    pub id: String,
    pub display_name: String,
    pub item_noun: String,
    pub supports_isolation: bool,
    pub supports_quota: bool,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IsolationRoots {
    pub codex_home: PathBuf,
    pub electron_user_data: PathBuf,
}

/// Token-free summary of a managed instance safe to expose to UI and AI callers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedInstance {
    pub id: String,
    pub label: String,
    pub adapter_id: String,
    pub active: bool,
    pub healthy: bool,
    pub auth_present: bool,
    pub tier: Option<String>,
    pub quota_remaining_pct: Option<f64>,
    pub reset_at: Option<String>,
    pub dual_root_verified: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterOutcome {
    pub ok: bool,
    pub status: String,
    pub code: Option<String>,
    pub message: String,
    pub verified: bool,
    pub data: Option<Value>,
}

impl AdapterOutcome {
    pub fn ok(status: impl Into<String>, message: impl Into<String>, verified: bool) -> Self {
        Self {
            ok: true,
            status: status.into(),
            code: None,
            message: message.into(),
            verified,
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn err(
        status: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            ok: false,
            status: status.into(),
            code: Some(code.into()),
            message: message.into(),
            verified: false,
            data: None,
        }
    }
}

fn normalize_adapter_id(id: &str) -> String {
    id.trim().to_ascii_lowercase()
}

/// Provider-agnostic trait implemented by each desktop/CLI tool adapter.
pub trait ToolAdapter: Send + Sync {
    fn descriptor(&self) -> AdapterDescriptor;
    fn doctor(&self) -> Result<AdapterOutcome>;
    fn list_instances(&self) -> Result<Vec<ManagedInstance>>;
    fn verify_instance(&self, instance_id: &str) -> Result<AdapterOutcome>;
    fn prepare_instance(&self, instance_id: &str, label: &str) -> Result<AdapterOutcome>;
    fn launch_instance(&self, instance_id: &str) -> Result<AdapterOutcome>;
    fn stop_instance(&self, instance_id: &str) -> Result<AdapterOutcome>;
    fn remove_instance(&self, instance_id: &str) -> Result<AdapterOutcome>;
}

#[derive(Default)]
pub struct AdapterRegistry {
    adapters: BTreeMap<String, Arc<dyn ToolAdapter>>,
}

impl fmt::Debug for AdapterRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ids: Vec<&str> = self.adapters.keys().map(String::as_str).collect();
        f.debug_struct("AdapterRegistry")
            .field("adapter_ids", &ids)
            .finish()
    }
}

impl AdapterRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, adapter: Arc<dyn ToolAdapter>) -> Result<()> {
        let raw_id = adapter.descriptor().id;
        let id = normalize_adapter_id(&raw_id);
        if id.is_empty() {
            return Err(Fail::new("ADAPTER_ID_EMPTY", "Adapter id cannot be empty."));
        }
        if id.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(Fail::new(
                "ADAPTER_ID_INVALID",
                "Adapter id cannot contain whitespace or control characters.",
            ));
        }
        if self.adapters.contains_key(&id) {
            return Err(Fail::new(
                "ADAPTER_DUPLICATE",
                "Adapter id is already registered.",
            ));
        }
        self.adapters.insert(id, adapter);
        Ok(())
    }

    pub fn contains(&self, id: &str) -> bool {
        let key = normalize_adapter_id(id);
        !key.is_empty() && self.adapters.contains_key(&key)
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn ToolAdapter>> {
        let key = normalize_adapter_id(id);
        if key.is_empty() {
            return None;
        }
        self.adapters.get(&key).cloned()
    }

    pub fn get_required(&self, id: &str) -> Result<Arc<dyn ToolAdapter>> {
        self.get(id).ok_or_else(|| {
            Fail::new("ADAPTER_NOT_FOUND", "Requested adapter is not registered.")
        })
    }

    pub fn descriptors(&self) -> Vec<AdapterDescriptor> {
        self.adapters.values().map(|a| a.descriptor()).collect()
    }

    pub fn list_instances_for(&self, id: &str) -> Result<Vec<ManagedInstance>> {
        let adapter = self.get_required(id)?;
        adapter.list_instances()
    }

    pub fn list_all_instances(&self) -> Result<Vec<ManagedInstance>> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for adapter in self.adapters.values() {
            for item in adapter.list_instances()? {
                let key = (
                    normalize_adapter_id(&item.adapter_id),
                    item.id.trim().to_owned(),
                );
                if key.1.is_empty() || !seen.insert(key) {
                    return Err(Fail::new(
                        "INSTANCE_DUPLICATE",
                        "Adapter returned an empty or duplicate instance id.",
                    ));
                }
                out.push(item);
            }
        }
        Ok(out)
    }

    pub fn len(&self) -> usize {
        self.adapters.len()
    }

    pub fn is_empty(&self) -> bool {
        self.adapters.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct DummyAdapter {
        id: &'static str,
        fail_list: bool,
        dup_instances: bool,
    }

    impl DummyAdapter {
        fn ok(id: &'static str) -> Self {
            Self {
                id,
                fail_list: false,
                dup_instances: false,
            }
        }
    }

    impl ToolAdapter for DummyAdapter {
        fn descriptor(&self) -> AdapterDescriptor {
            AdapterDescriptor {
                id: self.id.to_owned(),
                display_name: format!("Tool {}", self.id),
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
            if self.fail_list {
                return Err(Fail::new("ADAPTER_OFFLINE", "Adapter unavailable."));
            }
            let one = ManagedInstance {
                id: format!("{}-1", self.id.trim()),
                label: "Work Plus".to_owned(),
                adapter_id: self.id.trim().to_owned(),
                active: true,
                healthy: true,
                auth_present: true,
                tier: Some("plus".to_owned()),
                quota_remaining_pct: Some(72.5),
                reset_at: Some("2026-12-30T14:00:00Z".to_owned()),
                dual_root_verified: true,
            };
            if self.dup_instances {
                return Ok(vec![one.clone(), one]);
            }
            Ok(vec![one])
        }

        fn verify_instance(&self, instance_id: &str) -> Result<AdapterOutcome> {
            Ok(
                AdapterOutcome::ok("verified", "dual roots verified", true)
                    .with_data(json!({ "instanceId": instance_id })),
            )
        }

        fn prepare_instance(&self, _instance_id: &str, _label: &str) -> Result<AdapterOutcome> {
            Ok(AdapterOutcome::ok("prepared", "ready", false))
        }

        fn launch_instance(&self, _instance_id: &str) -> Result<AdapterOutcome> {
            Ok(AdapterOutcome::ok("started", "launched", true))
        }

        fn stop_instance(&self, _instance_id: &str) -> Result<AdapterOutcome> {
            Ok(AdapterOutcome::ok("stopped", "stopped", false))
        }

        fn remove_instance(&self, _instance_id: &str) -> Result<AdapterOutcome> {
            Ok(AdapterOutcome::ok("removed", "removed", false))
        }
    }

    #[test]
    fn registry_registers_and_rejects_duplicates() {
        let mut reg = AdapterRegistry::new();
        assert!(reg.is_empty());
        reg.register(Arc::new(DummyAdapter::ok("codex"))).unwrap();
        assert_eq!(reg.len(), 1);
        assert!(reg.contains("CODEX"));
        assert!(reg.get(" codex ").is_some());

        for variant in ["codex", "CODEX", " codex "] {
            let dup = reg.register(Arc::new(DummyAdapter::ok(variant)));
            assert_eq!(dup.unwrap_err().code, "ADAPTER_DUPLICATE");
        }

        let empty = reg.register(Arc::new(DummyAdapter::ok("   ")));
        assert_eq!(empty.unwrap_err().code, "ADAPTER_ID_EMPTY");

        let invalid = reg.register(Arc::new(DummyAdapter::ok("bad id")));
        assert_eq!(invalid.unwrap_err().code, "ADAPTER_ID_INVALID");

        reg.register(Arc::new(DummyAdapter::ok("generic"))).unwrap();
        assert_eq!(reg.descriptors().len(), 2);
        assert_eq!(reg.list_all_instances().unwrap().len(), 2);
        assert_eq!(reg.list_instances_for("CODEX").unwrap().len(), 1);
        let missing = reg
            .get_required("missing")
            .err()
            .expect("expected ADAPTER_NOT_FOUND");
        assert_eq!(missing.code, "ADAPTER_NOT_FOUND");
        assert!(format!("{:?}", reg).contains("codex"));
    }

    #[test]
    fn list_all_instances_propagates_errors_and_rejects_duplicates() {
        let mut reg = AdapterRegistry::new();
        reg.register(Arc::new(DummyAdapter {
            id: "broken",
            fail_list: true,
            dup_instances: false,
        }))
        .unwrap();
        assert_eq!(
            reg.list_all_instances().unwrap_err().code,
            "ADAPTER_OFFLINE"
        );

        let mut dup_reg = AdapterRegistry::new();
        dup_reg
            .register(Arc::new(DummyAdapter {
                id: "dup",
                fail_list: false,
                dup_instances: true,
            }))
            .unwrap();
        assert_eq!(
            dup_reg.list_all_instances().unwrap_err().code,
            "INSTANCE_DUPLICATE"
        );
    }

    #[test]
    fn managed_instance_json_and_debug_contain_no_secret_fields() {
        let item = DummyAdapter::ok("codex")
            .list_instances()
            .unwrap()
            .remove(0);
        let v = serde_json::to_value(&item).unwrap();
        let obj = v.as_object().unwrap();
        let dbg = format!("{:?}", item).to_ascii_lowercase();
        for forbidden in [
            "token",
            "accesstoken",
            "refreshtoken",
            "access_token",
            "refresh_token",
            "cookie",
            "password",
            "secret",
            "api_key",
            "apikey",
        ] {
            assert!(!obj.contains_key(forbidden));
            assert!(!dbg.contains(forbidden));
        }
        assert_eq!(v["dualRootVerified"], json!(true));
    }
}
