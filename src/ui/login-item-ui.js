(() => {
  const api = window.codexAuth;
  const control = document.querySelector("#loginItemControl");
  const toggle = document.querySelector("#launchAtLogin");
  const status = document.querySelector("#loginItemStatus");
  const t = (...args) => window.CodexI18n.t(...args);
  const supported = ["win32", "darwin"].includes(api.platform);
  let checked = false;
  function render(snapshot) {
    if (!supported) return;
    control.hidden = false;
    const label = control.querySelector("span");
    label.dataset.i18n = api.platform === "win32" ? "登录时启动到托盘" : "登录时启动";
    label.textContent = t(label.dataset.i18n);
    checked = snapshot.settings?.launchAtLogin === true;
    toggle.checked = checked;
    const state = snapshot.settings?.launchAtLoginStatus;
    status.textContent = state === "requires-approval"
      ? t("请在系统设置 → 通用 → 登录项中允许启动。")
      : state === "blocked"
        ? t("Windows 已禁用此启动项，请在任务管理器 → 启动 中启用。")
        : "";
    status.hidden = !status.textContent;
  }
  if (supported) toggle.addEventListener("change", async () => {
    toggle.disabled = true;
    try { render(await api.updateSettings({ launchAtLogin: toggle.checked })); }
    catch (error) { toggle.checked = checked; status.textContent = t(error.message); status.hidden = false; }
    finally { toggle.disabled = false; }
  });
  window.CodexLoginItemUI = { render };
})();
