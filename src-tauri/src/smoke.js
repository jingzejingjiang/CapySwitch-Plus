(() => {
  const report = (ok, detail) =>
    window.__TAURI_INTERNALS__.invoke("bridge", { op: "test:result", args: [ok, detail] });
  const sleep = () => new Promise((r) => setTimeout(r, 100));
  window.addEventListener("error", (e) => report(false, e.message));
  window.addEventListener("unhandledrejection", (e) => report(false, String(e.reason)));
  window.addEventListener("load", async () => {
    try {
      if (location.pathname.endsWith("/message-dialog.html")) {
        for (let i = 0; i < 60 && !document.querySelector("#actions button.primary-btn"); i++) await sleep();
        document.querySelector("#actions button.primary-btn").click();
        return;
      }
      const s = await window.codexAuth.getState();
      if (s.accounts.length) throw Error("Unexpected non-empty test profile");
      for (let i = 0; i < 100 && !document.querySelector("#accountList")?.childElementCount; i++) await sleep();
      if (!document.querySelector("#accountList")?.childElementCount) throw Error("Account list did not render");
      const tab = document.querySelector("#usageTab");
      if (tab) {
        if (s.settings.wakeAllPlus !== false || s.settings.wakeEnabled || s.settings.wakeStart !== 390 || s.settings.wakeEnd !== 1320)
          throw Error("Unexpected Beijing schedule");
        const plan = await window.codexAuth.updateSettings({wakeStart:420,wakeEnd:1350,wakeWeekdays:true,wakeEnabled:true,wakeAllPlus:true});
        if (!plan.settings.wakeAllPlus || !plan.settings.wakeEnabled || plan.settings.wakeStart !== 420 || plan.settings.wakeEnd !== 1350 || !plan.settings.wakeWeekdays)
          throw Error("Schedule did not round-trip");
        await window.codexAuth.updateSettings({wakeEnabled:false});
        const controls = document.querySelectorAll(".window-controls button:not([hidden])");
        const width = document.querySelector(".window-titlebar").offsetWidth;
        if (window.codexAuth.platform === "win32" ? controls.length !== 3 || width + 138 !== innerWidth : width)
          throw Error("Unexpected main title bar");
        tab.click();
        for (let i = 0; i < 60 && document.querySelector("#quotaSource").textContent === "--"; i++) await sleep();
        if (
          tab.getAttribute("aria-selected") !== "true" ||
          document.querySelector("#quotaSource").textContent === "--"
        )
          throw Error("Usage view did not render");
      }
      if (location.pathname.endsWith("/widget.html") && window.codexAuth.platform === "win32") {
        const api = window.codexAuth;
        await api.startWidgetResize("nw");
        await api.setWidgetTopmost(true);
        if (!(await api.getWidgetTopmost()).pinned || (await api.startWidgetResize("nw")).ok ||
            (await api.updateWidgetResize()).ok || (await api.collapseWidgetDock()).ok)
          throw Error("Pinned widget accepted movement");
        await api.setWidgetTopmost(false);
        if (!(await api.startWidgetResize("nw")).ok) throw Error("Unpin did not restore resizing");
        await api.endWidgetResize();
      }
      await report(true);
    } catch (e) {
      await report(false, String(e));
    }
  });
})();
