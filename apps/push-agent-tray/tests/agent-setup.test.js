// The "Add agent…" form. Run: node --test apps/push-agent-tray/tests/agent-setup.test.js
"use strict";

const assert = require("node:assert/strict");
const { before, after, test } = require("node:test");
const { pathToFileURL } = require("node:url");
const path = require("node:path");
const { chromium } = require("../../../docs/examples/calls/tests/node_modules/@playwright/test");

require(path.join(__dirname, "..", "dist", "agent-setup.js"));
const { splitPasted } = globalThis.PushTraySetup;

const LINE = "https://chat.example.com ABC-123";
const WRONG_CODE = "The code is wrong, used or too old. Make a new agent in the web app and use its code.";
const UNREACHABLE = "The server could not be reached. Check the address and try again.";
const PLAIN_KEY = "On this computer the agent's key is a plain file. Anyone who can read your files can use it.";

let browser;
before(async () => { browser = await chromium.launch(); });
after(async () => { await browser?.close(); });

test("splitPasted takes one address and one code with any space between", () => {
  const expected = { server: "https://chat.example.com", code: "ABC-123" };
  assert.deepEqual(splitPasted(LINE), expected);
  assert.deepEqual(splitPasted("  https://chat.example.com \t  ABC-123\r\n"), expected);
  assert.deepEqual(splitPasted("https://chat.example.com\nABC-123"), expected);
});

test("splitPasted gives null for anything else", () => {
  for (const text of [
    "", "   ", "ABC-123", "https://chat.example.com", "https://chat.example.com ABC DEF",
    "chat.example.com ABC-123", "http://chat.example.com ABC-123", "ABC-123 https://chat.example.com",
    null, undefined, 42,
  ]) {
    assert.equal(splitPasted(text), null, String(text));
  }
});

async function openTray(options = {}) {
  const page = await browser.newPage({
    colorScheme: options.colorScheme || "light",
    viewport: options.viewport || { width: 900, height: 600 },
  });
  page.setDefaultTimeout(5000);
  await page.addInitScript((plainKey) => {
    window.calls = [];
    window.agents = [];
    window.plainKey = plainKey;
    window.pending = null;
    window.__TAURI_INTERNALS__ = {
      invoke(command, args) {
        window.calls.push({ command, args });
        if (command === "window_view") return Promise.resolve({ view: { agents: window.agents, global: {} } });
        if (command === "agent_view") return Promise.resolve(window.agents[0] || {});
        if (command === "agent_setup_info") return Promise.resolve({ plain_key: window.plainKey });
        if (command === "pick_work_folder") return Promise.resolve("C:\\work");
        if (command === "add_folder") return Promise.resolve(null);
        if (command === "set_up_agent") {
          return new Promise((resolve, reject) => { window.pending = { resolve, reject }; });
        }
        return Promise.resolve();
      },
    };
  }, Boolean(options.plainKey));
  await page.goto(pathToFileURL(path.join(__dirname, "../dist/index.html")).href);
  return page;
}

async function openForm(page) {
  await page.getByRole("button", { name: "Add agent…", exact: true }).click();
  await page.getByLabel("Code", { exact: true }).waitFor();
}

async function fillAll(page) {
  await page.getByLabel("Code", { exact: true }).fill("ABC-123");
  await page.getByLabel("Server", { exact: true }).fill("https://chat.example.com");
  await page.getByRole("button", { name: "Choose…" }).click();
  await page.getByLabel("Folder the agent works in", { exact: true }).waitFor();
  await page.waitForFunction(() => document.getElementById("setupFolder").value !== "");
}

const connect = (page) => page.getByRole("button", { name: /^Connect/ });
const setupCalls = (page) => page.evaluate(() => window.calls.filter((entry) => entry.command === "set_up_agent"));
const problem = (page) => page.locator("#setupProblem").textContent();

