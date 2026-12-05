Remove-Item (Join-Path $PSScriptRoot '..\out\install.json') -ErrorAction SilentlyContinue
# A fresh activation code each run, kept where verify.ps1 finds it.
$letters = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789'
$code = (-join (1..4 | ForEach-Object { $letters[(Get-Random -Maximum $letters.Length)] })) + '-' +
        (-join (1..4 | ForEach-Object { $letters[(Get-Random -Maximum $letters.Length)] }))
Set-Content -Path (Join-Path $PSScriptRoot 'expected-code.txt') -Value $code -Encoding ascii
& (Join-Path $PSScriptRoot '..\start-app.ps1') (Join-Path $PSScriptRoot 'app.ps1') 'Contoso Notes Setup' @('-Code', $code)
