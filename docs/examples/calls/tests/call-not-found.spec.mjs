// CALL_NOT_FOUND in the calls example (docs/calls.md, "Client rules"): it comes straight
// from the gateway and can overtake the CallEnded that says why. These tests force that
// order with a fake WebSocket, so they need no server: the page is served by Playwright,
// while calls.js, protobuf.js, frame.proto, WebRTC and the fake microphone are real. The
// clock is paused, so the client's timers run only when a test moves it.
//   npx playwright test call-not-found.spec.mjs

import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { expect, test } from "@playwright/test";

const require = createRequire(import.meta.url);
const origin = "http://localhost/calls-client/";
const local = (path) => fileURLToPath(new URL(path, import.meta.url));
const files = {
  "": { body: '<!doctype html><script src="protobuf.js"></script>', contentType: "text/html" },
  "protobuf.js": { path: require.resolve("protobufjs/dist/protobuf.min.js"), contentType: "text/javascript" },
  "calls.js": { path: local("../calls.js"), contentType: "text/javascript" },
  "frame.proto": { path: local("../../../../crates/push-proto/proto/push/v1/frame.proto"), contentType: "text/plain" },
  "v1/calls/ice-servers": { json: { ice_servers: [], relay: false } },
};

const peer = "00000000-0000-7000-8000-000000000002";
const incomingId = "00000000-0000-7000-8000-0000000000aa";

// Runs in the page before any script: a WebSocket that records what the client sends and
// lets the test deliver server frames.
function installFakeSocket() {
  window.WebSocket = class {
    static OPEN = 1;
    constructor() {
      this.readyState = 1;
      window.socket = this;
      queueMicrotask(() => this.onopen());
    }
    send(bytes) {
      const frame = window.client.decode(bytes);
      if (frame.body === "identify") this.deliver({ ready: window.ready });
      else if (frame.body !== "ping") window.sent.push(frame);
    }
    deliver(body) {
      const { Frame } = window.client;
      this.onmessage({ data: Frame.encode(Frame.fromObject(body)).finish() });
    }
    close() {}
  };
}

test.use({ permissions: ["microphone"] });

test.beforeEach(async ({ page }) => {
  await page.route(`${origin}**`, (route) => route.fulfill(files[route.request().url().slice(origin.length)]));
  await page.clock.install({ time: 0 });
  await page.addInitScript(installFakeSocket);
  await page.goto(origin);
  await page.clock.pauseAt(1000);
  await page.evaluate(async (base) => {
    const { CallClient, uuidToBytes } = await import("./calls.js");
    window.uuidToBytes = uuidToBytes;
    window.sent = [];
    window.ends = [];
    window.logs = [];
    window.ready = {
      user_id: uuidToBytes("00000000-0000-7000-8000-000000000001"),
      device_id: uuidToBytes("00000000-0000-7000-8000-000000000003"),
      capabilities: ["CAPABILITY_CALLS"],
    };
    window.client = new CallClient({
      apiBase: base,
      token: "token",
      protoUrl: "frame.proto",
      onEvent: (kind, value) => {
        if (kind === "log") window.logs.push(value);
        if (kind === "call" && value.status === "ended") window.ends.push(value.endReason);
      },
    });
    await window.client.connect();
  }, origin);
});

// A server frame about the call `id`.
function deliver(page, name, id, fields = {}) {
  return page.evaluate(([frameName, callId, rest]) => {
    window.socket.deliver({ [frameName]: { call_id: window.uuidToBytes(callId), ...rest } });
  }, [name, id, fields]);
}

// The answer that overtakes CallEnded. What the client sent before it (the trickled
// candidates of a ringing call) is dropped, so `sent` holds only what follows.
const notFound = (page, id) => page.evaluate((callId) => {
  window.sent.length = 0;
  window.socket.deliver({ call_error: { call_id: window.uuidToBytes(callId), code: "ERROR_CODE_CALL_NOT_FOUND" } });
}, id);
const ended = (page, id) => deliver(page, "call_ended", id, { reason: "CALL_END_REASON_DECLINED" });

