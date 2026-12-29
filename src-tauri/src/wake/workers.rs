//! Local-only, opt-in console entry. Supports full CLI/tool execution permissions.
use super::*;
use crate::{engine::Profile, online, quota};
use serde::Deserialize;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    sync::mpsc,
    time::Duration,
};

const NAMES: [&str; 2] = ["A", "B"];
const DEFAULT_TIMEOUT: i64 = 900_000;
const MIN_TIMEOUT: i64 = 30_000;
const MAX_TIMEOUT: i64 = 3_600_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    id: String,
    #[serde(rename = "A")]
    a: Option<String>,
    #[serde(rename = "B")]
    b: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default, rename = "timeoutMs")]
    timeout_ms: Option<i64>,
}

fn parse(raw: &[u8]) -> Result<Batch> {
    let raw = raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(raw);
    let mut b: Batch = serde_json::from_slice(raw).map_err(|_| {
        crate::Fail::from("请输入 UTF-8 JSON 对象，仅支持 id、A、B、cwd、timeoutMs。")
    })?;
    if b.id.is_empty()
        || b.id.len() > 96
        || !b
            .id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
        || b.a.is_none() && b.b.is_none()
    {
        return Err("需要英文任务编号和至少一个分工。".into());
    }
    if let Some(dir) = &b.cwd {
        if dir.trim().is_empty() || !Path::new(dir).is_dir() {
            return Err("工作目录不存在或无效。".into());
        }
        b.cwd = Some(std::path::absolute(dir)?.to_string_lossy().into_owned());
    }
    if let Some(ms) = b.timeout_ms {
        if !(MIN_TIMEOUT..=MAX_TIMEOUT).contains(&ms) {
            return Err("timeoutMs 超出允许范围。".into());
        }
    }
    let sensitive = regex::Regex::new(r"(?i)(-----BEGIN [A-Z ]*PRIVATE KEY|github_pat_|gh[pousr]_[\w-]{20,}|sk-[\w-]{20,}|AIza[0-9A-Za-z_-]{35}|AKIA[0-9A-Z]{16}|eyJ[\w-]{20,}\.[\w-]+\.|bearer\s+[\w.-]{16,}|authorization\s*:\s*basic\s+[A-Za-z0-9+/=]{12,}|(?:access_token|refresh_token|id_token|api_key|password)[\x22']?\s*[:=]\s*[\x22']?[^\s,]{6,})").unwrap();
    for task in [&b.a, &b.b].into_iter().flatten() {
        if task.trim().is_empty() || task.len() > 65536 || sensitive.is_match(task) {
            return Err("任务为空、超过 64 KiB 或包含疑似凭据。".into());
        }
    }
    Ok(b)
}

fn open(profile: Profile) -> Result<Core> {
    if !profile.verify || profile.isolated {
        return Err("必须只读打开账号库。".into());
    }
    let mut c = Core::new(None, profile, mpsc::channel().0, Default::default());
    c.store.open()?;
    Ok(c)
}

fn pin(row: &V) -> String {
    hash(&format!(
        "worker-v1:{}:{}",
        text(&row["id"]),
        key(&row["identity"])
    ))
}

fn bind(c: &mut Core, file: &Path) -> Result<V> {
    let mut pins = Vec::new();
    let mut users = std::collections::HashSet::new();
    for row in c.store.rows().to_vec() {
        if plan(&row["identity"]) != "plus" {
            continue;
        }
        let (a, active) = c.context(text(&row["id"]))?;
        if active
            || row["needsReauth"] == true
            || plan(&a.identity) != "plus"
            || !users.insert(a.key())
        {
            return Err("请确认两个独立的后台 Plus 已登录。".into());
        }
        pins.push(pin(&row));
    }
    if pins.len() != 2 {
        return Err("首次绑定要求正好两个备用 Plus。".into());
    }
    fs::File::create_new(file)?.write_all(&serde_json::to_vec(&pins)?)?;
    Ok(json!({"bound":NAMES}))
}

fn remaining(q: &V) -> bool {
    plan(q) == "plus"
        && q["limitId"] == "codex"
        && q["session"]["windowMinutes"].as_f64() == Some(300.)
        && q["weekly"]["windowMinutes"].as_f64() == Some(10080.)
        && quota::available(q) == Some(true)
}

