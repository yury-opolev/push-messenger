// The Settings tab's values: what tray.json holds, and how the agent asks before it uses a
// tool. The bridge writes that mode, and uses it from its next start on.
"use strict";

(() => {
  const YOLO = "bypassPermissions";
  const byId = (id) => document.getElementById(id);
  // The agent on the page, its saved mode, and the agents with a change they do not use yet.
  let shown = null;
  let saved = null;
  let isBusy = false;
  const waiting = new Set();

  function showSaved() {
    byId("setMode").value = saved.mode;
    byId("setOwnAgents").value = saved.ownAgents ? "agents" : "me";
    byId("ownAgentsRow").hidden = saved.mode !== YOLO;
    byId("yoloConfirm").hidden = true;
  }

  function renderMode(agent) {
    const isOther = shown !== agent.id;
    const isAsking = !isOther && !byId("yoloConfirm").hidden;
    shown = agent.id;
    saved = agent.settings && agent.settings.defaultMode;
    byId("modeSettings").hidden = !saved;
    byId("modeRestart").hidden = !waiting.has(agent.id);
    if (isOther) byId("modeProblem").textContent = "";
    // A refresh must not take away what the person is choosing.
    const isInUse = ["setMode", "setOwnAgents"].includes(document.activeElement.id);
    const isChoosing = isAsking || isBusy || isInUse;
    if (saved && (isOther || !isChoosing)) showSaved();
  }

  function render(agent) {
    const settings = agent.settings || {};
    byId("setAutostart").checked = Boolean(settings.autostart);
    byId("setShowPeek").checked = Boolean(settings.showPeek);
    const messages = byId("setPeekMessages");
    if (document.activeElement !== messages) messages.value = String(settings.peekMessages || 20);
    byId("configPath").textContent = settings.configPath || "";
    byId("yoloSign").hidden = settings.yolo !== true;
    renderMode(agent);
  }

  function wire({ call, refreshAgent }) {
    const save = async (setting) => {
      const id = shown;
      isBusy = true;
      byId("yoloConfirm").hidden = true;
      const isRunning = await call("modeProblem", "set_agent_mode", { id, setting });
      isBusy = false;
      if (isRunning === true) waiting.add(id);
      if (isRunning !== undefined && id === shown) saved = setting;
      if (id === shown && saved) showSaved();
      await refreshAgent();
    };
    const restart = async () => {
      const id = shown;
      byId("restartNow").disabled = true;
      const restarted = await call("modeProblem", "restart_agent", { id });
      byId("restartNow").disabled = false;
      if (restarted !== undefined) waiting.delete(id);
      await refreshAgent();
    };

    byId("setMode").addEventListener("change", (event) => {
      const mode = event.target.value;
      if (mode !== YOLO) return save({ mode, ownAgents: false });
      byId("yoloConfirm").hidden = false;
      byId("yoloNo").focus();
      return undefined;
    });
    byId("yoloYes").addEventListener("click", () => {
      byId("setMode").focus();
      return save({ mode: YOLO, ownAgents: false });
    });
    byId("yoloNo").addEventListener("click", () => {
      showSaved();
      byId("setMode").focus();
    });
    byId("setOwnAgents").addEventListener("change", (event) =>
      save({ mode: saved.mode, ownAgents: event.target.value === "agents" }));
    byId("restartNow").addEventListener("click", restart);
  }

  globalThis.PushTraySettings = { render, wire };
})();
