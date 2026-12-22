# Saves the plain fixtures as macro-enabled files in real Office (COM):
#   report.docx -> report.docm, book.xlsx -> book.xlsm, deck.pptx -> deck.pptm
# A VBA module is added when Office allows it ("Trust access to the VBA project
# object model"); the workbook always gets an Excel 4 macro sheet, which needs
# no such setting. Run from the repo root: pwsh tests/fixtures/make-macro-fixtures.ps1
$ErrorActionPreference = 'Stop'
$dir = (Resolve-Path "$PSScriptRoot").Path
$code = "Sub Hello()`r`n    MsgBox ""hello""`r`nEnd Sub"
function Add-Vba($proj) { try { $proj.VBComponents.Add(1).CodeModule.AddFromString($code); 'vba' } catch { 'no vba' } }

$word = New-Object -ComObject Word.Application; $word.Visible = $false; $word.DisplayAlerts = 0
try {
    $d = $word.Documents.Open("$dir\report.docx", $false, $false, $false)
    $v = Add-Vba $d.VBProject
    $d.SaveAs2("$dir\report.docm", 13)   # wdFormatXMLDocumentMacroEnabled
    $d.Close(0); Write-Output "report.docm ($v)"
} finally { $word.Quit() }

$xl = New-Object -ComObject Excel.Application; $xl.Visible = $false; $xl.DisplayAlerts = $false
try {
    $wb = $xl.Workbooks.Open("$dir\book.xlsx")
    $v = Add-Vba $wb.VBProject
    $last = $wb.Sheets.Item($wb.Sheets.Count)
    $m = $wb.Excel4MacroSheets.Add([Type]::Missing, $last)
    $m.Name = 'Macro1'; $m.Range('A1').Formula = '=RETURN()'
    $wb.Sheets.Item(1).Activate()
    $wb.SaveAs("$dir\book.xlsm", 52)     # xlOpenXMLWorkbookMacroEnabled
    $wb.Close($false); Write-Output "book.xlsm ($v, Excel 4 macro sheet)"
    # Excel stores the folder it saved to; the fixture is public.
    & python "$dir\strip-path.py" "$dir\book.xlsm"
    if ($LASTEXITCODE) { throw 'strip-path.py failed' }
} finally { $xl.Quit() }

$ppt = New-Object -ComObject PowerPoint.Application
try {
    $p = $ppt.Presentations.Open("$dir\deck.pptx", 0, 0, 0)
    $v = Add-Vba $p.VBProject
    $p.SaveAs("$dir\deck.pptm", 25)      # ppSaveAsOpenXMLPresentationMacroEnabled
    $p.Close(); Write-Output "deck.pptm ($v)"
} finally { $ppt.Quit() }
