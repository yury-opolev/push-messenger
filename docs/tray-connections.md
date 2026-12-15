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

`redirect_port: 0` selects a free port; use a fixed port only when registration
requires it. Register `http://127.0.0.1:<port>/callback` according to the provider's
native/public-client loopback redirect policy. A loopback listener exists only during
explicit Sign in. It accepts a single callback, verifies Host, state and absence of
Origin, and closes on redirect, rejection, Cancel, Sign out or timeout (180 seconds).
Provider consent and tenant policies still apply.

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

The Connections tab shows host, verified account (when available), scopes, relative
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

## Security and encrypted persistence

- Only refresh credentials and their issuer/client/account metadata are persisted,
  keyed by connection name and account, and bound to the complete configuration.
  Configuration changes cannot reuse old credentials; Sign out can still delete them.
  Access and ID tokens are memory-only.
- Windows uses the current user's encrypted Credential Manager with
  `CRED_PERSIST_LOCAL_MACHINE` (local persistence across logons, **not** the unrelated
  DPAPI `CRYPTPROTECT_LOCAL_MACHINE` protection scope). No machine-scope DPAPI flag,
  enterprise roaming, plaintext fallback or embedded encryption key is used.
  macOS uses native Keychain; Linux uses native Secret Service. Secure-store access,
  write/size or deletion failures are reported; failed acquisition never enables access.
- Encryption algorithms and key management are OS/provider-controlled. No AES-bit
  strength or post-quantum guarantee is claimed. Native OS secure-store trust includes
  the user's configured Keychain/Secret Service protection policy.
- Local administrators and malware running as the same user remain outside this
  isolation boundary. OAuth access necessarily exists in tray memory and on the
  TLS-protected request to the configured provider.
- Windows pipe name is `\\.\pipe\push-agent-tray-connections-<SHA256(user SID)>`;
  every pipe instance has a protected current-user/SYSTEM DACL, rejects remote clients,
  and checks the impersonated client's token SID. Clients check the server's SID too.
  Unix uses a 0600 socket in a private runtime subdirectory and checks peer UID.
  Linux needs an absolute `XDG_RUNTIME_DIR`; macOS also supports its private
  `~/Library/Application Support/push-messenger/runtime` directory.
- IPC contains only JSON-RPC messages, session-specific MCP data and non-secret status.
  Provider credentials never enter adapter traffic, bridge/backend environment, generated
  configuration, or logs. Status/error paths do not echo provider response bodies.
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

Native OS encryption is the appropriate at-rest control here, rather than a custom
post-quantum envelope. NIST's PQC guidance allows continued AES use; ML-KEM establishes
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
real Windows named pipes, JSON/SSE, concurrent sessions and sign-out races.

Native synthetic-store and production-Coda tests are opt-in:

```powershell
cargo build -p push-bridge --bin push-agent-bridge --locked
$env:CODA_TEST_EXE = (Get-Command coda).Source
$env:BRIDGE_TEST_EXE = (Resolve-Path .\target\debug\push-agent-bridge.exe).Path
cargo test -p push-mcp-connections production_coda_bridge_launcher --lib -- --ignored
cargo test -p push-mcp-connections native_store_is_user_scoped --lib -- --ignored
```

The Coda test uses the real production bridge launcher command and production Coda,
two concurrent processes, isolated fixture homes, **explicit `CODA_USER_MCP_DIR`**,
only synthetic credentials, and project isolation on/off. `CODA_HOME` alone does not
isolate Coda's user MCP configuration. It fails if the tray endpoint is already occupied
rather than attaching to an actual tray. It never prompts a model or invokes real login.

Real-account consent/browser UX, reboot, a second OS account/remote Windows client,
and macOS/Linux desktop secure-store behavior require their respective native/manual
acceptance environments; controlled tests must not be presented as proof of those.
