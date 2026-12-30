// Types of push-sdk for Node.js (index.js). docs/sdk-bindings.md describes every call.
// Ids are UUID strings; times are microseconds since the Unix epoch, except fields ending in
// `Ms` (activity and presence), which are milliseconds. Bytes are Buffers (typed Uint8Array).

/** The servers and the database of one app profile. */
export interface Config {
  /** auth-svc's public URL: `https://push.example`. */
  authUrl: string;
  /** The gateway's WebSocket: `wss://push.example/v1/socket`. */
  socketUrl: string;
  /** The SQLite file of this profile; `:memory:` keeps nothing. */
  databasePath: string;
  /** The `Host` header, when the URLs name an address rather than the virtual host. */
  host?: string;
  /** How long a request waits for the connection, and then for its answer (15 000). */
  requestTimeoutMs?: number;
  /**
   * Allows `http://` and `ws://` URLs beyond this machine (loopback, `localhost`,
   * `*.localhost`, `*.local`, `*.test`), which send passwords, tokens and messages in
   * plaintext. Development clusters only (false).
   */
  allowInsecureTransport?: boolean;
  /**
   * Advertises that this app shows image attachments (`Message.attachments`): turn it on
   * once the UI renders them. Off (false), the server sends `[image]` text in place of
   * images and `sendImages` fails with `not_available`.
   */
  attachments?: boolean;
  /**
   * Advertise that this app shows file attachments and can send them. Off by default: the server
   * then sends `[file: name, size]` text in place of files and `sendFiles` fails with `not_available`.
   */
  files?: boolean;
  /**
   * Advertise that this app shows emoji reactions. Off by default: the server then sends none
   * and `setReaction` fails with `not_available`.
   */
  reactions?: boolean;
  /** 32 bytes that encrypt the whole database; never stored or logged by the SDK. */
  databaseKey?: Uint8Array;
}

/**
 * The app's secret store: a few small values under `SECRET_KEYS`. Methods may return
 * promises. Loaded once when the client opens, then written through. A `save` or `delete`
 * that has not answered within 30 s fails the call with `secrets`; if the store carries it
 * out after all, the SDK follows it (a newer write still wins), and a late failure changes
 * nothing.
 *
 * The methods must not call the client (`account()`, `signIn()`, anything): the SDK waits
 * for the store while the client's call waits for the JavaScript thread, so the two
 * deadlock until the 30 s end.
 */
export interface SecretStore {
  load(key: string): Uint8Array | null | undefined | Promise<Uint8Array | null | undefined>;
  save(key: string, value: Uint8Array): void | Promise<void>;
  delete(key: string): void | Promise<void>;
}

export type Platform = 'ios' | 'android' | 'web' | 'desktop' | 'other';

export interface Account {
  userId: string;
  deviceId: string;
}

export type ConnectionState =
  | { state: 'offline' | 'connecting' | 'connected' | 'signedOut' | 'deviceRemoved' | 'openedElsewhere' | 'sessionInUse' }
  | { state: 'reconnecting'; attempt: number; retryInMs: number };

export interface Message {
  conversationId: string;
  /** Chosen by the sending device; the handle for edit, delete and cancel. */
  clientMsgId: string;
  messageId: string | null;
  seq: number | null;
  senderId: string;
  /**
   * `rich`: a card from an approved template, its body JSON `{tpl, params, fallback}`;
   * `answer`: an answer to a card, its body JSON `{card, values, fallback}`.
   */
  kind: 'text' | 'system' | 'rich' | 'answer';
  /** null once deleted. */
  body: string | null;
  clientTs: number | null;
  serverTs: number | null;
  editedAt: number | null;
  deleted: boolean;
  status: 'pending' | 'sent' | 'delivered' | 'read' | 'received';
  /** Cards: the seq of the answer that closed the card, once answered. */
  answerSeq: number | null;
  /** Answers: the seq of the card they answer. */
  cardSeq: number | null;
  /** The images on the message; the user's own message gets them when the server delivers it back. */
  attachments: Attachment[];
}

/** An attachment on a message: an image, or a file. */
export interface Attachment {
  id: string;
  /** `image/png`, `image/jpeg`, `image/webp` or `image/gif`. */
  mediaType: string;
  /** Bytes of the full image. */
  size: number;
  /** Pixels of the upright image. */
  width: number;
  height: number;
  /** A WebP or JPEG image (its first bytes tell), at most 160 px a side, to show at once. */
  thumbnail: Uint8Array;
  /** The SHA-256 of the full image or file: 32 bytes. */
  sha256: Uint8Array;
  kind: 'image' | 'file';
  /** The cleaned name of a file; empty for an image. */
  fileName: string;
  /** A pending or quarantined file is not downloadable; the state changes live (`messageEdited`). */
  scanState: 'none' | 'pending' | 'clean' | 'quarantined';
}

