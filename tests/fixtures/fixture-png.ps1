# Dot-sourced by make-fixtures.ps1 and make-lo-fixtures.ps1: writes the small
# two-bar PNG that the fixtures embed as their picture.
function New-FixturePng([string] $Path) {
    Add-Type -AssemblyName System.Drawing
    $bmp = New-Object System.Drawing.Bitmap 120, 60
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.Clear([System.Drawing.Color]::White)
    $g.FillRectangle([System.Drawing.Brushes]::SteelBlue, 10, 20, 20, 40)
    $g.FillRectangle([System.Drawing.Brushes]::Orange, 50, 5, 20, 55)
    $g.Dispose(); $bmp.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png); $bmp.Dispose()
}
