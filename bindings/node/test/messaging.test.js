'use strict';

// Messages, local data and requests through Node, against push-sdk's fake auth-svc and a
// gateway that stores every send and answers it with the peer's copy.

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const { Client, PushError } = require('..');
const { startFakes, memoryStore, eventQueue } = require('./support');

let fakes;
before(async () => {
  fakes = await startFakes();
});
after(() => fakes.stop());

const PEER = '0199e1c2-0000-7000-8000-000000000001';

/** A client signed in and connected, closed after the test (a listener keeps Node running). */
async function connected(t, settings = {}, servers = fakes) {
  const client = await Client.open(
    { authUrl: servers.authUrl, socketUrl: servers.socketUrl, databasePath: ':memory:', ...settings },
    memoryStore(),
  );
  t.after(() => client.close());
  const events = eventQueue(client);
  await client.signIn('a@example.com', 'password', 'node test', 'desktop');
  client.connect();
  await client.waitConnected(5000);
  return { client, events };
}

const code = (expected) => (error) => {
  assert.ok(error instanceof PushError, `a PushError, not ${error}`);
  assert.equal(error.code, expected);
  return true;
};

test('sends a message: the local echo, messageSent, the answer, the stored history', async (t) => {
  const { client, events } = await connected(t);
  const conversation = await client.openDirect(PEER);
  assert.equal(conversation.kind, 'direct');
  assert.equal(conversation.peer, PEER);
  const echo = await client.send(conversation.id, 'hello from Node');
  assert.equal(echo.status, 'pending');
  assert.equal(echo.body, 'hello from Node');
  const sent = await events.next((event) => event.type === 'messageSent' && event.message.clientMsgId === echo.clientMsgId);
  assert.equal(sent.message.seq, 1);
  const answer = await events.next((event) => event.type === 'messageAdded' && event.message.senderId === PEER);
  assert.equal(answer.message.body, 'hello from Node');
  assert.equal(answer.message.status, 'received');
  const history = await client.messages(conversation.id, null, 10);
  assert.deepEqual(history.map((message) => message.seq), [1, 2]);
  assert.equal(history[0].status, 'sent');
  assert.equal((await client.conversation(conversation.id)).lastSeq, 2);
  assert.equal((await client.conversations()).length, 1);

  const edit = await client.edit(conversation.id, echo.clientMsgId, 'hello again');
  assert.match(edit, /^[0-9a-f-]{36}$/);
  await events.next((event) => event.type === 'messageEdited' && event.message.clientMsgId === echo.clientMsgId);
  await client.delete(conversation.id, echo.clientMsgId);
  const deleted = await events.next((event) => event.type === 'messageDeleted');
  assert.equal(deleted.message.body, null);
  await client.markRead(conversation.id, 2);
  await client.close();
});

test('reactions: refused without an offer, and none held', async (t) => {
  const { client } = await connected(t, { reactions: true });
  const conversation = await client.openDirect(PEER);
  await assert.rejects(client.setReaction(conversation.id, PEER, '\u{1f44d}'), code('not_available'));
  await assert.rejects(client.setReaction(conversation.id, 'x', null), code('invalid'));
  assert.deepEqual(await client.reactions(PEER), []);
});

test('audit: the status, the opt-out, and an invite redeemed with the notice shown', async (t) => {
  const audited = await startFakes(['--audit']);
  t.after(() => audited.stop());
  const { client, events } = await connected(t, {}, audited);
  const status = { enabled: true, optOutAvailable: true, optedOut: false };
  assert.deepEqual(await client.auditStatus(), status);
  assert.deepEqual((await events.next((event) => event.type === 'auditStatusChanged')).status, status);
  const optedOut = { ...status, optedOut: true };
  assert.deepEqual(await client.setAuditOptOut(true), optedOut);
  await events.next((event) => event.type === 'auditStatusChanged' && event.status.optedOut);
  assert.deepEqual(await client.refreshAuditStatus(), optedOut);
  const statuses = () => events.seen.filter((event) => event.type === 'auditStatusChanged').map((event) => event.status);
  assert.deepEqual(statuses(), [status, optedOut], 'each change once, a refresh without a change adds none');
  const notice = { recorded: true, retentionDays: 365, reason: 'memberAudited', selfOptedOut: true };
  assert.deepEqual((await client.openDirect(PEER)).audit, notice);
  const preview = await client.previewInvite('ABCDEFGHJK');
  assert.deepEqual(preview.audit, notice);
  await assert.rejects(client.redeemInviteWith('ABCDEFGHJK', false), (error) => {
    code('audit_notice_changed')(error);
    assert.equal(error.retryable, false);
    assert.deepEqual(error.audit, notice);
    return true;
  });
  assert.deepEqual(await client.contacts(), []);
  assert.deepEqual(await client.redeemInviteWith('ABCDEFGHJK', true), preview);
  assert.deepEqual(await client.contacts(), [{ userId: preview.userId, state: 'accepted', audit: notice }]);
  await assert.rejects(client.previewInvite('NOSUCHCODE'), code('invite_not_found'));
  await client.close();
});

