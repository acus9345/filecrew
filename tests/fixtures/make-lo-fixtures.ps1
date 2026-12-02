# Builds fixtures with LibreOffice: starts a headless soffice listening on a
# named pipe and runs each tests/fixtures/lo-*.py against it (UNO over the
# pipe, LibreOffice's own python). The outputs are committed, so tests don't
# need LibreOffice. Re-run only to refresh them:
#   pwsh tests/fixtures/make-lo-fixtures.ps1               # every lo-*.py
#   pwsh tests/fixtures/make-lo-fixtures.ps1 -Only odf     # lo-odf.py
#   pwsh tests/fixtures/make-lo-fixtures.ps1 -Only odf,pdf
# Each script is run as   python.exe lo-<name>.py <pipe> <outdir> <png>
# (see lo-common.py for the connection helper). Office-made fixtures:
# make-fixtures.ps1.
param(
    # Script names without the lo- prefix and .py suffix; default is all of them.
    [string[]] $Only = @(),
    # Where the scripts write their fixtures; the default is the committed folder.
    [string] $OutDir = $PSScriptRoot,
    # Where the lo-*.py scripts are.
    [string] $ScriptsDir = $PSScriptRoot,
    [string] $LibreOfficeDir = 'C:\Program Files\LibreOffice\program',
    # Longest a single script may run before it is killed.
    [int] $TimeoutSec = 180
)
$ErrorActionPreference = 'Stop'

# ---- which scripts ----
$available = @(Get-ChildItem -LiteralPath $ScriptsDir -Filter 'lo-*.py' -File |
    Where-Object { $_.Name -ne 'lo-common.py' } | Sort-Object Name)
$Only = @($Only | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
if ($Only.Count -gt 0) {
    $scripts = foreach ($n in $Only) {
        $short = $n -replace '^lo-', '' -replace '\.py$', ''
        $hit = $available | Where-Object { $_.Name -eq "lo-$short.py" }
        if (-not $hit) {
            $have = ($available | ForEach-Object { $_.BaseName -replace '^lo-', '' }) -join ', '
            throw "no script lo-$short.py in $ScriptsDir (have: $(if ($have) { $have } else { 'none' }))"
        }
        $hit
    }
} else {
    $scripts = $available
}
if (@($scripts).Count -eq 0) {
    Write-Output "no lo-*.py scripts in $ScriptsDir; nothing to do"
    exit 0
}

$soffice = Join-Path $LibreOfficeDir 'soffice.exe'
$python = Join-Path $LibreOfficeDir 'python.exe'
foreach ($f in $soffice, $python) { if (-not (Test-Path -LiteralPath $f)) { throw "not found: $f (is LibreOffice installed?)" } }

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path -LiteralPath $OutDir).Path

# ---- shared picture (same drawing as make-fixtures.ps1) ----
. (Join-Path $PSScriptRoot 'fixture-png.ps1')
$png = Join-Path $env:TEMP "filecrew-chart-$PID.png"
New-FixturePng $png

# A pipe name and profile of our own: runs never collide, and a LibreOffice
# the user has open (which would take over a start on the default profile)
# is left alone.
$pipe = "filecrew_lo_$PID"
$loProfile = Join-Path $env:TEMP "filecrew-lo-profile-$PID"

# Kill a process and everything it started (soffice.exe launches soffice.bin).
function Stop-Tree([System.Diagnostics.Process] $p) {
    if ($null -eq $p) { return }
    try { if (-not $p.HasExited) { & taskkill.exe /PID $p.Id /T /F *> $null } } catch { }
    try { [void] $p.WaitForExit(10000) } catch { }
}

# soffice's own output goes to logs (it prints harmless python warnings); they
# are shown only if something fails.
$logOut = Join-Path $env:TEMP "filecrew-lo-$PID.out.log"
$logErr = Join-Path $env:TEMP "filecrew-lo-$PID.err.log"

$office = $null
$failed = @()
$ok = $false
try {
    # ---- start soffice ----
    # No argument has a space (the URL form of the profile path is escaped).
    $office = Start-Process -FilePath $soffice -PassThru -WindowStyle Hidden `
        -RedirectStandardOutput $logOut -RedirectStandardError $logErr `
        -ArgumentList '--headless', '--invisible', '--nologo', '--norestore',
            "--accept=pipe,name=$pipe;urp;",
            "-env:UserInstallation=$([Uri]::new($loProfile).AbsoluteUri)"

    # ---- run the scripts ----
    foreach ($s in $scripts) {
        if ($office.HasExited) { throw 'soffice exited before the script could run' }
        Write-Output "== $($s.Name)"
        $pi = [System.Diagnostics.ProcessStartInfo]::new($python)
        foreach ($a in $s.FullName, $pipe, $OutDir, $png) { $pi.ArgumentList.Add($a) }
        $pi.UseShellExecute = $false
        $pi.WorkingDirectory = $ScriptsDir
        $py = [System.Diagnostics.Process]::Start($pi)
        if ($py.WaitForExit($TimeoutSec * 1000)) {
            if ($py.ExitCode -ne 0) { Write-Output "FAIL $($s.Name): exit code $($py.ExitCode)"; $failed += $s.Name }
        } else {
            Stop-Tree $py
            Write-Output "FAIL $($s.Name): no result after ${TimeoutSec}s, killed"
            $failed += $s.Name
        }
    }
    $ok = $true
} finally {
    Stop-Tree $office
    # Anything left of ours (a wrapper that exited, a stuck soffice.bin) is
    # found by this run's pipe name in its command line (the ';' stops
    # filecrew_lo_12 matching filecrew_lo_123), never by process name alone.
    Get-CimInstance Win32_Process -Filter "Name like 'soffice%'" -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -and $_.CommandLine.Contains("pipe,name=$pipe;") } |
        ForEach-Object { & taskkill.exe /PID $_.ProcessId /T /F *> $null }
    if (-not $ok -or $failed.Count -gt 0) {
        foreach ($log in $logErr, $logOut) {
            try {
                if ((Test-Path -LiteralPath $log) -and (Get-Item -LiteralPath $log).Length -gt 0) {
                    Write-Output "--- soffice $(Split-Path $log -Leaf) (last lines)"
                    Get-Content -LiteralPath $log -Tail 15
                }
            } catch { }
        }
    }
    for ($i = 0; $i -lt 10 -and (Test-Path -LiteralPath $loProfile); $i++) {
        Remove-Item -LiteralPath $loProfile -Recurse -Force -ErrorAction SilentlyContinue
        if (Test-Path -LiteralPath $loProfile) { Start-Sleep -Milliseconds 500 }
    }
    Remove-Item -LiteralPath $png, $logOut, $logErr -Force -ErrorAction SilentlyContinue
}

if ($failed.Count -gt 0) { Write-Output "failed: $($failed -join ', ')"; exit 1 }
Write-Output "fixtures written: $(($scripts | ForEach-Object { $_.Name }) -join ', ')"