fn standby_auth(
    c: &mut Core,
    tag: &str,
    timeout: i64,
) -> std::result::Result<(String, Auth), &'static str> {
    let row = c
        .store
        .rows()
        .iter()
        .find(|r| pin(r) == tag)
        .ok_or("binding_missing")?;
    let id = text(&row["id"]).to_owned();
    if plan(&row["identity"]) != "plus"
        || row["needsReauth"] == true
        || row["onlineQuotaStatus"]["retryAt"]
            .as_i64()
            .unwrap_or_default()
            > ms()
    {
        return Err("account_unavailable");
    }
    let (a, active) = c.context(&id).map_err(|_| "store_error")?;
    if active || plan(&a.identity) != "plus" {
        return Err("login_or_account_changed");
    }
    if a.expires <= ms() + timeout + 60000 {
        return Err("auth_expired");
    }
    if online::due(&a) {
        return Err("reauth_due");
    }
    Ok((id, a))
}

fn claim(root: &Path, id: &str, name: &str) -> Result<()> {
    fs::File::create_new(root.join(format!("{}-{name}.once", hash(id))))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn work(
    root: &Path,
    profile: fn() -> Profile,
    tag: &str,
    name: &str,
    id: &str,
    task: Option<String>,
    work_dir: Option<&Path>,
    timeout: i64,
    is_status: bool,
) -> V {
    let started = ms();
    let mut out = json!({"worker":name,"started":started,"state":"unavailable","submitted":false});
    let result = (|| -> std::result::Result<&str, &str> {
        let mut c = open(profile()).map_err(|_| "store_error")?;
        let live = c.store.current().map_err(|_| "foreground_unknown")?;
        let (account, a) = standby_auth(&mut c, tag, timeout)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join(format!("{name}.lock")))
            .map_err(|_| "lock_error")?;
        fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| "busy")?;
        let sessions = tempfile::tempdir_in(root).map_err(|_| "directory_error")?;
        crate::data::mkdir(&sessions.path().join("login-sessions"))
            .map_err(|_| "directory_error")?;
        let expected = hash(&a.raw);
        let foreground = hash(&live.raw);
        let tag = tag.to_owned();
        let (tx, rx) = mpsc::channel();
        let (status_tx, status_rx) = mpsc::channel();
        let (err_tx, err_rx) = mpsc::channel();
        let workspace = text(&a.identity["userId"]).to_owned();
        let key = (root.to_owned(), id.to_owned(), name.to_owned());
        let running = standby::launch_session(
            sessions.path(),
            &a,
            &account,
            Default::default(),
            0,
            timeout,
            work_dir,
            !is_status && work_dir.is_some(),
            move |rpc, thread| {
                let limits = rpc.call(6, "account/rateLimits/read", json!({}))?;
                let q = quota::usage(&limits, &workspace, ms())?;
                status_tx
                    .send(json!({"used5h":q["session"]["usedPercent"],"usedWeek":q["weekly"]["usedPercent"],
                        "planVerified":plan(&q)=="plus","available":remaining(&q)}))
                    .map_err(|_| "任务已结束")?;
                if !remaining(&q) || task.is_none() {
                    return Ok(());
                }
                let mut now = open(profile()).map_err(|_| {
                    let _ = err_tx.send("store_error");
                    crate::Fail::from("账号库不可用。")
                })?;
                let (_, fresh) = standby_auth(&mut now, &tag, timeout).map_err(|code| {
                    let _ = err_tx.send(code);
                    crate::Fail::from("账号状态已变化。")
                })?;
                if hash(&fresh.raw) != expected || hash(&now.store.current()?.raw) != foreground {
                    let _ = err_tx.send("session_changed");
                    return Err("登录已变化。".into());
                }
                let task = format!("只完成本轮分工，不再调用其他代理或 plus-workers。遵守项目授权范围，不读取或输出凭据。\n\n{}",task.unwrap());
                if claim(&key.0, &key.1, &key.2).is_err() {
                    let _ = err_tx.send("duplicate_batch");
                    return Err("重复任务编号。".into());
                }
                status_tx
                    .send(json!({"submitted":true,"submittedAt":ms()}))
                    .map_err(|_| "任务已结束")?;
                let answer = rpc.answer(thread, &task, "medium")?;
                tx.send(answer)
                    .map_err(|_| crate::Fail::from("任务已结束。"))
            },
        )
        .map_err(|_| "launch_error")?;
        let path = running.cwd.path().to_owned();
        let reply = running
            .rpc
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_millis(timeout as u64));
        drop(running);
        for event in status_rx.try_iter() {
            out.as_object_mut()
                .unwrap()
                .extend(event.as_object().unwrap().clone());
        }
        out["sessionRemoved"] = json!(!path.exists());
        out["foregroundUnchanged"] = json!(c.store.current().is_ok_and(|a| a.raw == live.raw));
        match reply {
            Ok(Ok(())) if out["available"] != true => Err("quota_unavailable"),
            Ok(Ok(())) if is_status => Ok("ready"),
            Ok(Ok(())) => {
                out["answer"] = json!(rx.try_recv().map_err(|_| "no_answer")?);
                Ok("completed")
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err("timeout"),
            _ => Err(err_rx.try_recv().unwrap_or("session_failed")),
        }
    })();
    out["state"] = json!(result.unwrap_or_else(|e| e));
    out["finished"] = json!(ms());
    out
}

