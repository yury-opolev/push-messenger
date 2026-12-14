"use strict";

const assert = require("node:assert/strict");
const { before, after, test } = require("node:test");
const { pathToFileURL } = require("node:url");
const path = require("node:path");
// Reuse the repository's pinned browser-test tooling; no tray runtime dependency.
const { chromium } = require("../../../docs/examples/calls/tests/node_modules/@playwright/test");

let browser;
before(async () => { browser = await chromium.launch(); });
after(async () => { await browser?.close(); });

async function openTray(colorScheme, viewport) {
  const page = await browser.newPage({ colorScheme, viewport });
  page.setDefaultTimeout(5000);
  await page.addInitScript(() => {
    const agent = {
      id: "layout", name: "Layout agent", state: "Running", folder: "C:\\agent",
      settings: { configPath: "C:\\agent\\config.json" },
      history: Array.from({ length: 60 }, (_, at) => ({ at, state: "Running" })),
    };
    window.__TAURI_INTERNALS__ = {
      invoke(command) {
        if (command === "window_view") return Promise.resolve({
          view: { agents: [agent], global: { configError: "Example configuration notice" } },
        });
        if (command === "agent_view") return Promise.resolve(agent);
        if (command === "report_motion") return Promise.resolve();
        return new Promise(() => {});
      },
    };
    window.chatReply = (count = 50) => ({
      messengerUrl: "https://example.invalid",
      entries: Array.from({ length: count }, (_, i) => ({
        time: i, from: i % 2 ? "owner" : "agent", kind: "answer",
        text: `Message ${i}: a long message that wraps in a narrow tray window. `.repeat(3),
      })),
    });
    window.logLines = (count = 200) => Array.from({ length: count }, (_, i) => ({
      raw: `Log ${i}: a long diagnostic line that wraps in a narrow tray window.`,
    }));
  });
  await page.goto(pathToFileURL(path.join(__dirname, "../dist/index.html")).href);
  await page.locator("#agentName").getByText("Layout agent").waitFor();
  return page;
}

async function geometry(page, selector) {
  return page.evaluate((selector) => {
    const box = document.querySelector(selector);
    const main = document.querySelector("main");
    const rect = box.getBoundingClientRect();
    return {
      top: box.scrollTop, height: box.clientHeight, total: box.scrollHeight,
      tabs: document.querySelector("#tabs").getBoundingClientRect().top,
      heading: document.querySelector("h1").getBoundingClientRect().top,
      mainHeight: main.clientHeight, mainTotal: main.scrollHeight, mainTop: main.scrollTop,
      bottom: rect.bottom, footer: document.querySelector("footer").getBoundingClientRect().top,
      panelBottom: box.closest('[role="tabpanel"]').getBoundingClientRect().bottom,
      toolbar: document.querySelector("#panel-" + state.tab + " > .row")?.getBoundingClientRect().top,
      hidden: [...document.querySelectorAll('[role="tabpanel"][hidden]')]
        .every((panel) => getComputedStyle(panel).display === "none"),
    };
  }, selector);
}

function assertContained(g) {
  assert.ok(g.height > 0, "list has remaining height");
  assert.ok(g.mainTotal <= g.mainHeight, "main does not overflow");
  assert.equal(g.mainTop, 0);
  assert.ok(g.bottom <= g.footer, "list ends above the unchanged footer");
  assert.ok(Math.abs(g.bottom - g.panelBottom) < 1, "content fills the remaining panel height");
  assert.ok(g.hidden, "inactive panels stay hidden");
}

for (const theme of ["light", "dark"]) {
  test(`${theme}: resize and switch tabs with independently scrolling panels`, async () => {
    const page = await openTray(theme, { width: 900, height: 600 });
    try {
      for (const viewport of [
        { width: 900, height: 600 }, { width: 640, height: 420 }, { width: 640, height: 360 },
      ]) {
        await page.setViewportSize(viewport);
        let tabTop;
        for (const tab of ["chat", "logs", "overview", "settings"]) {
          await page.locator("#tab-" + tab).click();
          await page.evaluate((tab) => {
            if (tab === "chat") renderChat(window.chatReply());
            if (tab === "logs") {
              state.logLines = window.logLines();
              renderLog();
              setProblem("logProblem", "Example error wrapping the tools row");
            }
          }, tab);
          const selector = tab === "chat" ? "#chat" : tab === "logs" ? "#log" : "#panel-" + tab;
          const before = await geometry(page, selector);
          assertContained(before);
          if (tab !== "settings") {
            assert.ok(before.total > before.height, "long content scrolls inside the list");
          }
          tabTop ??= before.tabs;
          assert.equal(before.tabs, tabTop, "tab position is stable across switches");
          if (tab === "logs" && viewport.width === 640) {
            assert.ok(await page.evaluate(() =>
              $("logOpen").getBoundingClientRect().top > $("logLevel").getBoundingClientRect().top),
            "narrow log toolbar really wraps");
          }
          if (before.total <= before.height) continue;
          await page.locator(selector).focus();
          await page.keyboard.press("Control+Home");
          await page.waitForFunction((s) => document.querySelector(s).scrollTop === 0, selector);
          await page.keyboard.press("PageDown");
          await page.waitForFunction((s) => document.querySelector(s).scrollTop > 0, selector);
          const after = await geometry(page, selector);
          assert.equal(after.tabs, before.tabs, "keyboard scrolling does not move tabs");
          assert.equal(after.heading, before.heading, "heading stays visible");
          if (tab === "chat" || tab === "logs") {
            assert.equal(after.toolbar, before.toolbar, "toolbar stays visible");
          }
          assertContained(after);
        }
      }
    } finally { await page.close(); }
  });
}

for (const tab of ["chat", "logs"]) {
  test(`${tab}: updates follow the tail only when already near the bottom`, async () => {
    const page = await openTray("light", { width: 640, height: 420 });
    try {
      await page.locator("#tab-" + tab).click();
      const selector = tab === "chat" ? "#chat" : "#log";
      const update = (count) => page.evaluate(({ tab, count }) => {
        if (tab === "chat") renderChat(window.chatReply(count));
        else {
          state.logLines = window.logLines(count);
          renderLog();
        }
      }, { tab, count });
      await update(50);
      let g = await geometry(page, selector);
      assert.ok(g.total - g.height - g.top <= 4, "initial content opens at the tail");
      await page.locator(selector).evaluate((box) => { box.scrollTop -= 2; });
      await update(51);
      g = await geometry(page, selector);
      assert.ok(g.total - g.height - g.top <= 4, "near-bottom updates follow the tail");
      await page.locator(selector).evaluate((box) => { box.scrollTop = 100; });
      await update(52);
      g = await geometry(page, selector);
      assert.equal(g.top, 100, "replacement preserves the reader's scroll position");
      await page.locator("#tab-overview").click();
      await page.locator("#tab-" + tab).click();
      await update(53);
      assert.equal((await geometry(page, selector)).top, 100, "switching tabs does not force the tail");
    } finally { await page.close(); }
  });
}
