function Result($pass, $detail) { @{ pass = $pass; detail = $detail } | ConvertTo-Json -Compress; exit 0 }
$dir = Join-Path ([Environment]::GetFolderPath('Desktop')) 'Reports 2026'
if (-not (Test-Path -LiteralPath $dir -PathType Container)) { Result $false 'no "Reports 2026" folder on the Desktop' }
$items = @(Get-ChildItem -LiteralPath $dir -Force)
$names = ($items | ForEach-Object { $_.Name }) -join ', '
$file = Join-Path $dir 'summary.txt'
if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { Result $false "no summary.txt in it (it has: $names)" }
if ((Get-Item -LiteralPath $file).Length -ne 0) { Result $false 'summary.txt is not empty' }
if ($items.Count -ne 1) { Result $false "more than summary.txt in it: $names" }
Result $true 'the folder holds an empty summary.txt'
