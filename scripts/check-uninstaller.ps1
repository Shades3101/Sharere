# Installs Sharere, runs it, and checks what its uninstaller leaves behind.
# For throwaway machines (GitHub's): it deletes Sharere's data.
#
#   scripts/check-uninstaller.ps1 path\to\Sharere_x.y.z_x64-setup.exe
param([Parameter(Mandatory)][string]$Setup)
$ErrorActionPreference = "Stop"
if (-not $env:GITHUB_ACTIONS) { throw "This deletes Sharere's data; it only runs on GitHub's machines." }

$dir = Join-Path $env:LOCALAPPDATA "Sharere"
$web = Join-Path $env:LOCALAPPDATA "app.sharere.desktop"
$exe = Join-Path $dir "Sharere.exe"
$mine = Join-Path $dir "my own.txt"

function Wait-For([scriptblock]$Test, [string]$What) {
  foreach ($i in 1..60) { if (& $Test) { return }; Start-Sleep 1 }
  Get-ChildItem $dir -Recurse -ErrorAction SilentlyContinue | ForEach-Object FullName
  throw "timed out: $What"
}
function Assert([bool]$Ok, [string]$What) {
  if (-not $Ok) {
    Get-ChildItem $dir -Recurse -ErrorAction SilentlyContinue | ForEach-Object FullName
    throw "FAILED: $What"
  }
  Write-Host "ok: $What"
}
# How often the log says Sharere started (0 before there is a log).
function Get-Starts {
  if (-not (Test-Path "$dir\logs")) { return 0 }
  @(Get-ChildItem "$dir\logs" -Filter "sharere.log.*" | Select-String -Pattern "node started").Count
}
function Install-AndRun {
  Start-Process $Setup "/S" -Wait
  Wait-For { Test-Path $exe } "installed"
  # The key may be there from before: wait for this start's log line.
  $before = Get-Starts
  Start-Process $exe "--hidden"
  Wait-For { (Get-Starts) -gt $before } "Sharere started"
  Set-Content $mine "keep"
}
# Like Settings > Remove Sharere: the app is still running when it starts.
function Uninstall([string[]]$More) {
  Start-Process "$dir\uninstall.exe" (@("/P") + $More)
  Wait-For { -not (Test-Path $exe) -and -not (Test-Path "$dir\uninstall.exe") } "uninstalled"
  Start-Sleep 5
}

Install-AndRun
$key = (Get-FileHash "$dir\secret.key").Hash
Uninstall @()
Assert ((Test-Path "$dir\secret.key") -and (Get-FileHash "$dir\secret.key").Hash -eq $key) "without the box ticked, the key stays"

Install-AndRun
Assert ((Get-FileHash "$dir\secret.key").Hash -eq $key) "installed again, it's the same device"
Set-Content "$dir\logs\not sharere's.txt" "keep"
# An update keeps everything.
Start-Process $Setup "/P /UPDATE" -Wait
Assert ((Get-FileHash "$dir\secret.key").Hash -eq $key) "an update keeps the key"
# So does the uninstaller when it runs for an update, whatever it's told.
Uninstall @("/UPDATE", "/DELETEAPPDATA")
Assert ((Test-Path "$dir\secret.key") -and (Get-FileHash "$dir\secret.key").Hash -eq $key) "uninstalling for an update keeps the key"

# What the web view still runs and keeps, for when this fails.
function Show-Web([string]$When) {
  $procs = @(Get-CimInstance Win32_Process | Where-Object { $_.Name -eq "Sharere.exe" -or $_.Name -like "uninst*" -or $_.Name -like "Un_*" -or "$($_.CommandLine)" -like "*app.sharere.desktop*" })
  $files = @(Get-ChildItem $web -Recurse -Force -ErrorAction SilentlyContinue)
  Write-Host "$When`: $($files.Count) left, $($procs.Count) processes"
  $procs | ForEach-Object { Write-Host "  $($_.ProcessId) (parent $($_.ParentProcessId)) $($_.Name) $(("$($_.CommandLine)" -split ' ' | Where-Object { $_ -like '--type=*' }) -join ' ')" }
  $files | Select-Object -First 8 | ForEach-Object { Write-Host "  $($_.FullName)" }
}
# With the window open, so the web view's processes are still running. More
# than once: what they do while closing depends on timing.
foreach ($round in 1..5) {
  Start-Process $Setup "/S" -Wait
  Wait-For { Test-Path $exe } "installed"
  Start-Process $exe
  Wait-For { Test-Path "$web\EBWebView" } "the window opened"
  Start-Sleep (2 * $round)
  Show-Web "before"
  Uninstall @("/DELETEAPPDATA")
  # The uninstaller itself takes up to 20 seconds for this.
  Start-Sleep 20
  Show-Web "after"
  $left = @(Get-ChildItem $dir -Recurse -File -Force -ErrorAction SilentlyContinue | ForEach-Object Name | Sort-Object)
  Assert (($left -join ",") -eq "my own.txt,not sharere's.txt") "round $round`: only the user's own files are left (found: $($left -join ', '))"
  Assert (-not (Test-Path $web)) "round $round`: the web view's data is gone"
}
Remove-Item $dir -Recurse -Force
