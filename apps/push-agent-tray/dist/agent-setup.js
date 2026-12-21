// The "Add agent…" form: a person pastes the line the web app gave them and the bridge sets
// the agent up. The page only collects the words and shows the answer, as text. The code is
// never kept: it is emptied when the form closes and after a try that used it up.
"use strict";

const SETUP_WRONG_CODE = "The code is wrong, used or too old. Make a new agent in the web app and use its code.";
const SETUP_CONNECTED = "The agent is connected, but the tray could not add it.";
const SETUP_FIELDS = ["setupCode", "setupServer", "setupName", "setupFolder", "setupCoda"];
const SETUP_DEFAULTS = { setupName: "coda", setupCoda: "coda" };
const SETUP_REQUIRED = ["setupCode", "setupServer", "setupName", "setupFolder"];

// "https://host CODE", as the web app copies it: { server, code }, or null for anything else.
function splitPasted(text) {
  if (typeof text !== "string") return null;
  const words = text.trim().split(/\s+/);
  if (words.length !== 2 || !/^https:\/\/\S/i.test(words[0])) return null;
  return { server: words[0], code: words[1] };
}

function setupById(id) {
  return document.getElementById(id);
}

function setupFormValues() {
  const value = (id) => setupById(id).value.trim();
  return {
    code: value("setupCode"),
    server: value("setupServer"),
    name: value("setupName"),
    workFolder: value("setupFolder"),
    coda: value("setupCoda"),
  };
}

function setupResetFields() {
  for (const id of SETUP_FIELDS) setupById(id).value = SETUP_DEFAULTS[id] || "";
  setupById("setupCode").removeAttribute("aria-invalid");
  setupById("setupProblem").textContent = "";
}

function setupUpdateButton(running) {
  const connect = setupById("setupConnect");
  const missing = SETUP_REQUIRED.some((id) => setupById(id).value.trim() === "");
  connect.disabled = missing && !running;
  connect.textContent = running ? "Connecting…" : "Connect";
  // Not "disabled" while it runs: a disabled button would drop the focus.
  connect.setAttribute("aria-disabled", String(running));
  setupById("agentSetup").setAttribute("aria-busy", String(running));
}

// The one place that fills both fields from a pasted line.
function setupOnInput(event) {
  const pasted = event.target.id === "setupCode" || event.target.id === "setupServer"
    ? splitPasted(event.target.value) : null;
  if (pasted) {
    setupById("setupServer").value = pasted.server;
    setupById("setupCode").value = pasted.code;
  }
  setupById("setupProblem").textContent = "";
  setupById("setupCode").removeAttribute("aria-invalid");
}

function wireAgentSetup({ call, onAdded }) {
  const form = setupById("agentSetup");
  let running = false;

  const close = (focusButton) => {
    setupResetFields();
    form.hidden = true;
    document.body.classList.remove("adding");
    if (focusButton) setupById("addAgent").focus();
  };

  const open = async () => {
    setupById("setupDone").textContent = "";
    if (form.hidden) setupResetFields();
    form.hidden = false;
    document.body.classList.add("adding");
    setupUpdateButton(running);
    setupById("setupCode").focus();
    const info = await call("setupProblem", "agent_setup_info");
    setupById("setupKeyWarning").hidden = !(info && info.plain_key === true);
  };

  const refused = () => {
    const sentence = setupById("setupProblem").textContent;
    if (sentence.startsWith(SETUP_CONNECTED)) {
      // The code is used up and the agent exists: nothing is left to try in this form.
      setupById("setupDone").textContent = sentence;
      return close(true);
    }
    const codeIsUsedUp = sentence === SETUP_WRONG_CODE;
    if (codeIsUsedUp) {
      setupById("setupCode").value = "";
      setupById("setupCode").setAttribute("aria-invalid", "true");
    }
    setupUpdateButton(false);
    setupById(codeIsUsedUp ? "setupCode" : "setupServer").focus();
  };

  const submit = async (event) => {
    event.preventDefault();
    if (running || setupById("setupConnect").disabled) return;
    running = true;
    setupUpdateButton(true);
    const added = await call("setupProblem", "set_up_agent", { form: setupFormValues() });
    running = false;
    if (!added || !added.id) return refused();
    setupById("setupDone").textContent = "Connected. Key: " + added.thumbprint
      + ". The agent's page in the web app must show the same key.";
    close(true);
    await onAdded(added.id);
  };

  const chooseFolder = async () => {
    const folder = await call("setupProblem", "pick_work_folder");
    if (typeof folder === "string" && folder !== "") setupById("setupFolder").value = folder;
    setupUpdateButton(running);
    setupById("setupFolder").focus();
  };

  setupById("addAgent").addEventListener("click", open);
  setupById("addFolder").addEventListener("click", async () => {
    await onAdded(await call("addProblem", "add_folder"));
  });
  form.addEventListener("submit", submit);
  form.addEventListener("input", (event) => {
    setupOnInput(event);
    setupUpdateButton(running);
  });
  form.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && !running) close(true);
  });
  setupById("chooseFolder").addEventListener("click", chooseFolder);
  setupById("setupCancel").addEventListener("click", () => { if (!running) close(true); });
  // Choosing an agent or the connections leaves the form.
  for (const id of ["agents", "showConnections"]) {
    setupById(id).addEventListener("click", () => { if (!form.hidden && !running) close(false); });
  }
}

globalThis.PushTraySetup = { splitPasted, wireAgentSetup };
