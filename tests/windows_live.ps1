# Drives a real Windows desktop through the built server: opens Notepad, types,
# reads the screen back and asks for what happened between two pictures.
# Scripted calls, not a model choosing actions. Run it on a machine you can spare:
#   pwsh tests/windows_live.ps1 -Exe target\release\windows-mcp-rs.exe -Out live
param(
    [Parameter(Mandatory)][string]$Exe,
    [string]$Out = "live",
    [int]$Port = 8127
)
$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force $Out | Out-Null
$config = Join-Path $Out "cfg.toml"
Set-Content $config "[rust]`n[server]`nauth_key = 'live-check-key'"
$server = Start-Process $Exe -ArgumentList '--config', $config, '--port', $Port -PassThru -WindowStyle Hidden `
    -RedirectStandardError (Join-Path $Out "server.log")
$failed = [System.Collections.Generic.List[string]]::new()
$script:id = 0

function Call([string]$step, [string]$name, [hashtable]$arguments) {
    $script:id++
    $body = @{ jsonrpc = "2.0"; id = $script:id; method = "tools/call"
               params = @{ name = $name; arguments = $arguments } } | ConvertTo-Json -Depth 10 -Compress
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $reply = Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:$Port/mcp" -TimeoutSec 90 `
        -Headers @{ Authorization = 'Bearer live-check-key' } -ContentType 'application/json' -Body $body
    $text = ($reply.result.content | Where-Object type -eq 'text' | ForEach-Object text) -join "`n"
    $picture = $reply.result.content | Where-Object type -eq 'image' | Select-Object -First 1
    if ($picture) { [IO.File]::WriteAllBytes((Join-Path (Resolve-Path $Out) "$step.jpg"), [Convert]::FromBase64String($picture.data)) }
    $head = ($text -replace "\s+", " "); if ($head.Length -gt 200) { $head = $head.Substring(0, 200) }
    Write-Host ("== {0}: {1} ms, error={2}, chars={3}, picture={4}`n   {5}" -f $step, $clock.ElapsedMilliseconds, [bool]$reply.result.isError, $text.Length, [bool]$picture, $head)
    Set-Content (Join-Path $Out "$step.txt") $text
    [pscustomobject]@{ Text = $text; Failed = [bool]$reply.result.isError; Picture = [bool]$picture }
}
function Expect([bool]$ok, [string]$what) { if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $failed.Add($what) } }

try {
    foreach ($try in 1..30) {
        try { Invoke-RestMethod "http://127.0.0.1:$Port/health" -TimeoutSec 2 | Out-Null; break } catch { Start-Sleep -Milliseconds 500 }
    }
    $line = "Pilot drove Notepad on Windows"
    $null = Call "open" "App" @{ mode = "launch"; name = "notepad" }
    Start-Sleep 3
    $null = Call "place" "App" @{ mode = "resize"; name = "Notepad"; window_loc = @(20, 20); window_size = @(800, 500) }
    Start-Sleep 1
    $typed = Call "type" "Type" @{ loc = @(420, 270); text = $line }
    Expect (-not $typed.Failed) "typing was accepted"
    Start-Sleep 1
    $read = Call "read" "Snapshot" @{ full_values = $true }
    Expect ($read.Text.Contains($line)) "the typed line is in the window"
    $first = Call "look" "Snapshot" @{}
    $again = Call "look-again" "Snapshot" @{}
    Expect ($again.Text.Length -lt $first.Text.Length / 2) "a repeat look is under half as long"
    $shot = Call "shot" "Screenshot" @{}
    Expect $shot.Picture "a screenshot came back"
    $save = Call "save-dialog" "Shortcut" @{ shortcut = "ctrl+s" }
    Expect (-not $save.Failed) "a dialog that opens late is not called a failure"
    Start-Sleep 2
    $null = Call "close-dialog" "Shortcut" @{ shortcut = "esc" }
    Start-Sleep 2
    $replay = Call "replay" "Screenshot" @{ action = "replay" }
    Expect $replay.Picture "what happened in between came back as a picture"
}
finally {
    Get-Process notepad -ErrorAction SilentlyContinue | Stop-Process -Force
    Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
}
if ($failed.Count) { throw "$($failed.Count) of the checks failed: $($failed -join '; ')" }
