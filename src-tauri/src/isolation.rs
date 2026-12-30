#![allow(dead_code)]
//! Dual-root write verification for isolated desktop instances.
//!
//! Safety-check pattern adapted from MIT-licensed `bloodarea/MindMux`
//! (Copyright (c) 2026 MultiOpen contributors) and `tandem-chatgpt-desktop`
//! (Copyright (c) 2026 Jiahao Zhang), verifying both `CODEX_HOME` and the
//! Chromium user-data directory to catch fake-success switches cleanly.

use crate::error::{Fail, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DualRootConfig {
    pub instance_id: String,
    pub codex_home: PathBuf,
    pub electron_user_data: PathBuf,
    pub expected_auth_sha256: Option<String>,
    pub max_stale_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RootCheck {
    pub name: String,
    pub path: String,
    pub exists: bool,
    pub is_dir: bool,
    pub file_count: usize,
    pub fresh_write: bool,
    pub auth_hash_matched: Option<bool>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DualRootReport {
    pub ok: bool,
    pub instance_id: String,
    pub codex_home: RootCheck,
    pub electron_user_data: RootCheck,
    pub reason: Option<String>,
}

fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn normalize_dir(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn inspect_root(
    name: &str,
    path: &Path,
    probe_time: SystemTime,
    max_stale_secs: Option<u64>,
) -> RootCheck {
    let path_str = path.to_string_lossy().into_owned();
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(_) => {
            return RootCheck {
                name: name.to_owned(),
                path: path_str,
                exists: false,
                is_dir: false,
                file_count: 0,
                fresh_write: false,
                auth_hash_matched: None,
                detail: "directory missing".to_owned(),
            };
        }
    };
    if !meta.is_dir() {
        return RootCheck {
            name: name.to_owned(),
            path: path_str,
            exists: true,
            is_dir: false,
            file_count: 0,
            fresh_write: false,
            auth_hash_matched: None,
            detail: "path is not a directory".to_owned(),
        };
    }

    let mut file_count = 0usize;
    let mut fresh_write = false;
    let cutoff = max_stale_secs.and_then(|s| probe_time.checked_sub(Duration::from_secs(s)));

    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            file_count += 1;
            if let Ok(em) = entry.metadata() {
                if let Ok(modified) = em.modified() {
                    let is_fresh = match cutoff {
                        Some(c) => modified >= c,
                        None => modified >= probe_time,
                    };
                    if is_fresh {
                        fresh_write = true;
                    }
                }
            }
        }
    }

    let detail = if file_count == 0 {
        "directory empty".to_owned()
    } else if fresh_write {
        "fresh write observed".to_owned()
    } else {
        "no fresh write observed".to_owned()
    };

    RootCheck {
        name: name.to_owned(),
        path: path_str,
        exists: true,
        is_dir: true,
        file_count,
        fresh_write,
        auth_hash_matched: None,
        detail,
    }
}

/// Verifies that both isolation roots exist, are distinct directories, contain
/// fresh writes, and (when expected) that `codex_home/auth.json` matches the
/// expected SHA-256 digest.
pub fn verify_dual_roots(cfg: &DualRootConfig, probe_time: SystemTime) -> DualRootReport {
    let mut codex = inspect_root("codex_home", &cfg.codex_home, probe_time, cfg.max_stale_secs);
    let electron = inspect_root(
        "electron_user_data",
        &cfg.electron_user_data,
        probe_time,
        cfg.max_stale_secs,
    );

    if !codex.exists || !codex.is_dir {
        return DualRootReport {
            ok: false,
            instance_id: cfg.instance_id.clone(),
            codex_home: codex,
            electron_user_data: electron,
            reason: Some("codex_home_missing".to_owned()),
        };
    }

    if !electron.exists || !electron.is_dir {
        return DualRootReport {
            ok: false,
            instance_id: cfg.instance_id.clone(),
            codex_home: codex,
            electron_user_data: electron,
            reason: Some("electron_root_missing".to_owned()),
        };
    }

    if normalize_dir(&cfg.codex_home) == normalize_dir(&cfg.electron_user_data) {
        return DualRootReport {
            ok: false,
            instance_id: cfg.instance_id.clone(),
            codex_home: codex,
            electron_user_data: electron,
            reason: Some("roots_aliased".to_owned()),
        };
    }

    if let Some(expected) = cfg.expected_auth_sha256.as_deref() {
        let auth_file = cfg.codex_home.join("auth.json");
        let matched = match sha256_file_hex(&auth_file) {
            Ok(actual) => actual.eq_ignore_ascii_case(expected.trim()),
            Err(_) => false,
        };
        codex.auth_hash_matched = Some(matched);
        if !matched {
            codex.detail = "auth.json sha256 mismatch".to_owned();
            return DualRootReport {
                ok: false,
                instance_id: cfg.instance_id.clone(),
                codex_home: codex,
                electron_user_data: electron,
                reason: Some("auth_hash_mismatch".to_owned()),
            };
        }
    }

    if !codex.fresh_write {
        return DualRootReport {
            ok: false,
            instance_id: cfg.instance_id.clone(),
            codex_home: codex,
            electron_user_data: electron,
            reason: Some("stale_codex_home".to_owned()),
        };
    }

    if !electron.fresh_write {
        return DualRootReport {
            ok: false,
            instance_id: cfg.instance_id.clone(),
            codex_home: codex,
            electron_user_data: electron,
            reason: Some("stale_electron_root".to_owned()),
        };
    }

    DualRootReport {
        ok: true,
        instance_id: cfg.instance_id.clone(),
        codex_home: codex,
        electron_user_data: electron,
        reason: None,
    }
}

/// Exact byte-for-byte readback check for generated launch scripts (e.g., `launch.cmd`).
pub fn verify_launch_cmd_exact(path: &Path, expected: &str) -> Result<()> {
    let actual = fs::read_to_string(path)?;
    if actual != expected {
        return Err(Fail::new(
            "LAUNCH_CMD_MISMATCH",
            "launch script readback did not match expected content.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn valid_dual_roots_with_matching_auth_hash_passes() {
        let dir = tempdir().unwrap();
        let codex = dir.path().join("codex-home");
        let electron = dir.path().join("electron");
        fs::create_dir_all(&codex).unwrap();
        fs::create_dir_all(&electron).unwrap();

        let auth_bytes = b"{\"account\":\"demo\"}";
        let auth_path = codex.join("auth.json");
        fs::write(&auth_path, auth_bytes).unwrap();
        fs::write(electron.join("Preferences"), b"{}").unwrap();
        let expected_hash = sha256_file_hex(&auth_path).unwrap();

        let cfg = DualRootConfig {
            instance_id: "acc-01".to_owned(),
            codex_home: codex,
            electron_user_data: electron,
            expected_auth_sha256: Some(expected_hash),
            max_stale_secs: Some(60),
        };
        let report = verify_dual_roots(&cfg, SystemTime::now());
        assert!(report.ok);
        assert_eq!(report.reason, None);
        assert_eq!(report.codex_home.auth_hash_matched, Some(true));
    }

    #[test]
    fn mismatched_auth_hash_catches_fake_switch() {
        let dir = tempdir().unwrap();
        let codex = dir.path().join("codex-home");
        let electron = dir.path().join("electron");
        fs::create_dir_all(&codex).unwrap();
        fs::create_dir_all(&electron).unwrap();
        fs::write(codex.join("auth.json"), b"{\"account\":\"wrong\"}").unwrap();
        fs::write(electron.join("Preferences"), b"{}").unwrap();

        let cfg = DualRootConfig {
            instance_id: "acc-02".to_owned(),
            codex_home: codex,
            electron_user_data: electron,
            expected_auth_sha256: Some("0".repeat(64)),
            max_stale_secs: Some(60),
        };
        let report = verify_dual_roots(&cfg, SystemTime::now());
        assert!(!report.ok);
        assert_eq!(report.reason.as_deref(), Some("auth_hash_mismatch"));
    }

    #[test]
    fn aliased_roots_are_rejected() {
        let dir = tempdir().unwrap();
        let shared = dir.path().join("shared");
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("marker"), b"1").unwrap();

        let cfg = DualRootConfig {
            instance_id: "acc-03".to_owned(),
            codex_home: shared.clone(),
            electron_user_data: shared,
            expected_auth_sha256: None,
            max_stale_secs: Some(60),
        };
        let report = verify_dual_roots(&cfg, SystemTime::now());
        assert!(!report.ok);
        assert_eq!(report.reason.as_deref(), Some("roots_aliased"));
    }

    #[test]
    fn missing_electron_root_fails_closed() {
        let dir = tempdir().unwrap();
        let codex = dir.path().join("codex-home");
        fs::create_dir_all(&codex).unwrap();
        fs::write(codex.join("auth.json"), b"{}").unwrap();

        let cfg = DualRootConfig {
            instance_id: "acc-04".to_owned(),
            codex_home: codex,
            electron_user_data: dir.path().join("missing"),
            expected_auth_sha256: None,
            max_stale_secs: Some(60),
        };
        let report = verify_dual_roots(&cfg, SystemTime::now());
        assert!(!report.ok);
        assert_eq!(report.reason.as_deref(), Some("electron_root_missing"));
    }

    #[test]
    fn launch_cmd_readback_detects_tampering() {
        let dir = tempdir().unwrap();
        let cmd = dir.path().join("launch.cmd");
        let expected = "@echo off\r\nset CODEX_HOME=C:\\demo\r\n";
        fs::write(&cmd, expected).unwrap();
        assert!(verify_launch_cmd_exact(&cmd, expected).is_ok());
        assert!(verify_launch_cmd_exact(&cmd, "@echo off\r\n").is_err());
    }
}
