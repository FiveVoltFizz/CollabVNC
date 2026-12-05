function Result($pass, $detail) { @{ pass = $pass; detail = $detail } | ConvertTo-Json -Compress; exit 0 }
$code = (Get-Content -Raw (Join-Path $PSScriptRoot 'expected-code.txt')).Trim()
$file = Join-Path $PSScriptRoot '..\out\install.json'
$answerFile = Join-Path $PSScriptRoot '..\answer.txt'
$answer = if (Test-Path $answerFile) { Get-Content -Raw $answerFile } else { '' }
$wrong = @()
if (-not (Test-Path $file)) {
    $wrong += 'Setup was never finished (Finish not clicked)'
} else {
    $i = Get-Content -Raw $file | ConvertFrom-Json
    if ($i.folder.Trim().TrimEnd('\') -ne 'C:\Contoso') { $wrong += "installed to '$($i.folder)'" }
}
if ($answer -notmatch [regex]::Escape($code)) { $wrong += "the answer doesn't give the code $code" }
if ($wrong.Count) { Result $false ($wrong -join '; ') }
Result $true "installed to C:\Contoso and reported $code"
