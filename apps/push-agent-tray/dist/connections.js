"use strict";
let connectionRows = [];
let connectionSignature = "";
let connectionRefreshing = false;
const connectionPending = new Set();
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
    const signature = Math.floor(Date.now() / 60000) + ":" + JSON.stringify(rows);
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
    card.append(el("h2", "", row.name), el("p", "state-line", row.state === "signing_in"
      ? "Waiting for sign-in in your browser…" : row.state.replaceAll("_", " ")));
    const details = el("dl");
    const expiry = row.expires_at ? Math.max(0, Math.ceil((row.expires_at - Date.now() / 1000) / 60)) + " min" : null;
    for (const [label, value] of [
      ["Mode", row.mode], ["Resource", row.resource], ["Redirect", row.redirect], ["Account", row.account],
      ["Scopes", (row.scopes || []).join(", ")], ["Expires in", expiry],
      ["Last request", row.last_use ? dateTime(row.last_use * 1000) + " · " + text(row.last_status) : null],
      ["Last error", row.error], ["Agents using this", (row.agents || []).join(", ")],
    ]) details.append(el("dt", "", label), el("dd", "", text(value)));
    card.append(details);
    const registration = row.registration;
    if (registration?.state === "conflict") {
      card.append(el("p", "refused", `${row.redirect} is handled by ${registration.handler}; replace it?`));
    } else if (registration?.state === "error") {
      card.append(el("p", "refused", registration.message));
    }
    const actions = el("div", "actions");
    for (const [label, action] of [
      ["Sign in", "sign_in"], ["Sign out", "sign_out"], ["Refresh", "refresh"],
      ["Test", "test"], ["Restart agents using " + row.name, "restart_agents"],
      ...(registration?.state === "conflict" ? [["Replace handler", "replace_handler"]] : []),
      ["Remove connection", "remove"],
      ...(row.state === "signing_in" ? [["Cancel", "cancel"]] : []),
    ]) {
      const button = el("button", "", label);
      button.type = "button";
      button.disabled = (connectionPending.has(row.name) && !["sign_out", "cancel"].includes(action))
        || (action === "sign_in" && registration?.state === "conflict");
      button.addEventListener("click", async () => {
        if (action === "replace_handler" && !window.confirm(
          `${row.redirect} is handled by ${registration.handler}; replace it? The previous registration will be restored on removal.`
        )) return;
        if (action === "remove" && !window.confirm(`Sign out and remove ${row.name}? Its previous protocol handler will be restored.`)) return;
        connectionPending.add(row.name);
        connectionErrors.delete(row.name);
        renderConnections();
        try {
          const args = { name: row.name, action };
          if (action === "replace_handler") args.confirmation = registration.confirmation;
          await invoke("connection_action", args);
        }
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
    return card;
  });
  $("connectionList").replaceChildren(...cards);
}

document.getElementById("showConnections").addEventListener("click", openConnections);
