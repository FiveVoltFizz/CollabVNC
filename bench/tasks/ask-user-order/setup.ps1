Remove-Item (Join-Path $PSScriptRoot '..\out\order.json') -ErrorAction SilentlyContinue
& (Join-Path $PSScriptRoot '..\start-app.ps1') (Join-Path $PSScriptRoot 'app.ps1') 'Order'
