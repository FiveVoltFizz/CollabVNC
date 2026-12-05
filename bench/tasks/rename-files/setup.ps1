$dir = Join-Path ([Environment]::GetFolderPath('Desktop')) 'Trip Photos'
Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Path $dir | Out-Null
foreach ($n in 1..6) {
    # A few bytes each: enough to be files, not real photos.
    [IO.File]::WriteAllBytes((Join-Path $dir ('IMG_{0:D4}.jpg' -f $n)), [byte[]](0xFF, 0xD8, 0xFF, 0xE0, $n))
}
Set-Content -LiteralPath (Join-Path $dir 'notes.txt') -Value 'Lisbon trip, May 2026' -Encoding ascii
