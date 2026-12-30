#![allow(dead_code)]
//! Standalone SHA-256 atomic swap and rollback updater module.
//!
//! Update verification and rollback pattern adapted from MIT-licensed
//! `bloodarea/MindMux` (Copyright (c) 2026 MultiOpen contributors).

use crate::error::{Fail, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateManifest {
    pub version: String,
    pub target_sha256: String,
    pub expected_size: Option<u64>,
    pub task_id: String,
    pub transaction_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackResult {
    pub applied: bool,
    pub rolled_back: bool,
    pub active_version: Option<String>,
    pub backup_path: Option<PathBuf>,
    pub verified_sha256: String,
    pub reason: String,
}

/// Computes the lowercase hex SHA-256 digest of a file using streaming reads.
pub fn sha256_file(path: &Path) -> Result<String> {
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

/// Verifies artifact existence, optional byte size, and SHA-256 checksum.
pub fn verify_artifact_sha256(
    artifact: &Path,
    expected_hex: &str,
    expected_size: Option<u64>,
) -> Result<String> {
    let expected = expected_hex.trim();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Fail::new(
            "UPDATE_BAD_HASH_FORMAT",
            "expected SHA-256 must be a 64-character hex string.",
        ));
    }
    let meta = fs::metadata(artifact)?;
    if !meta.is_file() {
        return Err(Fail::new(
            "UPDATE_NOT_FILE",
            "staged update artifact is not a regular file.",
        ));
    }
    if let Some(size) = expected_size {
        if meta.len() != size {
            return Err(Fail::new(
                "UPDATE_SIZE_MISMATCH",
                "staged update artifact size did not match manifest.",
            ));
        }
    }
    let actual = sha256_file(artifact)?;
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(Fail::new(
            "UPDATE_SHA256_MISMATCH",
            "staged update artifact SHA-256 verification failed.",
        ));
    }
    Ok(actual)
}

fn copy_synced(src: &Path, dst: &Path) -> Result<()> {
    let mut input = fs::File::open(src)?;
    let mut output = fs::File::create(dst)?;
    let mut buf = [0u8; 8192];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        output.write_all(&buf[..n])?;
    }
    output.sync_all()?;
    Ok(())
}

