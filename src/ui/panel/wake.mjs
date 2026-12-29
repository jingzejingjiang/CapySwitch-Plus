import { api, q, t } from "../shared/ui.mjs";
import { els, state } from "./context.mjs";
import { showToast } from "./feedback.mjs";

const el = name => document.getElementById("wake" + name);
const clock = m => [Math.floor(m / 60), m % 60].map(n => String(n).padStart(2, "0")).join(":");
const bj = ms => {
  if (!Number.isFinite(ms) || ms <= 0 || ms > 8.64e15 - 28800000) return "—";
  return new Date(ms + 28800000).toISOString().slice(5, 16).replace("T", " ");
};
const cacheKey = "capyswitch.resetNews.v1";
let news = {}, editing = false, saving = false, checking = false, updating = false;
try { news = JSON.parse(localStorage.getItem(cacheKey)) || {}; } catch { /* no cache */ }
const current = snapshot => snapshot?.accounts?.find(a => a.isActive);
const draft = () => ({
  wakeAllPlus: el("Scope").value === "all",
  wakeStart: els.wakeStart.valueAsNumber / 60000,
  wakeEnd: els.wakeEnd.valueAsNumber / 60000,
  wakeWeekdays: els.wakeWeekdays.checked
});
function preview() {
  const all = draft().wakeAllPlus;
  el("ScopeNote").textContent = all ? t("所有 Plus · 各自消耗额度") : t("仅当前 Plus · 消耗额度");
  el("Explain").textContent = all ? t("逐个检查已保存的 Plus（含以后添加的账号），不切换当前登录。每个账号每天最多 4 次。") : t("每 5 小时一次，最多 4 次。只用当前账号，已有窗口时顺延。");
  const { wakeStart: start, wakeEnd: end } = draft();
  const valid = Number.isInteger(start) && Number.isInteger(end) && start < end;
  const times = [];
  for (let m = start; valid && m < end && times.length < 4; m += 300) times.push(clock(m));
  els.wakePreview.textContent = valid ? (els.wakeWeekdays.checked ? t("工作日 · 北京时间 ") : t("北京时间 ")) + times.join(" · ") + (editing ? t("  ·  未保存") : "") : t("结束时间必须晚于开始时间。");
  els.wakeSave.disabled = !valid || !editing || saving;
  els.wakeEnabled.disabled = saving || (editing && !els.wakeEnabled.checked);
}

function reviewTimes(snapshot) {
  const o = news.observatory;
  const now = Date.now();
  const quota = current(snapshot)?.quotaSnapshot;
  const account = [quota?.session, quota?.weekly].filter(w => w?.usedPercent > 0)
    .map(w => w.resetsAt * 1000 + 30000).filter(at => at > now && at < now + 8 * 86400000).sort((a,b) => a-b)[0];
  const forecast = !o?.stale && now - o?.checked < 6*3600000 && o?.checked <= now + 60000
    ? [o.start, o.end].find(at => at > now && at < now + 7 * 86400000) : null;
  return { account, forecast: forecast ? forecast + 60000 : null };
}
function showNews(snapshot) {
  const r = news.tracker, o = news.observatory;
  const labels = { reset: t("重置公告"), grant: t("赠卡公告"), both: t("重置和赠卡") };
  const lines = r?.latest ? [labels[r.latest.kind] + " · " + bj(r.latest.at)] : [];
  if (r?.grant && r.grant.at !== r.latest.at) lines.push(t("赠卡公告") + " · " + bj(r.grant.at));
  el("Event").textContent = (lines.join("\n") || "—") + (news.oldTracker ? t(" · 更新失败") : "");
  el("Window").textContent = !o ? "—" : (o.stale ? t("数据已过期") : o.start > 0 && (o.end || o.start) > Date.now()
    ? t("预告 {0} 至 {1}", bj(o.start), bj(o.end)) : t("暂无有效预告")) + t(" · 更新 {0}", bj(o.checked));
  const quota = current(snapshot)?.quotaSnapshot;
  const reset = quota?.session;
  const at = reset?.resetsAt * 1000;
  el("Account").textContent = reset?.usedPercent > 0 && at > Date.now()
    ? t("本轮到期 {0}", bj(at)) : t("当前账号");
  const last = snapshot?.lastReview;
  el("Review").textContent = q.resetCreditsLabel(quota?.resetCredits, {compact:true}) +
    (last ? " · " + (last.ok ? t("已复核 {0}", bj(last.at)) : t("复核未完成 {0}", bj(last.at))) : "");
  const {account,forecast} = reviewTimes(snapshot);
  const when = snapshot?.settings?.wakeReviewAt;
  el("FollowRow").hidden = !when && !forecast && !account;
  el("Follow").disabled = updating || checking;
  el("Follow").checked = !!when;
  el("FollowText").textContent = when ? t("已预约一次复核 · {0}",bj(when)) :
    forecast ? t("按预告复核 {0}",bj(forecast)) : t("按本人到期复核 {0}",bj(account));
  el("NewsNote").textContent = checking ? t("正在核对公告和本人额度…") :
    t("北京时间 · 公告仅供参考，复核只查额度。") +
    (news.partial ? t(" · 部分来源未更新") : "");
  el("NewsNote").title = news.fetched ? t("获取于 {0}", bj(news.fetched)) : "";
}

