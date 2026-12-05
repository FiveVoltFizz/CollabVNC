# Shared by the tasks' setups: start a WinForms test app (a PowerShell
# script) with no console window, and wait until its window is up.
param([string]$Script, [string]$Title, [string[]]$AppArgs = @())
$argList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-WindowStyle', 'Hidden', '-File', "`"$Script`"") + $AppArgs
Start-Process powershell.exe -ArgumentList $argList | Out-Null
$deadline = (Get-Date).AddSeconds(20)
while ((Get-Date) -lt $deadline) {
    if (Get-Process powershell -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowTitle -eq $Title }) { exit 0 }
    Start-Sleep -Milliseconds 250
}
Write-Error "the '$Title' window didn't open"
exit 1