async function refuse(page, sentence) {
  await page.evaluate((sentence) => window.pending.reject(sentence), sentence);
  await page.waitForFunction(() => document.getElementById("setupProblem").textContent !== "");
}

test("the first button is Add agent… and Add agent folder… stays below it", async () => {
  const page = await openTray();
  try {
    const names = await page.locator("nav button:not([hidden])").allTextContents();
    assert.deepEqual(names.slice(-2), ["Add agent…", "Add agent folder…"]);
    await page.getByRole("button", { name: "Add agent folder…" }).click();
    await page.waitForFunction(() => window.calls.some((entry) => entry.command === "add_folder"));
  } finally { await page.close(); }
});

test("the form has the labels, hints and defaults of the spec", async () => {
  const page = await openTray();
  try {
    await openForm(page);
    const code = page.getByLabel("Code", { exact: true });
    assert.equal(await code.getAttribute("autocomplete"), "off");
    assert.equal(await code.inputValue(), "");
    assert.equal(await page.getByLabel("Name on this computer", { exact: true }).inputValue(), "coda");
    assert.equal(await page.getByLabel("Coda program", { exact: true }).inputValue(), "coda");
    assert.equal(await page.getByLabel("Folder the agent works in", { exact: true }).inputValue(), "");
    const description = (id) => page.evaluate((id) => {
      const field = document.getElementById(id);
      return field.getAttribute("aria-describedby").split(" ")
        .map((part) => document.getElementById(part).textContent).join(" ");
    }, id);
    assert.equal(await description("setupCode"), "Paste what the web app gave you. It works once, for ten minutes.");
    assert.equal(await description("setupServer"), "Such as https://chat.example.com");
    assert.equal(await description("setupName"), "Small letters, digits and dashes.");
    assert.equal(await description("setupFolder"), "The agent can read and change files here.");
    assert.equal(await description("setupCoda"), "A name on the PATH, or the full path.");
    const server = await page.getByLabel("Server", { exact: true }).boundingBox();
    const button = await connect(page).boundingBox();
    assert.ok(server.y < button.y, "the server field is above Connect");
  } finally { await page.close(); }
});

test("a pasted line fills the code and the server, in either field", async () => {
  const page = await openTray();
  try {
    await openForm(page);
    const code = page.getByLabel("Code", { exact: true });
    const server = page.getByLabel("Server", { exact: true });
    await code.fill(LINE);
    assert.equal(await code.inputValue(), "ABC-123");
    assert.equal(await server.inputValue(), "https://chat.example.com");
    await code.fill("");
    await server.fill("");
    await server.fill("https://other.example.com NEW-9");
    assert.equal(await code.inputValue(), "NEW-9");
    assert.equal(await server.inputValue(), "https://other.example.com");
    await server.fill("https://third.example.com");
    assert.equal(await code.inputValue(), "NEW-9", "an address alone leaves the code");
  } finally { await page.close(); }
});

test("Connect is off until code, server, name and folder have text", async () => {
  const page = await openTray();
  try {
    await openForm(page);
    assert.equal(await connect(page).isDisabled(), true);
    await page.getByLabel("Code", { exact: true }).fill("ABC-123");
    await page.getByLabel("Server", { exact: true }).fill("https://chat.example.com");
    assert.equal(await connect(page).isDisabled(), true, "no folder yet");
    await page.getByLabel("Folder the agent works in", { exact: true }).fill("   ");
    assert.equal(await connect(page).isDisabled(), true, "spaces are no text");
    await page.getByLabel("Folder the agent works in", { exact: true }).fill("C:\\work");
    assert.equal(await connect(page).isDisabled(), false);
    await page.getByLabel("Name on this computer", { exact: true }).fill("");
    assert.equal(await connect(page).isDisabled(), true);
    await page.getByLabel("Name on this computer", { exact: true }).fill("coda");
    await page.getByLabel("Code", { exact: true }).fill("");
    assert.equal(await connect(page).isDisabled(), true);
  } finally { await page.close(); }
});

