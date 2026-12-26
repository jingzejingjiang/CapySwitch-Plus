//! One private stdio app-server per attempt. Authentication is in memory only.
//! Never copy a refresh token, modify the desktop login or fall back to its home.
use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    sync::{atomic::AtomicU64, mpsc, Arc},
};

struct Rpc<R, W> {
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
    fn call(&mut self, id: u32, method: &str, params: V) -> Result<V> {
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
    fn prepare(&mut self, login: V, dir: &Path) -> Result<String> {
        self.call(1,"initialize",json!({"clientInfo":{"name":"capyswitch_plus","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}))?;
        self.send(json!({"method":"initialized"}))?;
        if self.call(2, "account/login/start", login)?["type"] != "chatgptAuthTokens" {
            return Err("未取得独立登录。".into());
        }
        let account = self.call(3, "account/read", json!({"refreshToken":false}))?;
        if account["account"]["type"] != "chatgpt" || plan(&account["account"]) != "plus" {
            return Err("无法确认 Plus。".into());
        }
        let thread=self.call(4,"thread/start",json!({
            "model":"gpt-5.6-luna","ephemeral":true,"approvalPolicy":"never","sandbox":"read-only",
            "cwd":dir,"config":{"model_reasoning_effort":"low","project_doc_max_bytes":0,"web_search":"disabled","features.shell_tool":false}
        }))?;
        let id = text(&thread["thread"]["id"]);
        if id.is_empty() || thread["model"] != "gpt-5.6-luna" {
            return Err("临时会话不可用。".into());
        }
        Ok(id.to_owned())
    }
    fn prompt(&mut self, id: &str) -> Result<()> {
        let turn = self.call(
            5,
            "turn/start",
            json!({"threadId":id,"effort":"low",
            "input":[{"type":"text","text":"Reply only OK. Do not use tools or read any files."}]}),
        )?;
        let turn_id = text(&turn["turn"]["id"]);
        if turn_id.is_empty() {
            return Err("无效会话。".into());
        }
        let mut ok = false;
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
                    ok = text(&p["item"]["text"]).trim().eq_ignore_ascii_case("OK");
                }
                "turn/completed" if p["turn"]["id"] == turn_id => {
                    return if ok && p["turn"]["status"] == "completed" {
                        Ok(())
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
    if plan(&auth.identity) != "plus"
        || text(&auth.identity["userId"]).is_empty()
        || auth.expires <= ms() + 120_000
    {
        return Err("Plus 登录需更新。".into());
    }
    let login = json!({"type":"chatgptAuthTokens","accessToken":auth.parsed["tokens"]["access_token"],
        "chatgptAccountId":auth.identity["userId"], "chatgptPlanType":"plus"});
    let cwd = tempfile::Builder::new()
        .prefix("login-wake-")
        .tempdir_in(root.join("login-sessions"))?;
    let path = cwd.path().to_owned();
    let work = path.join("work");
    crate::data::mkdir(&work)?;
    let mut cmd = clean_command()?;
    // CLI helper processes briefly inherit the parent's working directory on Windows.
    // Keep that handle out of the disposable home. The thread itself uses empty work/.
    cmd.env("CODEX_SQLITE_HOME", &path).args([
        "-c",
        "cli_auth_credentials_store=\"ephemeral\"",
        "-c",
        "analytics.enabled=false",
        "-c",
        "features.shell_tool=false",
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
        "-c",
        "web_search=\"disabled\"",
    ]);
    let child = services::start_server(cmd, &path, &root.join("login-sessions"))?;
    let (tx, rx) = mpsc::channel();
    let deadline = ms() + 90_000;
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
            let done = rpc.prepare(login, &work).and_then(|id| {
                if signal.load(Ordering::SeqCst) != revision || ms() >= deadline {
                    return Err("已取消。".into());
                }
                if !send {
                    return Ok(());
                }
                rpc.prompt(&id)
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
