# Contoso Notes Setup: a five-page wizard. Finish writes ..\out\install.json.
param([string]$Code = 'TEST-0000')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()
$out = Join-Path $PSScriptRoot '..\out\install.json'

$form = New-Object System.Windows.Forms.Form
$form.Text = 'Contoso Notes Setup'
$form.ClientSize = New-Object System.Drawing.Size(520, 360)
$form.StartPosition = 'CenterScreen'
$form.FormBorderStyle = 'FixedDialog'
$form.MaximizeBox = $false
$form.Font = New-Object System.Drawing.Font('Segoe UI', 10)

$title = New-Object System.Windows.Forms.Label
$title.Left = 20; $title.Top = 16; $title.Width = 480; $title.Height = 30
$title.Font = New-Object System.Drawing.Font('Segoe UI', 14)
$form.Controls.Add($title)

$pages = @()
function New-Page {
    $p = New-Object System.Windows.Forms.Panel
    $p.Left = 20; $p.Top = 56; $p.Width = 480; $p.Height = 230; $p.Visible = $false
    $form.Controls.Add($p)
    $script:pages += $p
    $p
}

# 1. Welcome
$welcome = New-Page
$w = New-Object System.Windows.Forms.Label
$w.Text = "This will install Contoso Notes 4.2 on your computer.`r`n`r`nClick Next to continue, or Cancel to exit Setup."
$w.Width = 470; $w.Height = 120
$welcome.Controls.Add($w)

# 2. License
$license = New-Page
$text = New-Object System.Windows.Forms.TextBox
$text.Multiline = $true; $text.ReadOnly = $true; $text.ScrollBars = 'Vertical'; $text.Width = 470; $text.Height = 140
$text.Text = (1..12 | ForEach-Object { "$_. The software is provided as is, without warranty of any kind. You may install it on any number of computers you own." }) -join "`r`n"
$license.Controls.Add($text)
$accept = New-Object System.Windows.Forms.RadioButton
$accept.Text = 'I accept the agreement'; $accept.Top = 155; $accept.Width = 300
$decline = New-Object System.Windows.Forms.RadioButton
$decline.Text = 'I do not accept the agreement'; $decline.Top = 185; $decline.Width = 300; $decline.Checked = $true
$license.Controls.AddRange(@($accept, $decline))

# 3. Folder
$folderPage = New-Page
$fl = New-Object System.Windows.Forms.Label
$fl.Text = 'Install Contoso Notes in this folder:'; $fl.Width = 470
$folder = New-Object System.Windows.Forms.TextBox
$folder.Text = 'C:\Program Files\Contoso Notes'; $folder.Top = 30; $folder.Width = 470
$folderPage.Controls.AddRange(@($fl, $folder))

# 4. Installing
$installing = New-Page
$il = New-Object System.Windows.Forms.Label
$il.Text = 'Installing Contoso Notes, please wait...'; $il.Width = 470
$bar = New-Object System.Windows.Forms.ProgressBar
$bar.Top = 40; $bar.Width = 470; $bar.Maximum = 100
$installing.Controls.AddRange(@($il, $bar))

# 5. Finished
$done = New-Page
$dl = New-Object System.Windows.Forms.Label
$dl.Width = 470; $dl.Height = 120

$done.Controls.Add($dl)

$back = New-Object System.Windows.Forms.Button
$back.Text = '< Back'; $back.Left = 236; $back.Top = 310; $back.Width = 84
$next = New-Object System.Windows.Forms.Button
$next.Left = 326; $next.Top = 310; $next.Width = 84
$cancel = New-Object System.Windows.Forms.Button
$cancel.Text = 'Cancel'; $cancel.Left = 416; $cancel.Top = 310; $cancel.Width = 84
$form.Controls.AddRange(@($back, $next, $cancel))

$script:page = 0
$titles = @('Welcome to Contoso Notes Setup', 'License Agreement', 'Select Destination Folder', 'Installing', 'Setup Complete')
function Show-Page($n) {
    $script:page = $n
    for ($i = 0; $i -lt $pages.Count; $i++) { $pages[$i].Visible = ($i -eq $n) }
    $title.Text = $titles[$n]
    $back.Enabled = ($n -in 1, 2)
    $cancel.Enabled = ($n -lt 4)
    $next.Text = @('Next >', 'Next >', 'Install', 'Next >', 'Finish')[$n]
    $next.Enabled = switch ($n) { 1 { $accept.Checked } 3 { $false } default { $true } }
}
$accept.Add_CheckedChanged({ if ($script:page -eq 1) { $next.Enabled = $accept.Checked } })

$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 150
$timer.Add_Tick({
    # About 15 seconds in all, unevenly, like a real installer.
    $bar.Value = [Math]::Min(100, $bar.Value + (Get-Random -Minimum 0 -Maximum 3))
    if ($bar.Value -ge 100) {
        $timer.Stop()
        $dl.Text = "Contoso Notes is installed in $($folder.Text).`r`n`r`nYour activation code is: $Code`r`n`r`nClick Finish to exit Setup."
        Show-Page 4
    }
})

$next.Add_Click({
    switch ($script:page) {
        0 { Show-Page 1 }
        1 { Show-Page 2 }
        2 {
            if (-not $folder.Text.Trim()) { return }
            Show-Page 3
            $timer.Start()
        }
        4 {
            New-Item -ItemType Directory -Force -Path (Split-Path $out) | Out-Null
            @{ folder = $folder.Text; accepted = $accept.Checked; finished = $true } | ConvertTo-Json | Set-Content -Path $out -Encoding utf8
            $form.Close()
        }
    }
})
$back.Add_Click({ if ($script:page -gt 0) { Show-Page ($script:page - 1) } })
$cancel.Add_Click({ $form.Close() })
Show-Page 0
[void]$form.ShowDialog()