/** A file to send: its name and exactly one of `path` (read when it is uploaded) and `data`. */
export type FileUpload = { name: string; path: string; data?: undefined } | { name: string; data: Uint8Array; path?: undefined };

/** An image to send: PNG, JPEG, WebP or GIF, within attachmentMaxBytes() (10 MiB if unknown). */
export interface ImageUpload {
  mediaType: string;
  data: Uint8Array;
}

/** A link to a full image that needs no token until it expires: never log or share it. */
export interface AttachmentLink {
  /** Absolute, on the gateway's origin. */
  url: string;
  /** Microseconds since the Unix epoch. */
  expiresAt: number;
}

export interface Conversation {
  id: string;
  kind: 'direct' | 'group' | 'unknown';
  peer: string | null;
  title: string | null;
  lastSeq: number;
  readSeq: number;
  unread: number;
  peerDeliveredSeq: number;
  peerReadSeq: number;
  updatedAt: number;
  /** The user hid it (listings include hidden conversations; the app filters). */
  hidden: boolean;
  /** Direct only: the peer's account was deleted. */
  peerDeleted: boolean;
  /** Set while audit is on: whether the conversation is recorded. */
  audit?: AuditDisclosure | null;
}

export interface Contact {
  userId: string;
  state: 'none' | 'requestedOut' | 'requestedIn' | 'accepted' | 'blocked';
  /** Set while audit is on, for a request the user may accept: show it before accepting. */
  audit?: AuditDisclosure | null;
}

/** Whether a conversation is recorded for the audit trail; show a banner while `recorded`. */
export interface AuditDisclosure {
  recorded: boolean;
  /** How long records are kept. */
  retentionDays: number;
  reason: 'unspecified' | 'memberAudited' | 'allOptedOut' | 'noAgent' | 'auditOff';
  /** The user opted out; while `recorded`, their opt-out does not apply here. */
  selfOptedOut: boolean;
}

/** The user's own audit status. Show no opt-out control without `optOutAvailable`. */
export interface AuditSelf {
  enabled: boolean;
  optOutAvailable: boolean;
  optedOut: boolean;
}

/** An invite's creator and the audit notice of the direct conversation with them. */
export interface InviteNotice {
  userId: string;
  audit: AuditDisclosure | null;
}

export interface Invite {
  code: string;
  expiresAt: number;
  maxUses: number;
  uses: number;
}

export interface Profile {
  kind: 'user' | 'agent';
  ownerUserId: string | null;
  /** An agent's owner, for the notice "Chats with <agent> are visible to its owner, <owner>". */
  ownerDisplayName: string | null;
  ownerHandle: string | null;
  userId: string;
  /** Empty for a deleted account. */
  handle: string;
  displayName: string;
  /** A deleted account's tombstone: displayName "Deleted agent" or "Deleted account". */
  deleted: boolean;
}

export interface Device {
  deviceId: string;
  name: string;
  platform: string;
  createdAt: string;
  lastSeenAt: string | null;
  current: boolean;
}

export interface OwnedAgent {
  userId: string;
  handle: string;
  displayName: string;
  kind: 'agent';
  ownerUserId: string;
  state: 'active' | 'pending';
  expiresAt: string | null;
  clientAppId: string | null;
  credential: string | null;
  keyThumbprint: string | null;
  devices: Omit<Device, 'current'>[];
}

export interface OwnedAgents {
  agents: OwnedAgent[];
  /** Effective allowance; lowering it does not disable existing agents. */
  limit: number;
}

export interface ErrorDetail {
  code: string;
  message: string;
  retryable: boolean;
  retryAfterS: number | null;
  /** `audit_notice_changed`: the current notice. */
  audit?: AuditDisclosure;
  /** `contact_requests_paused`: when the pause ends, in milliseconds since the Unix epoch. */
  pausedUntil?: number;
}

export type ActivityState = 'typing' | 'working' | 'waiting' | 'idle';

