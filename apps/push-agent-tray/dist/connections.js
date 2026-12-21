"use strict";
let connectionRows = [];
let connectionSignature = "";
let connectionRefreshing = false;
const connectionPending = new Set();
const connectionErrors = new Map();
let diagnosticsStatus = {enabled: false, until: null};
let diagnosticsRefreshing = false;
let diagnosticsSetting = false;

async function refreshDiagnostics() {
  if (diagnosticsRefreshing || diagnosticsSetting) return;
  diagnosticsRefreshing = true;
  try {
    const status = await invoke("diagnostics_view");
    if (!status || typeof status.enabled !== "boolean"
        || (status.enabled && !Number.isFinite(status.until))) {
      throw new Error("Invalid diagnostics status");
    }
    const changed = status.enabled !== diagnosticsStatus.enabled || status.until !== diagnosticsStatus.until;
    diagnosticsStatus = status;
    $("verboseDiagnostics").checked = status.enabled;
    $("diagnosticsIndicator").hidden = !status.enabled;
    $("diagnosticsIndicator").textContent = status.enabled
      ? "Verbose diagnostics on until " + dateTime(status.until * 1000) : "";
    setProblem("diagnosticsProblem", "");
    if (changed) renderConnections();
  } catch (error) { setProblem("diagnosticsProblem", error); }
  finally { diagnosticsRefreshing = false; }
}

async function setDiagnostics() {
  diagnosticsSetting = true;
  $("verboseDiagnostics").disabled = true;
  try {
    await invoke("set_diagnostics", {enabled: $("verboseDiagnostics").checked});
    diagnosticsSetting = false;
    await refreshDiagnostics();
  } catch (error) {
    $("verboseDiagnostics").checked = diagnosticsStatus.enabled;
    setProblem("diagnosticsProblem", error);
  } finally {
    diagnosticsSetting = false;
    $("verboseDiagnostics").disabled = false;
  }
}

function diagnosticsButton(row) {
  const button = el("button", "", "Copy diagnostics");
  button.type = "button";
  button.disabled = !diagnosticsStatus.enabled;
  button.addEventListener("click", async () => {
    button.disabled = true;
    try {
      const records = await invoke("connection_diagnostics", {name: row.name, limit: 100});
      if (typeof records !== "string") throw new Error("Invalid diagnostic records");
      await navigator.clipboard.writeText(records);
      connectionErrors.delete(row.name);
    } catch (error) { connectionErrors.set(row.name, errorText(error)); }
    finally { renderConnections(); }
  });
  return button;
}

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
    await refreshDiagnostics();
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
    actions.append(diagnosticsButton(row));
    card.append(actions, el("p", "refused", connectionErrors.get(row.name) || ""));
    return card;
  });
  $("connectionList").replaceChildren(...cards);
}

document.getElementById("showConnections").addEventListener("click", () => openConnections());
document.getElementById("verboseDiagnostics").addEventListener("change", setDiagnostics);
