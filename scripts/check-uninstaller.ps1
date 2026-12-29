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
function Install-AndRun {
  Start-Process $Setup "/S" -Wait
  Wait-For { Test-Path $exe } "installed"
  Start-Process $exe "--hidden"
  Wait-For { (Test-Path "$dir\secret.key") -and (Test-Path "$dir\port") } "Sharere started"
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
# An update (the installer runs the old uninstaller this way) keeps everything.
Start-Process $Setup "/P /UPDATE" -Wait
Assert ((Get-FileHash "$dir\secret.key").Hash -eq $key) "an update keeps the key"
Start-Process $exe "--hidden"
Start-Sleep 5

Uninstall @("/DELETEAPPDATA")
$left = @(Get-ChildItem $dir -Force -ErrorAction SilentlyContinue | ForEach-Object Name)
Assert (($left -join ",") -eq "my own.txt") "only the user's own file is left (found: $($left -join ', '))"
Assert (-not (Test-Path $web)) "the web view's data is gone"
Remove-Item $dir -Recurse -Force