/** Another member's live activity in a conversation; a newer one from the same user and conversation replaces it. */
export interface Activity {
  conversationId: string;
  userId: string;
  state: ActivityState;
  /** Plain text to show inert (never as links or markup). */
  label: string | null;
  /** When to stop showing it: milliseconds since the Unix epoch on this device's clock (`idle`: at once). */
  expiresAtMs: number;
}

/** `unknown`: not visible (not an accepted contact, blocked, sharing off on either side, or no such user). */
export type PresenceState = 'unknown' | 'online' | 'offline';

export interface Presence {
  userId: string;
  state: PresenceState;
  /** Offline only: milliseconds since the Unix epoch, a whole minute. */
  lastSeenMs: number | null;
}

export type OutgoingPolicy = 'allowed' | 'ask' | 'off';

/** An agent's settings, set by its owner (proactive agents). */
export interface AgentSettings {
  inbound: 'ownerOnly' | 'ownerAgents' | 'contacts';
  /** Who reaches the backend with files. */
  files: 'ownerOnly' | 'ownerAgents' | 'contacts';
  requests: OutgoingPolicy;
  chats: OutgoingPolicy;
  groups: OutgoingPolicy;
  calls: OutgoingPolicy;
}

/** An action an agent started on its own. Times are milliseconds since the Unix epoch. */
export interface OutgoingAction {
  actionId: string;
  agentId: string;
  kind: 'request' | 'chat' | 'group' | 'invite' | 'call';
  targetId: string | null;
  conversationId: string | null;
  title: string | null;
  memberIds: string[];
  state: 'waiting' | 'approved' | 'ownerDeclined' | 'expired' | 'failed';
  /** `failed`: why, as an error code. */
  error: string | null;
  createdAtMs: number;
  resolvedAtMs: number | null;
}

/** One person's reaction to a message; `emoji` is null once removed. */
export interface Reaction {
  conversationId: string;
  messageId: string;
  userId: string;
  emoji: string | null;
}

export type PushEvent =
  | ({ type: 'connectionStateChanged' } & ConnectionState)
  | { type: 'messageAdded' | 'messageSent' | 'messageEdited' | 'messageDeleted'; message: Message }
  | {
      type: 'sendFailed';
      conversationId: string;
      clientMsgId: string;
      kind: 'send' | 'edit' | 'delete';
      error: ErrorDetail;
    }
  | { type: 'receiptChanged'; conversationId: string; peerDeliveredSeq: number; peerReadSeq: number }
  | { type: 'reactionChanged'; reaction: Reaction }
  | { type: 'conversationChanged'; conversation: Conversation }
  | { type: 'contactChanged'; contact: Contact }
  | { type: 'auditChanged'; conversationId: string; audit: AuditDisclosure }
  | { type: 'auditStatusChanged'; status: AuditSelf | null }
  | { type: 'activityChanged'; activity: Activity }
  | { type: 'presenceChanged'; presence: Presence }
  | { type: 'agentRequestWaiting'; agentId: string; requesterId: string }
  | { type: 'agentContactChanged'; agentId: string; userId: string; state: Contact['state'] }
  | { type: 'agentSettingsChanged'; settings: AgentSettings }
  | { type: 'outgoingActionChanged'; action: OutgoingAction }
  | { type: 'signedOut' | 'deviceRemoved' | 'openedElsewhere' | 'eventsLost' };

/** A failed call; `code` is the SDK's stable error code, as in Rust and C. */
export class PushError extends Error {
  constructor(detail: {
    code: string;
    message: string;
    retryable?: boolean;
    retryAfterS?: number | null;
    audit?: AuditDisclosure | null;
    pausedUntil?: number | null;
  });
  readonly name: 'PushError';
  readonly code: string;
  readonly retryable: boolean;
  readonly retryAfterS: number | null;
  /** `audit_notice_changed`: the current notice; null otherwise. */
  readonly audit?: AuditDisclosure | null;
  /** `contact_requests_paused`: when the pause ends, in milliseconds since the Unix epoch; null otherwise. */
  readonly pausedUntil?: number | null;
}

export class Client {
  private constructor();
  static open(config: Config, secretStore: SecretStore): Promise<Client>;
  /**
   * Delivers every event, in order, to `listener`; one listener per client. Throws `closed`
   * once the client is closed. A listener keeps
   * Node running until `close()`. The connection alone does not: without an event listener or
   * another pending call, Node may exit after `connect()`, so an app keeps a listener or a
   * pending call.
   */
  onEvent(listener: (event: PushEvent) => void): void;
  /**
   * Stops the connection and closes the database. Calls still pending reject with `closed`
   * and their work is aborted, so the database is closed when this resolves. Rejects with
   * `timeout` if that work does not end within 5 s (the database closes once it does).
   * The whole close takes at most about 15 s: 5 s for the calls, 5 s for other holders of the
   * client, 5 s for the runtime to end. Later
   * calls fail with `closed`; calling `close()` again returns the same promise.
   */
  close(): Promise<void>;

