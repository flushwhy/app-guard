param(
  [string] $EnginePath
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $EnginePath) {
  $EnginePath = Join-Path $root '_build/default/bin/app_guard_events.exe'
  if (-not (Test-Path $EnginePath)) {
    $EnginePath = Join-Path $root '_build/default/bin/app_guard.exe'
  }
}
if (-not (Test-Path $EnginePath)) { throw "engine not found: $EnginePath" }

$work = Join-Path $root 'test/tmp'
New-Item -ItemType Directory -Force -Path $work | Out-Null
$leakySrc = Join-Path $root 'test/leaky.rs'
$leaky = Join-Path $work 'ag-test-leaky.exe'
$name = 'ag-test-leaky.exe'
$script:Failed = $false

function Stop-TestProcesses {
  Get-CimInstance Win32_Process | Where-Object {
    $_.Name -eq $name -or
    ($_.CommandLine -and $_.CommandLine -like '*app-guard-test-stop-*')
  } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
}

function Wait-ForEvent {
  param([string] $File, [string] $Pattern, [int] $Seconds)
  $deadline = (Get-Date).AddSeconds($Seconds)
  while ((Get-Date) -lt $deadline) {
    if (Test-Path $File) {
      $text = Get-Content $File -Raw
      if ($text -match $Pattern) { return $true }
    }
    Start-Sleep -Milliseconds 200
  }
  return $false
}

function Invoke-AdaptiveTest {
  param([bool] $AutoRestart)

  $mode = if ($AutoRestart) { 'restart' } else { 'trim' }
  Write-Host "== adaptive $mode =="
  Stop-TestProcesses

  & rustc -O -o $leaky $leakySrc
  if ($LASTEXITCODE -ne 0) { throw 'could not build test/leaky.rs' }

  $stop = Join-Path $work ("app-guard-test-stop-{0}.txt" -f [guid]::NewGuid().ToString('N'))
  $out = Join-Path $work "adaptive-$mode-out.txt"
  $err = Join-Path $work "adaptive-$mode-err.txt"
  Remove-Item $stop, $out, $err -ErrorAction SilentlyContinue

  $victim = Start-Process -FilePath $leaky -ArgumentList @('5', '400') -PassThru -WindowStyle Hidden
  Start-Sleep -Seconds 1
  $initialPid = $victim.Id

  $args = @(
    '--events', '--every', '1', '--for', '2',
    '--adaptive', '--attach-name', $name,
    '--baseline', '10', '--growth-mb', '10', '--trend-mb', '5',
    '--warmup', '2', '--cooldown', '5',
    '--stop-file', $stop
  )
  if ($AutoRestart) {
    $args += @('--auto-restart', '--restart-command', $leaky)
  }

  $engine = Start-Process -FilePath $EnginePath -ArgumentList $args `
    -RedirectStandardOutput $out -RedirectStandardError $err -PassThru -WindowStyle Hidden

  $actionPattern = if ($AutoRestart) { 'AG\|restart\|.*leak-shaped growth' } else { 'AG\|trim\|.*leak-shaped growth' }
  $ok = (Wait-ForEvent $out 'AG\|start\|attached' 10) -and
        (Wait-ForEvent $out 'AG\|baseline\|learned baseline' 10) -and
        (Wait-ForEvent $out 'AG\|status\|ram=[0-9]+ baseline=[0-9]+ trend=(flat|rising|spike)' 10) -and
        (Wait-ForEvent $out 'AG\|status\|.*trend=rising' 25) -and
        (Wait-ForEvent $out $actionPattern 25)
  if (-not $ok) { $script:Failed = $true; Write-Host 'FAIL: expected events were not emitted' }

  if ($AutoRestart -and $ok) {
    if (-not (Wait-ForEvent $out 'AG\|start\|restarted .*saved command' 15)) {
      $script:Failed = $true
      Write-Host 'FAIL: no restart-from-saved-command event'
    } else {
      Start-Sleep -Milliseconds 800
      $current = Get-CimInstance Win32_Process -Filter "Name = '$name'" | Select-Object -First 1
      if (-not $current -or $current.ProcessId -eq $initialPid) {
        $script:Failed = $true
        Write-Host "FAIL: victim was not replaced (old=$initialPid new=$($current.ProcessId))"
      } else {
        Write-Host "PASS: victim restarted, pid $initialPid -> $($current.ProcessId)"
      }
    }
  }

  Set-Content -Path $stop -Value 'stop'
  try { $engine | Wait-Process -Timeout 15 -ErrorAction Stop } catch {}
  if (-not $engine.HasExited) {
    $script:Failed = $true
    Write-Host 'FAIL: engine did not exit on stop file'
    Stop-Process -Id $engine.Id -Force -ErrorAction SilentlyContinue
  }
  Start-Sleep -Milliseconds 800
  if (Get-CimInstance Win32_Process -Filter "Name = '$name'") {
    $script:Failed = $true
    Write-Host 'FAIL: victim was left running after engine shutdown'
  }

  Write-Host '-- engine events --'
  if (Test-Path $out) { Get-Content $out | Select-String '^AG\|' }
  if (Test-Path $err) { Get-Content $err | Select-Object -First 10 }
}

try {
  Invoke-AdaptiveTest -AutoRestart $false
  Invoke-AdaptiveTest -AutoRestart $true
} finally {
  Stop-TestProcesses
}

if ($script:Failed) {
  Write-Host 'ADAPTIVE TESTS FAILED'
  exit 1
}
Write-Host 'ADAPTIVE TESTS PASSED'