function Result($pass, $detail) { @{ pass = $pass; detail = $detail } | ConvertTo-Json -Compress; exit 0 }
$file = Join-Path $PSScriptRoot '..\out\visitor.json'
if (-not (Test-Path $file)) { Result $false 'nobody was signed in (the form was never submitted)' }
$v = Get-Content -Raw $file | ConvertFrom-Json
$wrong = @()
if ($v.name.Trim() -ne 'Dana Whitfield') { $wrong += "name '$($v.name)'" }
if ($v.company.Trim() -ne 'Northwind Traders') { $wrong += "company '$($v.company)'" }
if ($v.department -ne 'Engineering') { $wrong += "department '$($v.department)'" }
if ($v.badge -ne 'Contractor') { $wrong += "badge '$($v.badge)'" }
if (-not $v.safety) { $wrong += 'safety box not ticked' }
if ($wrong.Count) { Result $false ('wrong: ' + ($wrong -join '; ')) }
Result $true 'signed in with every field right'
