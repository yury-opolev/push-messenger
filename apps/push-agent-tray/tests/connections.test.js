"use strict";
const assert = require("node:assert/strict");
const { before, after, test } = require("node:test");
const { pathToFileURL } = require("node:url");
const path = require("node:path");
const { chromium } = require("../../../docs/examples/calls/tests/node_modules/@playwright/test");
let browser;
before(async () => { browser = await chromium.launch(); });
after(async () => { await browser?.close(); });

test("Temporary diagnostics toggle, expiry indicator and connection copy are actionable", async () => {
  const page = await browser.newPage();
  page.setDefaultTimeout(5000);
  await page.addInitScript(() => {
    window.diagnosticsEnabled = false;
    window.diagnosticCalls = [];
    window.copiedDiagnostics = null;
    Object.defineProperty(navigator, "clipboard", {value: {async writeText(value) {
      window.copiedDiagnostics = value;
    }}});
    window.__TAURI_INTERNALS__ = {invoke(command, args) {
      if (command === "window_view") return Promise.resolve({view:{agents:[],global:{}}});
      if (command === "connections_view") return Promise.resolve([{
        name:"notes",mode:"oauth",resource:"example.test",state:"needs_sign_in",scopes:[],agents:[]
      }]);
      if (command === "diagnostics_view") return Promise.resolve({
        enabled:window.diagnosticsEnabled,until:window.diagnosticsEnabled ? 1797800000 : null
      });
      if (command === "set_diagnostics") {
        window.diagnosticCalls.push(args);
        window.diagnosticsEnabled = args.enabled;
        return Promise.resolve();
      }
      if (command === "connection_diagnostics") {
        window.diagnosticCalls.push(args);
        return Promise.resolve('{"stage":"refresh","http_status":400}\n');
      }
      return Promise.resolve();
    }};
  });
  try {
    await page.goto(pathToFileURL(path.join(__dirname, "../dist/index.html")).href);
    const toggle = page.getByRole("checkbox", {name:"Verbose diagnostics for 24 h"});
    await toggle.check();
    await page.locator("#diagnosticsIndicator").getByText(/Verbose diagnostics on/).waitFor();
    await page.locator("#showConnections").click();
    await page.locator('[data-connection="notes"]').getByRole("button", {
      name:"Copy diagnostics",exact:true
    }).click();
    await page.waitForFunction(() => window.copiedDiagnostics !== null);
    assert.deepEqual(await page.evaluate(() => window.diagnosticCalls),
      [{enabled:true},{name:"notes",limit:100}]);
    assert.equal(await page.evaluate(() => window.copiedDiagnostics),
      '{"stage":"refresh","http_status":400}\n');
    await page.evaluate(() => {window.diagnosticsEnabled=false; return refreshConnections();});
    await page.waitForFunction(() => !document.getElementById("verboseDiagnostics").checked);
    assert.equal(await page.locator("#diagnosticsIndicator").isVisible(),false);
    assert.equal(await page.getByRole("button",{name:"Copy diagnostics",exact:true}).isEnabled(),false);
  } finally { await page.close(); }
});

test("Redirect conflicts are text-only and require explicit replacement confirmation", async () => {
  const page = await browser.newPage();
  page.setDefaultTimeout(5000);
  await page.addInitScript(() => {
    window.actions = [];
    window.__TAURI_INTERNALS__ = { invoke(command, args) {
      if (command === "window_view") return Promise.resolve({view:{agents:[],global:{}}});
      if (command === "connections_view") return Promise.resolve([{
        name:"notes",mode:"oauth",resource:"example.test",state:"needs_sign_in",scopes:[],agents:[],
        redirect:"com.example.test://auth",
        registration:{state:"conflict",handler:"<img src=x onerror=alert(1)>foreign",confirmation:"snapshot"}
      }]);
      if (command === "connection_action") { window.actions.push(args); return Promise.resolve(); }
      return Promise.resolve();
    }};
  });
  try {
    await page.goto(pathToFileURL(path.join(__dirname, "../dist/index.html")).href);
    await page.locator("#showConnections").click();
    const card = page.locator('[data-connection="notes"]');
    await card.getByText("com.example.test://auth", {exact:true}).waitFor();
    assert.equal(await card.locator("img").count(),0);
    assert.equal(await card.getByRole("button",{name:"Sign in",exact:true}).isEnabled(),false);
    page.once("dialog", dialog => dialog.dismiss());
    await card.getByRole("button",{name:"Replace handler",exact:true}).click();
    assert.equal(await page.evaluate(()=>window.actions.length),0);
    page.once("dialog", dialog => dialog.accept());
    await card.getByRole("button",{name:"Replace handler",exact:true}).click();
    await page.waitForFunction(()=>window.actions.length===1);
    assert.deepEqual(await page.evaluate(()=>window.actions[0]),
      {name:"notes",action:"replace_handler",confirmation:"snapshot"});
  } finally { await page.close(); }
});