function sync(page, id, state) {
  return page.evaluate(([callId, rest]) => {
    window.socket.deliver({ call_sync: { calls: [{ call_id: window.uuidToBytes(callId), ...rest }] } });
  }, [id, state]);
}

const sentBodies = (page) => page.evaluate(() => window.sent.map((frame) => frame.body));
const ends = (page) => page.evaluate(() => window.ends);

// Places a call and waits until it rings; the media objects stay reachable for the test.
async function ringingCall(page) {
  const id = await page.evaluate(async (callee) => {
    const callId = await window.client.call(callee);
    const call = window.client.calls.get(callId);
    window.kept = { call, pc: call.pc, tracks: call.stream.getTracks() };
    return callId;
  }, peer);
  return id;
}

const media = (page) => page.evaluate(() => ({
  connection: window.kept.pc.signalingState,
  tracks: window.kept.tracks.map((track) => track.readyState),
}));
const released = { connection: "closed", tracks: ["ended"] };

test("CallEnded that CALL_NOT_FOUND overtook gives the reason, once", async ({ page }) => {
  const id = await ringingCall(page);
  await notFound(page, id);
  expect(await media(page)).toEqual(released);
  expect(await ends(page)).toEqual([]);
  await ended(page, id);
  await page.clock.runFor(5000);
  expect(await ends(page)).toEqual(["DECLINED"]);
});

test("without CallEnded the call ends after 2 seconds, and more errors do not restart the wait", async ({ page }) => {
  const id = await ringingCall(page);
  await notFound(page, id);
  await page.clock.runFor(1500);
  await notFound(page, id);
  await deliver(page, "call_error", id, { code: "ERROR_CODE_INVALID" });
  await page.clock.runFor(499);
  expect(await ends(page)).toEqual([]);
  await page.clock.runFor(1);
  expect(await ends(page)).toEqual(["ERROR CALL_NOT_FOUND"]);
});

test("no frame for the call goes out by itself during the wait", async ({ page }) => {
  const id = await ringingCall(page);
  await notFound(page, id);
  await page.evaluate(() => {
    const { call } = window.kept;
    window.client.localCandidate(call, { candidate: "candidate:1 1 udp 1 192.0.2.1 9 typ host" });
  });
  expect(await sentBodies(page)).toEqual([]);
  expect(await page.evaluate(() => window.kept.call.status)).toBe("ending");
});

test("a CallSync that still lists the call hangs it up", async ({ page }) => {
  const id = await ringingCall(page);
  await notFound(page, id);
  await sync(page, id, { status: "CALL_STATUS_RINGING", direction: "CALL_DIRECTION_OUT", this_device: true });
  expect(await sentBodies(page)).toEqual(["call_hangup"]);
  await ended(page, id);
  expect(await ends(page)).toEqual(["DECLINED"]);
});

// An incoming call rings here; CALL_NOT_FOUND then makes it wait.
async function ringingIncoming(page) {
  await deliver(page, "call_incoming", incomingId, {
    caller_user_id: Array.from({ length: 16 }, () => 2),
    offer_sdp: "offer",
    expires_in_ms: 45_000,
  });
}

const statuses = (page) => page.evaluate(() => [...window.client.calls.values()].map((call) => call.status));
const listedIncoming = {
  status: "CALL_STATUS_RINGING",
  direction: "CALL_DIRECTION_IN",
  peer_user_id: Array.from({ length: 16 }, () => 2),
  offer_sdp: "offer",
  expires_in_ms: 40_000,
};

test("a CallSync with a ringing incoming call rings it again instead of declining it", async ({ page }) => {
  await ringingIncoming(page);
  await notFound(page, incomingId);
  await sync(page, incomingId, listedIncoming);
  expect(await sentBodies(page)).toEqual([]);
  expect(await statuses(page)).toEqual(["incoming"]);
  // The old wait is over: its timer does not end the call that rings again.
  await page.clock.runFor(5000);
  expect(await statuses(page)).toEqual(["incoming"]);
});

