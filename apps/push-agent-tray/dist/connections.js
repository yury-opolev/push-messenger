"use strict";
let connectionRows = [];
let connectionSignature = "";
let connectionRefreshing = false;
const connectionPending = new Set();
const connectionLogs = new Set();
const connectionErrors = new Map();

function openConnections() {
  state.connectionsOpen = true;
  $("connections").hidden = false;
  $("agent").hidden = true;
  $("empty").hidden = true;
  $("showConnections").setAttribute("aria-pressed", "true");
}

async function refreshConnections() {
  if (connectionRefreshing) return;
  connectionRefreshing = true;
  try {
    const rows = await invoke("connections_view");
    if (!Array.isArray(rows)) return;
    connectionRows = rows;
    $("showConnections").hidden = !rows.length;
    const needs = rows.some(row => ["needs_sign_in", "signed_out", "failing"].includes(row.state));
    $("showConnections").textContent = needs ? "Connections — needs you" : "Connections";
    const signature = JSON.stringify(rows);
    if (signature !== connectionSignature) {
      connectionSignature = signature;
      renderConnections();
    }
  } catch (error) {
    setProblem("connectionProblem", error);
  } finally { connectionRefreshing = false; }
}

function renderConnections() {
  const cards = connectionRows.map(row => {
    const card = el("article", "connection");
    card.dataset.connection = row.name;
    card.append(el("h2", "", row.name), el("p", "state-line", row.state.replaceAll("_", " ")));
    const details = el("dl");
    const expiry = row.expires_at ? Math.max(0, Math.ceil((row.expires_at - Date.now() / 1000) / 60)) + " min" : null;
    for (const [label, value] of [
      ["Mode", row.mode], ["Resource", row.resource], ["Account", row.account],
      ["Scopes", (row.scopes || []).join(", ")], ["Expires in", expiry],
      ["Last request", row.last_use ? dateTime(row.last_use * 1000) + " · " + text(row.last_status) : null],
      ["Last error", row.error], ["Agents using this", (row.agents || []).join(", ")],
    ]) details.append(el("dt", "", label), el("dd", "", text(value)));
    card.append(details);
    const actions = el("div", "actions");
    for (const [label, action] of [
      ["Sign in", "sign_in"], ["Sign out", "sign_out"], ["Refresh", "refresh"],
      ["Test", "test"], ["Restart agents using " + row.name, "restart_agents"],
      ...(row.mode === "helper" ? [["Open log", "open_log"]] : []),
    ]) {
      const button = el("button", "", label);
      button.type = "button";
      button.disabled = connectionPending.has(row.name);
      button.addEventListener("click", async () => {
        if (action === "open_log") {
          connectionLogs.add(row.name);
          renderConnections();
          return;
        }
        connectionPending.add(row.name);
        connectionErrors.delete(row.name);
        renderConnections();
        try { await invoke("connection_action", { name: row.name, action }); }
        catch (error) { connectionErrors.set(row.name, errorText(error)); }
        finally {
          connectionPending.delete(row.name);
          renderConnections();
          void refreshConnections();
        }
      });
      actions.append(button);
    }
    card.append(actions, el("p", "refused", connectionErrors.get(row.name) || ""));
    if (connectionLogs.has(row.name)) {
      card.append(el("pre", "helper-log", (row.output || []).join("\n") || "No output yet."));
    }
    return card;
  });
  $("connectionList").replaceChildren(...cards);
}

document.getElementById("showConnections").addEventListener("click", openConnections);
