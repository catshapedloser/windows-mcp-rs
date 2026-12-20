<#
  windows-mcp-rs auto-updater. Runs hourly and at logon (scheduled task WindowsMCP-Gemini-Update,
  registered by install-windows.ps1). If the latest GitHub release has a different windows-mcp-rs.exe,
  it waits until the server has been idle for 5 minutes, swaps the binary, restarts the server and
  checks /health; if the new build fails it restores the previous one. Sign-in tokens live on disk,
  so Gemini stays connected across the restart. Log: %USERPROFILE%\.windows-mcp\update.log
  Manual run:  powershell -ExecutionPolicy Bypass -File "$env:USERPROFILE\.windows-mcp\update-windows.ps1" -Force
#>
param(
  [string]$Repo = 'catshapedloser/windows-mcp-rs',
  [string]$TaskName = 'WindowsMCP-Gemini',
  [int]$Port = 8000,
  [int]$IdleMinutes = 5,
  [switch]$Force
)
$ErrorActionPreference = 'Stop'
$Dir = Join-Path $env:USERPROFILE '.windows-mcp'
$Exe = Join-Path $Dir 'bin\windows-mcp-rs.exe'
$Log = Join-Path $Dir 'update.log'
function Log($m) { "$(Get-Date -Format 's') $m" | Add-Content -Path $Log -Encoding utf8 }
function Healthy { try { (Invoke-RestMethod "http://127.0.0.1:$Port/health" -TimeoutSec 3) -match 'ok' } catch { $false } }

try {
  [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
  $h = @{ 'User-Agent' = 'windows-mcp-rs-updater'; 'Accept' = 'application/vnd.github+json' }
  $rel = Invoke-RestMethod "https://api.github.com/repos/$Repo/releases/latest" -Headers $h -TimeoutSec 30
  $asset = $rel.assets | Where-Object name -eq 'windows-mcp-rs.exe' | Select-Object -First 1
  if (-not $asset) { Log "no windows-mcp-rs.exe in $($rel.tag_name)"; exit 0 }

  $local = if (Test-Path $Exe) { (Get-FileHash $Exe -Algorithm SHA256).Hash.ToLower() } else { '' }
  $remote = if ($asset.digest) { ($asset.digest -replace '^sha256:', '').ToLower() } else { $null }
  if ($remote -and $remote -eq $local) { exit 0 }

  # Keep the updater itself current (small, harmless if it fails).
  try {
    $u = Invoke-WebRequest "https://raw.githubusercontent.com/$Repo/main/dist/update-windows.ps1" -UseBasicParsing -TimeoutSec 30
    if ($u.Content -match 'windows-mcp-rs auto-updater') { [IO.File]::WriteAllText((Join-Path $Dir 'update-windows.ps1'), $u.Content, (New-Object Text.UTF8Encoding $false)) }
  } catch {}

  $new = Join-Path $Dir 'bin\windows-mcp-rs.new.exe'
  Invoke-WebRequest $asset.browser_download_url -OutFile $new -UseBasicParsing -TimeoutSec 300
  $bytes = [IO.File]::ReadAllBytes($new)
  if ($bytes.Length -lt 1MB -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) { Remove-Item $new -Force; throw "downloaded file is not a valid exe" }
  $newHash = (Get-FileHash $new -Algorithm SHA256).Hash.ToLower()
  if ($remote -and $newHash -ne $remote) { Remove-Item $new -Force; throw "checksum mismatch" }
  if ($newHash -eq $local) { Remove-Item $new -Force; exit 0 }

  # Only restart when Gemini isn't mid-task: the request log must have been quiet for $IdleMinutes.
  if (-not $Force) {
    $err = Join-Path $Dir 'rs.err.log'
    if ((Test-Path $err) -and ((Get-Date) - (Get-Item $err).LastWriteTime).TotalMinutes -lt $IdleMinutes) {
      Log "update $($rel.tag_name) ready but server busy; will retry next run"; exit 0
    }
  }

  Log "updating to $($rel.tag_name) ($newHash)"
  function Stop-Server {
    try { Stop-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue } catch {}
    Get-Process windows-mcp-rs -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe } | Stop-Process -Force
    for ($w = 0; $w -lt 20; $w++) {
      $st = try { (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue).State } catch { 'Ready' }
      $p = Get-Process windows-mcp-rs -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe }
      if (-not $p -and $st -ne 'Running') { break }
      Start-Sleep -Milliseconds 250
    }
  }
  function Start-Server {
    try {
      $task = Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
      if ($task -and $task.Settings.MultipleInstances -ne 'IgnoreNew') {
        $task.Settings.MultipleInstances = 'IgnoreNew'
        Set-ScheduledTask -InputObject $task -ErrorAction SilentlyContinue | Out-Null
      }
      Stop-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
      Start-ScheduledTask -TaskName $TaskName -ErrorAction Stop
    } catch {
      Log "Start-ScheduledTask failed ($($_.Exception.Message)); falling back to detached Start-Process"
      Start-Process -FilePath $Exe -ArgumentList "--config `"$(Join-Path $Dir 'config.toml')`"" -WindowStyle Hidden
    }
  }
  Stop-Server
  $bak = "$Exe.bak"
  for ($i = 1; $i -le 20; $i++) {
    try { if (Test-Path $Exe) { Copy-Item $Exe $bak -Force }; Move-Item $new $Exe -Force; break }
    catch { if ($i -eq 20) { throw }; Stop-Server; Start-Sleep -Milliseconds 300 }
  }
  Start-Server
  $ok = $false; for ($i = 0; $i -lt 30 -and -not $ok; $i++) { Start-Sleep -Milliseconds 500; $ok = Healthy }
  if ($ok) { Set-Content (Join-Path $Dir 'version.txt') $rel.tag_name; Log "updated to $($rel.tag_name)"; exit 0 }

  Log "new build failed health check; rolling back"
  Stop-Server
  Start-Sleep -Milliseconds 500
  if (Test-Path $bak) { Copy-Item $bak $Exe -Force }
  Start-Server
  exit 1
} catch {
  Log "error: $($_.Exception.Message)"
  if (-not (Healthy)) {
    try { Start-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue } catch {}
  }
  exit 1
}
