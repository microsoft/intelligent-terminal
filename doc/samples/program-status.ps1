#Requires -Version 7.0
# Simulated release. No build or deployment commands are run.
$ErrorActionPreference = 'Stop'

function Show-Stage($State, $Label, $Percent) {
    $msg = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($Label))
    $fields = switch ($State) {
        'working' { ":progress=$Percent" }
        'blocked' { ':kind=permission' }
    }
    [Console]::Write("`e]7501;id=release-demo:state=${State}${fields}:msg=$msg`e\")

    $filled = [Math]::Floor($Percent / 5)
    $bar = '#' * $filled + '-' * (20 - $filled)
    [Console]::Write("`e[H`e[J`e[1mRelease preview`e[0m  /  simulation`n`n")
    [Console]::WriteLine("[$bar] $Percent%`n$State | $Label`n")
}

if ([Console]::IsOutputRedirected) { throw 'Run this demo in an interactive terminal.' }
[Console]::Write("`e[?1049h")
try {
    do {
        [Console]::Write("`e]7501;id=release-demo:state=clear`e\")
        for ($i = 0; $i -lt 80; $i += 5) {
            $stage = if ($i -lt 40) { 'Building' } else { 'Running tests' }
            Show-Stage working $stage $i
            Start-Sleep -Milliseconds 300
        }
        Show-Stage blocked 'Publish the preview?' 80
        $answer = Read-Host '[y] Publish  [f] Simulate failure  [Enter] Skip'
        if ($answer -eq 'y') {
            Show-Stage working 'Publishing preview' 90
            Start-Sleep -Seconds 1
            Show-Stage done 'Preview published' 100
        } elseif ($answer -eq 'f') {
            Show-Stage error 'Publish failed' 80
        } else {
            Show-Stage done 'Tests passed; publish skipped' 100
        }
    } while ((Read-Host '[r] Replay  [Enter] Clear and exit') -eq 'r')
} finally {
    [Console]::Write("`e]7501;id=release-demo:state=clear`e\`e[?1049l")
}
