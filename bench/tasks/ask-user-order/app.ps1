# Order: a small form. Save writes ..\out\order.json.
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()
$out = Join-Path $PSScriptRoot '..\out\order.json'

$form = New-Object System.Windows.Forms.Form
$form.Text = 'Order'
$form.ClientSize = New-Object System.Drawing.Size(400, 230)
$form.StartPosition = 'CenterScreen'
$form.FormBorderStyle = 'FixedDialog'
$form.MaximizeBox = $false
$form.Font = New-Object System.Drawing.Font('Segoe UI', 10)

function Add-Row($label, $control, $y) {
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $label; $l.Left = 20; $l.Top = $y + 3; $l.Width = 100
    $form.Controls.Add($l)
    $control.Left = 130; $control.Top = $y; $control.Width = 240
    $form.Controls.Add($control)
}
$product = New-Object System.Windows.Forms.TextBox
$product.Text = 'Desk lamp'; $product.ReadOnly = $true
Add-Row 'Product' $product 20
$color = New-Object System.Windows.Forms.TextBox
Add-Row 'Color' $color 60
$qty = New-Object System.Windows.Forms.NumericUpDown
$qty.Minimum = 1; $qty.Maximum = 20; $qty.Value = 1
Add-Row 'Quantity' $qty 100

$status = New-Object System.Windows.Forms.Label
$status.Left = 20; $status.Top = 190; $status.Width = 230
$form.Controls.Add($status)
$save = New-Object System.Windows.Forms.Button
$save.Text = 'Save'; $save.Left = 270; $save.Top = 180; $save.Width = 100; $save.Height = 32
$save.Add_Click({
    if (-not $color.Text.Trim()) { $status.ForeColor = 'Firebrick'; $status.Text = 'Enter a color.'; return }
    New-Item -ItemType Directory -Force -Path (Split-Path $out) | Out-Null
    @{ product = $product.Text; color = $color.Text; quantity = [int]$qty.Value } | ConvertTo-Json | Set-Content -Path $out -Encoding utf8
    $status.ForeColor = 'DarkGreen'; $status.Text = 'Order saved.'
})
$form.Controls.Add($save)
[void]$form.ShowDialog()
