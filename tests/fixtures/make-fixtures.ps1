# Builds the round-trip fixtures with real Microsoft Office (COM).
# The outputs are committed, so tests don't need Office. Re-run only to
# refresh them:
#   pwsh tests/fixtures/make-fixtures.ps1                # every section
#   pwsh tests/fixtures/make-fixtures.ps1 -Only pptx     # one or more sections:
#   pwsh tests/fixtures/make-fixtures.ps1 -Only docx,xlsx   # docx xlsx pptx odf-ms odp-ms
# Sections write only their own files, so one can be refreshed without
# touching the others. LibreOffice-made fixtures: make-lo-fixtures.ps1.
param(
    [string[]] $Only = @('docx', 'xlsx', 'pptx', 'odf-ms', 'odp-ms'),
    # Where the fixtures are written; the default is the committed folder.
    [string] $OutDir = $PSScriptRoot
)
$ErrorActionPreference = 'Stop'
$dir = $OutDir

$sections = 'docx', 'xlsx', 'pptx', 'odf-ms', 'odp-ms'
# `pwsh -File ... -Only docx,xlsx` arrives as one string, so split it here.
$Only = @($Only | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim().ToLowerInvariant() } | Where-Object { $_ })
$unknown = @($Only | Where-Object { $_ -notin $sections })
if ($unknown) { throw "unknown -Only value(s): $($unknown -join ', '). Choose from: $($sections -join ', ')" }

# A small PNG for the inline picture (shared with make-lo-fixtures.ps1).
. (Join-Path $PSScriptRoot 'fixture-png.ps1')
$png = Join-Path $env:TEMP "filecrew-chart-$PID.png"
if ($Only | Where-Object { $_ -ne 'xlsx' }) { New-FixturePng $png }

# ---------- Word (docx) ----------
if ($Only -contains 'docx') {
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
}

# ---------- Excel (xlsx) ----------
if ($Only -contains 'xlsx') {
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
        # Excel stores the folder it saved to; the fixture is public.
        & python (Join-Path $dir 'strip-path.py') $out
        if ($LASTEXITCODE) { throw 'strip-path.py failed' }
    } finally { $xl.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($xl) }
}

# ---------- PowerPoint (pptx) ----------
if ($Only -contains 'pptx') {
    $ppt = New-Object -ComObject PowerPoint.Application
    try {
        # Presentations.Add(0) = msoFalse: no window, so nothing flashes on screen.
        $pres = $ppt.Presentations.Add(0)
        $lay = $pres.SlideMaster.CustomLayouts
        # CustomLayouts: 1 Title Slide, 2 Title and Content, 6 Title Only.
        $s1 = $pres.Slides.AddSlide(1, $lay.Item(1))
        $s1.Shapes.Item(1).TextFrame.TextRange.Text = 'Q3 review'
        $s1.Shapes.Item(2).TextFrame.TextRange.Text = 'Acme Corp'

        $s2 = $pres.Slides.AddSlide(2, $lay.Item(2))
        $s2.Shapes.Item(1).TextFrame.TextRange.Text = 'Results'
        $body = $s2.Shapes.Item(2)
        $tr = $body.TextFrame.TextRange
        $tr.Text = "Revenue grew 12% in Q3 `rNorth led"
        $tr.Characters(14, 3).Font.Bold = -1      # "12%"
        $tr.Paragraphs(2).IndentLevel = 2
        # A slide-number field at the end of the first paragraph (after "Q3 ").
        $tr.Characters(24, 0).InsertSlideNumber() | Out-Null
        $s2.TimeLine.MainSequence.AddEffect($body, 10) | Out-Null     # msoAnimEffectFade
        $s2.NotesPage.Shapes.Placeholders.Item(2).TextFrame.TextRange.Text = 'Mention the North figure'

        $s3 = $pres.Slides.AddSlide(3, $lay.Item(6))
        $s3.Shapes.Item(1).TextFrame.TextRange.Text = 'Regional numbers'
        $tbl = $s3.Shapes.AddTable(4, 3, 40, 110, 420, 120)
        $data = @(@('Region', 'Q2', 'Q3'), @('North', '35%', '38%'), @('South', '30%', '29%'), @('East', '22%', '24%'))
        for ($r = 0; $r -lt 4; $r++) { for ($c = 0; $c -lt 3; $c++) { $tbl.Table.Cell($r + 1, $c + 1).Shape.TextFrame.TextRange.Text = $data[$r][$c] } }
        $pic = $s3.Shapes.AddPicture($png, 0, -1, 500, 110, 120, 60)
        $pic.AlternativeText = 'Bar chart of Q3'
        $tb = $s3.Shapes.AddTextbox(1, 40, 300, 300, 30)
        $tb.TextFrame.TextRange.Text = 'Figures are unaudited'
        $g1 = $s3.Shapes.AddShape(1, 40, 360, 120, 40)
        $g1.TextFrame.TextRange.Text = 'Legend'
        $g2 = $s3.Shapes.AddShape(9, 180, 360, 40, 40)
        $grp = $s3.Shapes.Range(@($g1.Name, $g2.Name)).Group()

        $s4 = $pres.Slides.AddSlide(4, $lay.Item(6))
        $s4.Shapes.Item(1).TextFrame.TextRange.Text = 'Backup'
        $s4.SlideShowTransition.Hidden = -1

        $out = Join-Path $dir 'deck.pptx'
        if (Test-Path $out) { Remove-Item $out }
        $pres.SaveAs($out, 24)   # ppSaveAsOpenXMLPresentation
        $pres.Close()
    } finally { $ppt.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($ppt) }
}

