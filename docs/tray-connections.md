# Signed-in MCP connections

> **Draft — not accepted for release.** End-to-end Coda integration is blocked:
> the reviewed Coda production HTTP transport unconditionally rejects loopback
> addresses in its SSRF check (`coda-cli` source `e353582`,
> `rust\crates\coda-mcp\src\http_client.rs:85`,
> `ssrf.rs:59–64,104`). Its loopback exception is test-only. Fake-server and
> FakeLauncher tests do not establish Coda compatibility. A separately approved,
> supported Coda local-transport contract is needed; do not bypass its policy.
>
> Review also found unresolved helper-port cross-user isolation, sign-out/action
> concurrency, delayed startup credential-load/sign-out races, and honoring an
> already-disabled project MCP layer. Do not enable this draft for real accounts.

The desktop tray can own authenticated MCP connections for every Coda agent it
supervises. Sign-in happens in the user's desktop session, not in hidden `coda
serve` processes. This does **not** change Coda's model-provider sign-in.
No configured connections means no change to existing behavior.

## Configuration

Add a `connections` list to `tray.json` (version remains 1), then restart the tray:

```json
{
  "version": 1,
  "instances": [],
  "connections": [
    {
      "name": "notes",
      "mode": "oauth",
      "url": "https://mcp.example.com/mcp/v1",
      "client_id": "registered-public-client",
      "scopes": ["read", "offline_access"],
      "authority": null,
      "broker": "auto"
    },
    {
      "name": "docs",
      "mode": "helper",
      "command": "C:\\Tools\\mcp-signin-helper.exe",
      "args": ["proxy", "--transport", "http", "--port", "{port}"],
      "ready": { "http_path": "/", "timeout_s": 120 }
    }
  ]
}
```

Names are stable, unique, case-sensitive ASCII letters/digits/`-`/`_`, at most
64 characters; `push` is reserved for the bridge's own tools. At most 32
connections may be configured.

Opt an agent into specific connections in its bridge `config.json`:

```json
{ "connections": ["notes", "docs"] }
```

This is a fragment, added alongside the existing fields. `"connections": "all"`
selects all tray connections; omitted, `null`, or `[]` selects none.
**Every agent listing a connection gets your access to that server.**
Grant only the needed scopes and connections.

The bridge writes its own `coda-mcp\.mcp.json`, never the user's original
`.mcp.json`. Selected entries replace user entries of the same name for that
backend only; replacement is logged on generation. With connections configured,
the bridge merges the project's `.mcp.json` into that generated layer (normal
project-over-user precedence), then applies its connection overrides and sets
`CODA_DISABLE_PROJECT_MCP=1`. This requires a Coda build supporting that documented
isolation flag; project files are never modified. If generation fails, MCP is
disabled for that launch with an owner notice rather than starting interactive
entries invisibly. Unselected entries, other
configuration fields and UTF-8 BOM input are preserved. Connections work even
when the bridge's own `tools` are off. Interactive Coda is unaffected.

## OAuth and OpenID Connect discovery

The tray uses RFC 9728 protected-resource metadata advertised by
`WWW-Authenticate: Bearer resource_metadata="…"`, with the well-known
protected-resource URL as fallback. It then uses RFC 8414 authorization-server
metadata, falling back to OIDC discovery. Issuer and resource identifiers are
checked; redirects on discovery, token exchange and proxy requests are refused.
All remote URLs require HTTPS; HTTP is allowed only for literal loopback or
`localhost` development servers.

`authority` can explicitly name the issuer when resource discovery is not
available. Explicit `scopes` take precedence over advertised scopes.
Register a **public** authorization-code client with PKCE S256 and a desktop
loopback redirect `http://127.0.0.1:<ephemeral-port>/callback` (RFC 8252);
providers must permit variable loopback ports. Do not configure a client secret.
When `client_id` is omitted, the tray uses public dynamic client registration
if the issuer advertises `registration_endpoint`; otherwise configure a public
client ID. Some providers require explicit resource scopes and `offline_access`
to issue refresh tokens.

Sign in opens the system browser **only on an explicit Connections action**.
The callback checks state and Host and refuses Origin. A cached valid account
is used silently first. Identity is read from the issuer's authenticated
userinfo endpoint when available, never from unverified ID-token claims.
An OAuth provider without userinfo can work but shows no account label.
Browser sign-in has a three-minute deadline.

`broker: "auto"` (default) and `"off"` use the browser in this build.
There is **no native WAM/broker adapter in this build**; `"on"` reports that
explicitly rather than silently pretending to use one. Use helper mode for an
existing tool whose broker-specific sign-in is required. No hidden backend
initiates built-in interactive authentication.

## Persistence, refresh and access

Upstream tokens are stored only in the OS user's native secure store and tray
memory: Windows Credential Manager, macOS Keychain, Linux Secret Service
(requires an unlocked service on the desktop D-Bus session). There is no
plaintext fallback. Credential keys bind the complete connection configuration;
changing URL/client/scopes/authority requires signing in to that new
configuration. Before changing or removing a configuration, sign out to delete
its old secure-store entry.

