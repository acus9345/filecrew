# Builds tests/fixtures/plain.pdf with real Microsoft Word (COM): report.docx
# exported through "Save as PDF". It is a PDF with no form, made by a second
# producer than LibreOffice's form fixtures (form.pdf, form-locked.pdf come
# from lo-pdf.py through make-lo-fixtures.ps1). The output is committed, so
# tests don't need Word. Re-run only to refresh it:
#   pwsh tests/fixtures/make-pdf-fixtures.ps1
param(
    # Where plain.pdf is written; the default is the committed folder.
    [string] $OutDir = $PSScriptRoot,
    # The document to export.
    [string] $Source = (Join-Path $PSScriptRoot 'report.docx')
)
$ErrorActionPreference = 'Stop'
$src = (Resolve-Path -LiteralPath $Source).Path
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$dest = Join-Path (Resolve-Path -LiteralPath $OutDir).Path 'plain.pdf'

$word = New-Object -ComObject Word.Application
$word.Visible = $false
$word.DisplayAlerts = 0
try {
    # Documents.Open(FileName, ConfirmConversions, ReadOnly, AddToRecentFiles)
    $doc = $word.Documents.Open($src, $false, $true, $false)
    try {
        # ExportAsFixedFormat(OutputFileName, ExportFormat = 17 (wdExportFormatPDF))
        $doc.ExportAsFixedFormat($dest, 17)
    } finally {
        $doc.Close(0)
    }
} finally {
    $word.Quit()
    [void][Runtime.InteropServices.Marshal]::ReleaseComObject($word)
    [GC]::Collect(); [GC]::WaitForPendingFinalizers()
}
if (-not (Test-Path -LiteralPath $dest)) { throw "Word did not write $dest" }
Write-Output "fixture written: plain.pdf ($((Get-Item -LiteralPath $dest).Length) bytes)"
