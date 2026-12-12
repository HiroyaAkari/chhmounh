#!/usr/bin/env pwsh
<#
.SYNOPSIS
  PSMux PowerShell fallback — tmux-style session multiplexer for Chhmounh_V1
  on Windows machines without a built psmux.exe.

.DESCRIPTION
  Same CLI surface as the Rust psmux.exe (which speaks the tmux subset the
  bridge drives) and the same wire protocol: a loopback daemon holding piped
  session processes with bounded scrollback, JSON-lines over TCP with token
  auth. Use it when no psmux.exe is available:

    powershell -NoProfile -ExecutionPolicy Bypass -File psmux.ps1 new-session -d -s chhmounh
    powershell ... psmux.ps1 send-keys -t chhmounh -l -- "echo hi"
    powershell ... psmux.ps1 send-keys -t chhmounh Enter
    powershell ... psmux.ps1 capture-pane -t chhmounh -p

  Works on stock Windows PowerShell 5.1. State lives in
  %USERPROFILE%\.chhmounh\psmux (daemon.json + token).

.NOTES
  The Rust psmux.exe (pure std) is preferred when built; this script exists
  so a fresh Windows box with ONLY PowerShell can still run the bridge
  (CHH_MUX=psmux + this script on PATH).
#>
[CmdletBinding()]
param(
  [Parameter(ValueFromRemainingArguments = $true)]
  [object[]]$Rest
)

$ErrorActionPreference = 'Stop'
if (-not $Rest -or $Rest.Count -eq 0) {
  if ($Rest -is [array]) { $Rest = @() } else { $Rest = @() }
}

$StateDir = Join-Path $env:USERPROFILE '.chhmounh\psmux'
if ($env:CHH_PSMUX_DIR) { $StateDir = $env:CHH_PSMUX_DIR }
$StateFile = Join-Path $StateDir 'daemon.json'
$TokenFile = Join-Path $StateDir 'token'
$DefaultPort = 8791

function Read-State {
  if (Test-Path $StateFile) {
    try { return (Get-Content $StateFile -Raw | ConvertFrom-Json) } catch { return $null }
  }
  return $null
}

function New-Token {
  $bytes = New-Object byte[] 32
  $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
  $rng.GetBytes($bytes)
  $rng.Dispose()
  $hex = ($bytes | ForEach-Object { $_.ToString('x2') }) -join ''
  return $hex
}

