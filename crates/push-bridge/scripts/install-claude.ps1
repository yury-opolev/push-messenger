<#
.SYNOPSIS
Connects Claude Code to push-messenger: sets an agent up and writes the claude-push command.

.DESCRIPTION
Asks for the line that the web app copies ("Copy for the tray": the server's address and the
one-time code), sets the agent up with `push-agent-bridge setup`, and writes next to its
configuration:

- claude-mcp.json: the MCP server "push", which is the bridge;
- claude-settings.json: the hooks that tell the bridge when Claude works and is done.

Then it writes claude-push.cmd in -BinDir. Only a session started with claude-push uses the
bridge. Claude Code's own settings are not changed.

Run it again to write the files and the command again, for example after the bridge moved.
An agent that is set up already is kept, and no code is asked for.

Works with Windows PowerShell 5.1 and PowerShell 7.

.PARAMETER Exe
The path to push-agent-bridge.exe. By default the one next to the tray in
%LOCALAPPDATA%\Programs\push-messenger.

.PARAMETER Name
The agent's name on this computer. By default claude.

.PARAMETER BinDir
Where claude-push.cmd goes; a folder on the PATH. By default %USERPROFILE%\.local\bin.

.EXAMPLE
.\install-claude.ps1
#>
[CmdletBinding()]
param(
    [string]$Exe = (Join-Path $env:LOCALAPPDATA 'Programs\push-messenger\push-agent-bridge.exe'),
    [ValidatePattern('^[a-z][a-z0-9-]{0,31}$')]
    [string]$Name = 'claude',
    [string]$BinDir = (Join-Path $env:USERPROFILE '.local\bin')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Write-Utf8([string]$path, [string]$text) {
    [System.IO.File]::WriteAllText($path, $text, (New-Object System.Text.UTF8Encoding $false))
}

# Runs the bridge's setup. The code goes through standard input, never in an argument.
function Invoke-Setup([string]$line) {
    $server, $code = $line.Trim() -split '\s+', 2
    if (-not $code) {
        throw 'That is not the copied line: it holds the address, a space and the code.'
    }
    $request = @{ server = $server; code = $code; name = $Name; backend = 'claude' } | ConvertTo-Json -Compress
    $output = $request | & $Exe --dir $dir setup
    $answer = $output | Select-Object -Last 1 | ConvertFrom-Json
    if (-not $answer.ok) {
        throw "The agent could not be connected: $($answer.code). See docs/claude-channel.md."
    }
    Write-Host "Connected. The agent's page in the web app must show this key: $($answer.thumbprint)"
}

if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
    throw "No program at $Exe. Give its path with -Exe."
}
$Exe = (Resolve-Path -LiteralPath $Exe).ProviderPath
$dir = Join-Path $env:LOCALAPPDATA "push-messenger\agents\$Name"

$statePath = Join-Path $dir 'state.json'
$isSetUp = (Test-Path -LiteralPath $statePath) -and
    ((Get-Content -LiteralPath $statePath -Raw) -match '"enrolled_user_id"\s*:\s*"')
if ($isSetUp) {
    Write-Host "The agent $Name is set up already."
} else {
    Invoke-Setup (Read-Host 'Paste the line from the web app (Copy for the tray)')
}

$mcp = @{ mcpServers = @{ push = @{ command = $Exe; args = @('--dir', $dir, 'claude-channel') } } }
$mcpPath = Join-Path $dir 'claude-mcp.json'
Write-Utf8 $mcpPath ($mcp | ConvertTo-Json -Depth 5)

$hooks = [ordered]@{}
$states = [ordered]@{ UserPromptSubmit = 'busy'; Stop = 'idle'; StopFailure = 'idle'; Interrupt = 'idle' }
foreach ($event in $states.Keys) {
    $said = @{ state = $states[$event] }
    if ($event -in 'Stop', 'StopFailure') {
        # The bridge sends it to the chat when Claude did not use the reply tool.
        $said.text = '${last_assistant_message}'
    }
    $call = @{ type = 'mcp_tool'; server = 'push'; tool = 'session_state'; input = $said }
    $hooks[$event] = @(@{ hooks = @($call) })
}
$settingsPath = Join-Path $dir 'claude-settings.json'
Write-Utf8 $settingsPath (@{ hooks = $hooks } | ConvertTo-Json -Depth 8)

New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
$launcher = Join-Path $BinDir 'claude-push.cmd'
# chcp: the paths are UTF-8, also when the user's name is not plain ASCII.
$command = 'claude --mcp-config "{0}" --settings "{1}" --allowedTools mcp__push__reply --dangerously-load-development-channels server:push %*' -f $mcpPath, $settingsPath
Write-Utf8 $launcher "@echo off`r`nchcp 65001 >nul`r`n$command`r`n"
Write-Host "Wrote $launcher. Start Claude with: claude-push"
if (($env:Path -split ';' | ForEach-Object { $_.TrimEnd('\') }) -notcontains $BinDir.TrimEnd('\')) {
    Write-Warning "$BinDir is not on the PATH."
}