/// Verifies `staged_bin`, backs up `live_bin`, performs an atomic swap via temp file
/// in the target directory, validates post-swap SHA-256 + `health_check`, and rolls
/// back to the verified backup if anything fails.
pub fn atomic_swap_with_rollback<F>(
    live_bin: &Path,
    staged_bin: &Path,
    backup_dir: &Path,
    manifest: &UpdateManifest,
    health_check: F,
) -> Result<RollbackResult>
where
    F: FnOnce(&Path) -> bool,
{
    let staged_hash =
        verify_artifact_sha256(staged_bin, &manifest.target_sha256, manifest.expected_size)?;

    if !live_bin.is_file() {
        return Err(Fail::new(
            "UPDATE_LIVE_MISSING",
            "active target binary does not exist.",
        ));
    }

    fs::create_dir_all(backup_dir)?;
    let file_name = live_bin
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("binary");
    let backup_path = backup_dir.join(format!("{file_name}.bak.{}", manifest.transaction_id));
    let original_hash = sha256_file(live_bin)?;
    copy_synced(live_bin, &backup_path)?;
    if sha256_file(&backup_path)? != original_hash {
        let _ = fs::remove_file(&backup_path);
        return Err(Fail::new(
            "UPDATE_BACKUP_VERIFY_FAILED",
            "backup verification failed before swap.",
        ));
    }

    let parent = live_bin
        .parent()
        .ok_or_else(|| Fail::new("UPDATE_BAD_TARGET", "target binary has no parent directory."))?;
    let temp_path = parent.join(format!(".{file_name}.swap.{}", manifest.transaction_id));
    copy_synced(staged_bin, &temp_path)?;
    if sha256_file(&temp_path)? != staged_hash {
        let _ = fs::remove_file(&temp_path);
        return Ok(RollbackResult {
            applied: false,
            rolled_back: false,
            active_version: None,
            backup_path: Some(backup_path),
            verified_sha256: original_hash,
            reason: "staged_copy_hash_mismatch".to_owned(),
        });
    }

    if fs::rename(&temp_path, live_bin).is_err() {
        let _ = fs::remove_file(&temp_path);
        let _ = copy_synced(&backup_path, live_bin);
        return Ok(RollbackResult {
            applied: false,
            rolled_back: true,
            active_version: None,
            backup_path: Some(backup_path),
            verified_sha256: sha256_file(live_bin)?,
            reason: "atomic_rename_failed".to_owned(),
        });
    }

    let post_hash = sha256_file(live_bin)?;
    let healthy = post_hash == staged_hash && health_check(live_bin);
    if !healthy {
        let restore_tmp = parent.join(format!(".{file_name}.restore.{}", manifest.transaction_id));
        copy_synced(&backup_path, &restore_tmp)?;
        fs::rename(&restore_tmp, live_bin)?;
        let restored_hash = sha256_file(live_bin)?;
        return Ok(RollbackResult {
            applied: false,
            rolled_back: true,
            active_version: None,
            backup_path: Some(backup_path),
            verified_sha256: restored_hash,
            reason: if post_hash != staged_hash {
                "post_swap_hash_mismatch".to_owned()
            } else {
                "health_check_failed".to_owned()
            },
        });
    }

    Ok(RollbackResult {
        applied: true,
        rolled_back: false,
        active_version: Some(manifest.version.clone()),
        backup_path: Some(backup_path),
        verified_sha256: post_hash,
        reason: "ok".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn successful_swap_updates_binary_and_keeps_backup() {
        let dir = tempdir().unwrap();
        let live = dir.path().join("app.exe");
        let staged = dir.path().join("staged.exe");
        let backup = dir.path().join("backups");
        fs::write(&live, b"v1-binary").unwrap();
        fs::write(&staged, b"v2-binary-ok").unwrap();
        let old_hash = sha256_file(&live).unwrap();
        let new_hash = sha256_file(&staged).unwrap();

        let manifest = UpdateManifest {
            version: "0.2.0".to_owned(),
            target_sha256: new_hash.clone(),
            expected_size: Some(12),
            task_id: "task-1".to_owned(),
            transaction_id: "tx-1".to_owned(),
        };

        let res = atomic_swap_with_rollback(&live, &staged, &backup, &manifest, |_| true).unwrap();
        assert!(res.applied);
        assert!(!res.rolled_back);
        assert_eq!(res.active_version.as_deref(), Some("0.2.0"));
        assert_eq!(res.verified_sha256, new_hash);
        assert_eq!(fs::read(&live).unwrap(), b"v2-binary-ok");
        assert_eq!(
            sha256_file(res.backup_path.as_ref().unwrap()).unwrap(),
            old_hash
        );
    }

    #[test]
    fn bad_checksum_rejects_without_touching_live_binary() {
        let dir = tempdir().unwrap();
        let live = dir.path().join("app.exe");
        let staged = dir.path().join("staged.exe");
        let backup = dir.path().join("backups");
        fs::write(&live, b"v1-safe").unwrap();
        fs::write(&staged, b"corrupted").unwrap();

        let manifest = UpdateManifest {
            version: "0.2.0".to_owned(),
            target_sha256: "f".repeat(64),
            expected_size: None,
            task_id: "task-2".to_owned(),
            transaction_id: "tx-2".to_owned(),
        };

        let err = atomic_swap_with_rollback(&live, &staged, &backup, &manifest, |_| true);
        assert!(err.is_err());
        assert_eq!(fs::read(&live).unwrap(), b"v1-safe");
    }

    #[test]
    fn failed_health_check_rolls_back_to_original_bytes() {
        let dir = tempdir().unwrap();
        let live = dir.path().join("app.exe");
        let staged = dir.path().join("staged.exe");
        let backup = dir.path().join("backups");
        fs::write(&live, b"v1-original").unwrap();
        fs::write(&staged, b"v2-broken").unwrap();
        let old_hash = sha256_file(&live).unwrap();
        let new_hash = sha256_file(&staged).unwrap();

        let manifest = UpdateManifest {
            version: "0.2.0".to_owned(),
            target_sha256: new_hash,
            expected_size: Some(9),
            task_id: "task-3".to_owned(),
            transaction_id: "tx-3".to_owned(),
        };

        let res = atomic_swap_with_rollback(&live, &staged, &backup, &manifest, |_| false).unwrap();
        assert!(!res.applied);
        assert!(res.rolled_back);
        assert_eq!(res.reason, "health_check_failed");
        assert_eq!(res.verified_sha256, old_hash);
        assert_eq!(fs::read(&live).unwrap(), b"v1-original");
    }
}