  signUp(email: string, password: string, handle: string, displayName: string): Promise<void>;
  resendVerification(email: string): Promise<void>;
  forgotPassword(email: string): Promise<void>;
  signIn(email: string, password: string, deviceName: string, platform: Platform): Promise<Account>;
  /**
   * Signs in with a Microsoft Entra ID access token for auth-svc's API, obtained by the app
   * with MSAL (scope `api://<api-client-id>/access_as_user`). `handle` names the account on
   * its first sign-in only. Rejects with `entra_token_invalid` or `entra_unavailable`.
   */
  signInWithEntra(accessToken: string, handle: string | null, deviceName: string, platform: Platform): Promise<Account>;
  account(): Account | null;
  signOut(): Promise<void>;

  connect(): void;
  /** Maximum bytes per image on the current connection; null offline or if unknown. */
  attachmentMaxBytes(): number | null;
  /** Maximum bytes per file on the current connection; null offline or if unknown. */
  attachmentMaxFileBytes(): number | null;
  /** Bytes of file storage the user has left; null when unknown or unlimited. */
  attachmentQuotaRemaining(): number | null;
  disconnect(): void;
  connectionState(): ConnectionState;
  waitConnected(timeoutMs: number): Promise<void>;
  changeDatabaseKey(databaseKey: Uint8Array | null): Promise<void>;

  conversations(): Promise<Conversation[]>;
  conversation(conversationId: string): Promise<Conversation | null>;
  messages(conversationId: string, beforeSeq: number | null, limit: number): Promise<Message[]>;
  contacts(): Promise<Contact[]>;

  send(conversationId: string, text: string): Promise<Message>;
  /**
   * Queues a card: `body` is a RICH body as a JSON string. Rejects with `invalid` unless the
   * envelope is valid; the server checks the template and may refuse it later (`sendFailed`).
   */
  sendRich(conversationId: string, body: string): Promise<Message>;
  /**
   * Queues an answer: `body` is an ANSWER body as a JSON string naming a card held in the
   * conversation, from someone else and not answered yet; `invalid` otherwise.
   */
  sendAnswer(conversationId: string, body: string): Promise<Message>;
  /**
   * Queues a text message with 1 to 4 images; the caption may be empty or absent. Rejects with
   * `invalid` for no image or more than four, another type, an empty image or one over
   * attachmentMaxBytes() (10 MiB if unknown).
   * The images are uploaded, then the message sent, once connected; an image the server refuses
   * (`too_large`, `unsupported_type`, `too_many_pixels`, …) or a server without attachments
   * (`not_available`) fails it with `sendFailed`.
   */
  sendImages(conversationId: string, images: ImageUpload[], caption?: string | null): Promise<Message>;
  /**
   * Queues a text message with files; the caption may be empty or absent. Rejects with `invalid` for no
   * file, a file without a name or bytes, or one over attachmentMaxFileBytes(). Files go up with their
   * SHA-256 (resumable above 8 MiB); a refused file (`quota_exceeded`, `type_not_allowed`,
   * `blocked_content`, …) or a server without files (`not_available`) fails it with `sendFailed`.
   */
  sendFiles(conversationId: string, files: FileUpload[], caption?: string | null): Promise<Message>;
  /**
   * Saves an attachment in an existing folder under its cleaned name; resolves to the path. Rejects with
   * `integrity_error` (nothing is left in the folder) when the bytes fail their SHA-256 or digest.
   */
  saveAttachment(messageId: string, attachmentId: string, directory: string): Promise<string>;
  /**
   * A short-lived link to the full image of an attachment (5 minutes by default); ask again once it
   * expired. Rejects with `not_available` when the server takes no signature in a URL.
   */
  attachmentLink(messageId: string, attachmentId: string): Promise<AttachmentLink>;
  /**
   * The full image (a Buffer), fetched with the access token, so no URL carries a credential, and
   * checked against its size and SHA-256. Rejects with `not_found` once its message was deleted.
   */
  downloadAttachment(messageId: string, attachmentId: string): Promise<Uint8Array>;
  /** Changes a text, or a card's whole RICH body (not an answer, nor an answered card). */
  edit(conversationId: string, clientMsgId: string, text: string): Promise<string>;
  delete(conversationId: string, clientMsgId: string): Promise<string>;
  cancel(conversationId: string, clientMsgId: string): Promise<boolean>;
  /** Sets the user's reaction to a message to exactly one emoji; null removes it. */
  setReaction(conversationId: string, messageId: string, emoji: string | null): Promise<Reaction>;
  /** The current reactions to a message, from the local data. */
  reactions(messageId: string): Promise<Reaction[]>;
  markRead(conversationId: string, seq: number): Promise<void>;