function Invoke-Daemon {
  param([int]$Port)
  if (-not (Test-Path $StateDir)) { New-Item -ItemType Directory -Path $StateDir -Force | Out-Null }
  $token = New-Token
  Set-Content -Path $TokenFile -Value $token -NoNewline
  $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $Port)
  $listener.Start()
  $actualPort = ($listener.LocalEndpoint).Port
  @{ port = $actualPort; token = $token; pid = $PID } | ConvertTo-Json | Set-Content -Path $StateFile
  Write-Host "psmux daemon on 127.0.0.1:$actualPort (state: $StateDir)"
  $sessions = @{}
  function Send-Line { param($writer, $obj) $writer.WriteLine(($obj | ConvertTo-Json -Compress)); $writer.Flush() }
  while ($true) {
    $client = $listener.AcceptTcpClient()
    $stream = $client.GetStream()
    $reader = New-Object System.IO.StreamReader($stream)
    $writer = New-Object System.IO.StreamWriter($stream)
    # auth
    $authLine = $reader.ReadLine()
    try { $auth = $authLine | ConvertFrom-Json } catch { $auth = $null }
    if (-not $auth -or $auth.op -ne 'auth' -or $auth.token -ne $token) {
      Send-Line $writer @{ ok = $false; error = 'psmux: auth failed' }
      $client.Close(); continue
    }
    Send-Line $writer @{ ok = $true }
    # request loop
    while ($client.Connected) {
      $line = $null
      try { $line = $reader.ReadLine() } catch { break }
      if (-not $line) { break }
      try { $req = $line | ConvertFrom-Json } catch { Send-Line $writer @{ ok = $false; error = 'bad json' }; continue }
      $op = $req.op
      switch ($op) {
        'ping'    { Send-Line $writer @{ ok = $true; pong = $true; sessions = $sessions.Count } }
        'new'     {
          $argv = @($req.argv)
          if (-not $argv -or $argv.Count -eq 0) { $argv = @('cmd') }
          $psi = New-Object System.Diagnostics.ProcessStartInfo
          $psi.FileName = $argv[0]
          if ($argv.Count -gt 1) {
            $psi.Arguments = (($argv | Select-Object -Skip 1) -join ' ')
          }
          $psi.UseShellExecute = $false
          $psi.RedirectStandardInput = $true
          $psi.RedirectStandardOutput = $true
          $psi.RedirectStandardError = $true
          try {
            $proc = [System.Diagnostics.Process]::Start($psi)
            $sess = @{
              proc = $proc
              scroll = New-Object System.Collections.ArrayList
              bytes = 0
              started = [DateTime]::UtcNow
            }
            # Reader events: accumulate output into scrollback. The action
            # scriptblock runs in its own scope, so the session bag travels
            # via -MessageData ($Event.MessageData).
            $action = {
              if ($EventArgs.Data -ne $null) {
                $bag = $Event.MessageData
                [void]$bag.scroll.Add($EventArgs.Data)
                $bag.bytes += $EventArgs.Data.Length
                if ($bag.scroll.Count -gt 4000) { $bag.scroll.RemoveRange(0, 2000) }
              }
            }
            $outHandler = Register-ObjectEvent -InputObject $proc -EventName OutputDataReceived -MessageData $sess -Action $action
            $errHandler = Register-ObjectEvent -InputObject $proc -EventName ErrorDataReceived -MessageData $sess -Action $action
            $proc.BeginOutputReadLine()
            $proc.BeginErrorReadLine()
            $sessions[$req.name] = @{ sess = $sess; out = $outHandler; err = $errHandler }
            Send-Line $writer @{ ok = $true }
          } catch {
            Send-Line $writer @{ ok = $false; error = "spawn failed: $($_.Exception.Message)" }
          }
        }
        'has'     {
          $has = $sessions.ContainsKey($req.name)
          Send-Line $writer @{ ok = $true; has = $has }
        }
        'list'    {
          $arr = @()
          foreach ($name in $sessions.Keys) {
            $s = $sessions[$name].sess
            $arr += @{ name = $name; alive = -not $s.proc.HasExited; bytes = $s.bytes; started = 0 }
          }
          Send-Line $writer @{ ok = $true; sessions = $arr }
        }
        'send'    {
          if (-not $sessions.ContainsKey($req.name)) { Send-Line $writer @{ ok = $false; error = 'no session' }; continue }
          try {
            $sessions[$req.name].sess.proc.StandardInput.Write($req.text)
            $sessions[$req.name].sess.proc.StandardInput.Flush()
            Send-Line $writer @{ ok = $true }
          } catch { Send-Line $writer @{ ok = $false; error = 'stdin closed' } }
        }
        'key'     {
          if (-not $sessions.ContainsKey($req.name)) { Send-Line $writer @{ ok = $false; error = 'no session' }; continue }
          $bytesMap = @{ 'Enter' = "`n"; 'C-c' = [string][char]3; 'Escape' = [string][char]27; 'Tab' = "`t" }
          if ($bytesMap.ContainsKey($req.key)) {
            try {
              $sessions[$req.name].sess.proc.StandardInput.Write($bytesMap[$req.key])
              $sessions[$req.name].sess.proc.StandardInput.Flush()
              Send-Line $writer @{ ok = $true }
            } catch { Send-Line $writer @{ ok = $false; error = 'stdin closed' } }
          } else {
            Send-Line $writer @{ ok = $false; error = 'unknown key' }
          }
        }
        'capture' {
          if (-not $sessions.ContainsKey($req.name)) { Send-Line $writer @{ ok = $false; error = 'no session' }; continue }
          $text = ($sessions[$req.name].sess.scroll -join "`n") + "`n"
          Send-Line $writer @{ ok = $true; text = $text }
        }
        'kill'    {
          if ($sessions.ContainsKey($req.name)) {
            try { $sessions[$req.name].sess.proc.Kill() } catch {}
            Unregister-Event -SubscriptionId $sessions[$req.name].out.Id -ErrorAction SilentlyContinue
            Unregister-Event -SubscriptionId $sessions[$req.name].err.Id -ErrorAction SilentlyContinue
            $sessions.Remove($req.name) | Out-Null
            Send-Line $writer @{ ok = $true }
          } else {
            Send-Line $writer @{ ok = $false; error = 'no session' }
          }
        }
        'shutdown' {
          Send-Line $writer @{ ok = $true; bye = $true }
          Remove-Item $StateFile -ErrorAction SilentlyContinue
          $client.Close()
          $listener.Stop()
          exit 0
        }
        default   { Send-Line $writer @{ ok = $false; error = "unknown op $op" } }
      }
    }
    $client.Close()
  }
}

function Get-Client {
  param([int]$TimeoutMs = 2000)
  $st = Read-State
  if ($st) {
    try {
      $c = New-Object System.Net.Sockets.TcpClient
      $c.Connect('127.0.0.1', [int]$st.port)
      $c.ReceiveTimeout = $TimeoutMs
      $stream = $c.GetStream()
      $reader = New-Object System.IO.StreamReader($stream)
      $writer = New-Object System.IO.StreamWriter($stream)
      $writer.WriteLine(@{ op = 'auth'; token = $st.token } | ConvertTo-Json -Compress)
      $writer.Flush()
      $authReply = $reader.ReadLine()
      if ($authReply -match '"ok":\s*true') {
        return @{ client = $c; reader = $reader; writer = $writer }
      }
    } catch { }
  }
  return $null
}