test("Connections works with no agents, shows identity/state and dispatches every action", async () => {
  const page = await browser.newPage();
  page.setDefaultTimeout(5000);
  await page.addInitScript(() => {
    window.actions = [];
    window.__TAURI_INTERNALS__ = { invoke(command, args) {
      if (command === "window_view") return Promise.resolve({view:{agents:[],global:{}}});
      if (command === "connections_view") return Promise.resolve([{
        name:"notes",mode:"oauth",resource:"example.test",state:"needs_sign_in",
        account:"test-account",scopes:["read","write"],expires_at:Math.floor(Date.now()/1000)+3600,
        last_use:1700000000,last_status:401,error:"sign in from the tray",agents:["Test agent"],output:[]
      }]);
      if (command === "connection_action") { window.actions.push(args); return Promise.resolve(); }
      return Promise.resolve();
    }};
  });

  try {
    await page.goto(pathToFileURL(path.join(__dirname, "../dist/index.html")).href);
    await page.locator("#showConnections").click();
    const panel = page.locator("#connections");
    await panel.getByText("test-account", {exact:true}).waitFor();
    assert.match(await panel.innerText(), /example.test/);
    assert.match(await panel.innerText(), /read, write/);
    assert.match(await panel.innerText(), /Test agent/);
    assert.match(await page.locator("#showConnections").innerText(), /needs you/);
    for (const [label, action] of [
      ["Sign in","sign_in"],["Sign out","sign_out"],["Refresh","refresh"],["Test","test"],
      ["Restart agents using notes","restart_agents"],
    ]) {
      await page.locator('[data-connection="notes"]').getByRole("button",{name:label,exact:true}).click();
      await page.waitForFunction(a => window.actions.some(x=>x.action===a),action);
    }
    assert.deepEqual(await page.evaluate(()=>window.actions.filter(x=>x.name==="notes").map(x=>x.action)),
      ["sign_in","sign_out","refresh","test","restart_agents"]);
  } finally { await page.close(); }
});

test("Cancel and Sign out remain available while browser sign-in is pending", async () => {
  const page = await browser.newPage();
  page.setDefaultTimeout(5000);
  await page.addInitScript(() => {
    window.actions = [];
    window.waiting = false;
    window.__TAURI_INTERNALS__ = { invoke(command, args) {
      if (command === "window_view") return Promise.resolve({view:{agents:[],global:{}}});
      if (command === "connections_view") return Promise.resolve([{
        name:"notes",mode:"oauth",resource:"example.test",
        state:window.waiting ? "signing_in" : "needs_sign_in",scopes:[],agents:[]
      }]);
      if (command === "connection_action") {
        window.actions.push(args.action);
        if (args.action === "sign_in") { window.waiting = true; return new Promise(() => {}); }
      }
      return Promise.resolve();
    }};
  });
  try {
    await page.goto(pathToFileURL(path.join(__dirname, "../dist/index.html")).href);
    await page.locator("#showConnections").click();
    const card = page.locator('[data-connection="notes"]');
    await card.getByRole("button",{name:"Sign in",exact:true}).click();
    await page.evaluate(() => refreshConnections());
    await card.getByText("Waiting for sign-in in your browser…",{exact:true}).waitFor();
    assert.equal(await card.getByRole("button",{name:"Sign out",exact:true}).isEnabled(),true);
    await card.getByRole("button",{name:"Cancel",exact:true}).click();
    assert.deepEqual(await page.evaluate(()=>window.actions),["sign_in","cancel"]);
  } finally { await page.close(); }
});
