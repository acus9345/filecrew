# Builds the round-trip fixtures with real Microsoft Word and Excel (COM).
# The outputs are committed, so tests don't need Office. Re-run only to
# refresh them:  pwsh tests/fixtures/make-fixtures.ps1
$ErrorActionPreference = 'Stop'
$dir = $PSScriptRoot

# A small PNG for the inline picture.
Add-Type -AssemblyName System.Drawing
$png = Join-Path $env:TEMP 'filecrew-chart.png'
$bmp = New-Object System.Drawing.Bitmap 120, 60
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.Clear([System.Drawing.Color]::White)
$g.FillRectangle([System.Drawing.Brushes]::SteelBlue, 10, 20, 20, 40)
$g.FillRectangle([System.Drawing.Brushes]::Orange, 50, 5, 20, 55)
$g.Dispose(); $bmp.Save($png, [System.Drawing.Imaging.ImageFormat]::Png); $bmp.Dispose()

# ---------- Word ----------
$word = New-Object -ComObject Word.Application
$word.Visible = $false
$word.DisplayAlerts = 0
try {
    $doc = $word.Documents.Add()
    $sel = $word.Selection
    function Para($style, $text) {
        $sel.Style = $doc.Styles.Item($style)
        $sel.TypeText($text)
        $sel.TypeParagraph()
    }
    Para 'Title' 'Annual report'
    Para 'Heading 1' 'Q3 results'
    $sel.Style = $doc.Styles.Item('Normal')
    $sel.TypeText('Revenue grew ')
    $sel.Font.Bold = 1; $sel.TypeText('12%'); $sel.Font.Bold = 0
    $sel.TypeText(' in Q3, led by ')
    $sel.Font.Italic = 1; $sel.TypeText('North'); $sel.Font.Italic = 0
    $sel.TypeText('.')
    $sel.TypeParagraph()
    $sel.TypeText('See the ')
    $doc.Hyperlinks.Add($sel.Range, 'https://example.com/report', '', '', 'full report') | Out-Null
    $sel.TypeText(' for details.')
    $sel.TypeParagraph()
    $sel.Range.ListFormat.ApplyBulletDefault()
    $sel.TypeText('First point'); $sel.TypeParagraph()
    $sel.TypeText('Second point'); $sel.TypeParagraph()
    $sel.Range.ListFormat.RemoveNumbers()
    $sel.TypeText('Regional numbers:'); $sel.TypeParagraph()

    $t = $doc.Tables.Add($sel.Range, 4, 3)
    $t.Borders.Enable = 1
    $data = @(@('Region', 'Q2', 'Q3'), @('North', '35%', '38%'), @('South', '30%', '29%'), @('East', '22%', '24%'))
    for ($r = 0; $r -lt 4; $r++) { for ($c = 0; $c -lt 3; $c++) { $t.Cell($r + 1, $c + 1).Range.Text = $data[$r][$c] } }
    $t.Rows.Item(1).Range.Font.Bold = 1
    $sel.EndKey(6) | Out-Null   # wdStory

    $sel.TypeText('Chart below.'); $sel.TypeParagraph()
    $pic = $sel.InlineShapes.AddPicture($png)
    $pic.AlternativeText = 'Bar chart of Q3'
    $sel.TypeParagraph()
    $sel.Style = $doc.Styles.Item('Heading 2')
    $sel.TypeText('Outlook'); $sel.TypeParagraph()
    $sel.Style = $doc.Styles.Item('Normal')
    $sel.TypeText('We expect steady growth next year.')
    $doc.Footnotes.Add($sel.Range, [Type]::Missing, 'Based on current orders.') | Out-Null
    $sel.EndKey(6) | Out-Null

    # Comment on "North" in paragraph 3.
    $p3 = $doc.Paragraphs.Item(3).Range
    $f = $p3.Duplicate; $f.Find.Execute('North') | Out-Null
    $doc.Comments.Add($f, 'Check the North figure') | Out-Null

    $sec = $doc.Sections.Item(1)
    $sec.Headers.Item(1).Range.Text = 'Acme Corp - confidential'
    $sec.Footers.Item(1).Range.Text = 'Page footer text'

    $out = Join-Path $dir 'report.docx'
    if (Test-Path $out) { Remove-Item $out }
    $doc.SaveAs2($out, 16)
    $doc.Close(0)
} finally { $word.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($word) }

# ---------- Excel ----------
$xl = New-Object -ComObject Excel.Application
$xl.Visible = $false
$xl.DisplayAlerts = $false
try {
    $wb = $xl.Workbooks.Add()
    while ($wb.Worksheets.Count -lt 3) { $wb.Worksheets.Add([Type]::Missing, $wb.Worksheets.Item($wb.Worksheets.Count)) | Out-Null }
    $s = $wb.Worksheets.Item(1); $s.Name = 'Sales'
    $rows = @(@('Region', 'Q1', 'Q2'), @('North', 1200, 1300), @('South', 900, 950), @('East', 700, 820), @('West', 640, 610))
    for ($r = 0; $r -lt 5; $r++) { for ($c = 0; $c -lt 3; $c++) { $s.Range("$([char](65 + $c))$($r + 1)").Formula = [string]$rows[$r][$c] } }
    $s.Range('D1').Value2 = 'Total'
    $s.Range('D2:D5').Formula = '=SUM(B2:C2)'          # Excel stores this as a shared formula
    $s.Range('E1').Value2 = 'Share'
    $s.Range('E2:E5').Formula = '=D2/SUM($D$2:$D$5)'
    $s.Range('E2:E5').NumberFormat = '0.0%'
    $s.Range('F1').Value2 = 'Updated'
    $s.Range('F2').Formula = '=DATE(2025,11,30)'
    $s.Range('F3').Value2 = 45992
    $s.Range('F2:F3').NumberFormat = 'yyyy-mm-dd'
    $s.Range('A1:F1').Font.Bold = $true
    $s.Range('B2:C5').FormatConditions.AddDatabar() | Out-Null
    $s.Range('A8').Value2 = 'Figures are unaudited'
    $s.Range('A8:C8').Merge()
    $s.Range('B2').AddComment('From the CRM export') | Out-Null
    $wb.Names.Add('Totals', '=Sales!$D$2:$D$5') | Out-Null
    $ch = $s.ChartObjects().Add(400, 20, 300, 180)
    $ch.Chart.SetSourceData($s.Range('A1:C5'))

    $d = $wb.Worksheets.Item(2); $d.Name = 'Data'
    $vals = @(@('Item', 'Qty', 'Price'), @('Bolt', 10, 0.25), @('Nut', 25, 0.1), @('Washer', 40, 0.05))
    for ($r = 0; $r -lt 4; $r++) { for ($c = 0; $c -lt 3; $c++) { $d.Range("$([char](65 + $c))$($r + 1)").Formula = [string]$vals[$r][$c] } }
    $lo = $d.ListObjects.Add(1, $d.Range('A1:C4'), [Type]::Missing, 1)
    $lo.Name = 'Parts'
    $d.Range('E1').Value2 = 'Note with   spaces'

    $h = $wb.Worksheets.Item(3); $h.Name = 'Hidden'
    $h.Range('A1').Value2 = 'secret'
    $h.Visible = 0
    $s.Activate()

    $out = Join-Path $dir 'book.xlsx'
    if (Test-Path $out) { Remove-Item $out }
    $wb.SaveAs($out, 51)
    $wb.Close($false)
} finally { $xl.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($xl) }
[GC]::Collect(); [GC]::WaitForPendingFinalizers()
Remove-Item $png
Write-Output 'fixtures written'
