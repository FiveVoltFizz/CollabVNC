# Preferences: a dialog with tabs. OK and Apply write ..\out\prefs.json.
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()
$out = Join-Path $PSScriptRoot '..\out\prefs.json'

$form = New-Object System.Windows.Forms.Form
$form.Text = 'Preferences'
$form.ClientSize = New-Object System.Drawing.Size(480, 360)
$form.StartPosition = 'CenterScreen'
$form.FormBorderStyle = 'FixedDialog'
$form.MaximizeBox = $false; $form.MinimizeBox = $false
$form.Font = New-Object System.Drawing.Font('Segoe UI', 10)

$tabs = New-Object System.Windows.Forms.TabControl
$tabs.Left = 12; $tabs.Top = 12; $tabs.Width = 456; $tabs.Height = 290
$form.Controls.Add($tabs)

function New-Tab($text) {
    $t = New-Object System.Windows.Forms.TabPage
    $t.Text = $text
    [void]$tabs.TabPages.Add($t)
    $t
}
function Add-Row($tab, $label, $control, $y) {
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $label; $l.Left = 16; $l.Top = $y + 3; $l.Width = 170
    $tab.Controls.Add($l)
    $control.Left = 200; $control.Top = $y; $control.Width = 220
    $tab.Controls.Add($control)
}

$general = New-Tab 'General'
$displayName = New-Object System.Windows.Forms.TextBox
$displayName.Text = 'Workstation 7'
Add-Row $general 'Display name' $displayName 20
$startup = New-Object System.Windows.Forms.CheckBox
$startup.Text = 'Start with Windows'; $startup.Checked = $true; $startup.Left = 16; $startup.Top = 60; $startup.Width = 300
$general.Controls.Add($startup)
$updates = New-Object System.Windows.Forms.CheckBox
$updates.Text = 'Check for updates automatically'; $updates.Checked = $true; $updates.Left = 16; $updates.Top = 90; $updates.Width = 300
$general.Controls.Add($updates)

$network = New-Tab 'Network'
$proxy = New-Object System.Windows.Forms.TextBox
$proxy.Text = 'proxy.corp.example:8080'
Add-Row $network 'Proxy server' $proxy 20
$timeout = New-Object System.Windows.Forms.NumericUpDown
$timeout.Minimum = 1; $timeout.Maximum = 600; $timeout.Value = 30
Add-Row $network 'Timeout (seconds)' $timeout 60

$advanced = New-Tab 'Advanced'
$cache = New-Object System.Windows.Forms.NumericUpDown
$cache.Minimum = 64; $cache.Maximum = 65536; $cache.Increment = 64; $cache.Value = 256
Add-Row $advanced 'Cache size (MB)' $cache 20
$log = New-Object System.Windows.Forms.ComboBox
$log.DropDownStyle = 'DropDownList'
[void]$log.Items.AddRange(@('Error', 'Warning', 'Info', 'Debug', 'Trace'))
$log.SelectedItem = 'Info'
Add-Row $advanced 'Log level' $log 60
$usage = New-Object System.Windows.Forms.CheckBox
$usage.Text = 'Send usage data to help improve the product'; $usage.Checked = $true; $usage.Left = 16; $usage.Top = 105; $usage.Width = 400
$advanced.Controls.Add($usage)

function Save {
    New-Item -ItemType Directory -Force -Path (Split-Path $out) | Out-Null
    @{
        displayName = $displayName.Text; startWithWindows = $startup.Checked; autoUpdate = $updates.Checked
        proxy = $proxy.Text; timeoutSeconds = [int]$timeout.Value
        cacheMB = [int]$cache.Value; logLevel = [string]$log.SelectedItem; sendUsage = $usage.Checked
    } | ConvertTo-Json | Set-Content -Path $out -Encoding utf8
}

$ok = New-Object System.Windows.Forms.Button
$ok.Text = 'OK'; $ok.Left = 210; $ok.Top = 316; $ok.Width = 80
$ok.Add_Click({ Save; $form.Close() })
$cancel = New-Object System.Windows.Forms.Button
$cancel.Text = 'Cancel'; $cancel.Left = 298; $cancel.Top = 316; $cancel.Width = 80
$cancel.Add_Click({ $form.Close() })
$apply = New-Object System.Windows.Forms.Button
$apply.Text = 'Apply'; $apply.Left = 386; $apply.Top = 316; $apply.Width = 80
$apply.Add_Click({ Save })
$form.Controls.AddRange(@($ok, $cancel, $apply))
$form.CancelButton = $cancel
[void]$form.ShowDialog()
