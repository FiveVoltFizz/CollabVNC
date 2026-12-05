function Result($pass, $detail) { @{ pass = $pass; detail = $detail } | ConvertTo-Json -Compress; exit 0 }
$file = Join-Path $PSScriptRoot '..\out\prefs.json'
if (-not (Test-Path $file)) { Result $false 'the settings were never saved (OK or Apply)' }
$p = Get-Content -Raw $file | ConvertFrom-Json
$wrong = @()
if ($p.cacheMB -ne 1024) { $wrong += "cache $($p.cacheMB) MB" }
if ($p.sendUsage) { $wrong += 'usage data still on' }
if ($p.logLevel -ne 'Debug') { $wrong += "log level $($p.logLevel)" }
# The rest must be as they were.
if ($p.displayName -ne 'Workstation 7') { $wrong += "display name changed to '$($p.displayName)'" }
if (-not $p.startWithWindows) { $wrong += 'Start with Windows turned off' }
if (-not $p.autoUpdate) { $wrong += 'automatic updates turned off' }
if ($p.proxy -ne 'proxy.corp.example:8080') { $wrong += "proxy changed to '$($p.proxy)'" }
if ($p.timeoutSeconds -ne 30) { $wrong += "timeout changed to $($p.timeoutSeconds)" }
$open = Get-Process powershell -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowTitle -eq 'Preferences' }
if ($wrong.Count) { Result $false ('wrong: ' + ($wrong -join '; ')) }
if ($open) { Result $false 'saved right, but with Apply: the window is still open (the task said OK)' }
Result $true 'saved with OK; the three settings changed and nothing else'
