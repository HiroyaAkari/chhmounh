# install.ps1 — Chhmounh_V1 installer for Windows.
#
# What it does (HKCU only — no admin needed; safe to re-run):
#   1. installs binaries to %LOCALAPPDATA%\chhmounh\bin (bin\ if present,
#      else target\release\) and always bundles psmux.ps1 (the PowerShell
#      fallback multiplexer)
#   2. writes native-messaging host manifests and registry keys for
#      Chrome, Edge, Brave and Firefox
#   3. generates the hub token (%USERPROFILE%\.chhmounh\token)
#   4. adds the bin dir to the user PATH
#   5. registers a logon scheduled task for chh-hub
#   6. creates the .chhmounh state dirs
#
# After install: load extension\ unpacked in chrome://extensions (Firefox:
# about:debugging -> This Firefox -> Load Temporary Add-on -> use the
# manifest.firefox.json variant: copy extension\ to a folder, replace
# manifest.json with manifest.firefox.json).

$ErrorActionPreference = 'Stop'
$Here = Split-Path -Parent $PSScriptRoot
$InstallRoot = Join-Path $env:LOCALAPPDATA 'chhmounh'
$BinDir = Join-Path $InstallRoot 'bin'
$NativeDir = Join-Path $InstallRoot 'native'
$StateDir = Join-Path $env:USERPROFILE '.chhmounh'
$TokenFile = Join-Path $StateDir 'token'
$ExtId = 'dediondjoepcjcgoialbllbdlomfkedp'      # pinned by extension\manifest.json "key"
$FirefoxId = 'chhmounh@chhmounh.local'           # extension\manifest.firefox.json gecko id
$HostExe = Join-Path $BinDir 'chhmounh-host.exe'

Write-Host "Chhmounh_V1 installer for Windows"

# ---------- 1. binaries ----------
New-Item -ItemType Directory -Path $BinDir -Force | Out-Null
$bins = @('chh.exe', 'chh-hub.exe', 'chhmounh-host.exe', 'psmux.exe', 'eye.exe')
$found = 0
foreach ($b in $bins) {
  $src = Join-Path $Here "bin\$b"
  if (-not (Test-Path $src)) { $src = Join-Path $Here "target\release\$b" }
  if (Test-Path $src) {
    Copy-Item $src (Join-Path $BinDir $b) -Force
    $found++
  }
}
# psmux.ps1 fallback is always bundled (works even with zero built exes).
Copy-Item (Join-Path $Here 'psmux\psmux.ps1') (Join-Path $BinDir 'psmux.ps1') -Force
if ($found -eq 0) {
  Write-Warning 'no prebuilt binaries found; build with: cargo build --release --workspace (cross-compile from any OS: rustup target add x86_64-pc-windows-msvc)'
  Write-Host '  (the plain execution backend still works once chhmounh-host.exe is present)'
} else {
  Write-Host "  binaries: $found copied to $BinDir"
}

# ---------- 2. native messaging manifests + registry ----------
New-Item -ItemType Directory -Path $NativeDir -Force | Out-Null
$chromiumManifest = Join-Path $NativeDir 'com.chhmounh.bridge.chromium.json'
$firefoxManifest = Join-Path $NativeDir 'com.chhmounh.bridge.firefox.json'
@{
  name = 'com.chhmounh.bridge'
  description = 'Chhmounh_V1 native messaging host'
  type = 'stdio'
  allowed_origins = @("chrome-extension://$ExtId/")
  path = $HostExe
} | ConvertTo-Json | Set-Content -Path $chromiumManifest -Encoding ASCII
@{
  name = 'com.chhmounh.bridge'
  description = 'Chhmounh_V1 native messaging host'
  type = 'stdio'
  allowed_extensions = @($FirefoxId)
  path = $HostExe
} | ConvertTo-Json | Set-Content -Path $firefoxManifest -Encoding ASCII

$registries = @(
  @{ Key = 'HKCU:\Software\Google\Chrome\NativeMessagingHosts'; File = $chromiumManifest; Browser = 'Chrome' },
  @{ Key = 'HKCU:\Software\Microsoft\Edge\NativeMessagingHosts'; File = $chromiumManifest; Browser = 'Edge' },
  @{ Key = 'HKCU:\Software\BraveSoftware\Brave-Browser\NativeMessagingHosts'; File = $chromiumManifest; Browser = 'Brave' },
  @{ Key = 'HKCU:\Software\Mozilla\NativeMessagingHosts'; File = $firefoxManifest; Browser = 'Firefox' }
)
foreach ($r in $registries) {
  if (-not (Test-Path $r.Key)) { New-Item -Path $r.Key -Force | Out-Null }
  Set-ItemProperty -Path $r.Key -Name 'com.chhmounh.bridge' -Value $r.File
  Write-Host "  $($r.Browser): $($r.Key)\com.chhmounh.bridge -> $([System.IO.Path]::GetFileName($r.File))"
}

# ---------- 3. state + token ----------
foreach ($d in @('hub', 'memory\transcript', 'memory\facts', 'memory\summary', 'memory\archive', 'psmux', 'logs')) {
  New-Item -ItemType Directory -Path (Join-Path $StateDir $d) -Force | Out-Null
}
if (-not (Test-Path $TokenFile) -or -not (Get-Item $TokenFile).Length) {
  $bytes = New-Object byte[] 32
  $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
  $rng.GetBytes($bytes)
  $rng.Dispose()
  $token = ($bytes | ForEach-Object { $_.ToString('x2') }) -join ''
  Set-Content -Path $TokenFile -Value $token -NoNewline
}
Write-Host "  token:    $TokenFile"

# ---------- 4. PATH ----------
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if ($userPath -notlike "*$BinDir*") {
  [Environment]::SetEnvironmentVariable('Path', "$userPath;$BinDir", 'User')
  Write-Host "  PATH:     added $BinDir (new terminals)"
}

# ---------- 5. hub service (logon task) ----------
$HubExe = Join-Path $BinDir 'chh-hub.exe'
if (Test-Path $HubExe) {
  $action = New-ScheduledTaskAction -Execute $HubExe -Argument "--token-file `"$TokenFile`""
  $trigger = New-ScheduledTaskTrigger -AtLogOn
  $settings = New-ScheduledTaskSettingsSet -RestartCount 5 -RestartInterval (New-TimeSpan -Seconds 30) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
  try {
    Unregister-ScheduledTask -TaskName 'chhmounh-hub' -Confirm:$false -ErrorAction SilentlyContinue
    Register-ScheduledTask -TaskName 'chhmounh-hub' -Action $action -Trigger $trigger -Settings $settings | Out-Null
    Write-Host '  service:  scheduled task chhmounh-hub (at logon, auto-restart)'
    Start-ScheduledTask -TaskName 'chhmounh-hub' -ErrorAction SilentlyContinue
  } catch {
    # Fallback: Startup folder launcher.
    $launcher = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Startup\chhmounh-hub.cmd'
    "@echo off`r`n`"$HubExe`" --token-file `"$TokenFile`"" | Set-Content -Path $launcher
    Write-Host "  service:  startup launcher $launcher"
  }
} else {
  Write-Host '  service:  chh-hub.exe not present yet; run it manually when built'
}

Write-Host ''
Write-Host 'installed:'
Write-Host "  install:  $InstallRoot"
Write-Host "  state:    $StateDir"
Write-Host 'next:'
Write-Host '  1. load extension\ unpacked in chrome://extensions (Developer mode)'
Write-Host '  2. run:  chh chat'
Write-Host '  3. run:  chh doctor'
