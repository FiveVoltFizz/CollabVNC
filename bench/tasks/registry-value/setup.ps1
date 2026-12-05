New-Item -Path 'HKCU:\Software\CollabBench' -Force | Out-Null
Remove-ItemProperty -Path 'HKCU:\Software\CollabBench' -Name 'Mode' -ErrorAction SilentlyContinue
# Registry Editor opens where it was last: start it somewhere else.
Set-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Applets\Regedit' -Name 'LastKey' -Value 'Computer' -ErrorAction SilentlyContinue
