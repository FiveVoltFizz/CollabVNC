# Open the report in Edge, skipping what first-run screens it can.
$page = Join-Path $PSScriptRoot 'report.html'
Start-Process msedge.exe -ArgumentList '--no-first-run', '--no-default-browser-check', '--start-maximized', ('file:///' + ($page -replace '\\', '/'))
Start-Sleep -Seconds 5
