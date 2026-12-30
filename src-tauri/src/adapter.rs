#![allow(dead_code)]
//! Unified, provider-agnostic adapter contract for multi-tool account management.
//!
//! Architecture pattern adapted from MIT-licensed `bloodarea/MindMux`
//! (Copyright (c) 2026 MultiOpen contributors) — `doctor/list/prepare/launch/stop/remove`
//! contract translated into native Rust traits with zero Python bridge.

use crate::error::{Fail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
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

impl AdapterRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, adapter: Arc<dyn ToolAdapter>) -> Result<()> {
        let id = adapter.descriptor().id;
        if id.trim().is_empty() {
            return Err(Fail::new("ADAPTER_ID_EMPTY", "Adapter id cannot be empty."));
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

    pub fn get(&self, id: &str) -> Option<Arc<dyn ToolAdapter>> {
        self.adapters.get(id).cloned()
    }

    pub fn descriptors(&self) -> Vec<AdapterDescriptor> {
        self.adapters.values().map(|a| a.descriptor()).collect()
    }

    pub fn list_all_instances(&self) -> Result<Vec<ManagedInstance>> {
        let mut out = Vec::new();
        for adapter in self.adapters.values() {
            out.extend(adapter.list_instances()?);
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
            Ok(vec![ManagedInstance {
                id: format!("{}-1", self.id),
                label: "Work Plus".to_owned(),
                adapter_id: self.id.to_owned(),
                active: true,
                healthy: true,
                auth_present: true,
                tier: Some("plus".to_owned()),
                quota_remaining_pct: Some(72.5),
                reset_at: Some("2026-12-30T14:00:00Z".to_owned()),
                dual_root_verified: true,
            }])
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
        reg.register(Arc::new(DummyAdapter { id: "codex" })).unwrap();
        assert_eq!(reg.len(), 1);
        let dup = reg.register(Arc::new(DummyAdapter { id: "codex" }));
        assert!(dup.is_err());
        reg.register(Arc::new(DummyAdapter { id: "generic" }))
            .unwrap();
        assert_eq!(reg.descriptors().len(), 2);
        assert_eq!(reg.list_all_instances().unwrap().len(), 2);
    }

    #[test]
    fn managed_instance_json_contains_no_secret_fields() {
        let item = DummyAdapter { id: "codex" }
            .list_instances()
            .unwrap()
            .remove(0);
        let v = serde_json::to_value(&item).unwrap();
        let obj = v.as_object().unwrap();
        for forbidden in ["token", "accessToken", "refreshToken", "cookie", "password"] {
            assert!(!obj.contains_key(forbidden));
        }
        assert_eq!(v["dualRootVerified"], json!(true));
    }
}
