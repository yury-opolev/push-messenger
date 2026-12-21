// The Chat tab's entries as DOM nodes: text only (textContent), never HTML, Markdown or
// links. And the audit disclosure (docs/audit-trail.md): the recorded banner and the
// agent's own status in Settings. Loaded before app.js; also loaded by the Node tests.
"use strict";

(function (root) {
  const KIND_LABELS = { step: "step", card: "card", answer: "answer", note: "note" };

  function clockTime(ms) {
    const date = new Date(ms);
    return Number.isNaN(date.getTime()) ? "" : date.toLocaleTimeString();
  }

  function node(doc, tag, className, content) {
    const element = doc.createElement(tag);
    if (className) element.className = className;
    if (content !== undefined) element.textContent = content;
    return element;
  }

  // One <li> per entry, in the order given (the bridge sends them newest last).
  function chatItems(doc, entries) {
    return (entries || []).map((entry) => {
      const item = node(doc, "li", entry.from === "owner" ? "from-owner" : "from-agent");
      const meta = node(doc, "div", "meta");
      meta.append(node(doc, "time", null, clockTime(entry.time)));
      const kind = KIND_LABELS[entry.kind];
      if (kind) {
        const label = entry.kind === "card" && entry.cardState ? kind + " · " + entry.cardState : kind;
        meta.append(node(doc, "span", "kind", label));
      }
      item.append(meta, node(doc, "div", "text", String(entry.text || "")));
      return item;
    });
  }

  // The banner while the owner's conversation is recorded; "" otherwise.
  function auditBanner(audit) {
    if (!audit || !audit.recorded) return "";
    const days = audit.retentionDays;
    const retention = days > 0 ? " Retention: " + days + (days === 1 ? " day." : " days.") : "";
    return "This conversation is recorded for audit." + retention;
  }

  // The agent's own audit status, for Settings.
  function auditStatus(audit) {
    if (!audit || !audit.enabled) return "Audit trail: off.";
    if (audit.optOutAvailable && audit.optedOut) {
      return "Audit trail: on. This agent is opted out; a conversation with an audited member is still recorded.";
    }
    return "Audit trail: on. This agent's conversations are recorded.";
  }

  // The owner's opt-out for the agent: shown only where the server allows it, and
  // read-only: the tray cannot change it yet.
  function auditOptOut(audit) {
    const shown = Boolean(audit && audit.enabled && audit.optOutAvailable);
    return { shown, checked: shown && Boolean(audit.optedOut), disabled: true };
  }

  // Fills the banner, the status and the opt-out row found in `doc` by id.
  function renderAudit(doc, audit) {
    const banner = doc.getElementById("chatAudit");
    banner.textContent = auditBanner(audit);
    banner.hidden = !banner.textContent;
    doc.getElementById("auditStatus").textContent = auditStatus(audit);
    const optOut = auditOptOut(audit);
    doc.getElementById("auditOptOut").hidden = !optOut.shown;
    const box = doc.getElementById("auditOptOutBox");
    box.checked = optOut.checked;
    box.disabled = optOut.disabled;
  }

  root.PushTrayChat = { chatItems, auditBanner, auditStatus, auditOptOut, renderAudit };
})(typeof window !== "undefined" ? window : globalThis);
