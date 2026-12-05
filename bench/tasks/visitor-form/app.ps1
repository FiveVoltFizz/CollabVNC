# Visitor Sign-In: a small WinForms form. "Sign in" writes ..\out\visitor.json.
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()
$out = Join-Path $PSScriptRoot '..\out\visitor.json'

$form = New-Object System.Windows.Forms.Form
$form.Text = 'Visitor Sign-In'
$form.ClientSize = New-Object System.Drawing.Size(460, 330)
$form.StartPosition = 'CenterScreen'
$form.FormBorderStyle = 'FixedDialog'
$form.MaximizeBox = $false
$form.Font = New-Object System.Drawing.Font('Segoe UI', 10)

function Add-Row($label, $control, $y) {
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $label; $l.Left = 20; $l.Top = $y + 3; $l.Width = 130
    $form.Controls.Add($l)
    $control.Left = 160; $control.Top = $y; $control.Width = 270
    $form.Controls.Add($control)
}

$name = New-Object System.Windows.Forms.TextBox
Add-Row 'Full name' $name 20
$company = New-Object System.Windows.Forms.TextBox
Add-Row 'Company' $company 60
$dept = New-Object System.Windows.Forms.ComboBox
$dept.DropDownStyle = 'DropDownList'
[void]$dept.Items.AddRange(@('Sales', 'Support', 'Engineering', 'Finance', 'Reception'))
$dept.SelectedIndex = 0
Add-Row 'Visiting' $dept 100

$group = New-Object System.Windows.Forms.GroupBox
$group.Text = 'Badge type'; $group.Left = 20; $group.Top = 140; $group.Width = 410; $group.Height = 60
$visitor = New-Object System.Windows.Forms.RadioButton
$visitor.Text = 'Visitor'; $visitor.Left = 15; $visitor.Top = 25; $visitor.Checked = $true
$contractor = New-Object System.Windows.Forms.RadioButton
$contractor.Text = 'Contractor'; $contractor.Left = 140; $contractor.Top = 25
$group.Controls.AddRange(@($visitor, $contractor))
$form.Controls.Add($group)

$safety = New-Object System.Windows.Forms.CheckBox
$safety.Text = 'I have read the safety rules'; $safety.Left = 20; $safety.Top = 215; $safety.Width = 300
$form.Controls.Add($safety)

$status = New-Object System.Windows.Forms.Label
$status.Left = 20; $status.Top = 290; $status.Width = 260; $status.ForeColor = 'DarkGreen'
$form.Controls.Add($status)

$signIn = New-Object System.Windows.Forms.Button
$signIn.Text = 'Sign in'; $signIn.Left = 330; $signIn.Top = 280; $signIn.Width = 100; $signIn.Height = 32
$signIn.Add_Click({
    if (-not $name.Text.Trim()) { $status.ForeColor = 'Firebrick'; $status.Text = 'Enter the full name.'; return }
    New-Item -ItemType Directory -Force -Path (Split-Path $out) | Out-Null
    @{
        name = $name.Text; company = $company.Text; department = [string]$dept.SelectedItem
        badge = $(if ($contractor.Checked) { 'Contractor' } else { 'Visitor' }); safety = $safety.Checked
    } | ConvertTo-Json | Set-Content -Path $out -Encoding utf8
    $status.ForeColor = 'DarkGreen'; $status.Text = 'Signed in: ' + $name.Text
})
$form.Controls.Add($signIn)
$form.AcceptButton = $signIn
[void]$form.ShowDialog()