fn execute(profile: fn() -> Profile) -> Result<V> {
    let mode = std::env::args().nth(2).unwrap_or_default();
    let request = if matches!(mode.as_str(), "run" | "validate") {
        let mut raw = Vec::new();
        std::io::stdin().take(524289).read_to_end(&mut raw)?;
        if raw.len() > 524288 {
            return Err(crate::Fail::new("invalid_batch", "批次超过 512 KiB。"));
        }
        let b = parse(&raw).map_err(|e| crate::Fail::new("invalid_batch", &e.message))?;
        if mode == "validate" {
            return Ok(
                json!({"valid":true,"submitted":false,"project":b.cwd.is_some(),"timeoutMs":b.timeout_ms.unwrap_or(DEFAULT_TIMEOUT)}),
            );
        }
        Some(b)
    } else {
        None
    };
    let exe = std::env::current_exe()?;
    let base = exe.parent().ok_or("工作目录不可用")?;
    let file = base.join("pair.json");
    if mode == "bind" {
        return bind(&mut open(profile())?, &file);
    }
    let tags: [String; 2] = serde_json::from_slice(&fs::read(file)?)?;
    if tags[0] == tags[1] {
        return Err("重复的账号。".into());
    }
    let (id, tasks, work_dir, timeout) = match mode.as_str() {
        "status" => (String::new(), [None, None], None, 90_000),
        "run" => {
            let b = request.ok_or("缺少任务。")?;
            let timeout = b.timeout_ms.unwrap_or(DEFAULT_TIMEOUT);
            (b.id, [b.a, b.b], b.cwd, timeout)
        }
        _ => return Err("请选择 status 或 run。".into()),
    };
    let data = base.join("state");
    fs::create_dir_all(&data)?;
    let root = data.as_path();
    let batch = id.as_str();
    let work_path = work_dir.as_deref().map(Path::new);
    let is_status = mode == "status";
    let results = std::thread::scope(|s| {
        let mut jobs = Vec::new();
        for ((name, tag), task) in NAMES.into_iter().zip(&tags).zip(tasks) {
            if is_status || task.is_some() {
                jobs.push(s.spawn(move || {
                    work(
                        root, profile, tag, name, batch, task, work_path, timeout, is_status,
                    )
                }));
            }
        }
        jobs.into_iter()
            .map(|j| {
                j.join()
                    .unwrap_or_else(|_| json!({"state":"worker_failed"}))
            })
            .collect::<Vec<_>>()
    });
    Ok(json!({"id":id,"results":results}))
}

