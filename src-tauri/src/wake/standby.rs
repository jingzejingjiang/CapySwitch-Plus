//! One private stdio app-server per attempt. Authentication is in memory only.
//! Never copy a refresh token, modify the desktop login or fall back to its home.
use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    sync::{atomic::AtomicU64, mpsc, Arc},
};

pub(super) struct Rpc<R, W> {
    input: R,
    output: W,
}
impl<R: BufRead, W: Write> Rpc<R, W> {
    fn send(&mut self, msg: V) -> Result<()> {
        serde_json::to_writer(&mut self.output, &msg)?;
        self.output.write_all(b"\n")?;
        self.output.flush()?;
        Ok(())
    }
    fn read(&mut self) -> Result<V> {
        let mut line = String::new();
        let n = self.input.by_ref().take(1_048_577).read_line(&mut line)?;
        if !(1..=1_048_576).contains(&n) {
            return Err("客户端已关闭。".into());
        }
        let msg: V = serde_json::from_str(&line)?;
        // Reject all tool/approval requests and external-token refresh requests.
        if msg.get("id").is_some() && msg.get("method").is_some() {
            return Err("后台请求需要交互。".into());
        }
        Ok(msg)
    }
    pub(super) fn call(&mut self, id: u32, method: &str, params: V) -> Result<V> {
        self.send(json!({"id":id,"method":method,"params":params}))?;
        loop {
            let mut msg = self.read()?;
            if msg["id"] == id {
                if !msg["error"].is_null() || !msg["result"].is_object() {
                    return Err("客户端请求失败。".into());
                }
                return Ok(msg["result"].take());
            }
        }
    }
    fn prepare(&mut self, login: V, dir: &Path, full_access: bool) -> Result<String> {
        self.call(1,"initialize",json!({"clientInfo":{"name":"capyswitch_plus","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}))?;
        self.send(json!({"method":"initialized"}))?;
        if self.call(2, "account/login/start", login)?["type"] != "chatgptAuthTokens" {
            return Err("未取得独立登录。".into());
        }
        let account = self.call(3, "account/read", json!({"refreshToken":false}))?;
        if account["account"]["type"] != "chatgpt" || plan(&account["account"]) != "plus" {
            return Err("无法确认 Plus。".into());
        }
        let params = if full_access {
            json!({
                "model":"gpt-5.6-luna","ephemeral":true,"approvalPolicy":"never","sandbox":"danger-full-access",
                "cwd":dir,"config":{"model_reasoning_effort":"medium"}
            })
        } else {
            json!({
                "model":"gpt-5.6-luna","ephemeral":true,"approvalPolicy":"never","sandbox":"read-only",
                "cwd":dir,"config":{"model_reasoning_effort":"low","project_doc_max_bytes":0,"web_search":"disabled","features.shell_tool":false}
            })
        };
        let thread = self.call(4, "thread/start", params)?;
        let id = text(&thread["thread"]["id"]);
        if id.is_empty() || thread["model"] != "gpt-5.6-luna" {
            return Err("临时会话不可用。".into());
        }
        Ok(id.to_owned())
    }
    fn prompt(&mut self, id: &str) -> Result<()> {
        let answer = self.answer(
            id,
            "Reply only OK. Do not use tools or read any files.",
            "low",
        )?;
        if !answer.eq_ignore_ascii_case("OK") {
            return Err("未确认回复。".into());
        }
        Ok(())
    }
    pub(super) fn answer(&mut self, id: &str, task: &str, effort: &str) -> Result<String> {
        let turn = self.call(
            5,
            "turn/start",
            json!({"threadId":id,"effort":effort,
            "input":[{"type":"text","text":task}]}),
        )?;
        let turn_id = text(&turn["turn"]["id"]);
        if turn_id.is_empty() {
            return Err("无效会话。".into());
        }
        let mut answer = String::new();
        loop {
            let msg = self.read()?;
            let p = &msg["params"];
            if p["threadId"] != id {
                continue;
            }
            match text(&msg["method"]) {
                "item/completed"
                    if p["turnId"] == turn_id && p["item"]["type"] == "agentMessage" =>
                {
                    if p["item"]["phase"] != "commentary" {
                        answer = text(&p["item"]["text"]).trim().to_owned();
                    }
                }
                "turn/completed" if p["turn"]["id"] == turn_id => {
                    return if !answer.is_empty() && p["turn"]["status"] == "completed" {
                        Ok(answer)
                    } else {
                        Err("未确认回复。".into())
                    }
                }
                _ => {}
            }
        }
    }
}

pub(super) fn start(
    root: &Path,
    auth: &Auth,
    account: &str,
    signal: Arc<AtomicU64>,
    revision: u64,
    send: bool,
) -> Result<Running> {
    launch_session(
        root,
        auth,
        account,
        signal,
        revision,
        90_000,
        None,
        false,
        move |rpc, id| {
            if send {
                rpc.prompt(id)
            } else {
                Ok(())
            }
        },
    )
}

type Session = Rpc<BufReader<std::process::ChildStdout>, std::process::ChildStdin>;

#[allow(clippy::too_many_arguments)]
pub(super) fn launch_session(
    root: &Path,
    auth: &Auth,
    account: &str,
    signal: Arc<AtomicU64>,
    revision: u64,
    timeout: i64,
    work_dir: Option<&Path>,
    full_access: bool,
    run: impl FnOnce(&mut Session, &str) -> Result<()> + Send + 'static,
) -> Result<Running> {
    if plan(&auth.identity) != "plus"
        || text(&auth.identity["userId"]).is_empty()
        || auth.expires <= ms() + 120_000
    {
        return Err("Plus 登录需更新。".into());
    }
    let login = json!({"type":"chatgptAuthTokens","accessToken":auth.parsed["tokens"]["access_token"],
        "chatgptAccountId":auth.identity["userId"], "chatgptPlanType":"plus"});
    // Keep the disposable CODEX_HOME isolated so removing temp auth never deletes project files.
    let cwd = tempfile::Builder::new()
        .prefix("login-wake-")
        .tempdir_in(root.join("login-sessions"))?;
    let path = cwd.path().to_owned();
    let work = if let Some(dir) = work_dir {
        dir.to_owned()
    } else {
        let w = path.join("work");
        crate::data::mkdir(&w)?;
        w
    };
    let mut cmd = clean_command()?;
    cmd.env("CODEX_SQLITE_HOME", &path).args([
        "-c",
        "cli_auth_credentials_store=\"ephemeral\"",
        "-c",
        "analytics.enabled=false",
        // An ephemeral home must not start a plugin Git sync. Its descendants
        // can keep the caller's pipes and the temporary home open after exit.
        "--disable",
        "apps",
        "--disable",
        "plugins",
        "--disable",
        "remote_plugin",
        "--disable",
        "multi_agent",
        "--disable",
        "memories",
    ]);
    if !full_access {
        cmd.args([
            "-c",
            "features.shell_tool=false",
            "-c",
            "web_search=\"disabled\"",
        ]);
    }
    let sessions = root.join("login-sessions");
    let server_cwd = if full_access {
        work.as_path()
    } else {
        &sessions
    };
    let child = services::start_server(cmd, &path, server_cwd)?;
    let (tx, rx) = mpsc::channel();
    let deadline = ms() + timeout;
    let mut running = Running {
        child,
        cwd,
        account: account.to_owned(),
        revision,
        deadline,
        rpc: Some(rx),
    };
    let mut rpc = Rpc {
        input: BufReader::new(running.child.stdout.take().ok_or("无输出管道")?),
        output: running.child.stdin.take().ok_or("无输入管道")?,
    };
    std::thread::Builder::new()
        .name("plus-stdio".into())
        .spawn(move || {
            let done = rpc.prepare(login, &work, full_access).and_then(|id| {
                if signal.load(Ordering::SeqCst) != revision || ms() >= deadline {
                    return Err("已取消。".into());
                }
                run(&mut rpc, &id)
            });
            drop(rpc);
            let _ = tx.send(done);
        })?;
    Ok(running)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_uses_only_completed_answer_for_its_own_turn() {
        let item = |thread: &str, turn: &str, phase: &str, content: &str| {
            json!({"method":"item/completed","params":{"threadId":thread,"turnId":turn,
                "item":{"type":"agentMessage","phase":phase,"text":content}}})
        };
        let messages = [
            json!({"id":5,"result":{"turn":{"id":"job"}}}),
            item("mine","job","final_answer","核对结果"),
            item("other","job","final_answer","other thread"),
            item("mine","wrong","final_answer","other turn"),
            item("mine","job","commentary","progress"),
            json!({"method":"turn/completed","params":{"threadId":"mine","turn":{"id":"job","status":"completed"}}}),
        ].map(|v| v.to_string()).join("\n");
        let mut rpc = Rpc {
            input: std::io::Cursor::new(messages.as_bytes()),
            output: Vec::new(),
        };
        assert_eq!(
            rpc.answer("mine", "只做核对", "medium").unwrap(),
            "核对结果"
        );
        let request: V = serde_json::from_slice(&rpc.output).unwrap();
        assert_eq!(request["params"]["input"][0]["text"], "只做核对");
        let failed = messages.replace("\"status\":\"completed\"", "\"status\":\"failed\"");
        let mut rpc = Rpc {
            input: std::io::Cursor::new(failed.as_bytes()),
            output: Vec::new(),
        };
        assert!(rpc.answer("mine", "只做核对", "medium").is_err());
    }
    #[test]
    fn mock_turn_requires_matching_reply_and_no_tools() {
        let wire = |content: &str| Rpc {
            input: std::io::Cursor::new(content.as_bytes().to_vec()),
            output: Vec::new(),
        };
        let start = json!({"id":5,"result":{"turn":{"id":"A"}}});
        let done = json!({"method":"turn/completed","params":{"threadId":"T","turn":{"id":"A","status":"completed"}}});
        let item = json!({"method":"item/completed","params":{"threadId":"T","turnId":"A","item":{"type":"agentMessage","text":"OK"}}});
        let messages = format!("{start}\n{item}\n{done}\n");
        let mut rpc = wire(&messages);
        rpc.prompt("T").unwrap();
        assert_eq!(
            String::from_utf8(rpc.output)
                .unwrap()
                .matches("turn/start")
                .count(),
            1
        );
        assert!(wire(&format!("{start}\n{done}\n")).prompt("T").is_err());
        assert!(wire(&messages.replace("OK", "failed")).prompt("T").is_err());
        assert!(wire(&format!(
            "{start}\n{}\n{item}\n{done}\n",
            json!({"method":"requestApproval","id":123})
        ))
        .prompt("T")
        .is_err());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "Read-only logged-in account check, creates ephemeral threads but no turns"]
    fn live_standby_no_turn() {
        let mut core = Core::new(
            None,
            crate::engine::Profile {
                app_data: std::env::var_os("APPDATA").unwrap().into(),
                home: std::env::home_dir().unwrap().join(".codex"),
                verify: true,
                isolated: false,
                vault: None,
            },
            std::sync::mpsc::channel().0,
            Default::default(),
        );
        core.store.open().unwrap();
        let live = core.store.current().unwrap();
        let dir = tempfile::tempdir().unwrap();
        crate::data::mkdir(&dir.path().join("login-sessions")).unwrap();
        let mut count = 0;
        for row in core.store.rows().to_vec() {
            if plan(&row["identity"]) != "plus" || row["needsReauth"] == true {
                continue;
            }
            let id = text(&row["id"]);
            let (a, active) = core.context(id).unwrap();
            if active {
                continue;
            }
            let r = start(dir.path(), &a, id, core.signal.clone(), 0, false).unwrap();
            let p = r.cwd.path().to_owned();
            let res = r
                .rpc
                .as_ref()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(45))
                .unwrap();
            assert!(!p.join("auth.json").exists());
            res.unwrap();
            drop(r);
            assert!(!p.exists());
            assert!(core.store.current().unwrap().raw == live.raw);
            count += 1;
            println!("standby {count}: temporary login verified, Plus checked, ephemeral thread ready, no turn, home removed");
        }
        assert!(count > 0);
    }
}
