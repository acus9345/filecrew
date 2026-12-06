# Opens files in a headless LibreOffice and prints what it read (see
# lo-check.py). Fails if a file doesn't load. Own pipe and profile, like
# make-lo-fixtures.ps1, so a LibreOffice the user has open is left alone.
#   pwsh tests/lo-check.ps1 a.odt b.ods c.odp
param([Parameter(ValueFromRemainingArguments)] [string[]] $Files)
$ErrorActionPreference = 'Stop'
$LibreOfficeDir = 'C:\Program Files\LibreOffice\program'
$TimeoutSec = 180
$soffice = Join-Path $LibreOfficeDir 'soffice.exe'
$python = Join-Path $LibreOfficeDir 'python.exe'
foreach ($f in $soffice, $python) { if (-not (Test-Path -LiteralPath $f)) { throw "not found: $f (is LibreOffice installed?)" } }
$paths = @($Files | ForEach-Object { (Resolve-Path -LiteralPath $_).Path })
if ($paths.Count -eq 0) { throw 'no files given' }

$pipe = "filecrew_check_$PID"
$loProfile = Join-Path $env:TEMP "filecrew-check-profile-$PID"
$script = Join-Path $PSScriptRoot 'lo-check.py'
$common = Join-Path $PSScriptRoot 'fixtures'

function Stop-Tree([System.Diagnostics.Process] $p) {
    if ($null -eq $p) { return }
    try { if (-not $p.HasExited) { & taskkill.exe /PID $p.Id /T /F *> $null } } catch { }
    try { [void] $p.WaitForExit(10000) } catch { }
}

$office = $null
$code = 1
try {
    $office = Start-Process -FilePath $soffice -PassThru -WindowStyle Hidden `
        -RedirectStandardOutput (Join-Path $env:TEMP "filecrew-check-$PID.out.log") `
        -RedirectStandardError (Join-Path $env:TEMP "filecrew-check-$PID.err.log") `
        -ArgumentList '--headless', '--invisible', '--nologo', '--norestore',
            "--accept=pipe,name=$pipe;urp;",
            "-env:UserInstallation=$([Uri]::new($loProfile).AbsoluteUri)"
    $pi = [System.Diagnostics.ProcessStartInfo]::new($python)
    foreach ($a in $script, $pipe) { $pi.ArgumentList.Add($a) }
    foreach ($p in $paths) { $pi.ArgumentList.Add($p) }
    $pi.UseShellExecute = $false
    $pi.RedirectStandardOutput = $true
    # lo-check.py imports lo-common.py from the fixtures folder.
    $pi.Environment['PYTHONPATH'] = $common
    $py = [System.Diagnostics.Process]::Start($pi)
    $outTask = $py.StandardOutput.ReadToEndAsync()
    if ($py.WaitForExit($TimeoutSec * 1000)) {
        $code = $py.ExitCode
    } else {
        Stop-Tree $py
        Write-Output "FAIL no result after ${TimeoutSec}s, killed"
    }
    Write-Output $outTask.GetAwaiter().GetResult().TrimEnd()
} finally {
    Stop-Tree $office
    Get-CimInstance Win32_Process -Filter "Name like 'soffice%'" -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -and $_.CommandLine.Contains("pipe,name=$pipe;") } |
        ForEach-Object { & taskkill.exe /PID $_.ProcessId /T /F *> $null }
    for ($i = 0; $i -lt 10 -and (Test-Path -LiteralPath $loProfile); $i++) {
        Remove-Item -LiteralPath $loProfile -Recurse -Force -ErrorAction SilentlyContinue
        if (Test-Path -LiteralPath $loProfile) { Start-Sleep -Milliseconds 500 }
    }
    Remove-Item (Join-Path $env:TEMP "filecrew-check-$PID.out.log"), (Join-Path $env:TEMP "filecrew-check-$PID.err.log") -Force -ErrorAction SilentlyContinue
}
exit $code