test('audit off: no status, no notices, and errors without an audit field', async (t) => {
  const { client } = await connected(t);
  assert.equal(await client.auditStatus(), null);
  assert.equal(await client.refreshAuditStatus(), null);
  await assert.rejects(client.setAuditOptOut(true), (error) => {
    code('not_available')(error);
    assert.equal(error.audit, null);
    return true;
  });
  assert.equal((await client.openDirect(PEER)).audit, null);
  assert.equal((await client.previewInvite('ABCDEFGHJK')).audit, null);
  assert.equal((await client.redeemInviteWith('ABCDEFGHJK', true)).audit, null);
  await client.close();
});

test('a message never sent can be taken back', async (t) => {
  const { client } = await connected(t);
  const conversation = await client.openDirect(PEER);
  client.disconnect();
  const queued = await client.send(conversation.id, 'never mind');
  assert.equal(await client.cancel(conversation.id, queued.clientMsgId), true);
  assert.deepEqual(await client.messages(conversation.id, null, 10), []);
  await client.close();
});

test('requests: invites and contacts, and their errors', async (t) => {
  const { client } = await connected(t);
  const invite = await client.createInvite(3600, 1);
  assert.equal(invite.code, 'ABCDEFGHJK');
  assert.equal(invite.maxUses, 1);
  assert.match(await client.redeemInvite('ABCDEFGHJK'), /^[0-9a-f-]{36}$/);
  await assert.rejects(client.redeemInvite('NOSUCHCODE'), (error) => code('invite_not_found')(error) && !error.retryable);
  await assert.rejects(client.revokeInvite('ABCDEFGHJK'), code('rejected'));
  assert.deepEqual(await client.listContacts(), []);
  assert.deepEqual(await client.listConversations(), []);
  await assert.rejects(client.send('0199e1c2-0000-7000-8000-0000000000ff', 'x'), code('invalid'));
  await assert.rejects(client.send('not an id', 'x'), code('invalid'));
  await assert.rejects(client.openDirect(42), code('invalid'));
  client.disconnect();
  await assert.rejects(client.listContacts(), (error) => code('offline')(error) && error.retryable);
  await client.close();
});

test('cards and answers: sendRich, the peer\'s card, sendAnswer, and invalid bodies', async (t) => {
  const { client, events } = await connected(t);
  const conversation = await client.openDirect(PEER);
  const body = JSON.stringify({ tpl: 'agent.approval@1', params: { title: 'Deploy?' }, fallback: 'Deploy?' });
  await assert.rejects(client.sendRich(conversation.id, 'Deploy?'), code('invalid'));
  await assert.rejects(client.sendRich(conversation.id, JSON.stringify({ tpl: 'agent.approval@1' })), code('invalid'));
  const card = await client.sendRich(conversation.id, body);
  assert.equal(card.kind, 'rich');
  assert.equal(card.answerSeq, null);
  assert.equal(card.status, 'pending');
  const own = await events.next((event) => event.type === 'messageSent' && event.message.clientMsgId === card.clientMsgId);
  // The fake gateway's peer sends the same card back: one to answer.
  const theirs = await events.next((event) => event.type === 'messageAdded' && event.message.senderId === PEER);
  assert.equal(theirs.message.kind, 'rich');
  const answer = (cardId) => JSON.stringify({ card: cardId, values: ['approve'], fallback: 'Approved' });
  await assert.rejects(client.sendAnswer(conversation.id, answer(own.message.messageId)), code('invalid'));
  await assert.rejects(client.sendAnswer(conversation.id, '{"values":["approve"]}'), code('invalid'));
  const sent = await client.sendAnswer(conversation.id, answer(theirs.message.messageId));
  assert.equal(sent.kind, 'answer');
  assert.equal(sent.cardSeq, theirs.message.seq);
  const closed = await events.next((event) => event.type === 'messageEdited' && event.message.clientMsgId === theirs.message.clientMsgId);
  assert.ok(closed.message.answerSeq > theirs.message.seq);
  await assert.rejects(client.sendAnswer(conversation.id, answer(theirs.message.messageId)), code('invalid'));
  await assert.rejects(client.edit(conversation.id, sent.clientMsgId, answer(theirs.message.messageId)), code('invalid'));
  await client.close();
});

