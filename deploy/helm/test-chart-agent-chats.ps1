# Checks the chart's limits of messages between agents (agents.chatMessagesPer5Minutes and
# agents.chatMessagesPerHour, and the same with "session" for the sessions of one owner): the variables of message-svc and what is refused at render time.
# Requires Helm.
#
#   pwsh deploy/helm/test-chart-agent-chats.ps1
$ErrorActionPreference = 'Stop'
$chart = Join-Path $PSScriptRoot 'push-messenger'
$failures = 0

function Check([string] $name, [scriptblock] $test) {
    # A check that cannot even read the rendering has failed too.
    $passed = try { & $test } catch { $false }
    if ($passed) {
        Write-Output "ok   $name"
    } else {
        Write-Output "FAIL $name"
        $script:failures++
    }
}

# Every document with one of the variables: its name, then the variables with their values.
function Limits([string[]] $arguments) {
    $rendered = helm template push $chart @arguments | Out-String
    foreach ($document in $rendered -split '(?m)^---\s*$') {
        $found = [regex]::Matches($document, 'name: (PUSH_(?:AGENT|SESSION)_CHAT_\w+)\s+value: "(\d+)"')
        if ($found.Count -gt 0) {
            $name = [regex]::Match($document, '(?m)^  name: (\S+)').Groups[1].Value
            "$name " + (($found | ForEach-Object { "$($_.Groups[1].Value)=$($_.Groups[2].Value)" }) -join ' ')
        }
    }
}

Check 'only message-svc gets the limits: 30 and 120, and 150 and 1000 between sessions, unless set' {
    $limits = @(Limits @())
    $limits.Count -eq 1 -and $limits[0] -eq ('push-message-svc ' +
        'PUSH_AGENT_CHAT_MESSAGES_PER_5_MIN=30 PUSH_AGENT_CHAT_MESSAGES_PER_HOUR=120 ' +
        'PUSH_SESSION_CHAT_MESSAGES_PER_5_MIN=150 PUSH_SESSION_CHAT_MESSAGES_PER_HOUR=1000')
}
Check 'the limits render as set, 0 (off) and 1000 included' {
    $limits = @(Limits @('--set', 'agents.chatMessagesPer5Minutes=0',
        '--set', 'agents.chatMessagesPerHour=1000',
        '--set', 'agents.sessionChatMessagesPer5Minutes=1000',
        '--set', 'agents.sessionChatMessagesPerHour=0'))
    $limits.Count -eq 1 -and $limits[0] -eq ('push-message-svc ' +
        'PUSH_AGENT_CHAT_MESSAGES_PER_5_MIN=0 PUSH_AGENT_CHAT_MESSAGES_PER_HOUR=1000 ' +
        'PUSH_SESSION_CHAT_MESSAGES_PER_5_MIN=1000 PUSH_SESSION_CHAT_MESSAGES_PER_HOUR=0')
}
# Not `$name`: that is a parameter of Check, which the block would read instead.
foreach ($setting in 'chatMessagesPer5Minutes', 'chatMessagesPerHour',
    'sessionChatMessagesPer5Minutes', 'sessionChatMessagesPerHour') {
    foreach ($value in '-1', '1001', '1.5', 'many', 'null') {
        Check "agents.$setting=$value is refused" {
            $errorText = helm template push $chart --set "agents.$setting=$value" 2>&1 | Out-String
            $LASTEXITCODE -ne 0 -and
                $errorText.Contains("agents.$setting must be an integer from 0 to 1000")
        }
    }
}

if ($failures -gt 0) {
    Write-Output "$failures checks failed"
    exit 1
}
Write-Output 'all checks of the limit between agents passed'
