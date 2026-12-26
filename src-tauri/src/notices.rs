//! Public reset announcements. No account context, cookies or user-supplied URLs.
use crate::{
    auth::{ms, text, time},
    services, Result,
};
use serde_json::{json, Value as V};

pub const RSS: &str = "https://reset-tracker.com/codex/feed.xml";
pub const API: &str = "https://codex.gussuriworks.com/api/current?locale=en";

fn tracker(raw: &str) -> Option<V> {
    let mut events = vec![];
    for item in raw.split("<item>").skip(1).take(50) {
        let Some((body, _)) = item.split_once("</item>") else {
            continue;
        };
        let Some((_, tail)) = body.split_once("<pubDate>") else {
            continue;
        };
        let Some((date, _)) = tail.split_once("</pubDate>") else {
            continue;
        };
        let Ok(at) = chrono::DateTime::parse_from_rfc2822(date.trim()) else {
            continue;
        };
        let kind = if body.contains("<title>Codex · Usage reset</title>") {
            "reset"
        } else if body.contains("<title>Codex · Banked reset</title>") {
            "grant"
        } else if body.contains("<title>Codex · Reset + banked grant</title>") {
            "both"
        } else {
            continue;
        };
        events.push(json!({"kind":kind,"at":at.timestamp_millis()}));
    }
    events.sort_by_key(|e| std::cmp::Reverse(e["at"].as_i64()));
    let grant = events.iter().find(|e| e["kind"] != "reset");
    Some(json!({"latest":events.first()?,"grant":grant}))
}
fn observatory(raw: &str) -> Option<V> {
    let v: V = serde_json::from_str(raw).ok()?;
    let checked = time(&v["checkedAt"]);
    if v["schemaVersion"] != "public-v1" || checked <= 0 {
        return None;
    }
    let a = &v["viewModel"]["activeWindow"];
    let active = a["active"] == true && a["kind"] == "official";
    Some(
        json!({"checked":checked,"stale":v["dataHealth"]["stale"]!=false,
        "last":time(&v["lastRandomResetAt"]),
        "start":if active{time(&a["expectedAt"])}else{0},
        "end":if active{time(&a["expectedEndAt"])}else{0}}),
    )
}
fn fetch(url: &str, parse: fn(&str) -> Option<V>) -> Option<V> {
    let res = services::http(
        &json!([url,"GET",{"User-Agent":concat!("CapySwitch-Plus/", env!("CARGO_PKG_VERSION"))}]),
    )
    .ok()?;
    if res["status"] != 200 {
        return None;
    }
    parse(text(&res["text"]))
}
pub fn read() -> Result<V> {
    let (tracker, observatory) = std::thread::scope(|s| {
        let rss = s.spawn(|| fetch(RSS, tracker));
        let api = fetch(API, observatory);
        (rss.join().ok().flatten(), api)
    });
    if tracker.is_none() && observatory.is_none() {
        return Err("公告源不可用，保留上次结果。".into());
    }
    Ok(json!({"tracker":tracker,"observatory":observatory,"fetched":ms()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_only_known_dated_items() {
        let event="<item><title>Codex · Banked reset</title><pubDate>Fri, 25 Dec 2026 22:49:48 GMT</pubDate></item>";
        assert_eq!(tracker(event).unwrap()["latest"]["kind"], "grant");
        assert!(tracker("<item>n/a</item>").is_none());
        assert!(observatory("{}").is_none());
        let v=observatory(r#"{"schemaVersion":"public-v1","checkedAt":"2026-12-26T00:00:00Z","viewModel":{"activeWindow":{"active":true,"kind":"estimate","expectedAt":"2026-12-27T00:00:00Z"}}}"#).unwrap();
        assert_eq!(v["start"], 0);
        assert_eq!(v["stale"], true);
    }
    #[test]
    #[ignore = "requires public internet"]
    fn public_sources() {
        let v = read().unwrap();
        println!("{v}");
        assert!(v["tracker"].is_object() && v["observatory"].is_object());
    }
}
