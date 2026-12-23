// The "Add agent…" form: a person pastes the line the web app gave them and the bridge sets
// the agent up. The page only collects the words and shows the answer, as text. The code is
// never kept: it is emptied when the form closes and after a try that used it up.
"use strict";

const SETUP_WRONG_CODE = "The code is wrong, used or too old. Make a new agent in the web app and use its code.";
// The field each sentence is about. Any other sentence leaves the focus on Connect.
// A test ties these words to the ones the tray sends.
const SETUP_FOCUS = new Map([
  [SETUP_WRONG_CODE, "setupCode"],
  ["The server could not be reached. Check the address and try again.", "setupServer"],
  ["Use only the address, such as https://chat.example.com.", "setupServer"],
  ["Use 1 to 32 small letters, digits and dashes. Start with a letter.", "setupName"],
  ["This computer already has an agent with that name. Choose another name.", "setupName"],
  ["That folder does not exist.", "setupFolder"],
  ["Coda was not found. Give the full path to the program.", "setupCoda"],
]);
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
    mode: { mode: value("setupMode"), ownAgents: false },
  };
}

function setupResetFields() {
  for (const id of SETUP_FIELDS) setupById(id).value = SETUP_DEFAULTS[id] || "";
  setupById("setupMode").value = "default";
  setupById("setupYoloWarning").hidden = true;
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
  setupById("setupCancel").setAttribute("aria-disabled", String(running));
  setupById("agentSetup").setAttribute("aria-busy", String(running));
}

// Fills both fields from a pasted line, and drops the sentence of an earlier try.
function setupFillFrom(pasted) {
  if (pasted) {
    setupById("setupServer").value = pasted.server;
    setupById("setupCode").value = pasted.code;
  }
  setupById("setupProblem").textContent = "";
  setupById("setupCode").removeAttribute("aria-invalid");
}

function setupOnInput(event) {
  const isPasteField = event.target.id === "setupCode" || event.target.id === "setupServer";
  setupFillFrom(isPasteField ? splitPasted(event.target.value) : null);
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
    setupById(SETUP_FOCUS.get(sentence) || "setupConnect").focus();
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
  // A pasted line replaces what the field held: look at the pasted text, not at the field.
  form.addEventListener("paste", (event) => {
    if (event.target.id !== "setupCode" && event.target.id !== "setupServer") return;
    const pasted = splitPasted(event.clipboardData && event.clipboardData.getData("text"));
    if (!pasted) return;
    event.preventDefault();
    setupFillFrom(pasted);
    setupUpdateButton(running);
  });
  form.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && !running) close(true);
  });
  setupById("setupMode").addEventListener("change", (event) => {
    setupById("setupYoloWarning").hidden = event.target.value !== "bypassPermissions";
  });
  setupById("chooseFolder").addEventListener("click", chooseFolder);
  setupById("setupCancel").addEventListener("click", () => { if (!running) close(true); });
  // Choosing an agent or the connections leaves the form, from the list, the keyboard or the
  // tray's menu alike: those pages' own functions are the one place they all pass.
  for (const name of ["select", "openConnections"]) {
    const original = globalThis[name];
    if (typeof original !== "function") continue;
    globalThis[name] = (...args) => {
      if (!form.hidden && !running) close(false);
      return original(...args);
    };
  }
}

globalThis.PushTraySetup = { splitPasted, wireAgentSetup };
