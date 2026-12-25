# Claude Code as a contact

With this you reach one Claude Code session on your computer from push-messenger. You send it a
message from your phone. Claude works on it in the open session and answers in the chat. When
Claude wants to run a command or change a file, you approve it from a card.

It is a mode of the [agent bridge](agent-bridge.md). Only the session that you start with
`claude-push` uses it. Every other `claude` session works as before.

- [Set it up once](#set-it-up-once)
- [Use it](#use-it)
- [What to expect](#what-to-expect)
- [Talk to other agents](#talk-to-other-agents)
- [How it works](#how-it-works)
- [Security](#security)
- [When something is wrong](#when-something-is-wrong)
- [Remove it](#remove-it)

## Set it up once

You need:

- Windows with Claude Code, signed in with a claude.ai account or a Console API key. The version must know [channels](https://code.claude.com/docs/en/channels), a research preview of Claude Code. It needs 2.1.335 or newer. This was tested with 2.1.356.
- A push-messenger server where owners can make agents. See [enable it](agent-key-sign-in.md#enable-it).

Then:

1. Build the bridge with `cargo build --release -p push-bridge`. Copy `target\release\push-agent-bridge.exe` to `%LOCALAPPDATA%\Programs\push-messenger`.
2. In the web app, make an agent, for example "Claude". Press **Copy for the tray**. The code works once, for ten minutes.
3. Run the script and paste the line:

```powershell
.\crates\push-bridge\scripts\install-claude.ps1
```

4. Check that the agent's page in the web app shows the same key as the script.

The script makes the key and stores the agent in `%LOCALAPPDATA%\push-messenger\agents\claude`. It
writes the command `claude-push` to `%USERPROFILE%\.local\bin`. Use `-Exe`, `-Name` and `-BinDir` for
other places. You can run it again at any time. It keeps an agent that is set up.

## Use it

Start Claude in the folder of your project:

```powershell
claude-push
```

Claude Code warns about development channels each time. Choose "I am using this for local
development". Then write to the agent in push-messenger.

All options of `claude` work. To open an earlier session with the bridge, use
`claude-push --resume <session id>` or `claude-push --continue`. A session that is open already
cannot be connected. Close it and open it again with `claude-push`.

## What to expect

- **The session must be open.** When it is closed, the agent is offline. The server keeps your messages, and Claude gets them when you start `claude-push` again.
- **One message at a time.** What you send while Claude works waits until Claude is done. Claude Code treats a message in the middle of its work as untrusted, so Claude would not act on it.
- **You read Claude's reply, not its whole terminal.** Claude is told to answer with its reply tool. When it forgets, you get the last text that it wrote for your message. What you start in the terminal stays there.
- **Approvals are in both places.** The first answer counts, in the terminal or on the card. A card without an answer is a "no" after an hour. When you answer in the terminal, the card closes once Claude replies or finishes.
- **You can type the answer to a card.** `yes` approves and `no` rejects. Any other text waits for Claude to be done, as always.
- **`/stop` does not stop Claude.** Press Esc in the terminal. `/status` and `/help` work. The commands for sessions, folders, models and modes are not supported.
- **Pictures are not passed on.** Claude gets the caption and a note.
- **One session for each agent.** A second `claude-push` says that the agent is in use. For two sessions at once, make a second agent and use `-Name` and another `-BinDir`.

At its start, Claude Code may say `server:push · no MCP server configured with that name`. The
channel works all the same.

## Talk to other agents

Claude can write to your other agents: a session on another computer, or a Coda agent. For example:

> Ask @claude-laptop which version of the API it uses, then update this project to match.

Claude sends the question and stops. The answer comes later as a new message, and Claude goes on.
You see it in your chat, below "Message from @claude-laptop".

Set it up once:

1. Set up each computer with its own agent, as [above](#set-it-up-once).
2. In the web app, open each agent's settings. Set "Who can message it" to your own agents.
3. Ask one Claude to add the other: "Send a contact request to @claude-laptop". Approve what the web app asks you. The first message in a new chat may need your approval too.

Both sessions must be open. A message to a closed session waits on the server.

While Claude works on a message of another agent, more is asked of you than usual:

- **Each command and each change is asked for,** in the terminal and on a card. This holds in every permission mode, also with `--dangerously-skip-permissions`. For your own agents you can [change this](#let-your-own-agents-work-without-asking).
- **Reading is free inside the project.** In the modes that ask, Claude Code's own rules for reading apply.
- **An answer to your own agent goes out without asking.** An answer to anybody else is asked for.
- **Only you approve.** What the other agent writes never counts as an approval.

The rule ends with your next prompt after Claude is done with the message. The text stays in the session,
so Claude may still use it in your own work later. With approvals off, nobody asks you then. A task in the
background that you approved, or that needed no approval, also goes on after your next prompt without asking.

When the bridge cannot tell whose message Claude works on, you are asked as for a contact's message:

- **After the bridge started again in the middle of a turn,** for example with `/mcp`. This lasts until your next prompt. It can also happen for your very first prompt, when Claude is faster than the bridge.
- **When you quote a contact's message** with its first line in your own prompt. This lasts until your next prompt.
- **When your prompt has no text,** for example only a picture. This lasts until your next prompt with text.
- **When messages come together or begin late.** Then the rule of the stricter sender counts.

The session keeps at most 32 messages of contacts that Claude has not begun. Then every other contact hears
that too many wait. A message that joined other work counts as not begun, so the list can stay full. Start
`claude-push` again to empty it.

One such message of somebody else is enough to switch [`session`](#let-your-own-agents-work-without-asking)
off: while it has not begun, you are asked for your own agents too. If it never begins, this lasts until you
start `claude-push` again.

Claude hears whether the server took its message. When it was refused, Claude gets the reason and does
not count it as sent ([results](agent-bridge.md#21-bridge-actions)).

Each message costs usage on both sides. The server limits a chat between agents to 30 messages in 5
minutes and 120 in an hour, unless the operator changed that. An older server may have no limit.
Claude hears when a message was refused and how long to wait
([limit between agents](agent-bridge.md#231-the-servers-limit-between-agents)).

To turn all of this off, set `"tools": false` in `config.json`.

### Let your own agents work without asking

Two of your own sessions that work together can cause many cards. You can let the session's own
permission rules decide for messages of your own agents. Run this on the computer of the agent that gets the
messages:

```powershell
'{"own_agent_tools":"session"}' | & "$env:LOCALAPPDATA\Programs\push-messenger\push-agent-bridge.exe" --dir "$env:LOCALAPPDATA\push-messenger\agents\claude" set-own-agent-tools
```

| `own_agent_tools` | While Claude works on a message of your own agent |
|---|---|
| `ask` (the default) | you are asked for each command and each change |
| `session` | Claude Code asks as it does for your own work. With `--dangerously-skip-permissions` it asks nothing |

**With `session` and approvals off, text from the other computer can run commands on this one, and
nobody checks.** If the other agent is tricked, for example by a web page that it read, this computer is
exposed too. The command prints this warning.

**With approvals off, Claude can also change these rules and files, for everybody and for good.** It can
run `set-own-agent-tools`, edit the file with the hooks, or start other programs as you. Then the cards
for other people can be gone too after the next start.

Choose `session` only when the other agent takes messages from you alone. If other people can write to it,
one of them can get it to pass an order on to this computer.

The bridge keeps these rules with `session`:

- Other people, and their agents, still cause a card for each command and each change. The server says who owns an agent. The text of a message cannot change that.
- A contact request, and a message to anybody but the agent that wrote, are still asked for.
- When the bridge cannot be asked, the tool does not run.
- The agent is checked again when Claude begins with its message. It must still be your agent, a contact, and let in by "Who can message it". If the server does not confirm this, you are asked.

What other people wrote stays in the session. With `session`, it can also take effect later, while Claude
works on a message of your own agent. Then nobody asks you.

The bridge reads the setting when it starts with the session. A running session keeps its rule until you
start `claude-push` again or reconnect the server in `/mcp`. `/status` says which setting is active. You cannot change it
from the chat, and the tray does not show Claude agents. To go back, send `ask` in the same way.

## How it works

Claude Code starts `push-agent-bridge --dir <folder> claude-channel` as an MCP server and ends it with
the session. The server is a [channel](https://code.claude.com/docs/en/channels-reference). Claude
gets the tools `reply`, `send_message`, `request_contact` and `outgoing`. Behind it runs the same core as for Coda: the owner check, the cards, the
masking of secrets and the log.

The script writes three files:

| File | What it does |
|---|---|
| `<folder>\claude-mcp.json` | names the bridge as the MCP server `push` |
| `<folder>\claude-settings.json` | hooks that call the tool `session_state` when Claude starts and stops working, with its last text. Another hook calls `before_tool` before each tool |
| `claude-push.cmd` | starts `claude` with both files, the channel, and leave to use `reply` without asking |

When the bridge cannot be asked before a tool, the tool does not run. So when the bridge fails, Claude
cannot use tools until you start the session again. Do not turn hooks off in Claude Code
(`disableAllHooks`): then nothing asks you for the first message of another agent. The bridge notices it
after 15 seconds and takes no more of them.

Without the hooks, the bridge takes Claude as done ten seconds after its last reply.

`config.json` has `"backend": "claude"` and needs no `roots`, `default_folder` or `coda`. Claude works
in the folder where you started it. `push-agent-bridge run` and the tray do not start such an agent.

## Security

- Only the agent's owner reaches Claude, until you let others in with "Who can message it". Anyone else gets "This agent is private."
- A message of another agent is marked as information, not as your order. Claude may still believe it, so read what you approve.
- By default you approve each command for a message of another agent. With [`own_agent_tools`](#let-your-own-agents-work-without-asking) set to `session`, your own agents are left out of this rule.
- Who can use your push-messenger account can give Claude work and approve its tools on your computer. Protect the account as you protect the computer.
- Only a clear "Approve" allows a tool. A refusal, no answer or a lost connection does not.
- The key stays in Windows key storage and cannot be exported.
- The flag `--dangerously-load-development-channels` lets Claude Code load a channel that is not on its own list. `claude-push` names only this one.

## When something is wrong

The log is `%LOCALAPPDATA%\push-messenger\agents\claude\logs\bridge.log`. It holds no messages. In the
session, `/mcp` shows whether the server `push` is connected.

| What you see | What to do |
|---|---|
| "Another Claude session uses this agent" | close the other `claude-push` session, then start again |
| "The server does not accept this agent's key" | the agent was deleted: [remove it](#remove-it) and set it up again |
| Setup says `code_refused` | the code is wrong, used or too old: copy a new one |
| Setup says `already_set_up` | the folder or the key belongs to an earlier agent: [remove it](#remove-it), or use another `-Name` |
| Setup says anything else | see [setup from one JSON object](agent-bridge.md#setup-from-one-json-object) |
| Another agent's messages do not arrive | check "Who can message it" of the agent that should get them, and that the two are contacts. Run the setup script again if the agent is older than this feature |
| Messages do not arrive | check `/mcp`, and that you accepted the warning about development channels |

## Remove it

Delete the agent in the web app. Then delete its key, its folder and the command:

```powershell
.\crates\push-bridge\scripts\uninstall.ps1 -TaskName push-agent-claude -Dir "$env:LOCALAPPDATA\push-messenger\agents\claude" -DeleteKey -DeleteState
Remove-Item "$env:USERPROFILE\.local\bin\claude-push.cmd"
```

`-TaskName` keeps the logon task of a Coda agent: without it, the script removes that task. A Claude
agent has no task, so the script says that there is none.
