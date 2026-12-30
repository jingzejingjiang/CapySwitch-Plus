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

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn validate_transaction_id(tx_id: &str) -> Result<&str> {
    if tx_id.is_empty()
        || tx_id == "."
        || tx_id == ".."
        || tx_id.contains("..")
        || !tx_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(Fail::new(
            "UPDATE_BAD_TX_ID",
            "transaction_id must contain only ASCII letters, digits, '-', '_', or '.'.",
        ));
    }
    Ok(tx_id)
}

fn target_parent_dir(live_bin: &Path) -> Result<&Path> {
    let parent = live_bin.parent().ok_or_else(|| {
        Fail::new(
            "UPDATE_BAD_TARGET",
            "target binary has no parent directory.",
        )
    })?;
    if parent.as_os_str().is_empty() {
        Ok(Path::new("."))
    } else {
        Ok(parent)
    }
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

fn restore_from_backup(
    live_bin: &Path,
    parent: &Path,
    file_name: &str,
    tx_id: &str,
    backup_path: &Path,
    original_hash: &str,
    reason: &str,
) -> Result<RollbackResult> {
    let restore_tmp = parent.join(format!(".{file_name}.restore.{tx_id}"));
    let mut restore_guard = TempFileGuard::new(restore_tmp.clone());

    copy_synced(backup_path, &restore_tmp).map_err(|err| {
        Fail::new(
            "UPDATE_ROLLBACK_FAILED",
            &format!(
                "rollback ({reason}) failed while staging backup {}: {}",
                backup_path.display(),
                err.message
            ),
        )
    })?;

    let staged_restore_hash = sha256_file(&restore_tmp).map_err(|err| {
        Fail::new(
            "UPDATE_ROLLBACK_FAILED",
            &format!(
                "rollback ({reason}) failed while hashing staged backup {}: {}",
                backup_path.display(),
                err.message
            ),
        )
    })?;
    if staged_restore_hash != original_hash {
        return Err(Fail::new(
            "UPDATE_ROLLBACK_FAILED",
            &format!(
                "rollback ({reason}) aborted: backup {} hash mismatch.",
                backup_path.display()
            ),
        ));
    }

    fs::rename(&restore_tmp, live_bin).map_err(|err| {
        Fail::new(
            "UPDATE_ROLLBACK_FAILED",
            &format!(
                "rollback ({reason}) failed to replace target with backup {}: {err}",
                backup_path.display()
            ),
        )
    })?;
    restore_guard.disarm();

    let restored_hash = sha256_file(live_bin).map_err(|err| {
        Fail::new(
            "UPDATE_ROLLBACK_FAILED",
            &format!(
                "rollback ({reason}) replaced target but failed to verify hash (backup {}): {}",
                backup_path.display(),
                err.message
            ),
        )
    })?;
    if restored_hash != original_hash {
        return Err(Fail::new(
            "UPDATE_ROLLBACK_FAILED",
            &format!(
                "rollback ({reason}) post-restore hash mismatch (backup {}).",
                backup_path.display()
            ),
        ));
    }

    Ok(RollbackResult {
        applied: false,
        rolled_back: true,
        active_version: None,
        backup_path: Some(backup_path.to_path_buf()),
        verified_sha256: restored_hash,
        reason: reason.to_owned(),
    })
}

/// Verifies `staged_bin`, atomically backs up `live_bin`, performs an atomic swap via a
/// temp file in the target directory, validates post-swap SHA-256 + `health_check`, and
/// rolls back to the verified backup if anything fails.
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
    let tx_id = validate_transaction_id(&manifest.transaction_id)?;
    let staged_hash =
        verify_artifact_sha256(staged_bin, &manifest.target_sha256, manifest.expected_size)?;

    if !live_bin.is_file() {
        return Err(Fail::new(
            "UPDATE_LIVE_MISSING",
            "active target binary does not exist.",
        ));
    }

    let parent = target_parent_dir(live_bin)?;
    fs::create_dir_all(backup_dir)?;
    let file_name = live_bin
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("binary");
    let backup_path = backup_dir.join(format!("{file_name}.bak.{tx_id}"));
    let backup_tmp = backup_dir.join(format!(".{file_name}.bak.{tx_id}.tmp"));
    let original_hash = sha256_file(live_bin)?;

    {
        let mut backup_guard = TempFileGuard::new(backup_tmp.clone());
        copy_synced(live_bin, &backup_tmp)?;
        if sha256_file(&backup_tmp)? != original_hash {
            return Err(Fail::new(
                "UPDATE_BACKUP_VERIFY_FAILED",
                "backup verification failed before swap.",
            ));
        }
        // Atomic replace of any stale backup for this transaction_id.
        fs::rename(&backup_tmp, &backup_path)?;
        backup_guard.disarm();
    }

    let temp_path = parent.join(format!(".{file_name}.swap.{tx_id}"));
    let mut swap_guard = TempFileGuard::new(temp_path.clone());
    copy_synced(staged_bin, &temp_path)?;
    if sha256_file(&temp_path)? != staged_hash {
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
        // Guard removes temp_path on return. Never overwrite a locked/live target in place.
        match sha256_file(live_bin) {
            Ok(current_hash) if current_hash == original_hash => {
                return Ok(RollbackResult {
                    applied: false,
                    rolled_back: false,
                    active_version: None,
                    backup_path: Some(backup_path),
                    verified_sha256: current_hash,
                    reason: "atomic_rename_failed".to_owned(),
                });
            }
            _ => {
                return restore_from_backup(
                    live_bin,
                    parent,
                    file_name,
                    tx_id,
                    &backup_path,
                    &original_hash,
                    "atomic_rename_failed",
                );
            }
        }
    }
    swap_guard.disarm();

    let post_hash = match sha256_file(live_bin) {
        Ok(hash) => hash,
        Err(_) => {
            return restore_from_backup(
                live_bin,
                parent,
                file_name,
                tx_id,
                &backup_path,
                &original_hash,
                "post_swap_hash_read_failed",
            );
        }
    };

    let healthy = post_hash == staged_hash && health_check(live_bin);
    if !healthy {
        let reason = if post_hash != staged_hash {
            "post_swap_hash_mismatch"
        } else {
            "health_check_failed"
        };
        return restore_from_backup(
            live_bin,
            parent,
            file_name,
            tx_id,
            &backup_path,
            &original_hash,
            reason,
        );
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

    fn list_dir_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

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
        assert!(!dir.path().join(".app.exe.swap.tx-1").exists());
        assert!(!backup.join(".app.exe.bak.tx-1.tmp").exists());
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
        assert_eq!(err.unwrap_err().code, "UPDATE_SHA256_MISMATCH");
        assert_eq!(fs::read(&live).unwrap(), b"v1-safe");
        assert!(!backup.exists());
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
        assert!(!dir.path().join(".app.exe.swap.tx-3").exists());
        assert!(!dir.path().join(".app.exe.restore.tx-3").exists());
        assert_eq!(list_dir_names(&backup), vec!["app.exe.bak.tx-3".to_owned()]);
    }

    #[test]
    fn verify_accepts_uppercase_and_mixed_case_hex() {
        let dir = tempdir().unwrap();
        let staged = dir.path().join("staged.bin");
        fs::write(&staged, b"hello-updater").unwrap();
        let lower = sha256_file(&staged).unwrap();
        let upper = lower.to_ascii_uppercase();

        assert_eq!(
            verify_artifact_sha256(&staged, &upper, Some(13)).unwrap(),
            lower
        );
        assert_eq!(
            verify_artifact_sha256(&staged, &format!("  {upper}\n"), None).unwrap(),
            lower
        );
    }

    #[test]
    fn verify_rejects_bad_hash_format_size_mismatch_missing_and_dir() {
        let dir = tempdir().unwrap();
        let staged = dir.path().join("staged.bin");
        fs::write(&staged, b"abc").unwrap();
        let hash = sha256_file(&staged).unwrap();

        assert_eq!(
            verify_artifact_sha256(&staged, "abcd", None)
                .unwrap_err()
                .code,
            "UPDATE_BAD_HASH_FORMAT"
        );
        assert_eq!(
            verify_artifact_sha256(&staged, &"z".repeat(64), None)
                .unwrap_err()
                .code,
            "UPDATE_BAD_HASH_FORMAT"
        );
        assert_eq!(
            verify_artifact_sha256(&staged, &hash, Some(4))
                .unwrap_err()
                .code,
            "UPDATE_SIZE_MISMATCH"
        );
        assert_eq!(
            verify_artifact_sha256(&dir.path().join("missing.bin"), &hash, None)
                .unwrap_err()
                .code,
            "ENOENT"
        );
        assert_eq!(
            verify_artifact_sha256(dir.path(), &hash, None)
                .unwrap_err()
                .code,
            "UPDATE_NOT_FILE"
        );
    }

    #[test]
    fn verify_empty_file_and_large_streaming_file() {
        let dir = tempdir().unwrap();
        let empty = dir.path().join("empty.bin");
        fs::write(&empty, b"").unwrap();
        let empty_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(
            verify_artifact_sha256(&empty, empty_sha, Some(0)).unwrap(),
            empty_sha
        );

        let large = dir.path().join("large.bin");
        let payload = vec![0x5au8; 8192 * 10 + 137];
        fs::write(&large, &payload).unwrap();
        let large_hash = sha256_file(&large).unwrap();
        assert_eq!(
            verify_artifact_sha256(&large, &large_hash, Some(payload.len() as u64)).unwrap(),
            large_hash
        );
    }

    #[test]
    fn stale_backup_is_atomically_overwritten_with_current_live_bytes() {
        let dir = tempdir().unwrap();
        let live = dir.path().join("app.exe");
        let staged = dir.path().join("staged.exe");
        let backup = dir.path().join("backups");
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join("app.exe.bak.tx-stale"), b"stale-old-backup").unwrap();
        fs::write(&live, b"v1-current").unwrap();
        fs::write(&staged, b"v2-new").unwrap();
        let new_hash = sha256_file(&staged).unwrap();

        let manifest = UpdateManifest {
            version: "0.2.0".to_owned(),
            target_sha256: new_hash,
            expected_size: Some(6),
            task_id: "task-stale".to_owned(),
            transaction_id: "tx-stale".to_owned(),
        };

        let res = atomic_swap_with_rollback(&live, &staged, &backup, &manifest, |_| true).unwrap();
        assert!(res.applied);
        assert_eq!(
            fs::read(res.backup_path.as_ref().unwrap()).unwrap(),
            b"v1-current"
        );
        assert_eq!(
            list_dir_names(&backup),
            vec!["app.exe.bak.tx-stale".to_owned()]
        );
    }

    #[test]
    fn missing_live_target_returns_error_without_creating_backup_dir() {
        let dir = tempdir().unwrap();
        let live = dir.path().join("missing.exe");
        let staged = dir.path().join("staged.exe");
        let backup = dir.path().join("backups");
        fs::write(&staged, b"v1-fresh").unwrap();
        let hash = sha256_file(&staged).unwrap();

        let manifest = UpdateManifest {
            version: "0.1.0".to_owned(),
            target_sha256: hash,
            expected_size: Some(8),
            task_id: "task-fresh".to_owned(),
            transaction_id: "tx-fresh".to_owned(),
        };

        let err =
            atomic_swap_with_rollback(&live, &staged, &backup, &manifest, |_| true).unwrap_err();
        assert_eq!(err.code, "UPDATE_LIVE_MISSING");
        assert!(!backup.exists());
        assert!(!live.exists());
    }

    #[test]
    fn invalid_transaction_id_is_rejected() {
        let dir = tempdir().unwrap();
        let live = dir.path().join("app.exe");
        let staged = dir.path().join("staged.exe");
        let backup = dir.path().join("backups");
        fs::write(&live, b"v1").unwrap();
        fs::write(&staged, b"v2").unwrap();
        let hash = sha256_file(&staged).unwrap();

        for bad_tx in ["", ".", "..", "../escape", "tx/1", "tx\\1", "tx 1"] {
            let manifest = UpdateManifest {
                version: "0.2.0".to_owned(),
                target_sha256: hash.clone(),
                expected_size: Some(2),
                task_id: "task-bad-tx".to_owned(),
                transaction_id: bad_tx.to_owned(),
            };
            let err = atomic_swap_with_rollback(&live, &staged, &backup, &manifest, |_| true)
                .unwrap_err();
            assert_eq!(err.code, "UPDATE_BAD_TX_ID", "tx={bad_tx}");
        }
        assert!(!backup.exists());
        assert_eq!(fs::read(&live).unwrap(), b"v1");
    }

    #[test]
    fn restore_failure_reports_error_and_cleans_restore_temp() {
        let dir = tempdir().unwrap();
        let live = dir.path().join("app.exe");
        let backup_path = dir.path().join("app.exe.bak.tx-rf");
        fs::write(&live, b"v2-broken").unwrap();
        fs::write(&backup_path, b"corrupted-backup").unwrap();

        let err = restore_from_backup(
            &live,
            dir.path(),
            "app.exe",
            "tx-rf",
            &backup_path,
            &"0".repeat(64),
            "health_check_failed",
        )
        .unwrap_err();
        assert_eq!(err.code, "UPDATE_ROLLBACK_FAILED");
        assert!(err.message.contains("health_check_failed"));
        assert!(err.message.contains("hash mismatch"));
        assert!(!dir.path().join(".app.exe.restore.tx-rf").exists());
    }
}