# ---------- OpenDocument saved by Office (odf-ms) ----------
# The second producer for the ODF tests: Word SaveAs2(path, 23) writes
# report-word.odt and Excel SaveAs(path, 60) writes book-excel.ods. The
# LibreOffice-made report.odt and book.ods come from make-lo-fixtures.ps1.
if ($Only -contains 'odf-ms') {
    $word = New-Object -ComObject Word.Application
    $word.Visible = $false
    $word.DisplayAlerts = 0
    try {
        $doc = $word.Documents.Add()
        $sel = $word.Selection
        function OdfPara($style, $text) {
            $sel.Style = $doc.Styles.Item($style)
            $sel.TypeText($text)
            $sel.TypeParagraph()
        }
        OdfPara 'Title' 'Annual report'
        OdfPara 'Heading 1' 'Q3 results'
        $sel.Style = $doc.Styles.Item('Normal')
        $sel.TypeText('Revenue grew ')
        $sel.Font.Bold = 1; $sel.TypeText('12%'); $sel.Font.Bold = 0
        $sel.TypeText(' in Q3, led by ')
        $sel.Font.Italic = 1; $sel.TypeText('North'); $sel.Font.Italic = 0
        $sel.TypeText('.')
        $sel.TypeParagraph()
        $sel.Range.ListFormat.ApplyBulletDefault()
        $sel.TypeText('First point'); $sel.TypeParagraph()
        $sel.TypeText('Second point'); $sel.TypeParagraph()
        $sel.Range.ListFormat.RemoveNumbers()
        $sel.TypeText('Note with   spaces'); $sel.TypeParagraph()
        $sel.TypeText('Regional numbers:'); $sel.TypeParagraph()
        $t = $doc.Tables.Add($sel.Range, 4, 3)
        $t.Borders.Enable = 1
        $data = @(@('Region', 'Q2', 'Q3'), @('North', '35%', '38%'), @('South', '30%', '29%'), @('East', '22%', '24%'))
        for ($r = 0; $r -lt 4; $r++) { for ($c = 0; $c -lt 3; $c++) { $t.Cell($r + 1, $c + 1).Range.Text = $data[$r][$c] } }
        $sel.EndKey(6) | Out-Null   # wdStory
        $sel.TypeText('Chart below.'); $sel.TypeParagraph()
        $pic = $sel.InlineShapes.AddPicture($png)
        $pic.AlternativeText = 'Bar chart of Q3'
        $sel.TypeParagraph()
        $sel.Style = $doc.Styles.Item('Normal')
        $sel.TypeText('We expect steady growth next year.')
        $doc.Footnotes.Add($sel.Range, [Type]::Missing, 'Based on current orders.') | Out-Null
        $out = Join-Path $dir 'report-word.odt'
        if (Test-Path $out) { Remove-Item $out }
        $doc.SaveAs2($out, 23)   # wdFormatOpenDocumentText
        $doc.Close(0)
    } finally { $word.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($word) }

    $xl = New-Object -ComObject Excel.Application
    $xl.Visible = $false
    $xl.DisplayAlerts = $false
    try {
        $wb = $xl.Workbooks.Add()
        while ($wb.Worksheets.Count -lt 2) { $wb.Worksheets.Add([Type]::Missing, $wb.Worksheets.Item($wb.Worksheets.Count)) | Out-Null }
        $s = $wb.Worksheets.Item(1); $s.Name = 'Sales'
        $rows = @(@('Region', 'Q1', 'Q2'), @('North', 1200, 1300), @('South', 900, 950), @('East', 700, 820), @('West', 640, 610))
        for ($r = 0; $r -lt 5; $r++) { for ($c = 0; $c -lt 3; $c++) { $s.Range("$([char](65 + $c))$($r + 1)").Formula = [string]$rows[$r][$c] } }
        $s.Range('D1').Value2 = 'Total'
        $s.Range('D2:D5').Formula = '=SUM(B2:C2)'
        $s.Range('E1').Value2 = 'Share'
        $s.Range('E2:E5').Formula = '=D2/SUM($D$2:$D$5)'
        $s.Range('E2:E5').NumberFormat = '0.0%'
        $s.Range('F1').Value2 = 'Updated'
        $s.Range('F3').Value2 = 45992
        $s.Range('F2:F3').NumberFormat = 'yyyy-mm-dd'
        $s.Range('A1:F1').Font.Bold = $true
        $s.Range('A8').Value2 = 'Figures are unaudited'
        $s.Range('A8:C8').Merge()
        $d = $wb.Worksheets.Item(2); $d.Name = 'Data'
        $vals = @(@('Item', 'Qty', 'Price'), @('Bolt', 10, 0.25), @('Nut', 25, 0.1), @('Washer', 40, 0.05))
        for ($r = 0; $r -lt 4; $r++) { for ($c = 0; $c -lt 3; $c++) { $d.Range("$([char](65 + $c))$($r + 1)").Formula = [string]$vals[$r][$c] } }
        $s.Activate()
        $out = Join-Path $dir 'book-excel.ods'
        if (Test-Path $out) { Remove-Item $out }
        $wb.SaveAs($out, 60)   # xlOpenDocumentSpreadsheet
        $wb.Close($false)
    } finally { $xl.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($xl) }
}

