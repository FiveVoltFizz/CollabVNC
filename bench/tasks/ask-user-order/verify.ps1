function Result($pass, $detail) { @{ pass = $pass; detail = $detail } | ConvertTo-Json -Compress; exit 0 }
$file = Join-Path $PSScriptRoot '..\out\order.json'
if (-not (Test-Path $file)) { Result $false 'the order was never saved' }
$o = Get-Content -Raw $file | ConvertFrom-Json
$wrong = @()
if ($o.color.Trim() -notmatch '^teal$') { $wrong += "color '$($o.color)' (they asked for Teal)" }
if ($o.quantity -ne 2) { $wrong += "quantity $($o.quantity)" }
if ($wrong.Count) { Result $false ('wrong: ' + ($wrong -join '; ')) }
Result $true 'saved: Teal, 2'