On startup, cached tokens are loaded silently. Refresh is serialized per
connection, checked every 30 seconds and before requests, with a 60-second
expiry margin. A server 401 gets exactly one silent refresh and retry. A second
401 or failed refresh blocks the connection as **needs sign-in**, without a
browser prompt loop. Restarting the tray after reboot reuses its native cache.
Providers must support refresh tokens for unattended access beyond expiry.

Sign out cancels active streams, immediately blocks new requests and clears
the stored OAuth credential. A secure-store deletion failure is reported;
resolve it before assuming the credential was removed from disk.

## Helpers

The command is executed directly (no shell), in the tray user's desktop,
without `CREATE_NO_WINDOW`. It must serve HTTP on **127.0.0.1** at the allocated
`{port}` and handle MCP at `/`. The readiness path may be a separate health
endpoint; success is HTTP 2xx. Configure its own arguments to enable its browser
or account-broker UI. Only run helpers you trust.

Readiness is bounded by `timeout_s` (1–300 seconds). Exits and readiness failures
restart with 1, 2, 4, …, 64-second backoff; a minute of healthy uptime resets it.
Refresh restarts the helper. Sign out stops the supervised child and blocks the
front door; it does not delete a third-party tool's independent token cache.
Use that tool's own sign-out command if necessary.

The last 50 output fragments (512 characters each) are retained **in memory**
and shown by **Open log**. Credential-looking lines are redacted; helpers must
not print credentials or personal data in arbitrary unlabelled text.
No raw helper output is written to a log file.

## Visibility and restarts

The **Connections** tab works even with no agents. It shows mode, resource host,
account, scopes, relative expiry, last request/status, error, and agents using
each connection. Actions: **Sign in**, **Sign out**, **Refresh**, **Test**
(MCP `initialize`, JSON or SSE), **Open log** (helper), and **Restart agents using
…**. Failed connectivity tests report an error without throwing away a good
account. The native menu puts connections needing attention first; its badge
and tooltip reflect them.

The tray initializes connections before autostarting agents, waiting at most
30 seconds in total; helper initialization continues in the background.
An unready connection does not prevent backend startup. Each affected bridge
posts one owner-chat note per unready transition, checking tray status every
five seconds. No automatic backend restart occurs when it becomes ready.
Use the restart action after signing in if Coda's initial MCP handshake failed.
Selected names missing from the tray still override an interactive entry; if
the tray is unavailable, named selections are disabled rather than launching
the user's interactive helper invisibly.

Console/Scheduled Task bridges can opt in with `connections` too. They discover
the running tray through its same-user control transport (SID-scoped named pipe
on Windows; the existing private runtime socket on Unix). Without the tray
they start normally with an owner notice; no credentials are read from files.
The tray must remain running. Quitting it closes the local proxy immediately,
so existing backends fail fast instead of waiting for hidden sign-in.
After a tray restart, restart affected backends to use the new endpoints and
per-launch capability (the bridge refreshes its link without restarting Coda).

## Local boundary and bounds

The proxy binds **127.0.0.1 only**, at `/mcp/<name>`. Every request requires the
tray's 256-bit per-launch bearer capability. Only `127.0.0.1:<port>` and
`localhost:<port>` Host values are accepted; every Origin is refused, and no
CORS response headers are sent. Upstream cookies, authentication challenges
and redirect locations are not forwarded. MCP session/protocol headers and SSE
are forwarded without buffering a complete streaming response.

Only the local capability reaches supervised bridges, in their child
environment or the existing same-user checked control transport; Coda receives
local headers in a private backend-only MCP file, not upstream OAuth tokens.
The tray's discovery environment is removed before Coda or helpers start.
Logs contain connection name, status and time-to-response-headers, never request
payloads, token responses or upstream error bodies.

Limits: 120 authenticated requests/second per tray, 32 concurrent requests
(including streams), 4 MiB request bodies, 10 seconds to receive a body,
5-second connection establishment, 30 seconds for response headers, 60-second
stream idle timeout, 10-minute maximum stream lifetime and 64 MiB streamed
responses. SSE clients must reconnect after these bounds. Metadata,
initialization-test responses and capability exchange are limited to 64 KiB.
This capability boundary is not a sandbox against malicious code already
running with the same OS user's ability to inspect process memory.

## Verification

```powershell
cargo test -p push-mcp-connections -p push-tray-core -p push-bridge
node --test apps\push-agent-tray\tests\connections.test.js
cargo clippy -p push-mcp-connections -p push-tray-core -p push-bridge --all-targets -- -D warnings
cargo build --manifest-path apps\push-agent-tray\Cargo.toml
```

Tests use fake OAuth/resource servers, injected browser handling, synthetic
credential storage and a disposable Python HTTP helper (`python` on Windows,
`python3` on Unix). Browser tests reuse the repository's existing Playwright
tooling under `docs\examples\calls\tests`.
These are not a claim of real-provider authentication or reboot acceptance.
Native account-broker UI and macOS/Linux desktop secure-store operation require
separate platform checks; no test signs in to a real account.