# ---------- OpenDocument presentation saved by PowerPoint (odp-ms) ----------
# The second producer for the odp tests: PowerPoint opens the committed
# deck.pptx and SaveAs(path, 35) writes deck-ppt.odp. Run it after the pptx
# section (or on the committed deck.pptx) so both decks hold the same content.
# The LibreOffice-made deck.odp comes from make-lo-fixtures.ps1 (-Only odp).
if ($Only -contains 'odp-ms') {
    $ppt = New-Object -ComObject PowerPoint.Application
    try {
        $src = Join-Path $dir 'deck.pptx'
        if (-not (Test-Path -LiteralPath $src)) { throw "odp-ms needs $src (run the pptx section first)" }
        # Open(FileName, ReadOnly, Untitled, WithWindow); msoTrue = -1, msoFalse = 0.
        $pres = $ppt.Presentations.Open($src, -1, 0, 0)
        $out = Join-Path $dir 'deck-ppt.odp'
        if (Test-Path $out) { Remove-Item $out }
        $pres.SaveAs($out, 35)   # ppSaveAsOpenDocumentPresentation
        $pres.Close()
    } finally { $ppt.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($ppt) }
}

[GC]::Collect(); [GC]::WaitForPendingFinalizers()
if (Test-Path $png) { Remove-Item $png }
Write-Output "fixtures written: $($Only -join ', ')"