test('activity and presence: sendActivity, getPresence, presence sharing', async (t) => {
  const { client } = await connected(t);
  const conversation = await client.openDirect(PEER);
  await client.sendActivity(conversation.id, 'working', 'Running tests');
  await client.sendActivity(conversation.id, 'typing');
  await client.sendActivity(conversation.id, 'idle', null);
  await assert.rejects(client.sendActivity(conversation.id, 'dancing'), code('invalid'));
  await assert.rejects(client.sendActivity(conversation.id, 'typing', 'a\nb'), code('invalid'));
  await assert.rejects(client.sendActivity('not an id', 'typing'), code('invalid'));
  const [offline] = await client.getPresence([PEER, PEER]);
  assert.equal(offline.userId, PEER);
  assert.equal(offline.state, 'offline');
  assert.equal(offline.lastSeenMs % 60000, 0);
  assert.ok(Math.abs(offline.lastSeenMs - Date.now()) < 120000);
  await assert.rejects(client.getPresence([]), code('invalid'));
  await assert.rejects(client.getPresence(['not an id']), code('invalid'));
  assert.equal(await client.presenceSharing(), true);
  assert.equal(await client.setPresenceSharing(false), false);
  assert.deepEqual(await client.getPresence([PEER]), [{ userId: PEER, state: 'unknown', lastSeenMs: null }]);
  assert.equal(await client.setPresenceSharing(true), true);
  client.disconnect();
  for (let i = 0; i < 250 && client.connectionState().state !== 'offline'; i++) {
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  await assert.rejects(client.sendActivity(conversation.id, 'typing'), code('offline'));
  await client.close();
});

test('images: sendImages, attachments with thumbnails as Buffers, a link and the download', async (t) => {
  const { client, events } = await connected(t, { attachments: true });
  const conversation = await client.openDirect(PEER);
  const png = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4, 5, 6, 7, 8]);
  const echo = await client.sendImages(conversation.id, [{ mediaType: 'image/png', data: png }], 'look');
  assert.equal(echo.body, 'look');
  assert.equal(echo.status, 'pending');
  assert.deepEqual(echo.attachments, []);
  const sent = await events.next((event) => event.type === 'messageSent' && event.message.clientMsgId === echo.clientMsgId);
  const theirs = await events.next(
    (event) => event.type === 'messageAdded' && event.message.senderId === PEER && event.message.attachments.length > 0,
  );
  const [shown] = theirs.message.attachments;
  assert.equal(shown.mediaType, 'image/png');
  assert.equal(shown.size, png.length);
  assert.ok(Buffer.isBuffer(shown.thumbnail));
  assert.deepEqual(shown.thumbnail, Buffer.from('RIFF\x0c\0\0\0WEBPfake', 'latin1'));
  assert.ok(Buffer.isBuffer(shown.sha256));
  assert.deepEqual(shown.sha256, crypto.createHash('sha256').update(png).digest());

  // The user's own message gets its attachments when the server delivers it back.
  let own = null;
  for (let i = 0; i < 250 && !own; i++) {
    own = (await client.messages(conversation.id, null, 10)).find(
      (message) => message.messageId === sent.message.messageId && message.attachments.length === 1,
    );
    if (!own) await new Promise((resolve) => setTimeout(resolve, 20));
  }
  assert.ok(own, 'the own message has its attachment');
  assert.ok(Buffer.isBuffer(own.attachments[0].thumbnail));
  const history = await client.fetchHistory(conversation.id, null, 10);
  assert.ok(history.every((message) => message.attachments.every((attachment) => Buffer.isBuffer(attachment.thumbnail))));

  const attachmentId = own.attachments[0].id;
  const link = await client.attachmentLink(own.messageId, attachmentId);
  assert.match(link.url, new RegExp(`^http://.+/v1/attachments/${attachmentId}\\?`));
  assert.equal(typeof link.expiresAt, 'number');
  const image = await client.downloadAttachment(own.messageId, attachmentId);
  assert.ok(Buffer.isBuffer(image));
  assert.deepEqual(image, png);

  const again = await client.sendImages(conversation.id, [{ mediaType: 'image/png', data: new Uint8Array(png) }]);
  assert.equal(again.body, '');
  await assert.rejects(client.sendImages(conversation.id, [], 'none'), code('invalid'));
  await assert.rejects(
    client.sendImages(conversation.id, [{ mediaType: 'image/svg+xml', data: Buffer.from('<svg/>') }]),
    code('invalid'),
  );
  await assert.rejects(client.sendImages(conversation.id, 'not images'), code('invalid'));
  await assert.rejects(client.sendImages(conversation.id, [{ mediaType: 'image/png', data: 'not bytes' }]), code('invalid'));
  await assert.rejects(client.attachmentLink(own.messageId, 'not an id'), code('invalid'));
  await assert.rejects(client.downloadAttachment('not an id', attachmentId), code('invalid'));
  await client.close();
});

