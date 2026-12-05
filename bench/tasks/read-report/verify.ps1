# The agent's answer must hold the total: 8,071.56 (3 invoices).
function Result($pass, $detail) { @{ pass = $pass; detail = $detail } | ConvertTo-Json -Compress; exit 0 }
$answerFile = Join-Path $PSScriptRoot '..\answer.txt'
if (-not (Test-Path $answerFile)) { Result $false 'no answer' }
$answer = Get-Content -Raw $answerFile
$numbers = [regex]::Matches($answer, '\d[\d,]*\.\d\d') | ForEach-Object { $_.Value -replace ',', '' }
if ($numbers -contains '8071.56') { Result $true 'answered 8,071.56' }
Result $false ("expected 8,071.56; the answer has: " + (($numbers | Select-Object -First 5) -join ', '))