test("Choose… puts the folder in its field", async () => {
  const page = await openTray();
  try {
    await openForm(page);
    await fillAll(page);
    assert.equal(await page.getByLabel("Folder the agent works in", { exact: true }).inputValue(), "C:\\work");
  } finally { await page.close(); }
});

test("while it runs the button says Connecting… and a second press does nothing", async () => {
  const page = await openTray();
  try {
    await openForm(page);
    await fillAll(page);
    await page.getByLabel("Name on this computer", { exact: true }).fill("  coda  ");
    await connect(page).click();
    await page.getByRole("button", { name: "Connecting…" }).waitFor();
    await page.evaluate(() => document.getElementById("setupConnect").click());
    await page.keyboard.press("Enter");
    assert.equal((await setupCalls(page)).length, 1);
    assert.deepEqual((await setupCalls(page))[0].args, { form: {
      code: "ABC-123", server: "https://chat.example.com", name: "coda",
      workFolder: "C:\\work", coda: "coda",
    } });
    await page.evaluate(() => window.pending.reject("x"));
    await page.getByRole("button", { name: "Connect", exact: true }).waitFor();
  } finally { await page.close(); }
});

test("a refusal shows its sentence as text, never as HTML", async () => {
  const page = await openTray();
  try {
    await openForm(page);
    await fillAll(page);
    await connect(page).click();
    const sentence = "<b>bold</b> <img src=x onerror=window.broken=1>";
    await refuse(page, sentence);
    assert.equal(await problem(page), sentence);
    assert.equal(await page.locator("#setupProblem *").count(), 0);
    assert.equal(await page.evaluate(() => window.broken), undefined);
  } finally { await page.close(); }
});

test("a refused code is emptied, focus goes to it, and the sentence is announced", async () => {
  const page = await openTray();
  try {
    await openForm(page);
    await fillAll(page);
    await connect(page).click();
    await refuse(page, WRONG_CODE);
    assert.equal(await problem(page), WRONG_CODE);
    assert.equal(await page.getByLabel("Code", { exact: true }).inputValue(), "");
    assert.equal(await page.evaluate(() => document.activeElement.id), "setupCode");
    assert.equal(await page.locator("#setupProblem").getAttribute("role"), "alert");
    assert.equal(await page.getByLabel("Code", { exact: true }).getAttribute("aria-invalid"), "true");
    await page.getByLabel("Code", { exact: true }).fill("NEW");
    assert.equal(await page.locator("#setupProblem").textContent(), "", "typing clears the sentence");
  } finally { await page.close(); }
});

test("a server that cannot be reached keeps the code", async () => {
  const page = await openTray();
  try {
    await openForm(page);
    await fillAll(page);
    await connect(page).click();
    await refuse(page, UNREACHABLE);
    assert.equal(await problem(page), UNREACHABLE);
    assert.equal(await page.getByLabel("Code", { exact: true }).inputValue(), "ABC-123");
    assert.equal(await page.evaluate(() => document.activeElement.id), "setupServer");
    assert.equal(await connect(page).isDisabled(), false, "the person can press it again");
  } finally { await page.close(); }
});

test("Cancel empties the code, closes the form and gives focus back", async () => {
  const page = await openTray();
  try {
    await openForm(page);
    await fillAll(page);
    await page.getByRole("button", { name: "Cancel" }).click();
    assert.equal(await page.locator("#agentSetup").isVisible(), false);
    assert.equal(await page.evaluate(() => document.activeElement.id), "addAgent");
    await openForm(page);
    assert.equal(await page.getByLabel("Code", { exact: true }).inputValue(), "");
    await page.getByLabel("Code", { exact: true }).fill("ABC-123");
    await page.keyboard.press("Escape");
    assert.equal(await page.locator("#agentSetup").isVisible(), false);
    await openForm(page);
    assert.equal(await page.getByLabel("Code", { exact: true }).inputValue(), "");
  } finally { await page.close(); }
});

