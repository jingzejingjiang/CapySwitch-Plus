//! Beijing wall-clock slots, driven by the existing native scheduler.
mod standby;
#[cfg(all(windows, feature = "plus-workers"))]
pub(crate) mod workers;
use crate::{auth::*, engine::Core, login, online::Query, services, Result};
use serde_json::{json, Value as V};
use std::{
    process::{Child, Stdio},
    sync::atomic::Ordering,
};

const MIN: i64 = 60_000;
const DAY: i64 = 1440 * MIN;
const FIVE: i64 = 300 * MIN;
const BJT: i64 = 480 * MIN;
// A failed probe, a busy account or a short outage may clear up long before the
// next five-hour slot, so keep retrying inside the slot instead of burning it.
const RETRY: i64 = 5 * MIN;
const RETRIES: i64 = 12;

#[derive(Default)]
pub struct Wake {
    pub next: i64,
    status: &'static str,
    running: Option<Running>,
}
struct Running {
    rpc: Option<std::sync::mpsc::Receiver<Result<()>>>,
    child: Child,
    account: String,
    cwd: tempfile::TempDir,
    deadline: i64,
    revision: u64,
}
impl Drop for Running {
    fn drop(&mut self) {
        if self.rpc.is_some() {
            // Let the stdio server and its helpers close the temporary home on EOF.
            for _ in 0..25 {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
        }
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

// A late login or resume catches only the most recent slot, never the backlog.
// Defer active windows to their actual reset within the selected hours.
fn slot(t: i64, settings: &V, last: i64, deferred: i64) -> Option<i64> {
    let start = settings["wakeStart"].as_i64()?;
    let end = settings["wakeEnd"].as_i64()?;
    if start < 0 || end <= start || end > 1440 {
        return None;
    }
    let today = (t + BJT).div_euclid(DAY);
    for day in today..=today + 7 {
        if settings["wakeWeekdays"] == true && (day + 3).rem_euclid(7) >= 5 {
            continue;
        }
        let midnight = day * DAY - BJT;
        let stop = midnight + end * MIN;
        let mut at = midnight + start * MIN;
        while at < stop && at < midnight + start * MIN + 4 * FIVE {
            let due = at.max(deferred);
            if due < stop && t < stop && due > last && t < due + FIVE {
                return Some(due);
            }
            at += FIVE;
        }
    }
    None
}

#[derive(Debug, PartialEq)]
enum Action {
    Wait(i64),
    Skip(&'static str),
    Send,
}
fn decide(q: &V, t: i64) -> Action {
    let s = &q["session"];
    let w = &q["weekly"];
    let Some((used, weekly)) = s["usedPercent"].as_f64().zip(w["usedPercent"].as_f64()) else {
        return Action::Skip("unknown");
    };
    let reset = (s["resetsAt"].as_f64().unwrap_or_default() * 1000.) as i64;
    if q["unknownWindow"] == true
        || q["limitId"] != "codex"
        || (!plan(q).is_empty() && plan(q) != "plus")
        || s["windowMinutes"].as_f64() != Some(300.)
        || w["windowMinutes"].as_f64() != Some(10080.)
        || !(0.0..=100.0).contains(&used)
        || !(0.0..=100.0).contains(&weekly)
        || reset <= 0
        || reset > t + FIVE + MIN
    {
        return Action::Skip("unknown");
    }
    if weekly >= 100. {
        return Action::Skip("weekly");
    }
    // An unused bucket may show a moving now + 5 h reset even before use.
    if reset > t && (used > 0. || reset < t + FIVE - MIN) {
        return Action::Wait(reset + 10_000);
    }
    if used > 0. || q["allowed"] == false || q["limitReached"] == true {
        return Action::Skip("blocked");
    }
    Action::Send
}

fn has_reply(cwd: &tempfile::TempDir) -> bool {
    std::fs::read_to_string(cwd.path().join("reply"))
        .is_ok_and(|reply| reply.trim().eq_ignore_ascii_case("OK"))
}

// The desktop reader uses Windows Internet Settings. The bundled CLI can
// require HTTPS_PROXY instead. Mirror only an enabled loopback proxy, never
// credentials, remote hosts, PAC URLs or a replacement for explicit env vars.
#[cfg(windows)]
fn local_proxy() -> Option<String> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    if ["HTTPS_PROXY", "ALL_PROXY", "HTTP_PROXY"]
        .iter()
        .any(|k| std::env::var_os(k).is_some())
    {
        return None;
    }
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;
    if key.get_value::<u32, _>("ProxyEnable").ok()? != 1 {
        return None;
    }
    let excluded: String = key.get_value("ProxyOverride").unwrap_or_default();
    if excluded
        .to_ascii_lowercase()
        .split(';')
        .any(|s| s.contains("chatgpt") || s.contains("openai") || s == "*")
    {
        return None;
    }
    let server: String = key.get_value("ProxyServer").ok()?;
    let addr = server.trim().parse::<std::net::SocketAddr>().ok()?;
    (addr.ip().is_loopback() && addr.port() > 0).then(|| format!("http://{addr}"))
}

fn clean_command() -> Result<std::process::Command> {
    let exe = login::executable()?;
    let mut cmd = services::command(&exe);
    #[cfg(windows)]
    if let Some(url) = local_proxy() {
        cmd.env("HTTPS_PROXY", &url).env("HTTP_PROXY", &url);
    }
    services::clear_codex_env(&mut cmd);
    Ok(cmd)
}
fn launch(home: &std::path::Path) -> Result<(Child, tempfile::TempDir)> {
    let mut cmd = clean_command()?;
    let cwd = tempfile::tempdir()?;
    // Keep the empty working directory alive until the child exits.
    let child = cmd
        .env("CODEX_SQLITE_HOME", cwd.path())
        .arg("exec")
        .arg("--output-last-message")
        .arg(cwd.path().join("reply"))
        .current_dir(cwd.path())
        .env("CODEX_HOME", home)
        .args([
            "--ephemeral",
            "--skip-git-repo-check",
            "--ignore-user-config",
            "--sandbox",
            "read-only",
            "--model",
            "gpt-5.6-luna",
            "-c",
            "model_reasoning_effort=\"low\"",
            "-c",
            "cli_auth_credentials_store=\"file\"",
            "-c",
            "project_doc_max_bytes=0",
            "-c",
            "features.shell_tool=false",
            "-c",
            "web_search=\"disabled\"",
            "Reply only OK. Do not use tools or read any files.",
        ])
        .stdout(Stdio::null())
        .spawn()?;
    Ok((child, cwd))
}

impl Core {
    pub fn wake_busy(&self, id: &str) -> bool {
        self.schedule
            .wake
            .running
            .as_ref()
            .is_some_and(|r| r.account == id)
    }
    pub fn wake_status(&self) -> V {
        let w = &self.schedule.wake;
        let last = &self.store.index["wakeRun"];
        json!({"next":w.next,"state":w.status,"lastAt":last["at"],"result":last["result"]})
    }
    pub fn wake_for(&self, row: &V, t: i64) -> Option<i64> {
        let s = &self.store.index["settings"];
        if s["wakeEnabled"] != true
            || plan(&row["identity"]) != "plus"
            || row["needsReauth"] == true
            || (s["wakeAllPlus"] != true && self.store.index["activeAccountId"] != row["id"])
        {
            return None;
        }
        let last = row["wakeRun"]["at"].as_i64().unwrap_or(0);
        let wait = row["wakeWait"]
            .as_i64()
            .filter(|at| *at > last && *at > t - FIVE && *at <= t + FIVE + MIN)
            .unwrap_or(0);
        let mut at = slot(t, s, last, wait)?;
        // A late catch-up can fall seconds before the next slot. Allow the
        // 90 s turn and the first minute of rounded 0% usage to settle.
        // Apply this only to an existing next slot, never create a retry.
        let earliest = last.saturating_add(3 * MIN);
        if at < earliest
            && matches!(
                text(&row["wakeRun"]["result"]),
                "pending" | "sent" | "confirmed" | "changed" | "cli"
            )
        {
            at = slot(t, s, last, earliest)?;
        }
        let day = (t + BJT).div_euclid(DAY);
        if (last + BJT).div_euclid(DAY) == day && row["wakeRun"]["count"].as_u64().unwrap_or(0) >= 4
        {
            at = slot((day + 1) * DAY - BJT, s, last, 0)?;
        }
        Some(at)
    }
    fn wake_candidate(&self, t: i64) -> Option<(String, i64, bool)> {
        self.store
            .rows()
            .iter()
            .filter_map(|row| {
                let at = self.wake_for(row, t)?;
                Some((
                    text(&row["id"]).to_owned(),
                    at,
                    row["wakeWait"].as_i64() == Some(at),
                ))
            })
            .min_by_key(|entry| entry.1)
    }
    fn wake_record(&mut self, id: &str, at: i64, result: &str, wait: i64) -> Result<()> {
        let i = self.store.pos(id)?;
        self.store.edit(|idx| {
            let row = &mut idx["accounts"][i];
            row["wakeWait"] = json!(wait);
            // A deferred wait or a retry keeps the slot open; only a final
            // result moves the per-account ledger forward.
            if !matches!(result, "active" | "retry") {
                let last = row["wakeRun"]["at"].as_i64().unwrap_or(0);
                let same_day = (at + BJT).div_euclid(DAY) == (last + BJT).div_euclid(DAY);
                let n = if same_day {
                    row["wakeRun"]["count"].as_u64().unwrap_or(0)
                } else {
                    0
                };
                let count = n.saturating_add(u64::from(at != last));
                row["wakeRun"] = json!({"at":at,"result":result,"count":count});
                idx["wakeRun"] = json!({"at":at,"result":result,"id":id});
            }
            Ok(())
        })
    }
    fn wake_retry(&mut self, id: &str, slot: i64) -> Result<i64> {
        let i = self.store.pos(id)?;
        let mut tries = 0;
        self.store.edit(|idx| {
            let row = &mut idx["accounts"][i];
            tries = if row["wakeRetry"]["at"].as_i64() == Some(slot) {
                row["wakeRetry"]["n"].as_i64().unwrap_or(0) + 1
            } else {
                1
            };
            row["wakeRetry"] = json!({"at":slot,"n":tries});
            Ok(())
        })?;
        Ok(tries)
    }
    fn wake_plan(&mut self, t: i64, status: &'static str) {
        let candidate = self.wake_candidate(t);
        self.schedule.wake.next = candidate.map_or(0, |c| c.1.max(t + 3000));
        self.schedule.wake.status = status;
        self.changed();
    }
    fn wake_check_with(
        &mut self,
        id: &str,
        t: i64,
        clock: impl Fn() -> i64,
        probe: impl FnOnce(&mut Self, &str) -> Result<V>,
        spawn: impl FnOnce(&std::path::Path) -> Result<(Child, tempfile::TempDir)>,
    ) -> Result<Action> {
        let revision = self.signal.load(Ordering::SeqCst);
        let (before, active) = self.context(id)?;
        let all = self.store.setting("wakeAllPlus") == true;
        if plan(&before.identity) != "plus"
            || (!active && !all)
            || active != (self.store.index["activeAccountId"] == id)
        {
            return Ok(Action::Skip("account"));
        }
        let q = probe(self, id)?;
        let action = decide(&q, clock());
        if action != Action::Send {
            return Ok(action);
        }
        let (fresh, still_active) = self.context(id)?;
        let row = &self.store.rows()[self.store.pos(id)?];
        if self.signal.load(Ordering::SeqCst) != revision
            || fresh.key() != before.key()
            || active != still_active
            || plan(&fresh.identity) != "plus"
            || (q["authFingerprint"].is_string() && q["authFingerprint"] != hash(&fresh.raw))
            || (!active && plan(&q) != "plus")
            || !matches!(self.wake_for(row,clock()),Some(at) if at<=t)
        {
            return Ok(Action::Skip("changed"));
        }
        // Persist an account-specific claim before any subprocess can submit a turn.
        self.wake_record(id, t, "pending", 0)?;
        let result = if all {
            standby::start(
                &self.store.root,
                &fresh,
                id,
                self.signal.clone(),
                revision,
                true,
            )
        } else {
            spawn(&self.store.home).map(|(child, cwd)| Running {
                child,
                cwd,
                rpc: None,
                account: id.to_owned(),
                deadline: ms() + 90_000,
                revision,
            })
        };
        match result {
            Ok(r) => {
                self.schedule.wake.running = Some(r);
                Ok(Action::Send)
            }
            Err(_) => Ok(Action::Skip("cli")),
        }
    }
    pub fn cancel_wake_before_switch(&mut self) {
        if let Some(r) = self.schedule.wake.running.take() {
            let id = r.account.clone();
            drop(r);
            let at = self.store.index["wakeRun"]["at"]
                .as_i64()
                .unwrap_or_else(ms);
            let _ = self.wake_record(&id, at, "changed", 0);
        }
        self.schedule.wake.next = 0;
        self.schedule.wake.status = "";
    }
    pub fn review_limits(&mut self) -> Result<()> {
        let a = self.store.current()?;
        let pos = self.store.find(&a.key()).ok_or("请先保存当前登录。")?;
        let id = text(&self.store.rows()[pos]["id"]).to_owned();
        self.online(&id, Query::Review)?;
        if self.store.current()?.key() == a.key() {
            let _ = self.subscription(&id);
        }
        Ok(())
    }
    pub fn wake_tick(&mut self, t: i64) {
        if self.store.profile.isolated || self.store.profile.verify {
            return;
        }
        if let Some(r) = &mut self.schedule.wake.running {
            let mut result = if let Some(rx) = &r.rpc {
                match rx.try_recv() {
                    _ if r.revision != self.signal.load(Ordering::SeqCst) => "changed",
                    Ok(Ok(())) => "sent",
                    Err(std::sync::mpsc::TryRecvError::Empty) if t < r.deadline => return,
                    _ => "cli",
                }
            } else {
                match r.child.try_wait() {
                    _ if r.revision != self.signal.load(Ordering::SeqCst) => "changed",
                    Ok(Some(s)) if s.success() && has_reply(&r.cwd) => "sent",
                    Ok(None) if t < r.deadline => return,
                    _ => "cli",
                }
            };
            let id = r.account.clone();
            self.schedule.wake.running = None;
            let at = self.store.index["wakeRun"]["at"].as_i64().unwrap_or(t);
            // A successful CLI exit alone does not prove a new usage window.
            let mut wait = 0;
            if result == "sent" {
                if let Ok(q) = self.online(&id, Query::Wake) {
                    if let Action::Wait(reset) = decide(&q, ms()) {
                        if reset >= at + FIVE - MIN && reset <= at + FIVE + 3 * MIN {
                            result = "confirmed";
                            wait = reset;
                        }
                    }
                }
            }
            let _ = self.wake_record(&id, at, result, wait);
            self.wake_plan(ms(), result);
            return;
        }
        let review = self.store.setting("wakeReviewAt").as_i64().unwrap_or(0);
        if review > 0 && t >= review && !self.login.busy() {
            if self
                .store
                .edit(|idx| {
                    idx["settings"]["wakeReviewAt"] = json!(0);
                    idx["lastReview"] = json!({"at":t,"ok":false});
                    Ok(())
                })
                .is_err()
            {
                return;
            }
            if t - review < 15 * MIN && self.review_limits().is_ok() {
                let _ = self.store.edit(|idx| {
                    idx["lastReview"]["ok"] = json!(true);
                    Ok(())
                });
            }
            self.changed();
        }
        if self.store.setting("wakeEnabled") != true
            || self.login.busy()
            || t < self.schedule.wake.next
            || t < self.schedule.backoff
        {
            return;
        }
        let Some((id, due, waiting)) = self.wake_candidate(t) else {
            if self.schedule.wake.status != "account" {
                self.schedule.wake.status = "account";
                self.schedule.wake.next = 0;
                self.changed();
            }
            return;
        };
        if due > t {
            self.schedule.wake.next = due;
            self.schedule.wake.status = if waiting { "active" } else { "ready" };
            self.changed();
            return;
        }
        let action =
            self.wake_check_with(&id, t, ms, |core, id| core.online(id, Query::Wake), launch);
        let (reason, wait) = match action {
            Ok(Action::Wait(reset)) => ("active", reset),
            Ok(Action::Skip(reason)) => (reason, 0),
            Ok(Action::Send) => {
                self.wake_plan(t, "pending");
                return;
            }
            // The probe failed without an answer: keep the slot and try again.
            Err(_) => match self.wake_retry(&id, due) {
                Ok(n) if n <= RETRIES => ("retry", t + RETRY),
                _ => ("unknown", 0),
            },
        };
        if self.wake_record(&id, t, reason, wait).is_err() {
            self.schedule.wake.next = t + FIVE;
            self.schedule.wake.status = "storage";
            self.changed();
        } else {
            self.wake_plan(t, reason);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn current_plus_requires_an_ok_reply() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("reply");
        assert!(!has_reply(&dir));
        std::fs::write(&file, "error").unwrap();
        assert!(!has_reply(&dir));
        std::fs::write(&file, "OK\r\n").unwrap();
        assert!(has_reply(&dir));
    }
    #[test]
    fn failed_probe_keeps_the_slot_for_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Core::new(
            None,
            crate::engine::Profile {
                home: dir.path().join("home"),
                app_data: dir.path().join("app"),
                isolated: false,
                verify: false,
                vault: None,
            },
            std::sync::mpsc::channel().0,
            Default::default(),
        );
        std::fs::create_dir_all(&c.store.root).unwrap();
        let t = midnight() + 390 * MIN;
        c.store.index["accounts"] = json!([{"id":"a","identity":{"planType":"plus"}}]);
        c.store.index["activeAccountId"] = json!("a");
        c.update_settings(json!({"wakeEnabled":true})).unwrap();
        c.wake_record("a", t, "retry", t + RETRY).unwrap();
        // A retry must not consume the slot or move the ledger forward.
        assert!(c.store.rows()[0]["wakeRun"].is_null());
        assert_eq!(c.store.rows()[0]["wakeWait"], json!(t + RETRY));
        assert_eq!(c.wake_retry("a", t).unwrap(), 1);
        assert_eq!(c.wake_retry("a", t).unwrap(), 2);
        assert_eq!(c.wake_retry("a", t + RETRY).unwrap(), 1);
        let row = c.store.rows()[0].clone();
        assert_eq!(c.wake_for(&row, t + 10), Some(t + RETRY));
        assert_eq!(c.wake_for(&row, t + RETRY), Some(t + RETRY));
    }
    #[test]
    fn late_catch_up_does_not_send_again_at_the_next_minute() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Core::new(
            None,
            crate::engine::Profile {
                home: dir.path().join("home"),
                app_data: dir.path().join("app"),
                isolated: true,
                verify: false,
                vault: None,
            },
            std::sync::mpsc::channel().0,
            Default::default(),
        );
        let s = &mut c.store.index["settings"];
        s["wakeEnabled"] = json!(true);
        s["wakeAllPlus"] = json!(true);
        let next = midnight() + 690 * MIN;
        let last = next - 10_000;
        let mut row = json!({"id":"a","identity":{"planType":"plus"}});
        assert_eq!(c.wake_for(&row, next), Some(next));
        for result in ["pending", "sent", "confirmed", "changed", "cli"] {
            row["wakeRun"] = json!({"at":last,"result":result});
            assert_eq!(c.wake_for(&row, next), Some(last + 3 * MIN));
        }
        row["wakeWait"] = json!(last + FIVE);
        assert_eq!(c.wake_for(&row, next), Some(last + FIVE));
        row["wakeWait"] = V::Null;
        c.store.index["settings"]["wakeEnd"] = json!(691);
        assert_eq!(c.wake_for(&row, next), Some(midnight() + DAY + 390 * MIN));
    }
    #[test]
    fn account_ledger_survives_restart_and_keeps_plus_independent() {
        let root = tempfile::tempdir().unwrap();
        let profile = || crate::engine::Profile {
            home: root.path().join("home"),
            app_data: root.path().join("app"),
            verify: false,
            isolated: false,
            vault: None,
        };
        let mut c = Core::new(
            None,
            profile(),
            std::sync::mpsc::channel().0,
            Default::default(),
        );
        std::fs::create_dir_all(&c.store.root).unwrap();
        let accounts = json!([
            {"id":"p","identity":{"planType":"pro"}},
            {"id":"a","identity":{"planType":"plus"}},
            {"id":"b","identity":{"planType":"plus"}},
            {"id":"r","identity":{"planType":"plus"},"needsReauth":true}
        ]);
        c.store.index["accounts"] = accounts;
        c.store.index["activeAccountId"] = json!("p");
        let t = midnight() + 390 * MIN;
        c.update_settings(json!({"wakeEnabled":true})).unwrap();
        assert!(c.wake_candidate(t).is_none());
        c.update_settings(json!({"wakeAllPlus":true})).unwrap();
        assert_eq!(c.wake_candidate(t).unwrap().0, "a");
        c.wake_record("a", t, "pending", 0).unwrap();
        assert_eq!(c.wake_candidate(t).unwrap().0, "b");
        c.wake_record("a", t, "cli", 0).unwrap();
        assert_eq!(c.store.rows()[1]["wakeRun"]["count"], 1);
        c.wake_record("b", t, "active", t + MIN).unwrap();
        let mut restarted = Core::new(
            None,
            profile(),
            std::sync::mpsc::channel().0,
            Default::default(),
        );
        restarted.store.index =
            serde_json::from_slice(&std::fs::read(c.store.root.join("accounts.json")).unwrap())
                .unwrap();
        assert_eq!(
            restarted.wake_candidate(t + 5),
            Some(("b".to_string(), t + MIN, true))
        );
        assert_eq!(
            restarted.wake_for(&restarted.store.rows()[1], t + 5),
            Some(t + FIVE)
        );
        assert!(restarted
            .wake_for(&restarted.store.rows()[3], t + 5)
            .is_none());
        c.update_settings(json!({"wakeEnabled":false})).unwrap();
        assert!(c.wake_candidate(t + MIN).is_none());
    }
    #[test]
    fn plus_probe_waits_and_persists_before_launch() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Core::new(
            None,
            crate::engine::Profile {
                home: dir.path().join("home"),
                app_data: dir.path().join("app"),
                isolated: false,
                verify: false,
                vault: None,
            },
            std::sync::mpsc::channel().0,
            Default::default(),
        );
        std::fs::create_dir_all(&c.store.root).unwrap();
        std::fs::create_dir_all(&c.store.home).unwrap();
        std::fs::write(c.store.home.join("auth.json"), crate::tests::auth("active")).unwrap();
        let row = c.store.current().unwrap().record("test");
        c.store.index["activeAccountId"] = row["id"].clone();
        let id = text(&row["id"]).to_owned();
        c.store.rows_mut().push(row);
        c.update_settings(json!({"wakeEnabled":true})).unwrap();
        let t = midnight() + 390 * MIN;
        let usage = |used| json!({"limitId":"codex","planType":"plus","session":{"windowMinutes":300,"usedPercent":used,"resetsAt":(t+FIVE)/1000},"weekly":{"windowMinutes":10080,"usedPercent":2}});
        let waiting = c
            .wake_check_with(
                &id,
                t,
                || t,
                |_, _| Ok(usage(2)),
                |_| panic!("active window"),
            )
            .unwrap();
        assert_eq!(waiting, Action::Wait(t + FIVE + 10000));
        assert!(c.store.index["wakeRun"].is_null());
        let changed = c
            .wake_check_with(
                &id,
                t,
                || t,
                |core, _| {
                    core.signal.fetch_add(1, Ordering::SeqCst);
                    Ok(usage(0))
                },
                |_| panic!("account changing"),
            )
            .unwrap();
        assert_eq!(changed, Action::Skip("changed"));
        let mut called = false;
        let failed = c
            .wake_check_with(
                &id,
                t,
                || t,
                |_, _| Ok(usage(0)),
                |_| {
                    called = true;
                    Err("CLI unavailable".into())
                },
            )
            .unwrap();
        assert!(called);
        assert_eq!(failed, Action::Skip("cli"));
        assert_eq!(c.store.index["wakeRun"]["at"], t);
        c.wake_tick(t + 100);
        assert_eq!(c.schedule.wake.next, t + FIVE);
    }

    #[test]
    #[ignore = "requires a signed-in non-Plus account"]
    fn live_non_plus_guard() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = Core::new(
            None,
            crate::engine::Profile {
                home: std::env::home_dir().unwrap().join(".codex"),
                app_data: dir.path().to_owned(),
                isolated: false,
                verify: false,
                vault: None,
            },
            std::sync::mpsc::channel().0,
            Default::default(),
        );
        let live = core.store.current().unwrap();
        assert_ne!(plan(&live.identity), "plus");
        let row = live.record("test");
        core.store.index["activeAccountId"] = row["id"].clone();
        let id = text(&row["id"]).to_owned();
        core.store.rows_mut().push(row);
        assert_eq!(
            core.wake_check_with(
                &id,
                ms(),
                ms,
                |_, _| panic!("unexpected network call"),
                |_| panic!("unexpected prompt")
            )
            .unwrap(),
            Action::Skip("account")
        );
        assert!(core.schedule.wake.running.is_none());
        assert!(core.store.index["wakeRun"].is_null());
    }
    // Explicit test only. It uses the current Plus login and a separate temporary
    // CapySwitch store. Never switch accounts, touch the user's index or redeem a reset.
    #[test]
    #[ignore = "live Plus usage check, optional single chargeable prompt"]
    fn live_active_window() {
        use crate::engine::Profile;
        let dir = tempfile::tempdir().unwrap();
        let home = std::env::home_dir().unwrap().join(".codex");
        let mut core = Core::new(
            None,
            Profile {
                home,
                app_data: dir.path().to_owned(),
                isolated: false,
                verify: false,
                vault: None,
            },
            std::sync::mpsc::channel().0,
            Default::default(),
        );
        std::fs::create_dir_all(&core.store.root).unwrap();
        let live = core.store.current().unwrap();
        assert_eq!(plan(&live.identity), "plus");
        let row = live.record("test");
        let id = text(&row["id"]).to_owned();
        core.store.rows_mut().push(row);
        core.store.index["activeAccountId"] = json!(id);
        let q = core.online(&id, Query::Wake).unwrap();
        let report = |q: &V| {
            println!(
                "source={} used={} weekly={} reset={} span={}",
                q["source"],
                q["session"]["usedPercent"],
                q["weekly"]["usedPercent"],
                q["session"]["resetsAt"],
                q["session"]["windowMinutes"]
            )
        };
        report(&q);
        let t = ms();
        let start = (t + BJT).rem_euclid(DAY) / MIN;
        assert!(start < 1439);
        let Action::Wait(at) = decide(&q, t) else {
            panic!("Test requires a running window")
        };
        assert!(at > t + 5 * MIN);
        core.update_settings(json!({"wakeEnabled":true,"wakeStart":start,"wakeEnd":1439}))
            .unwrap();
        core.wake_tick(t);
        assert!(core.schedule.wake.running.is_none());
        assert_eq!(core.schedule.wake.status, "active");
        assert!(core.store.index["wakeRun"].is_null());
        let next = core.schedule.wake.next;
        core.schedule = crate::schedule::Schedule::new();
        core.wake_tick(ms());
        assert_eq!(core.schedule.wake.next, next);
        core.review_limits().unwrap();
        let snapshot = &core.store.rows()[0]["quotaSnapshot"];
        println!("Reviewed current account. Weekly window present={}, reset count present={}, subscription expiry present={}",
        snapshot["weekly"].is_object(),snapshot["resetCredits"]["availableCount"].is_number(),core.store.rows()[0]["subscription"]["activeUntil"].is_string()||core.store.rows()[0]["identity"]["subscription"]["activeUntil"].is_string());
        assert!(core.store.index["wakeRun"].is_null());
        println!("Live active slot skipped, restart preserved wait until {next}");
        if std::env::var("CAPY_TEST_SINGLE_PROMPT").as_deref() != Ok("yes") {
            return;
        }
        assert!(
            q["session"]["usedPercent"].as_f64().unwrap() < 90.
                && q["weekly"]["usedPercent"].as_f64().unwrap() < 95.
        );
        assert!(q["allowed"] != false && q["limitReached"] != true);
        assert!(
            live.expires > ms() + 10 * MIN && core.store.current().unwrap().key() == live.key()
        );
        let (child, cwd) = launch(&core.store.home).unwrap();
        let mut r = Running {
            rpc: None,
            child,
            cwd,
            deadline: ms() + 90_000,
            revision: 0,
            account: id.clone(),
        };
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: Running owns this process handle for the duration of the wait.
            let outcome = unsafe {
                windows_sys::Win32::System::Threading::WaitForSingleObject(
                    r.child.as_raw_handle(),
                    90_000,
                )
            };
            assert_eq!(outcome, 0, "CLI did not return in 90 seconds");
        }
        let status = r.child.wait().unwrap();
        println!(
            "CLI exit={:?}, reply_present={}",
            status.code(),
            has_reply(&r.cwd)
        );
        assert!(status.success() && has_reply(&r.cwd));
        assert!(std::fs::read_to_string(r.cwd.path().join("reply"))
            .unwrap()
            .trim()
            .eq_ignore_ascii_case("OK"));
        println!("One real CLI reply verified as OK");
        let after = core.online(&id, Query::Wake).unwrap();
        report(&after);
        assert!(
            (after["session"]["resetsAt"].as_f64().unwrap()
                - q["session"]["resetsAt"].as_f64().unwrap())
            .abs()
                < 30.
        );
    }
    fn midnight() -> i64 {
        time(&json!("2026-12-26T00:00:00+08:00"))
    }
    #[test]
    fn four_slots_bjt_and_rollover() {
        let d = midnight();
        let s = crate::store::defaults();
        assert_eq!(s["wakeEnabled"], false);
        let mut last = 0;
        for m in [390, 690, 990, 1290, 1830] {
            let at = d + m * MIN;
            assert_eq!(slot(at - 1, &s, last, 0), Some(at));
            assert_eq!(slot(at, &s, last, at), Some(at));
            assert_ne!(slot(at + 100, &s, at, 0), Some(at));
            last = at;
        }
    }
    #[test]
    fn wake_late_and_weekends() {
        let d = midnight();
        let mut s = crate::store::defaults();
        assert_eq!(slot(d + 510 * MIN, &s, 0, 0), Some(d + 390 * MIN));
        assert_eq!(slot(d + 630 * MIN, &s, 0, 0), Some(d + 390 * MIN));
        assert_eq!(
            slot(d + 710 * MIN, &s, 0, d + 690 * MIN),
            Some(d + 690 * MIN)
        );
        let late = d + 815 * MIN;
        assert_eq!(slot(late, &s, 0, 0), Some(d + 690 * MIN));
        assert_eq!(slot(late + 1000, &s, late, 0), Some(d + 990 * MIN));
        assert_eq!(slot(late, &s, 0, late + MIN), Some(late + MIN));
        assert_eq!(slot(d + 1260 * MIN, &s, 0, 0), Some(d + 990 * MIN));
        assert_eq!(slot(d + 360 * MIN, &s, 0, 0), Some(d + 390 * MIN));
        assert_eq!(slot(d + 1320 * MIN, &s, 0, 0), Some(d + DAY + 390 * MIN));
        s["wakeWeekdays"] = json!(true);
        assert_eq!(slot(d, &s, 0, 0), Some(d + 2 * DAY + 390 * MIN));
        s["wakeEnd"] = json!(300);
        assert_eq!(slot(d, &s, 0, 0), None);
    }
    #[test]
    fn obey_server_then_cutoff() {
        let d = midnight();
        let s = crate::store::defaults();
        let at = d + 690 * MIN;
        assert_eq!(slot(at, &s, d + 391 * MIN, at + 35_000), Some(at + 35_000));
        assert_eq!(
            slot(at, &s, at - 1, d + 1321 * MIN),
            Some(d + DAY + 390 * MIN)
        );
        assert_eq!(
            slot(at + 35_000, &s, at - 1, at + 35_000),
            Some(at + 35_000)
        );
    }
    #[test]
    fn account_guards_and_idle_bucket() {
        let t = midnight();
        let mut q = json!({"limitId":"codex","planType":"plus","session":{"windowMinutes":300,"usedPercent":0,"resetsAt":(t+FIVE)/1000},
            "weekly":{"windowMinutes":10080,"usedPercent":2,"resetsAt":(t+DAY)/1000}});
        assert_eq!(decide(&q, t), Action::Send);
        q["session"]["usedPercent"] = json!(50);
        assert_eq!(decide(&q, t), Action::Wait(t + FIVE + 10_000));
        q["session"]["usedPercent"] = json!(0);
        q["session"]["resetsAt"] = json!((t + MIN) / 1000);
        assert_eq!(decide(&q, t), Action::Wait(t + MIN + 10000));
        q["weekly"]["usedPercent"] = json!(100);
        assert_eq!(decide(&q, t), Action::Skip("weekly"));
        q["weekly"]["usedPercent"] = json!(0);
        q["session"]["resetsAt"] = json!(t / 1000);
        q["allowed"] = json!(false);
        assert_eq!(decide(&q, t), Action::Skip("blocked"));
        q["planType"] = json!("business");
        assert_eq!(decide(&q, t), Action::Skip("unknown"));
        assert_eq!(decide(&V::Null, t), Action::Skip("unknown"));
    }
}
