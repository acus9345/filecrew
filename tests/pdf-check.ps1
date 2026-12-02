# Opens PDF files with Windows' own PDF reader (Windows.Data.Pdf, the engine
# behind the legacy Edge viewer) and renders page 1 of each. Fails if a file
# doesn't load, has no pages or doesn't render. It runs in Windows PowerShell
# 5.1, the shell that can call the WinRT API:
#   powershell.exe -NoProfile -File tests/pdf-check.ps1 a.pdf b.pdf
#   powershell.exe -NoProfile -File tests/pdf-check.ps1 -PngDir out a.pdf    # also keep each page as a PNG
#   powershell.exe -NoProfile -File tests/pdf-check.ps1 -PngDir out -Width 2400 a.pdf   # bigger render
[CmdletBinding(PositionalBinding = $false)]
param(
    # A folder to write one PNG per file (<name>.png); nothing is written without it.
    [string] $PngDir = '',
    # Width in pixels of the rendered page; 0 is the reader's default.
    [int] $Width = 0,
    [Parameter(ValueFromRemainingArguments)] [string[]] $Files
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime
[void][Windows.Data.Pdf.PdfDocument, Windows.Data.Pdf, ContentType = WindowsRuntime]
[void][Windows.Storage.StorageFile, Windows.Storage, ContentType = WindowsRuntime]
[void][Windows.Storage.Streams.InMemoryRandomAccessStream, Windows.Storage.Streams, ContentType = WindowsRuntime]

$asTaskOp = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
} | Select-Object -First 1
$asTaskAction = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncAction'
} | Select-Object -First 1

function Wait-Op($op, [Type] $result) {
    $task = $asTaskOp.MakeGenericMethod($result).Invoke($null, @($op))
    [void]$task.Wait(-1)
    $task.Result
}
function Wait-Action($action) {
    $task = $asTaskAction.Invoke($null, @($action))
    [void]$task.Wait(-1)
}

if ($PngDir) { New-Item -ItemType Directory -Force -Path $PngDir | Out-Null; $PngDir = (Resolve-Path -LiteralPath $PngDir).Path }
$fail = 0
foreach ($f in $Files) {
    try {
        $path = (Resolve-Path -LiteralPath $f).Path
        $file = Wait-Op ([Windows.Storage.StorageFile]::GetFileFromPathAsync($path)) ([Windows.Storage.StorageFile])
        $doc = Wait-Op ([Windows.Data.Pdf.PdfDocument]::LoadFromFileAsync($file)) ([Windows.Data.Pdf.PdfDocument])
        if ($doc.PageCount -lt 1) { throw 'no pages' }
        $page = $doc.GetPage(0)
        $stream = New-Object Windows.Storage.Streams.InMemoryRandomAccessStream
        if ($Width -gt 0) {
            $opts = New-Object Windows.Data.Pdf.PdfPageRenderOptions
            $opts.DestinationWidth = [uint32] $Width
            Wait-Action ($page.RenderToStreamAsync($stream, $opts))
        } else {
            Wait-Action ($page.RenderToStreamAsync($stream))
        }
        if ($stream.Size -lt 100) { throw "rendered $($stream.Size) bytes" }
        $size = $page.Size
        if ($PngDir) {
            $in = [System.IO.WindowsRuntimeStreamExtensions]::AsStreamForRead($stream.GetInputStreamAt(0))
            $png = Join-Path $PngDir ([IO.Path]::GetFileNameWithoutExtension($path) + '.png')
            $out = [IO.File]::Create($png)
            try { $in.CopyTo($out) } finally { $out.Dispose(); $in.Dispose() }
        }
        Write-Output ("OK {0} pages={1} page1={2:N0}x{3:N0}pt png={4} bytes" -f $f, $doc.PageCount, $size.Width, $size.Height, $stream.Size)
        $page.Dispose()
    } catch {
        Write-Output "FAIL $f $($_.Exception.Message)"
        $fail++
    }
}
exit $fail