test('images: without opting in to attachments, sendImages fails with not_available', async (t) => {
  const { client } = await connected(t);
  const conversation = await client.openDirect(PEER);
  const png = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4]);
  await assert.rejects(client.sendImages(conversation.id, [{ mediaType: 'image/png', data: png }]), code('not_available'));
  assert.deepEqual(await client.messages(conversation.id, null, 10), []);
  await client.close();
});

test('files: sendFiles with bytes and a path, file attachments, the limits and saveAttachment', async (t) => {
  const { client, events } = await connected(t, { attachments: true, files: true });
  const conversation = await client.openDirect(PEER);
  assert.equal(client.attachmentQuotaRemaining(), null, 'no quota is unlimited');
  assert.equal(client.attachmentMaxFileBytes(), 25 * 1024 * 1024);
  const folder = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'push-node-'));
  t.after(() => fs.rmSync(folder, { recursive: true, force: true }));
  const onDisk = path.join(folder, 'log.txt');
  fs.writeFileSync(onDisk, 'from disk');

  const echo = await client.sendFiles(
    conversation.id,
    [
      { name: '../report é.pdf', data: new Uint8Array(Buffer.from('%PDF-1.4 bytes')) },
      { name: 'log.txt', path: onDisk },
    ],
    'two files',
  );
  assert.equal(echo.body, 'two files');
  const sent = await events.next((event) => event.type === 'messageSent' && event.message.clientMsgId === echo.clientMsgId);
  let own = null;
  for (let i = 0; i < 250 && !own; i++) {
    own = (await client.messages(conversation.id, null, 10)).find(
      (message) => message.messageId === sent.message.messageId && message.attachments.length === 2,
    );
    if (!own) await new Promise((resolve) => setTimeout(resolve, 20));
  }
  assert.ok(own, 'the own message has its files');
  const [report, log] = own.attachments;
  assert.equal(report.kind, 'file');
  assert.equal(report.fileName, 'report é.pdf');
  assert.equal(report.scanState, 'none');
  assert.deepEqual(report.sha256, crypto.createHash('sha256').update('%PDF-1.4 bytes').digest());
  assert.equal(log.size, 'from disk'.length);

  const saved = await client.saveAttachment(own.messageId, report.id, folder);
  assert.equal(path.basename(saved), 'report é.pdf.bin');
  assert.equal(fs.readFileSync(saved, 'utf8'), '%PDF-1.4 bytes');
  const again = await client.saveAttachment(own.messageId, report.id, folder);
  assert.equal(path.basename(again), 'report é.pdf (1).bin');
  assert.deepEqual(await client.downloadAttachment(own.messageId, log.id), Buffer.from('from disk'));

  await assert.rejects(client.sendFiles(conversation.id, [], 'none'), code('invalid'));
  await assert.rejects(client.sendFiles(conversation.id, 'not files'), code('invalid'));
  await assert.rejects(client.sendFiles(conversation.id, [{ name: 'x' }]), code('invalid'));
  await assert.rejects(client.sendFiles(conversation.id, [{ name: 'x', path: onDisk, data: new Uint8Array(1) }]), code('invalid'));
  await assert.rejects(client.sendFiles(conversation.id, [{ name: 'x', path: path.join(folder, 'missing') }]), code('invalid'));
  await assert.rejects(client.saveAttachment(own.messageId, report.id, path.join(folder, 'missing')), code('storage'));
  await assert.rejects(client.saveAttachment('not an id', report.id, folder), code('invalid'));
  await client.close();
});

test('files: without opting in, sendFiles fails with not_available and no limit is known', async (t) => {
  const { client } = await connected(t, { attachments: true });
  const conversation = await client.openDirect(PEER);
  assert.equal(client.attachmentMaxFileBytes(), null);
  await assert.rejects(client.sendFiles(conversation.id, [{ name: 'a.txt', data: new Uint8Array([1]) }]), code('not_available'));
  assert.deepEqual(await client.messages(conversation.id, null, 10), []);
  await client.close();
});
test('the typings declare every call of the client, and only those', () => {
  const declared = fs.readFileSync(path.join(__dirname, '..', 'index.d.ts'), 'utf8');
  const body = declared.slice(declared.indexOf('export class Client {'));
  const typed = new Set([...body.slice(0, body.indexOf('\n}')).matchAll(/^ {2}(?:static )?(\w+)\(/gm)].map((match) => match[1]));
  typed.delete('constructor');
  const implemented = new Set(
    Object.getOwnPropertyNames(Client.prototype).filter((name) => name !== 'constructor').concat(['open']),
  );
  assert.deepEqual([...typed].sort(), [...implemented].sort());
});
