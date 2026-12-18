# Builds the blank files behind `filecrew new`, in real Office (COM) and
# LibreOffice, then strips the personal details the apps write into them.
# The outputs are committed; re-run only to refresh them:
#   pwsh src/blank/make-blank.ps1
# blank.docx  one empty paragraph; Title and Heading 1-3 are defined
# blank.xlsx  one empty sheet, "Sheet1"
# blank.pptx  one title slide (title and subtitle, both empty)
# blank.odt / blank.ods / blank.odp  the same three, from LibreOffice (lo-blank.py)
$ErrorActionPreference = 'Stop'
$dir = $PSScriptRoot

$word = New-Object -ComObject Word.Application; $word.Visible = $false; $word.DisplayAlerts = 0
try {
    $d = $word.Documents.Add()
    # A style is written to styles.xml once it has been used.
    foreach ($s in -63, -2, -3, -4) {    # wdStyleTitle, wdStyleHeading1..3
        $d.Paragraphs.Item(1).Range.Style = $s
    }
    $d.Paragraphs.Item(1).Range.Style = -1    # wdStyleNormal
    $d.SaveAs2("$dir\blank.docx", 12)         # wdFormatXMLDocument
    $d.Close(0)
} finally { $word.Quit() }

$xl = New-Object -ComObject Excel.Application; $xl.Visible = $false; $xl.DisplayAlerts = $false
try {
    $xl.SheetsInNewWorkbook = 1
    $wb = $xl.Workbooks.Add()
    $wb.Worksheets.Item(1).Name = 'Sheet1'
    $wb.SaveAs("$dir\blank.xlsx", 51)         # xlOpenXMLWorkbook
    $wb.Close($false)
} finally { $xl.Quit() }

$ppt = New-Object -ComObject PowerPoint.Application
try {
    $p = $ppt.Presentations.Add(0)            # no window
    [void] $p.Slides.Add(1, 1)                # ppLayoutTitle
    $p.SaveAs("$dir\blank.pptx", 24)          # ppSaveAsOpenXMLPresentation
    $p.Close()
} finally { $ppt.Quit() }

& pwsh -NoProfile -File (Join-Path $dir '..\..\tests\fixtures\make-lo-fixtures.ps1') -Only blank -ScriptsDir $dir -OutDir $dir
if ($LASTEXITCODE -ne 0) { throw 'LibreOffice step failed' }
& python (Join-Path $dir 'scrub.py') $dir
if ($LASTEXITCODE -ne 0) { throw 'scrub failed' }