  listConversations(): Promise<Conversation[]>;
  fetchHistory(conversationId: string, beforeSeq: number | null, limit: number): Promise<Message[]>;
  openDirect(userId: string): Promise<Conversation>;
  /**
   * Hides a direct conversation on all of the user's devices (the peer's view is unchanged); a
   * new message shows it again. Rejects with `invalid` for a group.
   */
  hideConversation(conversationId: string): Promise<Conversation>;
  /** Shows a hidden direct conversation again on all of the user's devices. */
  unhideConversation(conversationId: string): Promise<Conversation>;
  listContacts(): Promise<Contact[]>;
  requestContact(userId: string): Promise<Contact>;
  acceptContact(userId: string): Promise<Contact>;
  declineContact(userId: string): Promise<Contact>;
  block(userId: string): Promise<Contact>;
  unblock(userId: string): Promise<Contact>;
  createInvite(expiresInS: number, maxUses: number): Promise<Invite>;
  redeemInvite(code: string): Promise<string>;
  revokeInvite(code: string): Promise<void>;
  profiles(userIds: string[]): Promise<Profile[]>;
  lookup(handle: string): Promise<Profile>;
  /**
   * Changes the user's display name, handle or both (null leaves one as it is; at least one).
   * Rejects with `handle_taken` when someone else holds the handle, `rate_limited` after 5
   * handle changes a day.
   */
  updateProfile(displayName: string | null, handle: string | null): Promise<Profile>;
  devices(): Promise<Device[]>;
  ownedAgents(): Promise<OwnedAgents>;
  revokeDevice(deviceId: string): Promise<void>;

  /**
   * Tells the other members what the user is doing in a conversation, with an optional short
   * label (empty means none; otherwise 1 to 60 characters, plain text, no line breaks; ignored
   * with `idle`; rules in docs/activity-presence.md). Fire and forget: resolves once queued;
   * rejects with `invalid` for a bad label, `offline` unless connected. Others show it for
   * 30 s: send it again every 10 to 20 s, and `idle` when done.
   */
  sendActivity(conversationId: string, state: ActivityState, label?: string | null): Promise<void>;
  /** The presence of 1 to 100 users, one per distinct user in the order asked. */
  getPresence(userIds: string[]): Promise<Presence[]>;
  /** Switches sharing the user's presence on or off (reciprocal); resolves to the setting now. */
  setPresenceSharing(share: boolean): Promise<boolean>;
  presenceSharing(): Promise<boolean>;

  /**
   * The user's own audit status from the local data; null while audit is off. Changes arrive
   * as `auditStatusChanged`. An account without conversations learns an opt-out made on
   * another device only from `refreshAuditStatus()` or the next connection.
   */
  auditStatus(): Promise<AuditSelf | null>;
  /** Asks the server for the user's own audit status and keeps it; null while audit is off. */
  refreshAuditStatus(): Promise<AuditSelf | null>;
  /**
   * Opts the user out of the audit trail, or back in; resolves to the status now. Rejects with
   * `not_allowed` when opting out is not available, `not_available` while audit is off.
   */
  setAuditOptOut(optedOut: boolean): Promise<AuditSelf>;
  /** Who an invite would make a contact, and the audit notice to show first. Changes nothing. */
  previewInvite(code: string): Promise<InviteNotice>;
  /**
   * Redeems an invite, confirming the `recorded` of the notice shown (null: none). Rejects with
   * `audit_notice_changed`, whose `audit` is the current notice, when it changed since.
   */
  redeemInviteWith(code: string, confirmedRecorded: boolean | null): Promise<InviteNotice>;
}

export function deriveDatabaseKey(secret: Uint8Array | string, salt: Uint8Array | string): Promise<Uint8Array>;
export function newSalt(): Uint8Array;
export const SECRET_KEYS: readonly string[];
