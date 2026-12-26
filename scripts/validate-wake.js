const { fixture } = require("./browser-fixture");
const { installFixture } = require("./validate-panel-interactions");
const assert = require("node:assert/strict");
const fs = require("node:fs");

async function test() {
  const init = "(" + installFixture.toString() + ")('0.1.3');" + `
    const now = Date.now();
    panelFixture.snapshot.accounts[0].subscription = {activeUntil:new Date(now+864000000).toISOString()};
    panelFixture.quota.resetCredits = {source:"online-account",availableCount:1,checkedAt:new Date().toISOString()};
    codexAuth.reviewLimits = async () => structuredClone(panelFixture.snapshot);
    codexAuth.getResetNews = async () => ({
      fetched: now, tracker:{latest:{kind:"reset",at:now-7200000}},
      observatory:{checked:now,start:now+3600000,end:now+7200000,stale:false}
    });
  `;
  const { page, errors, close } = await fixture(860, 620, init);
  try {
    await page.goto("https://ui.test/index.html");
    page.setDefaultTimeout(6000);
    const btn = name => page.locator("#wake"+name);
    const read = key => page.evaluate(key => panelFixture.snapshot.settings[key], key);
    await page.locator("#settingsBtn").click();
    assert.equal(await page.locator("#loginItemControl").isVisible(),true);
    await page.locator("#launchAtLogin").click();
    assert.equal(await read("launchAtLogin"),true);
    await page.locator("#launchAtLogin").click();
    assert.equal(await read("launchAtLogin"),false);
    assert.equal(await btn("Enabled").isChecked(),false);
    assert.equal(await btn("Preview").textContent(), "北京时间 06:30 · 11:30 · 16:30 · 21:30");
    assert.equal(await btn("Editor").isVisible(),false);
    await btn("Enabled").click();
    assert.equal(await read("wakeEnabled"),true);
    fs.mkdirSync("output/playwright", {recursive:true});
    await page.locator(".wake-settings").evaluate(node=>node.scrollIntoView({block:"center"}));
    await page.waitForTimeout(450);
    await page.locator("#settingsDialog").screenshot({path:"output/playwright/wake-simple.png"});
    await btn("Edit").click();
    assert.equal(await btn("Scope").inputValue(), "current");
    assert.match(await btn("All").textContent(), /Plus（1）/);
    await btn("Scope").selectOption("all");
    await btn("Start").fill("08:30");
    assert.match(await btn("Preview").textContent(), /08:30.*13:30.*18:30/);
    await btn("End").fill("07:30");
    assert.equal(await btn("Save").isDisabled(),true);
    await btn("Start").fill("07:00");
    await btn("End").fill("22:30");
    await btn("Weekdays").click();
    assert.match(await btn("Preview").textContent(), /工作日.*07:00.*12:00.*17:00.*22:00/);
    await page.locator(".wake-settings").screenshot({path:"output/playwright/wake-edit.png"});
    await btn("Save").click();
    assert.equal(await btn("Editor").isVisible(),false);
    assert.equal(await read("wakeWeekdays"), true);
    assert.equal(await read("wakeAllPlus"), true);
    assert.equal(await read("wakeStart"),420);
    assert.equal(await read("wakeEnd"),1350);
    await btn("Edit").click();
    await btn("Scope").selectOption("current");
    await btn("Start").fill("08:30");
    await page.locator('[data-close-dialog="settingsDialog"]').click();
    await page.locator("#settingsBtn").click();
    assert.equal(await btn("Editor").isVisible(),false);
    assert.equal(await btn("Start").inputValue(),"07:00");
    assert.equal(await btn("Scope").inputValue(),"all");
    await page.locator('[data-close-dialog="settingsDialog"]').click();
    await page.locator("#usageTab").click();
    await btn("News").click();
    await page.waitForTimeout(450);
    assert.match(await btn("FollowText").textContent(), /按预告复核/);
    await btn("Dialog").screenshot({path:"output/playwright/wake-news.png"});
    await btn("Follow").click();
    assert.ok(await read("wakeReviewAt")>Date.now());
    await btn("Follow").click();
    assert.equal(await read("wakeReviewAt"),0);
    await page.evaluate(()=>{codexAuth.getResetNews = async()=>{throw Error("offline");};});
    await btn("Check").click();
    assert.match(await btn("FollowText").textContent(), /按本人到期复核/);
    assert.match(await btn("NewsNote").textContent(), /部分来源未更新/);
    await btn("Follow").click();
    assert.ok(await read("wakeReviewAt")>Date.now());
    await page.keyboard.press("Escape");
    assert.deepEqual(errors,[]);
    console.log("Beijing schedule, draft, announcement and recheck UI passed");
  } finally { await close(); }
}
test().catch(e=>{console.error(e);process.exitCode=1;});