test("success closes the form, empties the code, says the key and focuses the new agent", async () => {
  const page = await openTray();
  try {
    await openForm(page);
    await fillAll(page);
    await connect(page).click();
    await page.evaluate(() => {
      window.agents = [{ id: "new1", name: "coda", state: "Running", folder: "C:\\agents\\coda", settings: {}, history: [] }];
      window.pending.resolve({ id: "new1", thumbprint: "AB:CD" });
    });
    await page.locator("#setupDone").getByText("Connected.").waitFor();
    assert.equal(
      await page.locator("#setupDone").textContent(),
      "Connected. Key: AB:CD. The agent's page in the web app must show the same key.",
    );
    assert.equal(await page.locator("#setupDone").getAttribute("role"), "status");
    assert.equal(await page.locator("#agentSetup").isVisible(), false);
    await page.waitForFunction(() => document.activeElement.classList.contains("agent-row"));
    await openForm(page);
    assert.equal(await page.getByLabel("Code", { exact: true }).inputValue(), "");
    assert.equal(await page.locator("#setupDone").textContent(), "", "a new form starts clean");
  } finally { await page.close(); }
});

test("an agent that is connected but not added closes the form and says what to do", async () => {
  const page = await openTray();
  try {
    await openForm(page);
    await fillAll(page);
    await connect(page).click();
    const sentence = "The agent is connected, but the tray could not add it. Use Add agent folder… and pick C:\\agents\\coda.";
    await page.evaluate((sentence) => window.pending.reject(sentence), sentence);
    await page.locator("#setupDone").getByText("could not add it").waitFor();
    assert.equal(await page.locator("#setupDone").textContent(), sentence);
    assert.equal(await page.locator("#agentSetup").isVisible(), false);
    assert.equal(await page.evaluate(() => document.activeElement.id), "addAgent");
    await openForm(page);
    assert.equal(await page.getByLabel("Code", { exact: true }).inputValue(), "");
    assert.equal(await problem(page), "");
  } finally { await page.close(); }
});

test("with a plain key file the form warns, and without one it does not", async () => {
  for (const plainKey of [true, false]) {
    const page = await openTray({ plainKey });
    try {
      await openForm(page);
      const warning = page.locator("#setupKeyWarning");
      await page.waitForFunction((expected) => document.getElementById("setupKeyWarning").hidden === !expected, plainKey);
      assert.equal(await warning.isVisible(), plainKey);
      if (plainKey) { assert.equal(await warning.textContent(), PLAIN_KEY); }
    } finally { await page.close(); }
  }
});

test("the form is reached by keyboard in a sensible order, in both colour schemes", async () => {
  for (const colorScheme of ["light", "dark"]) {
    const page = await openTray({ colorScheme, viewport: { width: 640, height: 420 } });
    try {
      await openForm(page);
      assert.equal(await page.evaluate(() => document.activeElement.id), "setupCode", "focus moves into the form");
      const order = [];
      for (let step = 0; step < 6; step += 1) {
        await page.keyboard.press("Tab");
        order.push(await page.evaluate(() => document.activeElement.id));
      }
      assert.deepEqual(order, ["setupServer", "setupName", "setupFolder", "chooseFolder", "setupCoda", "setupCancel"]);
      await page.getByLabel("Code", { exact: true }).fill(LINE);
      await page.getByLabel("Folder the agent works in", { exact: true }).fill("C:\\work");
      await page.getByLabel("Code", { exact: true }).press("Enter");
      await page.getByRole("button", { name: "Connecting…" }).waitFor();
      assert.equal((await setupCalls(page)).length, 1);
      // Every control can be reached at the smallest size: the form scrolls, the page does not.
      const box = await page.evaluate(() => {
        const form = document.getElementById("agentSetup");
        return { scrolls: form.scrollHeight > form.clientHeight, overflowX: document.documentElement.scrollWidth > innerWidth };
      });
      assert.equal(box.overflowX, false);
    } finally { await page.close(); }
  }
});