test("a CallSync with the call active on this device hangs it up", async ({ page }) => {
  const id = await ringingCall(page);
  await notFound(page, id);
  await sync(page, id, { status: "CALL_STATUS_ACTIVE", direction: "CALL_DIRECTION_OUT", this_device: true });
  expect(await sentBodies(page)).toEqual(["call_hangup"]);
});

test("a late CallAccepted for a call without media here is hung up", async ({ page }) => {
  const id = await ringingCall(page);
  await notFound(page, id);
  await deliver(page, "call_accepted", id, { answer_sdp: "late" });
  expect(await sentBodies(page)).toEqual(["call_hangup"]);
  await page.clock.runFor(2000);
  await deliver(page, "call_accepted", id, { answer_sdp: "late" });
  expect(await sentBodies(page)).toEqual(["call_hangup", "call_hangup"]);
});

test("a CallSync with an outgoing ringing call this client no longer has cancels it", async ({ page }) => {
  const listed = { status: "CALL_STATUS_RINGING", direction: "CALL_DIRECTION_OUT" };
  await sync(page, incomingId, { ...listed, this_device: false });
  expect(await sentBodies(page)).toEqual([]);
  await sync(page, incomingId, { ...listed, this_device: true });
  expect(await sentBodies(page)).toEqual(["call_cancel"]);
});

test("an offer made as CALL_NOT_FOUND arrives is not sent", async ({ page }) => {
  const id = await ringingCall(page);
  await page.evaluate(async (callId) => {
    const { call, pc } = window.kept;
    const apply = pc.setLocalDescription.bind(pc);
    pc.setLocalDescription = async (description) => {
      await apply(description);
      window.sent.length = 0;
      window.socket.deliver({
        call_error: { call_id: window.uuidToBytes(callId), code: "ERROR_CODE_CALL_NOT_FOUND" },
      });
    };
    await window.client.restartIce(call);
  }, id);
  expect(await sentBodies(page)).toEqual([]);
  expect(await page.evaluate(() => window.logs.filter((line) => line.includes("failed")))).toEqual([]);
});

test("a CallSync with the call answered on another device sends nothing", async ({ page }) => {
  const id = await ringingCall(page);
  await notFound(page, id);
  await sync(page, id, { status: "CALL_STATUS_ACTIVE", direction: "CALL_DIRECTION_IN", this_device: false });
  expect(await sentBodies(page)).toEqual([]);
  expect(await ends(page)).toEqual(["TAKEN (answered on another device)"]);
});

test("Hang up during the wait sends CallHangup, not a cancel", async ({ page }) => {
  const id = await ringingCall(page);
  await notFound(page, id);
  await page.evaluate((callId) => window.client.hangup(callId), id);
  expect(await sentBodies(page)).toEqual(["call_hangup"]);
});

test("closing the client during the wait clears its timer", async ({ page }) => {
  const id = await ringingCall(page);
  await notFound(page, id);
  await page.evaluate(() => window.client.close());
  await page.clock.runFor(5000);
  expect(await ends(page)).toEqual([]);
});

test("CALL_NOT_FOUND while an answer is being prepared sends no accept, and CallTaken ends it", async ({ page }) => {
  await deliver(page, "call_incoming", incomingId, {
    caller_user_id: Array.from({ length: 16 }, () => 2),
    offer_sdp: "offer",
    expires_in_ms: 45_000,
  });
  // answer() stops at its first await; the error arrives before it goes on.
  await page.evaluate(async (callId) => {
    const answering = window.client.answer(callId);
    window.socket.deliver({
      call_error: { call_id: window.uuidToBytes(callId), code: "ERROR_CODE_CALL_NOT_FOUND" },
    });
    await answering;
  }, incomingId);
  expect(await sentBodies(page)).toEqual([]);
  await deliver(page, "call_taken", incomingId);
  expect(await ends(page)).toEqual(["TAKEN (answered on another device)"]);
});
