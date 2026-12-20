<#
  windows-mcp-rs installer: one command sets up the desktop-control MCP server for the Gemini app
  on this Windows PC (per-user, no admin rights needed).

    powershell -ExecutionPolicy Bypass -File install-windows.ps1            # install / upgrade
    powershell -ExecutionPolicy Bypass -File install-windows.ps1 -Uninstall # remove

  One connector for all computers: add this PC to a hub (the line the hub's installer prints):
    & ([scriptblock]::Create((irm https://raw.githubusercontent.com/catshapedloser/windows-mcp-rs/main/dist/install-windows.ps1))) -Join <hub-url> -JoinToken <token> [-Name "Windows laptop"]

  What it does:
    1. Copies windows-mcp-rs.exe to %USERPROFILE%\.windows-mcp\bin
    2. Creates %USERPROFILE%\.windows-mcp\config.toml with a fresh OAuth client ID/secret (kept on upgrade)
    3. Registers the per-user Scheduled Task "WindowsMCP-Gemini" (runs at logon in your desktop session)
    4. Exposes it at https://<this-pc>.<tailnet>.ts.net/mcp with Tailscale Funnel
    5. Verifies the server and prints what to paste into Gemini
#>
param(
  [int]$Port = 8000,
  [string]$TaskName = 'WindowsMCP-Gemini',
  [switch]$NoFunnel,
  [switch]$Uninstall,
  [switch]$ShowSecret,
  [switch]$NoClipboard,
  [switch]$NoAutoUpdate,
  # Join a hub (one connector for all computers): hub base URL + its join token; -Name = name shown in Gemini
  [string]$Join,
  [string]$JoinToken,
  [string]$Name,
  [string]$UpdateRepo = 'catshapedloser/windows-mcp-rs',
  # Where to download windows-mcp-rs.exe when it is not next to this script (one-line web install)
  [string]$ExeUrl = $(if ($env:WMCP_EXE_URL) { $env:WMCP_EXE_URL } else { 'https://github.com/catshapedloser/windows-mcp-rs/releases/latest/download/windows-mcp-rs.exe' })
)
$ErrorActionPreference = 'Stop'
$Dir = Join-Path $env:USERPROFILE '.windows-mcp'
$Bin = Join-Path $Dir 'bin'
$Exe = Join-Path $Bin 'windows-mcp-rs.exe'
$Cfg = Join-Path $Dir 'config.toml'
$Start = Join-Path $Dir 'start-windows-mcp-rs.cmd'
$Utf8 = New-Object System.Text.UTF8Encoding $false

function Say($m, $c = 'Gray') { Write-Host $m -ForegroundColor $c }
function New-Tok($n) { $b = New-Object byte[] $n; [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($b); [Convert]::ToBase64String($b).TrimEnd('=').Replace('+', '-').Replace('/', '_') }
function ConvertTo-TomlStr($s) { '"' + ($s -replace '\\', '\\' -replace '"', '\"') + '"' }
# Sets key = value (raw TOML) in [section] of a TOML text, adding the key or the section when missing.
function Set-TomlKey([string]$text, [string]$section, [string]$key, [string]$value) {
  $lines = [Collections.Generic.List[string]]($text -split "`r?`n")
  $start = -1
  for ($i = 0; $i -lt $lines.Count; $i++) { if ($lines[$i].Trim() -eq "[$section]") { $start = $i; break } }
  if ($start -lt 0) {
    while ($lines.Count -gt 0 -and $lines[$lines.Count - 1].Trim() -eq '') { $lines.RemoveAt($lines.Count - 1) }
    $lines.Add(''); $lines.Add("[$section]"); $lines.Add("$key = $value"); $lines.Add('')
    return ($lines -join "`r`n")
  }
  $end = $lines.Count
  for ($i = $start + 1; $i -lt $lines.Count; $i++) { if ($lines[$i].TrimStart().StartsWith('[')) { $end = $i; break } }
  for ($i = $start + 1; $i -lt $end; $i++) {
    if ($lines[$i] -match "^\s*$([regex]::Escape($key))\s*=") { $lines[$i] = "$key = $value"; return ($lines -join "`r`n") }
  }
  $at = $end; while ($at -gt $start + 1 -and $lines[$at - 1].Trim() -eq '') { $at-- }
  $lines.Insert($at, "$key = $value")
  return ($lines -join "`r`n")
}
function Get-TomlKey([string]$text, [string]$section, [string]$key) {
  $in = $false
  foreach ($l in ($text -split "`r?`n")) {
    $t = $l.Trim()
    if ($t.StartsWith('[')) { $in = ($t -eq "[$section]"); continue }
    if ($in -and $t -match "^$([regex]::Escape($key))\s*=\s*`"?([^`"]*)`"?\s*$") { return $Matches[1] }
  }
  return $null
}
function Find-Tailscale {
  $c = Get-Command tailscale -ErrorAction SilentlyContinue
  if ($c) { return $c.Source }
  foreach ($p in "$env:ProgramFiles\Tailscale\tailscale.exe", "${env:ProgramFiles(x86)}\Tailscale\tailscale.exe") { if (Test-Path $p) { return $p } }
  return $null
}

if ($Uninstall) {
  if (Test-Path $Cfg) {
    $t = [IO.File]::ReadAllText($Cfg)
    $hu = Get-TomlKey $t 'node' 'hub_url'; $ht = Get-TomlKey $t 'node' 'join_token'; $hn = Get-TomlKey $t 'node' 'name'
    if ($hu -and $ht) {
      try { Invoke-RestMethod "$($hu.TrimEnd('/'))/hub/leave" -Method Post -ContentType 'application/json' -Body (@{ token = $ht; name = $hn } | ConvertTo-Json -Compress) -TimeoutSec 20 | Out-Null; Say "Removed $hn from the hub $hu" } catch {}
    }
  }
  try { Stop-ScheduledTask -TaskName $TaskName -ErrorAction Stop } catch {}
  try { Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false -ErrorAction Stop; Say "Removed task $TaskName" } catch {}
  try { Unregister-ScheduledTask -TaskName "$TaskName-Update" -Confirm:$false -ErrorAction Stop; Say "Removed task $TaskName-Update" } catch {}
  Get-Process windows-mcp-rs -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe } | Stop-Process -Force
  $ts = Find-Tailscale; if ($ts -and -not $NoFunnel) { & $ts funnel --https=443 off 2>$null | Out-Null; Say 'Turned off Tailscale Funnel on :443' }
  Remove-Item $Exe, $Start -ErrorAction SilentlyContinue
  Say "Uninstalled. Config kept at $Cfg (delete it to forget the OAuth credentials)." Green
  return
}

# ---- 1. binary
New-Item -ItemType Directory -Force $Bin | Out-Null
$src = if ($PSScriptRoot) { Join-Path $PSScriptRoot 'windows-mcp-rs.exe' } else { '' }
if ($PSScriptRoot -and -not (Test-Path $src) -and ((Join-Path $PSScriptRoot 'bin\windows-mcp-rs.exe') -eq $Exe) -and (Test-Path $Exe) -and -not $PSBoundParameters.ContainsKey('ExeUrl')) { $src = $Exe }
if (-not $src -or -not (Test-Path $src)) {
  $src = Join-Path $env:TEMP 'windows-mcp-rs.download.exe'
  Say "Downloading windows-mcp-rs.exe from $ExeUrl ..."
  [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
  Invoke-WebRequest $ExeUrl -OutFile $src -UseBasicParsing
  if ((Get-Item $src).Length -lt 1MB) { throw "Download from $ExeUrl did not return the program (got $((Get-Item $src).Length) bytes)" }
}
try { Stop-ScheduledTask -TaskName $TaskName -ErrorAction Stop } catch {}
Get-Process windows-mcp-rs -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe } | Stop-Process -Force
Start-Sleep -Milliseconds 300
if ((Resolve-Path $src).Path -ne $Exe) {
  for ($i = 1; ; $i++) {
    try { Copy-Item $src $Exe -Force -ErrorAction Stop; break }
    catch { if ($i -ge 20) { throw }; Get-Process windows-mcp-rs -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe } | Stop-Process -Force; Start-Sleep -Milliseconds 250 }
  }
}
Say "Installed $Exe"
# keep a copy of this installer next to the program for later re-runs (-ShowSecret, -Uninstall, update)
$self = $MyInvocation.MyCommand.ScriptBlock
if ($self) { $selfPath = Join-Path $Dir 'install-windows.ps1'; if ($PSCommandPath -ne $selfPath) { [IO.File]::WriteAllText($selfPath, $self.ToString(), $Utf8) } }

# ---- 2. Tailscale / public URL
$publicUrl = $null
if (-not $NoFunnel) {
  $ts = Find-Tailscale
  if (-not $ts) {
    Say 'Tailscale is not installed. Installing it with winget (you will need to sign in once)...' Yellow
    winget install --id Tailscale.Tailscale -e --accept-source-agreements --accept-package-agreements | Out-Null
    $ts = Find-Tailscale
  }
  if ($ts) {
    $raw = & $ts status --json 2>$null | Out-String
    $st = $null; try { $st = $raw | ConvertFrom-Json } catch {}
    if (-not $st -or $st.BackendState -ne 'Running') {
      Say 'Tailscale is installed but not signed in. Opening sign-in...' Yellow
      & $ts up 2>&1 | Out-Host
      $st = (& $ts status --json | Out-String) | ConvertFrom-Json
    }
    if ($st -and $st.Self.DNSName) {
      $publicUrl = 'https://' + $st.Self.DNSName.TrimEnd('.')
    }
  } else {
    Say 'Tailscale could not be installed automatically; continuing local-only. Re-run after installing Tailscale.' Yellow
  }
}

# ---- 3. config (an existing config is kept; only port, public_url and missing keys are filled in,
#         so [hub]/[node] sections and API keys survive re-installs and updates)
$pub = if ($publicUrl) { "public_url = `"$publicUrl`"" } else { '# public_url = "https://<machine>.<tailnet>.ts.net"' }
if (Test-Path $Cfg) {
  Copy-Item $Cfg "$Cfg.bak" -Force
  $conf = [IO.File]::ReadAllText($Cfg).TrimStart([char]0xFEFF)
  $conf = Set-TomlKey $conf 'server' 'port' "$Port"
  if ($publicUrl) { $conf = Set-TomlKey $conf 'rust' 'public_url' "`"$publicUrl`"" }
} else {
  $conf = @"
# windows-mcp config (shared with the stock Python windows-mcp; [rust] is read by windows-mcp-rs only)
[server]
transport = "streamable-http"
host = "127.0.0.1"
port = $Port
allow_insecure_remote = true

[security]
oauth_client_id = "gemini-$(New-Tok 9)"
oauth_client_secret = "$(New-Tok 32)"

[rust]
$pub
max_image_width = 1280
jpeg_quality = 75
# The Gemini app drops images in tool results; false makes Screenshot return the on-screen element list instead.
images = false
# Click/Type/Scroll drive controls through UI Automation first, so your mouse, keyboard and focus are left alone.
background = true
# Extra https redirect hosts allowed for OAuth (loopback is always allowed):
# redirect_host_suffixes = ["google.com", "googleusercontent.com"]
"@
}
$cid = Get-TomlKey $conf 'security' 'oauth_client_id'
$sec = Get-TomlKey $conf 'security' 'oauth_client_secret'
if (-not $cid) { $cid = 'gemini-' + (New-Tok 9); $conf = Set-TomlKey $conf 'security' 'oauth_client_id' "`"$cid`"" }
if (-not $sec) { $sec = New-Tok 32; $conf = Set-TomlKey $conf 'security' 'oauth_client_secret' "`"$sec`"" }
# API key: lets a hub (and other agents, see AGENTS.md) call this server with Authorization: Bearer <key>
$apiKey = if ($conf -match '(?m)^\s*api_keys\s*=\s*\[\s*"([^"]+)"') { $Matches[1] } else { $null }
if (-not $apiKey) { $apiKey = New-Tok 33; $conf = Set-TomlKey $conf 'security' 'api_keys' "[`"$apiKey`"]"; Say 'Added an API key ([security] api_keys)' }
$joinName = $null; $joinAliases = @()
if ($Join) {
  if (-not $JoinToken) { throw '-Join needs -JoinToken (copy the whole line the hub printed)' }
  $joinName = if ($Name) { $Name } elseif (Get-TomlKey $conf 'node' 'name') { Get-TomlKey $conf 'node' 'name' } else { $env:COMPUTERNAME }
  $joinAliases = @('windows', 'pc')
  try { if (Get-CimInstance Win32_Battery -ErrorAction Stop) { $joinAliases += 'laptop' } else { $joinAliases += 'desktop' } } catch {}
  $conf = Set-TomlKey $conf 'node' 'hub_url' (ConvertTo-TomlStr $Join.TrimEnd('/'))
  $conf = Set-TomlKey $conf 'node' 'join_token' (ConvertTo-TomlStr $JoinToken)
  $conf = Set-TomlKey $conf 'node' 'name' (ConvertTo-TomlStr $joinName)
  $conf = Set-TomlKey $conf 'node' 'aliases' ('[' + (($joinAliases | ForEach-Object { "`"$_`"" }) -join ', ') + ']')
}
[IO.File]::WriteAllText($Cfg, $conf, $Utf8)
icacls $Cfg /inheritance:r /grant:r "${env:USERNAME}:F" | Out-Null

# ---- 4. start script (self-restarting) + Scheduled Task in the interactive session
$startCmd = @"
@echo off
setlocal
set ANONYMIZED_TELEMETRY=false
:loop
"$Exe" --config "$Cfg" 1>>"$Dir\rs.log" 2>>"$Dir\rs.err.log"
timeout /t 2 /nobreak >nul
goto loop
"@
[IO.File]::WriteAllText($Start, $startCmd, [Text.Encoding]::ASCII)
$RunLoop = Join-Path $Dir 'run-server.ps1'
$ExeQ = $Exe -replace "'", "''"
$CfgQ = $Cfg -replace "'", "''"
$DirQ = $Dir -replace "'", "''"
$runLoopPs1 = @"
`$env:ANONYMIZED_TELEMETRY = 'false'
while (`$true) {
  try {
    `$p = Start-Process -FilePath 'cmd.exe' -ArgumentList '/d','/c','call "$ExeQ" --config "$CfgQ" 1>>"$DirQ\rs.log" 2>>"$DirQ\rs.err.log"' -WindowStyle Hidden -PassThru
    if (`$p) { `$p.WaitForExit() }
  } catch {}
  Start-Sleep -Seconds 2
}
"@
[IO.File]::WriteAllText($RunLoop, $runLoopPs1, $Utf8)
$action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$RunLoop`""
$trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
$set = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -MultipleInstances IgnoreNew
$pr = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType Interactive -RunLevel Limited
Stop-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
Get-Process windows-mcp-rs -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe } | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 250
Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Settings $set -Principal $pr -Force | Out-Null
$t0 = Get-Date
Start-ScheduledTask -TaskName $TaskName
$ok = $false
while (((Get-Date) - $t0).TotalSeconds -lt 30) {
  try { Invoke-WebRequest "http://127.0.0.1:$Port/health" -UseBasicParsing -TimeoutSec 1 | Out-Null; $ok = $true; break } catch { Start-Sleep -Milliseconds 25 }
}
if (-not $ok) { Get-Content "$Dir\rs.err.log" -Tail 20 -ErrorAction SilentlyContinue; throw "Server did not start on port $Port" }
Say ("Server running on http://127.0.0.1:{0} (started in {1} ms)" -f $Port, [int]((Get-Date) - $t0).TotalMilliseconds) Green

# ---- 4b. automatic updates (hourly + at logon; swaps in new GitHub releases only when the server is idle)
$Upd = Join-Path $Dir 'update-windows.ps1'
$updSrc = if ($PSScriptRoot) { Join-Path $PSScriptRoot 'update-windows.ps1' } else { '' }
try {
  if ($updSrc -and (Test-Path $updSrc) -and ((Resolve-Path $updSrc).Path -ne $Upd)) { Copy-Item $updSrc $Upd -Force }
  elseif (-not (Test-Path $Upd) -or -not $PSScriptRoot) {
    $u = Invoke-WebRequest "https://raw.githubusercontent.com/$UpdateRepo/main/dist/update-windows.ps1" -UseBasicParsing -TimeoutSec 30
    [IO.File]::WriteAllText($Upd, $u.Content, $Utf8)
  }
} catch { Say "Could not fetch the updater ($($_.Exception.Message)); automatic updates are off until the next install." Yellow }
if ((Test-Path $Upd) -and -not $NoAutoUpdate) {
  $ua = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$Upd`" -TaskName `"$TaskName`" -Port $Port"
  $ut1 = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"; $ut1.Delay = 'PT3M'
  $ut2 = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(10) -RepetitionInterval (New-TimeSpan -Hours 1)
  $us = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -ExecutionTimeLimit (New-TimeSpan -Minutes 15) -MultipleInstances IgnoreNew
  Register-ScheduledTask -TaskName "$TaskName-Update" -Action $ua -Trigger $ut1, $ut2 -Settings $us -Principal $pr -Force | Out-Null
  Say "Automatic updates on (task $TaskName-Update, hourly; log $Dir\update.log)" Green
}

# ---- 5. Funnel
if ($publicUrl) {
  & $ts funnel --bg $Port 2>&1 | Out-Null
  $pubOk = $false
  for ($i = 0; $i -lt 10 -and -not $pubOk; $i++) {
    try { $m = Invoke-RestMethod "$publicUrl/.well-known/oauth-protected-resource/mcp" -TimeoutSec 15; $pubOk = [bool]$m.resource } catch { Start-Sleep 3 }
  }
  if ($pubOk) { Say "Public endpoint verified: $publicUrl/mcp" Green }
  else { Say "Funnel is on but $publicUrl is not reachable yet (Funnel must be allowed for this device in the Tailscale admin console: https://login.tailscale.com/admin/acls)." Yellow }
}

# ---- 5b. join the hub
$joined = $false
if ($Join) {
  Say ''
  if (-not $publicUrl) { Say 'Cannot join the hub: this PC has no public address (Tailscale/Funnel above). Fix that and re-run the same line.' Yellow }
  else {
    $body = @{ token = $JoinToken; name = $joinName; os = 'Windows'; url = $publicUrl; api_key = $apiKey; aliases = $joinAliases } | ConvertTo-Json -Compress
    try {
      $r = Invoke-RestMethod "$($Join.TrimEnd('/'))/hub/join" -Method Post -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes($body)) -TimeoutSec 40
      if ($r.ok) { $joined = $true; Say $r.message Green; Say "Nothing to add in Gemini: your existing hub connector now reaches `"$joinName`" too." Green }
      else { Say "Joining failed: $($r.error)" Yellow }
    } catch {
      $m = $_.ErrorDetails.Message; try { $m = ($m | ConvertFrom-Json).error } catch {}
      Say "Joining the hub failed: $(if ($m) { $m } else { $_.Exception.Message }). Re-run the same line to retry." Yellow
    }
  }
}
if ($joined) { return }

# ---- 6. what to paste into Gemini
$url = if ($publicUrl) { "$publicUrl/mcp" } else { "http://127.0.0.1:$Port/mcp" }
$copied = $false
if (-not $NoClipboard -and -not $ShowSecret) { try { Set-Clipboard -Value $sec; $copied = $true } catch {} }
$shown = if ($ShowSecret) { $sec } elseif ($copied) { '(copied to your clipboard - just paste it)' } else { "(stored in $Cfg; re-run with -ShowSecret to print it)" }
Say ''
Say '================ Gemini custom connector ================' Cyan
Say "  Server URL     : $url"
Say "  Client ID      : $cid"
Say "  Client Secret  : $shown"
Say "  Task           : $TaskName   Binary: $Exe"
Say '==========================================================' Cyan
Say ''
Say 'Add it in Gemini (gemini.google.com, once per PC; works on web, desktop app and phone after):' Cyan
Say '  1. Settings (gear, bottom left) > Developer Mode > Choose an app > Create new'
Say '  2. MCP Server URL = the Server URL above'
Say '  3. Additional settings > Show more: Client ID, then paste the Client Secret'
Say '  4. Next > Agree > Connect'
Say 'Name it after this PC so you can tell your computers apart in Gemini.'
