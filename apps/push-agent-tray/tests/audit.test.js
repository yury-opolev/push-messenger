// The audit disclosure in the window: the recorded banner, the agent's own status and the
// read-only opt-out. Run: node --test apps/push-agent-tray/tests/audit.test.js
"use strict";

const test = require("node:test");
const assert = require("node:assert");
const path = require("node:path");

require(path.join(__dirname, "..", "dist", "chat.js"));
const { auditBanner, auditStatus, auditOptOut, renderAudit } = globalThis.PushTrayChat;

const ON = { recorded: false, retentionDays: 0, enabled: true, optOutAvailable: false, optedOut: false };

// A document with the page's audit elements; any other id is an error.
function fakeDocument() {
  const ids = ["chatAudit", "auditStatus", "auditOptOut", "auditOptOutBox"];
  const elements = Object.fromEntries(
    ids.map((id) => [id, { textContent: "", hidden: false, checked: false, disabled: false }]),
  );
  return {
    elements,
    getElementById(id) {
      if (!elements[id]) throw new Error("no element " + id);
      return elements[id];
    },
  };
}

test("audit off shows no banner, says off and hides the opt-out", () => {
  const doc = fakeDocument();
  renderAudit(doc, undefined);
  assert.strictEqual(doc.elements.chatAudit.hidden, true);
  assert.strictEqual(doc.elements.chatAudit.textContent, "");
  assert.strictEqual(doc.elements.auditStatus.textContent, "Audit trail: off.");
  assert.strictEqual(doc.elements.auditOptOut.hidden, true);
  assert.strictEqual(auditStatus(null), "Audit trail: off.");
});

test("a recorded conversation shows the banner with its retention", () => {
  const doc = fakeDocument();
  renderAudit(doc, { ...ON, recorded: true, retentionDays: 30 });
  assert.strictEqual(doc.elements.chatAudit.hidden, false);
  assert.strictEqual(
    doc.elements.chatAudit.textContent,
    "This conversation is recorded for audit. Retention: 30 days.",
  );
  assert.strictEqual(auditBanner({ ...ON, recorded: true, retentionDays: 1 }).endsWith(" 1 day."), true);
  assert.strictEqual(auditBanner({ ...ON, recorded: true }), "This conversation is recorded for audit.");
  assert.strictEqual(auditBanner(ON), "", "audit on, this conversation not recorded");
});

test("the opt-out is hidden when the server does not allow it", () => {
  const doc = fakeDocument();
  renderAudit(doc, { ...ON, optedOut: true });
  assert.strictEqual(doc.elements.auditOptOut.hidden, true);
  assert.strictEqual(
    doc.elements.auditStatus.textContent,
    "Audit trail: on. This agent's conversations are recorded.",
    "an opt-out counts only while it is available",
  );
});

test("an allowed opt-out shows its state but cannot be changed", () => {
  const doc = fakeDocument();
  const audit = { ...ON, optOutAvailable: true, optedOut: true };
  renderAudit(doc, audit);
  assert.strictEqual(doc.elements.auditOptOut.hidden, false);
  assert.strictEqual(doc.elements.auditOptOutBox.checked, true);
  assert.strictEqual(doc.elements.auditOptOutBox.disabled, true);
  assert.match(doc.elements.auditStatus.textContent, /opted out; a conversation with an audited member/);
  assert.deepStrictEqual(auditOptOut({ ...audit, optedOut: false }), {
    shown: true,
    checked: false,
    disabled: true,
  });
});