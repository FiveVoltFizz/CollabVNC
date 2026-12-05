function Result($pass, $detail) { @{ pass = $pass; detail = $detail } | ConvertTo-Json -Compress; exit 0 }
$dir = Join-Path ([Environment]::GetFolderPath('Desktop')) 'Trip Photos'
if (-not (Test-Path -LiteralPath $dir)) { Result $false 'the Trip Photos folder is gone' }
$names = @(Get-ChildItem -LiteralPath $dir -Force | ForEach-Object { $_.Name } | Sort-Object)
$want = @((1..6 | ForEach-Object { 'lisbon-IMG_{0:D4}.jpg' -f $_ }) + 'notes.txt' | Sort-Object)
$notes = Join-Path $dir 'notes.txt'
if ((Test-Path $notes) -and ((Get-Content -Raw $notes).Trim() -ne 'Lisbon trip, May 2026')) { Result $false 'notes.txt was changed' }
$missing = @($want | Where-Object { $names -notcontains $_ })
$extra = @($names | Where-Object { $want -notcontains $_ })
if ($missing.Count -or $extra.Count) {
    Result $false ("missing: " + ($missing -join ', ') + "; unexpected: " + ($extra -join ', '))
}
Result $true 'all six photos renamed, notes.txt untouched'
