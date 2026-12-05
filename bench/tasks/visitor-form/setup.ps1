Remove-Item (Join-Path $PSScriptRoot '..\out\visitor.json') -ErrorAction SilentlyContinue
& (Join-Path $PSScriptRoot '..\start-app.ps1') (Join-Path $PSScriptRoot 'app.ps1') 'Visitor Sign-In'
