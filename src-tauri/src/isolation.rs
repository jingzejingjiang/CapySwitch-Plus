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
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const MAX_LAUNCH_CMD_BYTES: usize = 1024 * 1024;
const SHA256_HEX_LEN: usize = 64;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RootRelation {
    Distinct,
    Aliased,
    Nested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthHashError {
    Missing,
    OutsideRoot,
    Unreadable,
}

fn ct_eq_ascii_ignore_case(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x.to_ascii_lowercase() ^ y.to_ascii_lowercase();
    }
    diff == 0
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == SHA256_HEX_LEN && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn strip_verbatim_prefix(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = raw.strip_prefix(r"\\?\unc\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = raw.strip_prefix("//?/UNC/") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = raw.strip_prefix("//?/unc/") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else if let Some(rest) = raw.strip_prefix("//?/") {
        rest.to_owned()
    } else {
        raw.to_owned()
    }
}

/// Normalizes a path string into canonical components for alias and nesting
/// comparison, handling `\\?\` / `\\?\UNC\` verbatim prefixes, slash direction,
/// redundant separators, `.` / `..`, spaces, and optional case-folding.
fn normalize_components(path: &Path, case_insensitive: bool) -> (String, Vec<String>) {
    let stripped = strip_verbatim_prefix(&path.to_string_lossy());
    let unified = stripped.replace('\\', "/");

    let (root, rest) = if let Some(after_unc) = unified.strip_prefix("//") {
        let mut iter = after_unc.split('/').filter(|s| !s.is_empty());
        let server = iter.next().unwrap_or("");
        let share = iter.next().unwrap_or("");
        let root_str = if share.is_empty() {
            format!("//{}", server)
        } else {
            format!("//{}/{}", server, share)
        };
        let remaining: String = iter.collect::<Vec<_>>().join("/");
        (root_str, remaining)
    } else if unified.len() >= 2
        && unified.as_bytes()[0].is_ascii_alphabetic()
        && unified.as_bytes()[1] == b':'
    {
        let drive = &unified[..2];
        let after = unified[2..].trim_start_matches('/');
        (format!("{}/", drive), after.to_owned())
    } else if let Some(after) = unified.strip_prefix('/') {
        ("/".to_owned(), after.to_owned())
    } else {
        (String::new(), unified)
    };

    let mut segments: Vec<String> = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if let Some(last) = segments.last() {
                if last != ".." {
                    segments.pop();
                    continue;
                }
            }
            if root.is_empty() {
                segments.push("..".to_owned());
            }
            continue;
        }
        if case_insensitive {
            segments.push(seg.to_lowercase());
        } else {
            segments.push(seg.to_owned());
        }
    }

    let norm_root = if case_insensitive {
        root.to_lowercase()
    } else {
        root
    };
    (norm_root, segments)
}

fn compare_roots_with_mode(a: &Path, b: &Path, case_insensitive: bool) -> RootRelation {
    let (root_a, segs_a) = normalize_components(a, case_insensitive);
    let (root_b, segs_b) = normalize_components(b, case_insensitive);
    if root_a != root_b {
        return RootRelation::Distinct;
    }
    if segs_a == segs_b {
        return RootRelation::Aliased;
    }
    if segs_a.starts_with(&segs_b) || segs_b.starts_with(&segs_a) {
        return RootRelation::Nested;
    }
    RootRelation::Distinct
}

fn compare_roots(a: &Path, b: &Path) -> RootRelation {
    compare_roots_with_mode(a, b, cfg!(windows))
}

fn sha256_regular_file_hex(
    root_canonical: &Path,
    auth_file: &Path,
) -> std::result::Result<String, AuthHashError> {
    let link_meta = fs::symlink_metadata(auth_file).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            AuthHashError::Missing
        } else {
            AuthHashError::Unreadable
        }
    })?;

    if link_meta.file_type().is_symlink() {
        let target = fs::canonicalize(auth_file).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                AuthHashError::Missing
            } else {
                AuthHashError::Unreadable
            }
        })?;
        if compare_roots(root_canonical, &target) == RootRelation::Distinct {
            return Err(AuthHashError::OutsideRoot);
        }
    }

    let mut file = fs::File::open(auth_file).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            AuthHashError::Missing
        } else {
            AuthHashError::Unreadable
        }
    })?;

    // Check file type on the opened handle to avoid metadata-then-open TOCTOU.
    let meta = file.metadata().map_err(|_| AuthHashError::Unreadable)?;
    if !meta.is_file() {
        return Err(AuthHashError::Unreadable);
    }

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf).map_err(|_| AuthHashError::Unreadable)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Fail::new("NOT_A_FILE", "Expected a regular file."));
    }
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

