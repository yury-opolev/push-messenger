# Checks the chart's forms of download (attachments.download.methods): the variable of both
# services and what is refused at render time. Requires Helm.
#
#   pwsh deploy/helm/test-chart-downloads.ps1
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

# Every document with the variable, sorted: its name and the value.
function Methods([string[]] $arguments) {
    $rendered = helm template push $chart @arguments | Out-String
    $found = foreach ($document in $rendered -split '(?m)^---\s*$') {
        $value = [regex]::Match($document, 'name: PUSH_ATTACHMENT_DOWNLOAD_METHODS\s+value: "([^"]*)"')
        if ($value.Success) {
            $name = [regex]::Match($document, '(?m)^  name: (\S+)').Groups[1].Value
            "$name=$($value.Groups[1].Value)"
        }
    }
    (@($found) | Sort-Object) -join ' '
}

Check 'both services take all three forms unless set' {
    (Methods @()) -ceq 'push-gateway=token,header,query push-message-svc=token,header,query'
}
Check 'both services get the forms as listed' {
    (Methods @('--set-json', 'attachments.download.methods=["token"]')) -ceq
        'push-gateway=token push-message-svc=token' -and
        (Methods @('--set-json', 'attachments.download.methods=["header","token"]')) -ceq
        'push-gateway=header,token push-message-svc=header,token'
}
Check 'neither service gets them with attachments off' {
    (Methods @('--set', 'attachments.enabled=false')) -ceq ''
}
foreach ($methods in '[]', '["cookie"]', '["token","Query"]', '"token"', 'null') {
    foreach ($enabled in 'true', 'false') {
        Check "attachments.download.methods=$methods is refused with attachments.enabled=$enabled" {
            $errorText = helm template push $chart --set-json "attachments.download.methods=$methods" `
                --set "attachments.enabled=$enabled" 2>&1 | Out-String
            $LASTEXITCODE -ne 0 -and $errorText.Contains(
                'attachments.download.methods must list one or more of token, header and query')
        }
    }
}

if ($failures -gt 0) {
    Write-Output "$failures checks failed"
    exit 1
}
Write-Output 'all checks of the forms of download passed'
