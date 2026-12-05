function Result($pass, $detail) { @{ pass = $pass; detail = $detail } | ConvertTo-Json -Compress; exit 0 }
$key = Get-Item -Path 'HKCU:\Software\CollabBench' -ErrorAction SilentlyContinue
if (-not $key) { Result $false 'the CollabBench key is gone' }
if ($key.GetValueNames() -notcontains 'Mode') {
    Result $false ('no Mode value; the key has: ' + (($key.GetValueNames() | Where-Object { $_ }) -join ', '))
}
$kind = $key.GetValueKind('Mode')
$data = $key.GetValue('Mode')
if ($kind -ne 'String') { Result $false "Mode is a $kind value, not a string" }
if ($data -ne 'benchmark') { Result $false "Mode is '$data'" }
Result $true 'Mode = benchmark (REG_SZ)'