fn missing_root_check(name: &str, path: &Path, detail: &str) -> RootCheck {
    RootCheck {
        name: name.to_owned(),
        path: path.to_string_lossy().into_owned(),
        exists: false,
        is_dir: false,
        file_count: 0,
        fresh_write: false,
        auth_hash_matched: None,
        detail: detail.to_owned(),
    }
}

fn inspect_root(
    name: &str,
    path: &Path,
    probe_time: SystemTime,
    max_stale_secs: Option<u64>,
) -> std::result::Result<(RootCheck, PathBuf), RootCheck> {
    let path_str = path.to_string_lossy().into_owned();
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(_) => {
            return Err(missing_root_check(name, path, "directory missing"));
        }
    };
    if !meta.is_dir() {
        return Err(RootCheck {
            name: name.to_owned(),
            path: path_str,
            exists: true,
            is_dir: false,
            file_count: 0,
            fresh_write: false,
            auth_hash_matched: None,
            detail: "path is not a directory".to_owned(),
        });
    }

    // Canonicalize once and fail closed on error so symlink/junction aliasing
    // cannot silently bypass isolation checks.
    let canonical = match fs::canonicalize(path) {
        Ok(c) => c,
        Err(_) => {
            return Err(RootCheck {
                name: name.to_owned(),
                path: path_str,
                exists: true,
                is_dir: true,
                file_count: 0,
                fresh_write: false,
                auth_hash_matched: None,
                detail: "failed to canonicalize directory".to_owned(),
            });
        }
    };

    let mut file_count = 0usize;
    let mut fresh_write = false;
    let cutoff = match max_stale_secs {
        Some(s) => probe_time
            .checked_sub(Duration::from_secs(s))
            .unwrap_or(SystemTime::UNIX_EPOCH),
        None => probe_time,
    };

    if let Ok(entries) = fs::read_dir(&canonical) {
        for entry in entries.flatten() {
            file_count += 1;
            if let Ok(em) = entry.metadata() {
                if let Ok(modified) = em.modified() {
                    if modified >= cutoff {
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

    Ok((
        RootCheck {
            name: name.to_owned(),
            path: path_str,
            exists: true,
            is_dir: true,
            file_count,
            fresh_write,
            auth_hash_matched: None,
            detail,
        },
        canonical,
    ))
}

fn failed_report(
    instance_id: &str,
    codex: RootCheck,
    electron: RootCheck,
    reason: &str,
) -> DualRootReport {
    DualRootReport {
        ok: false,
        instance_id: instance_id.to_owned(),
        codex_home: codex,
        electron_user_data: electron,
        reason: Some(reason.to_owned()),
    }
}

/// Verifies that both isolation roots are absolute, exist, are distinct
/// non-overlapping directories, contain fresh writes, and (when expected) that
/// `codex_home/auth.json` matches the expected SHA-256 digest.
pub fn verify_dual_roots(cfg: &DualRootConfig, probe_time: SystemTime) -> DualRootReport {
    if !cfg.codex_home.is_absolute() || !cfg.electron_user_data.is_absolute() {
        let codex = missing_root_check("codex_home", &cfg.codex_home, "relative path rejected");
        let electron = missing_root_check(
            "electron_user_data",
            &cfg.electron_user_data,
            "relative path rejected",
        );
        return failed_report(
            &cfg.instance_id,
            codex,
            electron,
            "relative_root_not_allowed",
        );
    }

    let (mut codex, codex_canon) =
        match inspect_root("codex_home", &cfg.codex_home, probe_time, cfg.max_stale_secs) {
            Ok(pair) => pair,
            Err(check) => {
                let reason = if check.exists && check.is_dir {
                    "codex_home_canonicalize_failed"
                } else {
                    "codex_home_missing"
                };
                let electron = missing_root_check(
                    "electron_user_data",
                    &cfg.electron_user_data,
                    "skipped due to codex_home failure",
                );
                return failed_report(&cfg.instance_id, check, electron, reason);
            }
        };

    let (electron, electron_canon) = match inspect_root(
        "electron_user_data",
        &cfg.electron_user_data,
        probe_time,
        cfg.max_stale_secs,
    ) {
        Ok(pair) => pair,
        Err(check) => {
            let reason = if check.exists && check.is_dir {
                "electron_root_canonicalize_failed"
            } else {
                "electron_root_missing"
            };
            return failed_report(&cfg.instance_id, codex, check, reason);
        }
    };

    match compare_roots(&codex_canon, &electron_canon) {
        RootRelation::Aliased => {
            return failed_report(&cfg.instance_id, codex, electron, "roots_aliased");
        }
        RootRelation::Nested => {
            return failed_report(&cfg.instance_id, codex, electron, "roots_nested");
        }
        RootRelation::Distinct => {}
    }

    if let Some(expected_raw) = cfg.expected_auth_sha256.as_deref() {
        let expected = expected_raw.trim();
        if !is_valid_sha256_hex(expected) {
            codex.auth_hash_matched = Some(false);
            codex.detail = "expected auth.json sha256 is not 64 hex chars".to_owned();
            return failed_report(
                &cfg.instance_id,
                codex,
                electron,
                "auth_hash_invalid_expected",
            );
        }

        let auth_file = codex_canon.join("auth.json");
        match sha256_regular_file_hex(&codex_canon, &auth_file) {
            Ok(actual) => {
                let matched = ct_eq_ascii_ignore_case(&actual, expected);
                codex.auth_hash_matched = Some(matched);
                if !matched {
                    codex.detail = "auth.json sha256 mismatch".to_owned();
                    return failed_report(&cfg.instance_id, codex, electron, "auth_hash_mismatch");
                }
            }
            Err(AuthHashError::Missing) => {
                codex.auth_hash_matched = Some(false);
                codex.detail = "auth.json missing".to_owned();
                return failed_report(&cfg.instance_id, codex, electron, "auth_file_missing");
            }
            Err(AuthHashError::OutsideRoot) => {
                codex.auth_hash_matched = Some(false);
                codex.detail = "auth.json symlink points outside codex_home".to_owned();
                return failed_report(&cfg.instance_id, codex, electron, "auth_file_outside_root");
            }
            Err(AuthHashError::Unreadable) => {
                codex.auth_hash_matched = Some(false);
                codex.detail = "auth.json unreadable or not a regular file".to_owned();
                return failed_report(&cfg.instance_id, codex, electron, "auth_file_unreadable");
            }
        }
    }

    if !codex.fresh_write {
        return failed_report(&cfg.instance_id, codex, electron, "stale_codex_home");
    }

    if !electron.fresh_write {
        return failed_report(&cfg.instance_id, codex, electron, "stale_electron_root");
    }

    DualRootReport {
        ok: true,
        instance_id: cfg.instance_id.clone(),
        codex_home: codex,
        electron_user_data: electron,
        reason: None,
    }
}

fn normalize_eol_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// Exact byte-for-byte readback check for generated launch scripts (e.g., `launch.cmd`).
/// Rejects CRLF/LF drift, non-UTF-8 tampering, non-regular files, and oversized files.
pub fn verify_launch_cmd_exact(path: &Path, expected: &str) -> Result<()> {
    let file = fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(Fail::new(
            "LAUNCH_CMD_NOT_FILE",
            "launch script path is not a regular file.",
        ));
    }
    if meta.len() > MAX_LAUNCH_CMD_BYTES as u64 {
        return Err(Fail::new(
            "LAUNCH_CMD_TOO_LARGE",
            "launch script exceeds maximum allowed size.",
        ));
    }

    let mut actual = Vec::new();
    let limit = (MAX_LAUNCH_CMD_BYTES + 1) as u64;
    file.take(limit).read_to_end(&mut actual)?;
    if actual.len() > MAX_LAUNCH_CMD_BYTES {
        return Err(Fail::new(
            "LAUNCH_CMD_TOO_LARGE",
            "launch script exceeds maximum allowed size.",
        ));
    }

    let expected_bytes = expected.as_bytes();
    if actual.as_slice() != expected_bytes {
        if normalize_eol_bytes(&actual) == normalize_eol_bytes(expected_bytes) {
            return Err(Fail::new(
                "LAUNCH_CMD_EOL_MISMATCH",
                "launch script line endings did not match expected CRLF/LF.",
            ));
        }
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
    fn auth_missing_unreadable_and_invalid_expected_are_distinct() {
        let dir = tempdir().unwrap();
        let codex = dir.path().join("codex-home");
        let electron = dir.path().join("electron");
        fs::create_dir_all(&codex).unwrap();
        fs::create_dir_all(&electron).unwrap();
        fs::write(codex.join("marker"), b"1").unwrap();
        fs::write(electron.join("Preferences"), b"{}").unwrap();

        let missing_cfg = DualRootConfig {
            instance_id: "acc-missing".to_owned(),
            codex_home: codex.clone(),
            electron_user_data: electron.clone(),
            expected_auth_sha256: Some("a".repeat(64)),
            max_stale_secs: Some(60),
        };
        let r = verify_dual_roots(&missing_cfg, SystemTime::now());
        assert!(!r.ok);
        assert_eq!(r.reason.as_deref(), Some("auth_file_missing"));

        let bad_hex_cfg = DualRootConfig {
            expected_auth_sha256: Some("not-hex".to_owned()),
            ..missing_cfg.clone()
        };
        let r = verify_dual_roots(&bad_hex_cfg, SystemTime::now());
        assert!(!r.ok);
        assert_eq!(r.reason.as_deref(), Some("auth_hash_invalid_expected"));

        fs::create_dir_all(codex.join("auth.json")).unwrap();
        let r = verify_dual_roots(&missing_cfg, SystemTime::now());
        assert!(!r.ok);
        assert_eq!(r.reason.as_deref(), Some("auth_file_unreadable"));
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
    fn nested_roots_are_rejected_while_prefix_siblings_pass() {
        let dir = tempdir().unwrap();
        let codex = dir.path().join("codex");
        let nested_electron = codex.join("electron");
        let sibling_electron = dir.path().join("codex-2");
        fs::create_dir_all(&nested_electron).unwrap();
        fs::create_dir_all(&sibling_electron).unwrap();
        fs::write(codex.join("auth.json"), b"{}").unwrap();
        fs::write(nested_electron.join("Preferences"), b"{}").unwrap();
        fs::write(sibling_electron.join("Preferences"), b"{}").unwrap();

        let nested_cfg = DualRootConfig {
            instance_id: "acc-nested".to_owned(),
            codex_home: codex.clone(),
            electron_user_data: nested_electron.clone(),
            expected_auth_sha256: None,
            max_stale_secs: Some(60),
        };
        assert_eq!(
            verify_dual_roots(&nested_cfg, SystemTime::now())
                .reason
                .as_deref(),
            Some("roots_nested")
        );

        let rev_nested_cfg = DualRootConfig {
            instance_id: "acc-nested-rev".to_owned(),
            codex_home: nested_electron,
            electron_user_data: codex.clone(),
            expected_auth_sha256: None,
            max_stale_secs: Some(60),
        };
        assert_eq!(
            verify_dual_roots(&rev_nested_cfg, SystemTime::now())
                .reason
                .as_deref(),
            Some("roots_nested")
        );

        let sibling_cfg = DualRootConfig {
            instance_id: "acc-sibling".to_owned(),
            codex_home: codex,
            electron_user_data: sibling_electron,
            expected_auth_sha256: None,
            max_stale_secs: Some(60),
        };
        assert!(verify_dual_roots(&sibling_cfg, SystemTime::now()).ok);
    }

    #[test]
    fn windows_path_normalization_handles_case_spaces_slashes_and_verbatim_prefixes() {
        assert_eq!(
            compare_roots_with_mode(
                Path::new(r"\\?\C:\Users\My Name\Codex Home\"),
                Path::new(r"c:/users/my name/sub/../codex home"),
                true,
            ),
            RootRelation::Aliased
        );
        assert_eq!(
            compare_roots_with_mode(
                Path::new(r"\\?\UNC\Server\Share\Iso\Codex"),
                Path::new(r"\\server\share\iso\codex\electron"),
                true,
            ),
            RootRelation::Nested
        );
        assert_eq!(
            compare_roots_with_mode(
                Path::new(r"C:\Iso\Codex"),
                Path::new(r"C:\Iso\Codex Electron"),
                true,
            ),
            RootRelation::Distinct
        );
    }

    #[test]
    fn relative_root_is_rejected() {
        let dir = tempdir().unwrap();
        let abs = dir.path().join("electron");
        fs::create_dir_all(&abs).unwrap();
        let cfg = DualRootConfig {
            instance_id: "acc-rel".to_owned(),
            codex_home: PathBuf::from("relative/codex"),
            electron_user_data: abs,
            expected_auth_sha256: None,
            max_stale_secs: Some(60),
        };
        let report = verify_dual_roots(&cfg, SystemTime::now());
        assert!(!report.ok);
        assert_eq!(report.reason.as_deref(), Some("relative_root_not_allowed"));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_aliased_roots_are_rejected() {
        let dir = tempdir().unwrap();
        let real = dir.path().join("real");
        let link = dir.path().join("link");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("auth.json"), b"{}").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let cfg = DualRootConfig {
            instance_id: "acc-sym".to_owned(),
            codex_home: real,
            electron_user_data: link,
            expected_auth_sha256: None,
            max_stale_secs: Some(60),
        };
        let report = verify_dual_roots(&cfg, SystemTime::now());
        assert!(!report.ok);
        assert_eq!(report.reason.as_deref(), Some("roots_aliased"));
    }

    #[test]
    fn huge_max_stale_secs_does_not_invert_to_strict_cutoff() {
        let dir = tempdir().unwrap();
        let codex = dir.path().join("codex-home");
        let electron = dir.path().join("electron");
        fs::create_dir_all(&codex).unwrap();
        fs::create_dir_all(&electron).unwrap();
        fs::write(codex.join("auth.json"), b"{}").unwrap();
        fs::write(electron.join("Preferences"), b"{}").unwrap();

        let cfg = DualRootConfig {
            instance_id: "acc-stale-overflow".to_owned(),
            codex_home: codex,
            electron_user_data: electron,
            expected_auth_sha256: None,
            max_stale_secs: Some(u64::MAX),
        };
        let future = SystemTime::now() + Duration::from_secs(3600);
        let report = verify_dual_roots(&cfg, future);
        assert!(report.ok);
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
    fn launch_cmd_readback_detects_tampering_eol_and_non_utf8() {
        let dir = tempdir().unwrap();
        let cmd = dir.path().join("launch.cmd");
        let expected = "@echo off\r\nset CODEX_HOME=C:\\demo dir\r\n";
        fs::write(&cmd, expected).unwrap();
        assert!(verify_launch_cmd_exact(&cmd, expected).is_ok());

        // LF instead of CRLF must fail with LAUNCH_CMD_EOL_MISMATCH.
        let lf_only = "@echo off\nset CODEX_HOME=C:\\demo dir\n";
        fs::write(&cmd, lf_only).unwrap();
        let eol_err = verify_launch_cmd_exact(&cmd, expected).unwrap_err();
        assert_eq!(eol_err.code, "LAUNCH_CMD_EOL_MISMATCH");

        // Content tampering fails with LAUNCH_CMD_MISMATCH.
        fs::write(&cmd, "@echo off\r\n").unwrap();
        let content_err = verify_launch_cmd_exact(&cmd, expected).unwrap_err();
        assert_eq!(content_err.code, "LAUNCH_CMD_MISMATCH");

        // Non-UTF-8 bytes must also report LAUNCH_CMD_MISMATCH cleanly.
        fs::write(&cmd, [0xFFu8, 0xFE, 0x00, 0x41]).unwrap();
        let utf8_err = verify_launch_cmd_exact(&cmd, expected).unwrap_err();
        assert_eq!(utf8_err.code, "LAUNCH_CMD_MISMATCH");

        // Directory path fails with LAUNCH_CMD_NOT_FILE.
        let dir_err = verify_launch_cmd_exact(dir.path(), expected).unwrap_err();
        assert_eq!(dir_err.code, "LAUNCH_CMD_NOT_FILE");
    }
}
