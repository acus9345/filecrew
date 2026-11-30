# Opens files in real Word/Excel (COM, invisible) and prints what Office reads.
# Fails if Office can't open a file or opens it in repair mode.
#   pwsh tests/office-check.ps1 a.docx b.xlsx
param([Parameter(ValueFromRemainingArguments)] [string[]] $Files)
$ErrorActionPreference = 'Stop'
$fail = 0
$word = $null; $xl = $null
try {
    foreach ($f in $Files) {
        $p = (Resolve-Path $f).Path
        if ($p -like '*.docx') {
            if (-not $word) { $word = New-Object -ComObject Word.Application; $word.Visible = $false; $word.DisplayAlerts = 0 }
            try {
                # Open(FileName, ConfirmConversions, ReadOnly, AddToRecentFiles, ..., OpenAndRepair=false)
                $d = $word.Documents.Open($p, $false, $true, $false)
                Write-Output "OK $f paragraphs=$($d.Paragraphs.Count) tables=$($d.Tables.Count) images=$($d.InlineShapes.Count) comments=$($d.Comments.Count) footnotes=$($d.Footnotes.Count)"
                for ($i = 1; $i -le $d.Paragraphs.Count; $i++) {
                    $par = $d.Paragraphs.Item($i)
                    $t = $par.Range.Text.TrimEnd([char]13, [char]7)
                    Write-Output ("  {0} [{1}] {2}" -f $i, $par.Style.NameLocal, $t)
                }
                $d.Close(0)
            } catch { Write-Output "FAIL $f $($_.Exception.Message)"; $fail++ }
        } elseif ($p -like '*.xlsx') {
            if (-not $xl) { $xl = New-Object -ComObject Excel.Application; $xl.Visible = $false; $xl.DisplayAlerts = $false }
            try {
                $wb = $xl.Workbooks.Open($p, 0, $true)
                $cap = $xl.ActiveWindow.Caption
                if ($cap -match 'Repaired') { Write-Output "FAIL $f opened in repair mode"; $fail++ }
                else { Write-Output "OK $f sheets=$($wb.Worksheets.Count)" }
                foreach ($ws in $wb.Worksheets) {
                    $u = $ws.UsedRange
                    Write-Output "  [$($ws.Name)] used=$($u.Address(0,0)) charts=$($ws.ChartObjects().Count) tables=$($ws.ListObjects.Count)"
                    foreach ($c in $u.Cells) {
                        if ($c.Formula -ne '') { Write-Output ("    {0} {1} = {2}" -f $c.Address(0, 0), $c.Formula, $c.Text) }
                    }
                }
                $wb.Close($false)
            } catch { Write-Output "FAIL $f $($_.Exception.Message)"; $fail++ }
        }
    }
} finally {
    if ($word) { $word.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($word) }
    if ($xl) { $xl.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($xl) }
    [GC]::Collect(); [GC]::WaitForPendingFinalizers()
}
exit $fail
