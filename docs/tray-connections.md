# Signed-in MCP connections

The Rust tray owns OAuth and tokens. Bridge-run Coda starts
`push-agent-bridge connect <name>`, a credential-free stdio MCP adapter. It communicates
with the tray over authenticated per-user IPC; the tray sends HTTPS requests upstream.
There is **no persistent TCP listener, HTTP proxy, external sign-in helper, broker,
Coda modification or SSRF exception**. Model-provider sign-in is unchanged.
Nothing changes when connections are not configured.

## Configuration

Add optional connections to `tray.json`:

```json
{
  "version": 1,
  "instances": [],
  "connections": [{
    "name": "notes",
    "url": "https://mcp.example.com/mcp/v1",
    "authority": "https://login.example.com/tenant/v2.0",
    "client_id": "registered-public-client-id",
    "scopes": ["api://resource/Read.Write", "offline_access"],
    "redirect_port": 0
  }]
}
```

Names match `[a-z][a-z0-9-]{1,30}` and are unique. A bridge selecting `push` must
set `tools:false` to avoid its built-in tools' name. At most 32 connections are accepted. `client_id` and `scopes` are
explicit; there is no dynamic registration. The public client must permit authorization
code + PKCE S256 and issue refresh tokens (request the provider's offline-access scope).
When present, the provider's PKCE metadata must include S256. Clients always use
S256 even when this optional metadata field is omitted; there is no plain/downgrade path.

Omit `authority` to follow the protected resource's `WWW-Authenticate` metadata
(RFC 9728), then RFC 8414 / OIDC discovery. Otherwise discovery uses the configured
authority. Connection, issuer and metadata URLs require HTTPS. HTTP loopback is
permitted only in this crate's unit-test build, not in shipping tray configuration.

### Resource indicators

The optional per-connection `resource` controls the RFC 8707 resource indicator on
**authorization, token and refresh** requests:

- Omitted: send the connection's `url` (the MCP-spec default).
- A string, for example `"resource": "api://application-id"`: send that exact
  absolute URI, at most 4096 bytes, without fragment, credentials or whitespace.
- `"resource": false` or `"resource": null`: omit the parameter entirely.

**Microsoft Entra ID v2 authorities require `"resource": false`**: the scope prefix
(for example `api://application-id/Scope.ReadWrite`) carries the audience. Entra v2
does not implement RFC 8707 resource indicators and can reject a transport URL with
AADSTS9010010 / `invalid_target`. No provider is detected or special-cased implicitly.
Changing this setting invalidates the stored credential binding; sign in again.

### Refresh scopes

Refresh requests use the granted scopes we saved. If none were saved, they use
the configured scopes. They keep `offline_access` when it was configured. The
resource choice stays the same.

This lets Entra choose the API audience when one app is both client and API.
It avoids a scope-less refresh that the provider can refuse with AADSTS90009.

### Redirects

Omit `redirect` to retain exactly the existing
`http://127.0.0.1:<port>/callback` behavior and `redirect_port` (`0` selects a free
port). Existing configurations and stored-credential bindings are unchanged.
Optionally choose **one** redirect per connection:

Use an application-specific private scheme of 2–128 characters; single-letter schemes
are reserved as Windows drive letters. URI percent escapes must be well formed.

```json
"redirect": { "scheme": "com.example.app://auth" }
```

Use the private-use URI **already registered** on the public client. Reverse-DNS
application schemes are recommended (RFC 8252 §7.1); provider-issued private schemes
also work. HTTP(S), unsafe/well-known OS schemes, credentials, ports, query and fragment
are refused. A scheme can belong to only one connection, even with different paths.
Private-use redirects create **no TCP listener**.
For private redirects with an authority, an empty callback path and exactly `/`
are equivalent (`com.example.app://auth` and `com.example.app://auth/`), accommodating
Chromium external-protocol delivery. Other paths, including `//` and dot segments,
remain exact. Authorization and token requests retain the **configured redirect URI**;
callback compatibility never rewrites the token request's `redirect_uri`.

Authorization responses ignore unrecognized parameters (for example Entra's
`session_state` and vendor extensions); their values are never forwarded, persisted,
logged or displayed. Callbacks remain limited to 16 KiB and 32 parameters, including
ignored parameters. Duplicate `state`, `code`, `error`, `error_description`,
`error_uri` or `iss`, and mixed code/error responses, are rejected. Optional RFC 9207
`iss` must exactly match the discovered issuer; absence is allowed. `error_uri` is
ignored and never opened. Provider errors still appear as bounded text in Last error.

```json
"redirect": { "loopback": { "host": "localhost", "path": "", "port": 0 } }
```

Loopback accepts only `localhost`, `127.0.0.1` or `::1`; the path is empty or absolute,
without query, fragment or URL normalization. `port` is an integer from 0 to 65535.
`redirect_port` is ignored when `redirect` is supplied. The authorization request and
code redemption use exactly the same redirect spelling, including **no trailing slash
for an empty path**. Thus clients registered for `http://localhost` can use their
provider's RFC 8252 §7.3 any-port matching without adding another registered URI.
Use a fixed port only if the provider requires it. `localhost` binds IPv4 loopback
without DNS resolution, but retains `localhost` in the redirect; use `::1` explicitly
for IPv6 (the URI brackets it). Other hosts are never resolved or bound.

The loopback listener exists only during explicit Sign in: one callback, exact
Host/path, state and absence-of-Origin checks. It closes on redirect, rejection,
Cancel, Sign out or timeout (180 seconds). Provider consent and tenant policies still
apply; the tray cannot bypass the client's redirect-registration policy.

### Per-user protocol handlers

The tray registers configured private schemes on demand, without admin rights:

- **Windows:** `HKCU\Software\Classes\<scheme>`, `URL Protocol`, and the quoted command
  `"<tray exe>" --oauth-callback "%1"`. No protocol registration is written to HKLM.
  Windows' protected Default Apps/UserChoice selection is **not bypassed**; if it
  overrides this registration, Connections explains that you must select the tray in
  Windows Default apps and retry.
- **Linux:** a per-user `.desktop` entry in `$XDG_DATA_HOME/applications` (default
  `~/.local/share/applications`) and `xdg-mime default`. `xdg-utils` is required.
  Only this scheme's user MIME associations are changed/restored; unrelated choices
  are preserved. The entry invokes the same executable with `--oauth-callback`
  (through `/usr/bin/env`, not a shell).
- **macOS:** a per-user, `CFBundleURLTypes`-declaring URL-handler bundle under
  `~/Library/Application Support/push-messenger/oauth-handlers`, registered with
  LaunchServices. Its executable is a link to the **same tray binary** running a
  callback-only AppleEvent receiver; no external OAuth helper is introduced and the
  original signed app bundle is never modified. macOS may require native approval of
  a default-app change. Keep the tray executable in its installed location.

Connections shows the effective redirect and any registration conflict. An existing
foreign handler is never silently overwritten: **Replace handler** names it and
requires explicit confirmation, bound to the exact observed registration. Changes
made after that prompt require another confirmation.

Non-secret restoration journals live in `oauth-redirects` next to `tray.json`.
**Remove connection** signs out, updates configuration and restores its previous
handler. Removing a connection manually from `tray.json` reconciles registrations on
the next tray start. If another application changed a handler since the tray installed
it, cleanup refuses to overwrite the newer choice and keeps the restoration journal,
with an actionable error. Moving/upgrading the executable updates owned registrations
without losing the original backup.

**Uninstall:** quit the tray first. The Windows MSI runs
`push-agent-tray.exe --unregister-oauth-handlers` before removing files, as the invoking
user, and stops on restoration failure. For portable/manual installs on any platform,
run `push-agent-tray --unregister-oauth-handlers` before deleting the executable or
application bundle. A machine-wide uninstall cannot clean another user's private
settings: each user must perform their own cleanup. No account tokens are read by
this cleanup-only command.

The OS launches a short-lived `--oauth-callback "<uri>"` instance, which sends a single
bounded callback message to the running tray over its normal same-user-authenticated
IPC, then exits. It never starts the supervisor, opens credentials or stores a code.
If the tray is absent, it shows a short error and exits; restart Sign in from the tray.
On macOS LaunchServices supplies an open-URL AppleEvent to the callback-only instance,
which reads the raw native URL and performs the same IPC relay without initializing
Tauri or normalizing the callback path before validation.

Select connections in each bridge's `config.json`:

```json
{ "connections": ["notes"] }
```

Omitted, `null` or `[]` selects none. Named connections are injected even when the tray
is absent, producing a clear initialize error instead of falling back to interactive
backend authentication. A bridge owner gets one chat notice per unready transition:
“notes is not signed in on this machine; sign in from the tray”.

Only a backend-specific user MCP configuration is generated. Existing user servers
are preserved; selected connection names replace user entries for bridge-run Coda
only (logged once per generated launch). The original file is never edited. UTF-8 BOM
is accepted. Project MCP files are **never imported** into that user layer. Coda retains
its own project precedence and `--no-project-mcp` / `CODA_DISABLE_PROJECT_MCP` policy;
enable project isolation if a project must not supply or override tools. Configuration
generation failure disables MCP for that launch rather than exposing a fallback.

## Using the tray

The Connections tab shows host, redirect/registration, verified account (when available), scopes, relative
expiry, last request/status, last error, and configured agents using each connection.
Sign in opens the system browser; the waiting state has Cancel. Sign out remains
available during other actions. Refresh is silent. Test performs an MCP initialize
round trip, including SSE responses. The menu puts connections needing attention
first; the badge reflects their state. Restart agents explicitly after a previously
failed MCP startup or sign-out; sign-in never silently restarts a running backend.

Startup and periodic renewal use refresh tokens silently, never opening a browser.
One upstream 401 triggers one silent refresh and retry; another refusal requires
sign-in. Each stdio adapter owns independent MCP session IDs and streaming state.
GET notification streams reconnect with their own Last-Event-ID after disconnect,
idle or lifetime limits. A truncated POST response returns an error, never a hung request.
Sign-out cancels old-generation work and access for all adapters; old adapter sessions
cannot cross into a newly signed-in account. Cancellation cannot undo an operation
the upstream service already performed.

### Sign-in diagnostics

A matching provider error appears as bounded provider text in **Connections > Last
error**. The callback relay says sign-in failed and points there rather than calling
it a rejected callback. Rejections distinguish no pending sign-in, expiry, state
mismatch, redirect mismatch and invalid parameters, without echoing callback values.
Invalid parameters or redirect/state mismatches do not consume a valid pending sign-in.

The running tray writes `tray.log`, including in Windows GUI-subsystem release builds:
`%LOCALAPPDATA%\push-messenger\tray.log` on Windows, or
`$XDG_STATE_HOME/push-messenger/tray.log` (default
`~/.local/state/push-messenger/tray.log`) on macOS/Linux.
It is a single **1 MiB maximum** file, reset when the next line would exceed the limit.
Initialization errors stop tray setup instead of silently disabling diagnostics.
Default records keep timestamps, levels, source locations and fixed event/outcome categories.
Connection records also keep the stage and checked OS, HTTP or OAuth error numbers.
Arbitrary messages, provider descriptions, query URLs, authorization codes, state values
and tokens are **discarded**, not regex-filtered.
Callback-only relay processes never open this file; the owning tray logs the reply
outcome, avoiding concurrent-process rollover and callback-URI persistence.

### Temporary verbose diagnostics

Check **Verbose diagnostics for 24 h** in the tray window.
The visible indicator shows its deadline.
Each connection has **Copy diagnostics**, which copies its last 100 safe records.
The tray never copies credential files.

You can also add this setting to `tray.json`, choosing a future RFC 3339 deadline:

```json
"diagnostics": {"level": "verbose", "until": "2026-12-21T08:00:00Z"}
```

The maximum duration is seven days.
Expired settings revert to default logging, including when the tray is idle.
Uncheck the toggle, remove the setting or use `"diagnostics": null` to disable it.
Disabling or expiry deletes both verbose files.
Owned temporary files from interrupted writes are removed too.
Unexpired diagnostic history survives a tray restart.
Deletion failures are visible and retried; verbose logging stays disabled.

Windows files live in `%LOCALAPPDATA%\push-messenger\diagnostics\connections.jsonl`.
macOS/Linux use `$XDG_STATE_HOME/push-messenger/diagnostics/connections.jsonl`,
defaulting to `~/.local/state/push-messenger/diagnostics/connections.jsonl`.
The private directory permits only the current user and SYSTEM on Windows.
Unix directory/file permissions are `0700`/`0600`.
Each file is capped at **5 MiB**, with one `connections.1.jsonl` rotation.

Each JSON line contains `timestamp`, `identity`, `stage`, `outcome` and `detail`.
`identity` contains `connection`, `epoch` and `attempt`.
The connection identity is a SHA-256 digest, not its potentially private name.
The attempt is a random UUID; the epoch is the connection generation.
Unmatched callbacks are global rather than assigned to a connection.
Outcomes are `started`, `ok`, `failed`, `cancelled` or `refused`.

| Stage | Meaning | Detail group |
|---|---|---|
| `discovery` | Authorization metadata request and validation | Network |
| `authorize_opened` | Browser dispatch | Local |
| `callback` | Accepted or refused callback | Callback |
| `token_exchange` | Authorization-code exchange | Network |
| `id_verify` | ID-token signature and claims | Network |
| `key_write` | New envelope key protection/write | Storage |
| `file_write` | Atomic encrypted record replacement | Storage |
| `retire` | Old key retirement | Storage |
| `cleanup` | Startup or sign-out cleanup | Storage |
| `index_read` | Saved-account index read | Storage |
| `record_read` | Saved credential read/parse | Storage |
| `decrypt` | Key recovery and authenticated decryption | Storage |
| `binding_check` | Stored configuration binding validation | Storage |
| `refresh` | Refresh request and response validation | Network |
| `re_save` | Ordered credential persistence completion | Storage |
| `adapter_connect` | Backend connection resolution | Local |
| `upstream_request` | MCP HTTP requests, retries and response streams | Network |

Fields outside a stage's detail group are discarded:

| Group | Optional fields |
|---|---|
| Network | `http_status`, `os_error`, `oauth_error`, `oauth_code`, `error_codes`, `trace_id`, `correlation_id`, `request_id`, `elapsed_ms`, `timed_out`, `rejected_field`, `error`, `description` |
| Storage | `os_error`, `elapsed_ms`, `rejected_field`, `error` |
| Callback | `callback_outcome`, `oauth_error`, `oauth_code`, `error_codes`, `trace_id`, `correlation_id`, `request_id`, `elapsed_ms`, `timed_out`, `rejected_field`, `error`, `description` |
| Local | `os_error`, `elapsed_ms`, `timed_out`, `rejected_field`, `error` |

HTTP status is a valid status number.
OS/OAuth codes are checked unsigned numbers; `error_codes` keeps at most eight.
Timeouts record their elapsed milliseconds and `timed_out` flag.
Trace, correlation and request IDs must be UUIDs.
Provider JSON uses `trace_id` and `correlation_id`.
Request headers are `request-id`, `x-ms-request-id` and `x-request-id`.
Trace headers are `x-ms-correlation-request-id` and `trace-id`.

Allowed OAuth errors are `invalid_request`, `invalid_client`, `invalid_grant`,
`unauthorized_client`, `unsupported_grant_type`, `invalid_scope`, `invalid_target`, `access_denied`,
`server_error`, `temporarily_unavailable`, `interaction_required`, `login_required`
and `consent_required`.
Unknown provider strings are discarded.

Rejected field names are `state`, `code`, `issuer`, `redirect`, `error`,
`error_description`, `error_uri`, `parameters`, `resource`, `binding`,
`token_type` and `expires_in`; their values are never retained.
Error categories are `storage`, `secure_store_unavailable`, `secure_store_write`,
`secure_store_delete`, `invalid_credential`, `binding_mismatch`, `http`,
`transport`, `identity` and `invalid_response`.
Callback outcomes are `accepted`, `provider_error`, `no_pending`, `expired`,
`state_mismatch`, `redirect_mismatch` and `invalid_parameters`.

Raw provider descriptions can contain secrets, even in their first sentence.
Instead, descriptions are fixed text derived from these known codes:

| OAuth code | Canonical description |
|---|---|
| 90009 | The application cannot request a token for itself. |
| 7000218 | The request requires a client secret or client assertion. |
| 50076 | The request requires user interaction. |
| 65001 | The user or administrator has not consented to the application. |

Other codes retain their number without a description.
This deliberately replaces the requested raw first-sentence logging with safe canonical text.
Tokens, authorization codes, state, nonce and PKCE values are never logged.
Neither are cookies, passwords, key material, credential contents, bodies or full query URLs.
The copy action validates the same typed schema before returning records.
These guarantees use allowlists, not regex redaction.

## Security and encrypted persistence

- Only refresh credentials and their issuer/client/account metadata are persisted,
  keyed by connection name and account, and bound to the complete configuration.
  Configuration changes cannot reuse old credentials; Sign out can still delete them.
  Access and ID tokens are memory-only.
- Each encryption generates a fresh, single-use random 256-bit data key and a random
  128-bit key id using the OS CSPRNG. Its name is
  `v2.<first 128 bits of SHA256(connection key), hex>.<hex key id>`.
  Only **32 bytes** of key material are stored, never the serialized refresh credential.
  Windows keeps `key-<versioned id>.dpapi` beside the encrypted credential.
  DPAPI protects it with the current user's logon credentials and entropy bound to
  its key id. `CRYPTPROTECT_UI_FORBIDDEN` prevents prompts.
  `CRYPTPROTECT_LOCAL_MACHINE` is never used. These keys stay on this computer and
  do not roam. Credential Manager has a shared size limit, so it is not used for
  new envelope keys. Native plaintext is cleared before `LocalFree`.
  Numeric Win32 read and write errors do not include native names or key material.
  macOS keeps native Keychain and Linux keeps native Secret Service.
  Their key storage remains unchanged, in service `push-agent-tray.mcp.keys`.
- Refresh credentials and the account index use **AES-256-GCM**. Each key encrypts exactly
  once, with a fixed all-zero 96-bit nonce; keys are never loaded for encryption or reused
  by another record/write. This follows the
  [Microsoft SDL AES-GCM recommendation for data at rest](https://learn.microsoft.com/security/engineering/cryptographic-recommendations#aes-gcm-and-aes-ccm-recommendations),
  avoiding persistent nonce counters and invocation tracking. The v2 header contains
  `PUSHCR`, version byte `02`, algorithm byte `01` (AES-256-GCM, 256-bit single-use key,
  zero nonce), and the 16-byte key id. AAD binds that complete header and the logical
  connection/account key. Files contain ciphertext, not plaintext tokens.
  Working secret buffers are zeroized; this does not promise that every OS or cipher
  implementation's internal allocation is zeroized.
- Files live in `%LOCALAPPDATA%\push-messenger\credentials` on Windows,
  `~/Library/Application Support/push-messenger/credentials` on macOS, and
  `$XDG_DATA_HOME/push-messenger/credentials` (default
  `~/.local/share/push-messenger/credentials`) on Linux. Data directories must be
  inside the user profile. Filenames contain only hashes of connection/account keys.
  Windows directories have protected, inheritable full-access DACLs for the current
  user SID and SYSTEM only; Unix directories/files require owner-only 0700/0600 and
  the current effective UID. Symlinks and Windows reparse points are rejected.
- Each encrypted file is limited to **64 KiB** including its 40-byte header/key-id/tag
  overhead: at most **65,496 bytes** of serialized plaintext. Oversize writes are
  rejected before replacing the previous record. Writes use private create-new
  temporary files, flush, and atomic replacement. Every save first persists the new
  protected data key, atomically replaces the file naming that key id, and only then
  deletes unreferenced previous keys. An interruption before replacement leaves the
  old file/key valid; afterwards the new file/key are valid. No encryption retries
  reuse a key. Deletion or persistence failures remain explicit.
  A small non-secret `.state` marker prevents fallback to a legacy entry after an
  interrupted first save, even after startup removes orphaned keys/ciphertext.
- Legacy single-entry native credentials are read without changing them, migrated
  on the next successful refresh, then deleted. V1 files remain readable (including
  their former 65,500-byte plaintext limit) and migrate to v2 on their next write;
  their shared native key is retained until no sibling v1 record references it.
  Existing v2 entries with full 256-bit group hashes remain readable;
  subsequent writes use short groups and fresh key ids. On Windows a successful
  re-save removes the old Credential Manager keys named by the prior record.
  Private atomic `key-<id>.retiring` files save those IDs before record replacement.
  Startup retries targeted deletion after a failure or restart. The IDs stay until
  native deletion succeeds and no sibling record references them.
  It never lists unrelated native entries or writes new native keys. File hashes,
  authenticated headers and the encryption algorithm are unchanged.
  Refresh-token growth uses the same envelope path. Startup checks owned records
  and lists DPAPI key files on Windows. macOS and Linux list this service's native keys.
  It removes unreferenced keys, recognized temporary files
  and keyless ciphertext files. Sign out/Remove connection revoke every versioned key
  for that connection and remove all account/index files and the marker, even if the
  index cannot be decrypted. Other connections and unrelated native entries are untouched.
- Missing, unreadable, malformed or unauthenticated records mean **needs sign in**.
  Persistence failures show a fixed, specific **Last error**; no session-only fallback
  enables access after a failed save. Sign in can replace damaged storage, while
  permission or OS-store failures remain explicit.
- Local administrators and malware running as the same user remain outside this
  isolation boundary. OAuth access necessarily exists in tray memory and on the
  TLS-protected request to the configured provider.
- Windows pipe name is `\\.\pipe\push-agent-tray-connections-<SHA256(user SID)>`;
  every pipe instance has a protected current-user/SYSTEM DACL, rejects remote clients,
  and checks the impersonated client's token SID. Clients check the server's SID too.
  Unix uses a 0600 socket in a private runtime subdirectory and checks peer UID.
  Linux needs an absolute `XDG_RUNTIME_DIR`; macOS also supports its private
  `~/Library/Application Support/push-messenger/ipc/c.sock` endpoint. Its short
  private path fits the native Unix-socket pathname limit for normal user homes.
- Adapter IPC contains only JSON-RPC messages, session-specific MCP data and non-secret
  status. The sole exception on the tray control endpoint is the **single inbound OS
  OAuth callback URI**, containing its one-time authorization code and state; the
  acknowledgement contains neither. Codes, PKCE verifiers and tokens never appear in
  status, adapter traffic, bridge/backend environment, generated configuration or logs.
  Authorization error/error_description are bounded, control-stripped and displayed as
  text in Connections; token-response bodies are never echoed.
- Private callbacks require exact scheme/host/path (except the authority empty/root-path
  equivalence above) and matching state (constant-time),
  current generation and a still-pending, unexpired sign-in. Duplicate, unknown-state,
  wrong-URI, malformed/duplicate/unexpected parameters and mixed code/error responses
  are rejected without logging the URI or code. State, PKCE verifier and OIDC nonce
  remain only in memory. Cancel/Sign out invalidates them; timeout is 180 seconds.
- Another program running as the same user could take over a private scheme and receive
  a one-time code, but cannot redeem it without the tray's PKCE verifier. Protocol
  registration is not a defense against same-user malware, which can also inspect
  process memory. Prefer loopback when a deployment's scheme policy requires it.
- Per-message limit 4 MiB; upstream response lifetime 600 seconds, idle 60 seconds,
  headers 30 seconds; total upstream response 64 MiB. Requests and clients have explicit
  concurrency limits; queues and IPC writes are bounded.
- A generation-fenced state machine and ordered secure-store writer ensure sign-out
  wins over startup reads, sign-in, refresh, tests and already-started native writes.
  Access is revoked immediately; successful sign-out also confirms durable deletion.

OAuth uses maintained Rust `oauth2` PKCE/CSRF mechanisms and `openidconnect` ID-token
signature, issuer, audience, expiry and nonce verification; HTTPS transport is reqwest.
Account display uses a verified ID token or authenticated issuer userinfo. There is
no official Microsoft MSAL Rust SDK in Microsoft's supported-language list; these
community Rust libraries are not represented as MSAL.

AES-256 authenticated encryption with an OS-protected key is used rather than a custom
post-quantum cipher. This is not a post-quantum guarantee for the native key store.
NIST's PQC guidance allows continued AES use; ML-KEM establishes
shared secrets, not a standalone at-rest cipher. See
[Microsoft DPAPI](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata),
[credential persistence](https://learn.microsoft.com/en-us/windows/win32/api/wincred/ns-wincred-credentialw),
[encrypted Windows Vault storage](https://learn.microsoft.com/en-us/windows-server/security/windows-authentication/credentials-processes-in-windows-authentication#windows-vault-and-credential-manager),
[NIST PQC FAQ](https://csrc.nist.gov/projects/post-quantum-cryptography/faqs),
[FIPS 203](https://csrc.nist.gov/pubs/fips/203/final), and
[MSAL supported platforms](https://learn.microsoft.com/en-us/entra/identity-platform/msal-overview).

## Verification

Run the connection, bridge, tray-core and control transport Rust suites and tray browser
tests. They use synthetic accounts and controlled authorization/MCP servers, including
real Windows named pipes, exact private/localhost/IPv4/IPv6 redirect and PKCE redemption,
callback generation/expiry/cancellation/duplicate/error validation, JSON/SSE, concurrent
sessions and sign-out races. Native registration tests use only unique synthetic schemes;
Linux XDG tests run in an isolated child-process home. They never authenticate real accounts
or replace a user's actual registered schemes.

The optional configurable timeouts, system proxy and authorization hints are deferred.

Native synthetic-store and production-Coda tests are opt-in:

```powershell
cargo build -p push-bridge --bin push-agent-bridge --locked
$env:CODA_TEST_EXE = (Get-Command coda).Source
$env:BRIDGE_TEST_EXE = (Resolve-Path .\target\debug\push-agent-bridge.exe).Path
$env:TRAY_TEST_EXE = (Resolve-Path .\apps\push-agent-tray\target\release\push-agent-tray.exe).Path
cargo test -p push-mcp-connections production_coda_bridge_launcher --lib -- --ignored
cargo test -p push-mcp-connections native_store_is_user_scoped --lib -- --ignored
cargo test -p push-mcp-connections native_store_corrupt_synthetic --lib -- --ignored
cargo test -p push-mcp-connections native_os_protocol_launch --lib -- --ignored
```

Build the tray release executable first. The Coda test uses the actual tray
`--oauth-callback` process over the real per-user pipe for a synthetic private URI,
the real production bridge launcher command and production Coda,
two concurrent processes, isolated fixture homes, **explicit `CODA_USER_MCP_DIR`**,
only synthetic credentials, and project isolation on/off. `CODA_HOME` alone does not
isolate Coda's user MCP configuration. It fails if the tray endpoint is already occupied
rather than attaching to an actual tray. It never prompts a model or invokes real login.
The native OS launch test uses only a unique synthetic scheme and the actual callback-only
tray executable; Windows ShellExecute and macOS LaunchServices must deliver its callback
through the authenticated per-user tray endpoint.

Real-account consent/browser UX, reboot, a second OS account/remote Windows client,
and macOS/Linux desktop secure-store behavior require their respective native/manual
acceptance environments; controlled tests must not be presented as proof of those.