function Ensure-Daemon {
  $c = Get-Client
  if ($c) { return $c }
  # spawn daemon detached
  $self = $PSCommandPath
  $proc = Start-Process -FilePath 'powershell' `
    -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $self, 'daemon') `
    -WindowStyle Hidden -PassThru
  $deadline = (Get-Date).AddSeconds(15)
  while ((Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 200
    $c = Get-Client
    if ($c) { return $c }
  }
  throw "psmux: daemon did not come up"
}

function Invoke-Op {
  param($op)
  $c = Ensure-Daemon
  $c.writer.WriteLine(($op | ConvertTo-Json -Compress))
  $c.writer.Flush()
  $reply = $c.reader.ReadLine()
  $c.client.Close()
  return ($reply | ConvertFrom-Json)
}

function Main {
  if (-not $Rest) { Show-Usage; exit 2 }
  $cmd = [string]$Rest[0]
  $args2 = @()
  if ($Rest.Count -gt 1) { for ($i = 1; $i -lt $Rest.Count; $i++) { $args2 += [string]$Rest[$i] } }

  switch ($cmd) {
    'daemon'      { Invoke-Daemon -Port $DefaultPort }
    'start'       { $r = Invoke-Op @{ op = 'ping' }; Write-Host "psmux: daemon ok ($($r.sessions) sessions)" }
    'new-session' {
      $name = 'chhmounh'; $argv = @()
      $i = 0
      while ($i -lt $args2.Count) {
        $a = $args2[$i]
        if ($a -eq '-s') { $name = $args2[$i + 1]; $i++ }
        elseif ($a -eq '-x' -or $a -eq '-y') { $i++ }
        elseif ($a -eq '-d' -or $a -eq '--') { }
        else { $argv += $a }
        $i++
      }
      if ($argv.Count -eq 0) { $argv = @('cmd') }
      $r = Invoke-Op @{ op = 'new'; name = $name; argv = $argv }
      if (-not $r.ok) { Write-Error $r.error; exit 1 }
    }
    'has-session' {
      $t = Get-FlagValue $args2 '-t'
      $r = Invoke-Op @{ op = 'has'; name = $t }
      if ($r.has) { exit 0 } else { exit 1 }
    }
    'kill-session' {
      $t = Get-FlagValue $args2 '-t'
      $r = Invoke-Op @{ op = 'kill'; name = $t }
      if (-not $r.ok) { exit 1 }
    }
    'kill-server' {
      Invoke-Op @{ op = 'shutdown' } | Out-Null
      exit 0
    }
    'send-keys'   {
      $t = Get-FlagValue $args2 '-t'
      $literal = ($args2 -contains '-l')
      $idx = [array]::IndexOf($args2, '--')
      if ($idx -ge 0) { $keys = $args2[($idx + 1)..($args2.Count - 1)] }
      else { $keys = $args2 | Where-Object { $_ -ne '-t' -and $_ -ne $t -and $_ -ne '-l' } }
      if ($literal) {
        $text = $keys -join ' '
        if ($text) { Invoke-Op @{ op = 'send'; name = $t; text = $text } | Out-Null }
      } else {
        foreach ($k in $keys) {
          $isKey = ($k -eq 'Enter' -or $k -eq 'C-c' -or $k -eq 'Escape' -or $k -eq 'Tab')
          if ($isKey) { Invoke-Op @{ op = 'key'; name = $t; key = $k } | Out-Null }
          else { Invoke-Op @{ op = 'send'; name = $t; text = $k } | Out-Null }
        }
      }
    }
    'capture-pane' {
      $t = Get-FlagValue $args2 '-t'
      $r = Invoke-Op @{ op = 'capture'; name = $t }
      if ($r.ok) { Write-Host $r.text -NoNewline; exit 0 }
      Write-Error $r.error; exit 1
    }
    'list-sessions' {
      $r = Invoke-Op @{ op = 'list' }
      foreach ($s in $r.sessions) {
        $alive = if ($s.alive) { 'alive' } else { 'exited' }
        Write-Host "$($s.name): $($s.bytes) bytes ($alive)"
      }
    }
    default { Show-Usage; exit 2 }
  }
}

function Get-FlagValue {
  param($arr, $flag)
  for ($i = 0; $i -lt $arr.Count; $i++) {
    if ($arr[$i] -eq $flag) { return $arr[$i + 1] }
  }
  return ''
}

function Show-Usage {
  Write-Host "psmux — tmux-style multiplexer for Chhmounh_V1 (PowerShell fallback)"
  Write-Host "usage: psmux.ps1 daemon | start | new-session -d -s NAME [ARGV...] |"
  Write-Host "       has-session -t NAME | send-keys -t NAME [-l] [--] KEY... |"
  Write-Host "       capture-pane -t NAME -p | list-sessions | kill-session -t NAME | kill-server"
}

Main
