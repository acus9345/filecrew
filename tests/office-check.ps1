# Opens files in real Word/Excel/PowerPoint (COM, invisible) and prints what Office reads.
# Fails if Office can't open a file or opens it in repair mode.
#   pwsh tests/office-check.ps1 a.docx b.xlsx c.pptx d.odp
param([Parameter(ValueFromRemainingArguments)] [string[]] $Files)
$ErrorActionPreference = 'Stop'
$fail = 0
$word = $null; $xl = $null; $ppt = $null
try {
    foreach ($f in $Files) {
        $p = (Resolve-Path $f).Path
        if ($p -like '*.docx' -or $p -like '*.docm') {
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
        } elseif ($p -like '*.xlsx' -or $p -like '*.xlsm') {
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
        } elseif ($p -like '*.pptx' -or $p -like '*.pptm' -or $p -like '*.odp') {   # PowerPoint opens .odp too
            if (-not $ppt) { $ppt = New-Object -ComObject PowerPoint.Application }
            try {
                # Open(FileName, ReadOnly, Untitled, WithWindow); msoTrue = -1, msoFalse = 0.
                # PowerPoint throws on content it can't read, so a damaged file lands in the catch.
                $pres = $ppt.Presentations.Open($p, -1, 0, 0)
                Write-Output "OK $f slides=$($pres.Slides.Count)"
                foreach ($s in $pres.Slides) {
                    Write-Output ("  sl{0} hidden={1}" -f $s.SlideIndex, ($s.SlideShowTransition.Hidden -ne 0))
                    foreach ($sh in $s.Shapes) {
                        if ($sh.HasTable) {
                            for ($r = 1; $r -le $sh.Table.Rows.Count; $r++) {
                                $cells = @(); for ($c = 1; $c -le $sh.Table.Columns.Count; $c++) { $cells += ($sh.Table.Cell($r, $c).Shape.TextFrame.TextRange.Text -replace "[\r\v]", ' / ') }
                                Write-Output ("    [{0}] r{1} {2}" -f $sh.Name, $r, ($cells -join '|'))
                            }
                        } elseif ($sh.Type -eq 6) {   # msoGroup
                            foreach ($g in $sh.GroupItems) {
                                if ($g.HasTextFrame -and $g.TextFrame.HasText) { Write-Output ("    [{0}/{1}] {2}" -f $sh.Name, $g.Name, ($g.TextFrame.TextRange.Text -replace "[\r\v]", ' / ')) }
                            }
                        } elseif ($sh.HasTextFrame -and $sh.TextFrame.HasText) {
                            Write-Output ("    [{0}] {1}" -f $sh.Name, ($sh.TextFrame.TextRange.Text -replace "[\r\v]", ' / '))
                        }
                    }
                    if ($s.HasNotesPage) {
                        foreach ($ns in $s.NotesPage.Shapes) {
                            if ($ns.Type -eq 14 -and $ns.PlaceholderFormat.Type -eq 2 -and $ns.TextFrame.HasText) {   # body placeholder
                                Write-Output ("    [notes] {0}" -f ($ns.TextFrame.TextRange.Text -replace "[\r\v]", ' / '))
                            }
                        }
                    }
                }
                $pres.Close()
            } catch { Write-Output "FAIL $f $($_.Exception.Message)"; $fail++ }
        }
    }
} finally {
    if ($word) { $word.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($word) }
    if ($xl) { $xl.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($xl) }
    if ($ppt) { $ppt.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($ppt) }
    [GC]::Collect(); [GC]::WaitForPendingFinalizers()
}
exit $fail