export function renderWake(snapshot) {
  const s = snapshot?.settings || {};
  const count = (snapshot?.accounts || []).filter(a => a.planType?.toLowerCase() === "plus" && !a.needsReauth).length;
  el("All").textContent = t("所有已保存的 Plus（{0}）", count);
  els.wakeEnabled.checked = s.wakeEnabled === true;
  if (!editing) {
    el("Scope").value = s.wakeAllPlus === true ? "all" : "current";
    els.wakeStart.value = clock(s.wakeStart ?? 390);
    els.wakeEnd.value = clock(s.wakeEnd ?? 1320);
    els.wakeWeekdays.checked = !!s.wakeWeekdays;
  }
  preview();
  const w = snapshot?.wakeStatus;
  const labels = {
    pending: t("请求待确认"), sent: t("已发送，窗口待确认"), confirmed: t("已确认新窗口"), active: t("等待本轮到期"), account: t("请登录并保存 Plus 账号"),
    cli: t("请求失败，请检查 Codex CLI"), unknown: t("额度未核实，已跳过"), retry: t("额度未核实，稍后重试"), blocked: t("额度受限，已跳过"),
    weekly: t("周额度用尽"), changed: t("状态已变更"), storage: t("保存失败，已暂停")
  };
  els.wakeStatus.textContent = [w?.state === "storage" ? labels.storage : "", s.wakeEnabled && w?.next ? t("下次检查 {0}", bj(w.next)) : "",
    s.wakeEnabled && w?.state === "active" ? labels.active : "",
    s.wakeEnabled && w?.state === "retry" ? labels.retry : "",
    w?.lastAt ? bj(w.lastAt) + " " + (labels[w.result] || "—") : "",
    s.wakeEnabled && w?.state === "account" ? labels.account : "",
    s.wakeEnabled ? t("请保留托盘。开机或唤醒较晚时，只补查时段内最近一次。") : ""].filter(Boolean).join(" · ");
  if (el("Dialog").open) showNews(snapshot);
}

export function wireWake(render) {
  const edit = () => { editing = true; preview(); };
  for (const input of [els.wakeStart, els.wakeEnd, els.wakeWeekdays, el("Scope")]) input.addEventListener("input", edit);
  function expand(open) {
    el("Editor").hidden = !open;
    el("Edit").setAttribute("aria-expanded", String(open));
    el("Edit").textContent = open ? t("收起") : t("调整");
    if (!open) { editing = false; renderWake(state.snapshot); }
  }
  el("Edit").onclick = () => expand(el("Editor").hidden);
  for (const input of [els.wakeStart, els.wakeEnd]) input.onkeydown = event => {
    if (event.key === "Enter") { event.preventDefault(); els.wakeSave.click(); }
  };
  els.wakeSave.onclick = async () => {
    saving = true;
    preview();
    try {
      const snapshot = await api.updateSettings(draft());
      editing = false;
      render(snapshot);
      expand(false);
      el("Edit").focus({preventScroll:true});
    } catch (e) { showToast(e.message); }
    finally { saving = false; preview(); }
  };
  els.settingsDialog.addEventListener("close", () => expand(false));
  for (const name of ["Tracker", "Observatory"]) el(name).onclick = () => api.openAppLink(name.toLowerCase()).catch(e => showToast(e.message));
  async function refresh() {
    if (checking) return;
    checking = true;
    el("Check").disabled = true;
    showNews(state.snapshot);
    try {
      const [publicData, personal] = await Promise.allSettled([api.getResetNews(), api.reviewLimits()]);
      const data = publicData.value || {};
      news = {
        tracker: data.tracker ?? news.tracker, oldTracker: !data.tracker,
        observatory: data.observatory ?? (news.observatory && {...news.observatory, stale:true}),
        fetched: data.fetched || news.fetched, partial: !data.tracker || !data.observatory
      };
      if (personal.status === "fulfilled") render(personal.value);
      else if (el("Dialog").open) showToast(t("本人额度未更新"));
      try { localStorage.setItem(cacheKey, JSON.stringify(news)); } catch { /* memory only */ }
    } finally {
      checking = false;
      el("Check").disabled = false;
      showNews(state.snapshot);
    }
  }
  el("News").onclick = () => {
    el("Dialog").showModal();
    refresh().catch(e => showToast(e.message));
  };
  el("Check").onclick = () => refresh().catch(e => showToast(e.message));
  el("Follow").onchange = async () => {
    const {account,forecast} = reviewTimes(state.snapshot);
    const when = el("Follow").checked ? forecast || account : 0;
    if (when === undefined) return showNews(state.snapshot);
    updating = true;
    el("Follow").disabled = true;
    try { render(await api.updateSettings({ wakeReviewAt: Math.round(when) })); }
    catch (e) { showToast(e.message); }
    finally { updating = false; showNews(state.snapshot); }
  };
}
