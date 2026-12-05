# Runs inside Windows Sandbox when it logs on (the .wsb's LogonCommand):
# start collabvnc-server with MCP, commands and a trace, and tell the host
# where to find it through the shared run folder (C:\bench\run).
$ErrorActionPreference = 'Continue'
$run = 'C:\bench\run'
$exe = 'C:\collabvnc\collabvnc-server.exe'
$data = 'C:\bench\data'

# The sandbox is thrown away afterwards: let the host in.
netsh advfirewall set allprofiles state off | Out-Null

& $exe --mcp-token --data-dir $data | Set-Content -Path "$run\token.txt" -Encoding ascii
Start-Process -FilePath $exe -WindowStyle Hidden `
    -ArgumentList @('--mcp', '--allow-commands', '--data-dir', $data, '--mcp-trace', "$run\trace.jsonl") `
    -RedirectStandardOutput "$run\server.log" -RedirectStandardError "$run\server.err.log"

$ip = Get-NetIPAddress -AddressFamily IPv4 |
    Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' } |
    Select-Object -First 1 -ExpandProperty IPAddress
Set-Content -Path "$run\ip.txt" -Value $ip -Encoding ascii
Set-Content -Path "$run\ready.txt" -Value (Get-Date -Format o) -Encoding ascii