pub(crate) fn cli(profile: fn() -> Profile) -> i32 {
    // The standalone process starts without the GUI's network environment.
    // Apply the same loopback-only Windows proxy before spawning any threads.
    if let Some(url) = local_proxy() {
        std::env::set_var("HTTPS_PROXY", &url);
        std::env::set_var("HTTP_PROXY", &url);
    }
    let (code, obj) = match execute(profile) {
        Ok(v) => (0, v),
        Err(e) if e.code == "invalid_batch" => (
            2,
            json!({"error":e.message,"code":e.code,"submitted":false}),
        ),
        Err(_) => (
            2,
            json!({"error":"调度器初始化失败，请检查账号绑定和本地目录。","code":"setup_failed","submitted":false}),
        ),
    };
    if serde_json::to_writer(std::io::stdout().lock(), &obj).is_err() {
        return 3;
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_jobs_before_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let cwd_ok = serde_json::to_vec(&json!({
            "id": "demo-cwd",
            "A": "one",
            "cwd": dir.path().to_string_lossy(),
            "timeoutMs": 600000
        }))
        .unwrap();
        assert!(parse(&cwd_ok).is_ok());
        assert!(parse(br#"{"id":"demo","A":"one","B":"two"}"#).is_ok());
        for bad in [
            r#"{"id":"x"}"#,
            r#"{"id":"x","A":" "}"#,
            r#"{"id":"x","A":"x","A":"y"}"#,
            r#"{"id":"x","A":"text","file":"c"}"#,
            r#"{"id":"x","A":"text","cwd":"Z:\\does-not-exist-987654"}"#,
            r#"{"id":"x","A":"text","timeoutMs":1000}"#,
            r#"{"id":"x","A":"text","timeoutMs":9999999}"#,
            r#"{"id":"x","A":"refresh_token=not-a-real-secret"}"#,
        ] {
            assert!(parse(bad.as_bytes()).is_err());
        }
    }
    #[test]
    fn one_attempt_per_batch_and_worker() {
        let dir = tempfile::tempdir().unwrap();
        claim(dir.path(), "one", "A").unwrap();
        claim(dir.path(), "one", "B").unwrap();
        assert!(claim(dir.path(), "one", "A").is_err());
    }
    #[test]
    fn usable_active_window_but_no_pro_or_exhausted_quota() {
        let reset = ms() / 1000 + 200;
        let mut q = json!({"planType":"plus","limitId":"codex","session":{"usedPercent":57,"windowMinutes":300,"resetsAt":reset},"weekly":{"usedPercent":7,"windowMinutes":10080,"resetsAt":reset}});
        assert!(remaining(&q));
        q["planType"] = json!("pro");
        assert!(!remaining(&q));
        q["planType"] = json!("plus");
        q["weekly"]["usedPercent"] = json!(100);
        assert!(!remaining(&q));
    }
    #[test]
    fn quota_threshold_and_edge_cases() {
        let future = ms() / 1000 + 200;
        let base = || {
            json!({
                "planType": "plus",
                "limitId": "codex",
                "session": {"usedPercent": 97.9, "windowMinutes": 300, "resetsAt": future},
                "weekly": {"usedPercent": 50.0, "windowMinutes": 10080, "resetsAt": future},
            })
        };
        assert!(remaining(&base()));
        let mut at_limit = base();
        at_limit["session"]["usedPercent"] = json!(98.0);
        assert!(!remaining(&at_limit));
        let mut stale = base();
        stale["session"]["resetsAt"] = json!(ms() / 1000 - 1);
        assert!(!remaining(&stale));
        let mut unknown = base();
        unknown["unknownWindow"] = json!(true);
        assert!(!remaining(&unknown));
        let mut denied = base();
        denied["allowed"] = json!(false);
        assert!(!remaining(&denied));
        let mut reached = base();
        reached["limitReached"] = json!(true);
        assert!(!remaining(&reached));
    }
    #[test]
    fn expanded_secret_filter_rejects_common_keys() {
        let synthetic_google = format!("{}SyExampleKey0000000000000000000000000", "AIza");
        let synthetic_aws = format!("{}IOSFODNN7EXAMPLE", "AKIA");
        let synthetic_basic = format!("Authorization: {} dXNlcjpwYXNzMTIzNDU2", "Basic");
        for payload in [synthetic_google, synthetic_aws, synthetic_basic] {
            let body = serde_json::to_vec(&json!({"id": "sec-test", "A": payload})).unwrap();
            assert!(parse(&body).is_err());
        }
    }
}
