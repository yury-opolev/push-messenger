// "Default mode" on the Settings tab and in the form.
// Run: node --test apps/push-agent-tray/tests/agent-settings.test.js
"use strict";

const assert = require("node:assert/strict");
const { before, after, test } = require("node:test");
const { pathToFileURL } = require("node:url");
const path = require("node:path");
const { chromium } = require("../../../docs/examples/calls/tests/node_modules/@playwright/test");

const YOLO = "bypassPermissions";

let browser;
before(async () => { browser = await chromium.launch(); });
after(async () => { await browser?.close(); });

// Two agents of Coda and one without a mode; `refusal` is what set_agent_mode answers.
async function openSettings({ mode = "default", refusal = null } = {}) {
  const page = await browser.newPage({ viewport: { width: 900, height: 700 } });
  page.setDefaultTimeout(5000);
  await page.addInitScript(({ mode, refusal }) => {
    const agent = (id, defaultMode) => ({
      id, name: id, state: "Idle", history: [], settings: { configPath: id, defaultMode },
    });
    window.calls = [];
    window.agents = [
      agent("coda", { mode, ownAgents: false }),
      agent("other", { mode: "plan", ownAgents: false }),
      agent("claude", null),
    ];
    window.__TAURI_INTERNALS__ = {
      invoke(command, args) {
        const { agents } = window;
        const found = args && agents.find((each) => each.id === args.id);
        if (command === "window_view") return Promise.resolve({ view: { agents, global: {} } });
        if (command === "agent_view") return Promise.resolve(structuredClone(found));
        if (command === "set_agent_mode" || command === "restart_agent") {
          window.calls.push({ command, args });
          if (refusal) return Promise.reject(refusal);
          found.settings.restartDue = command === "set_agent_mode";
          if (args.setting) found.settings.defaultMode = args.setting;
          return Promise.resolve(null);
        }
        return Promise.resolve();
      },
    };
  }, { mode, refusal });
  await page.goto(pathToFileURL(path.join(__dirname, "../dist/index.html")).href);
  await choose(page, "coda");
  return page;
}

async function choose(page, name) {
  await page.getByRole("option", { name }).click();
  await page.locator("#agentName").getByText(name, { exact: true }).waitFor();
  await page.getByRole("tab", { name: "Settings" }).click();
}

const calls = (page) => page.evaluate(() => window.calls);
const modeOf = (page) => page.locator("#setMode").inputValue();

async function withPage(options, body) {
  const page = await openSettings(options);
  try { await body(page); } finally { await page.close(); }
}

test("a mode that asks is saved at once and a restart is offered", () => withPage({}, async (page) => {
  assert.equal(await page.locator("#ownAgentsRow").isVisible(), false);
  assert.equal(await page.locator("#modeRestart").isVisible(), false);
  await page.locator("#setMode").selectOption("acceptEdits");
  await page.getByRole("button", { name: "Restart now" }).click();
  await page.locator("#modeRestart").waitFor({ state: "hidden" });
  assert.deepEqual(await calls(page), [
    { command: "set_agent_mode", args: { id: "coda", setting: { mode: "acceptEdits", ownAgents: false } } },
    { command: "restart_agent", args: { id: "coda" } },
  ]);
}));

test("the offer to restart ends when the agent restarted in another way", () => withPage({}, async (page) => {
  await page.locator("#setMode").selectOption("plan");
  await page.locator("#modeRestart").waitFor();
  await page.evaluate(() => {
    window.agents[0].settings.restartDue = false;
    window.dispatchEvent(new Event("focus"));
  });
  await page.locator("#modeRestart").waitFor({ state: "hidden" });
}));

test("yolo is saved only after a second yes", () => withPage({}, async (page) => {
  await page.locator("#setMode").selectOption(YOLO);
  await page.getByRole("button", { name: "Cancel" }).click();
  assert.equal(await modeOf(page), "default");
  assert.deepEqual(await calls(page), []);

  await page.locator("#setMode").selectOption(YOLO);
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  assert.equal(await page.locator("#yoloConfirm").isVisible(), true, "a refresh keeps the question");
  await page.getByRole("button", { name: "Turn on yolo" }).click();
  await page.locator("#ownAgentsRow").waitFor();
  assert.equal(await page.locator("#setOwnAgents").inputValue(), "me");
  assert.deepEqual((await calls(page))[0].args.setting, { mode: YOLO, ownAgents: false });
}));

test("own agents are a choice of their own, and end with yolo", () => withPage({ mode: YOLO }, async (page) => {
  await page.getByLabel("Who can message it in yolo mode").selectOption({ label: "Me and my agents" });
  await page.locator("#modeRestart").waitFor();
  await page.locator("#setMode").selectOption("default");
  await page.locator("#ownAgentsRow").waitFor({ state: "hidden" });
  assert.deepEqual((await calls(page)).map((each) => each.args.setting), [
    { mode: YOLO, ownAgents: true },
    { mode: "default", ownAgents: false },
  ]);
}));

test("a refusal is told and the saved mode comes back", () => withPage({ refusal: "<b>No</b>" }, async (page) => {
  await page.locator("#setMode").selectOption("plan");
  await page.locator("#modeProblem").getByText("<b>No</b>").waitFor();
  assert.equal(await modeOf(page), "default");
  assert.equal(await page.locator("#modeRestart").isVisible(), false);
}));

test("each agent shows its own mode, and one without a mode shows none", () => withPage({}, async (page) => {
  await page.locator("#setMode").selectOption(YOLO);
  await choose(page, "other");
  assert.equal(await modeOf(page), "plan");
  assert.equal(await page.locator("#yoloConfirm").isVisible(), false);
  await choose(page, "claude");
  assert.equal(await page.locator("#modeSettings").isVisible(), false);
}));

test("the form warns about yolo and starts with asking", () => withPage({}, async (page) => {
  await page.getByRole("button", { name: "Add agent…", exact: true }).click();
  assert.equal(await page.locator("#setupMode").inputValue(), "default");
  assert.equal(await page.locator("#setupYoloWarning").isVisible(), false);
  await page.locator("#setupMode").selectOption(YOLO);
  assert.equal(await page.locator("#setupYoloWarning").isVisible(), true);
}));

test("an agent in yolo has a sign in the list and beside its name", () => withPage({}, async (page) => {
  const sign = page.locator("#yoloSign");
  const listed = () => page.locator(".agent-row.in-yolo .name").allTextContents();
  assert.equal(await sign.isVisible(), false);
  assert.deepEqual(await listed(), []);
  await page.evaluate(() => {
    window.agents[0].yolo = true;
    window.agents[0].settings.yolo = true;
    window.dispatchEvent(new Event("focus"));
  });
  await sign.waitFor();
  assert.deepEqual(await listed(), ["coda"]);
  await choose(page, "other");
  assert.equal(await sign.isVisible(), false);
}));
