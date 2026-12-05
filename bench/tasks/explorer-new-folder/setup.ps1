$desktop = [Environment]::GetFolderPath('Desktop')
Remove-Item -LiteralPath (Join-Path $desktop 'Reports 2026') -Recurse -Force -ErrorAction SilentlyContinue
