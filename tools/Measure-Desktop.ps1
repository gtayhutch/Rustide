#Requires -Version 7.4
# Run only against the inspected release build. No package installation or network access.
# Observer contains only the three listed files from pywin32 312, CPython 3.12 x64.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $Executable,
    [Parameter(Mandatory)][string] $Observer,
    [Parameter(Mandatory)][ValidateSet('resize', 'windows', 'launch')][string] $Scenario
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$Scenario = $Scenario.ToLowerInvariant()
$exe = Get-Item -LiteralPath $Executable
if ($exe.Name -ne 'rustide-desktop.exe') { throw 'Expected a desktop prototype' }
$observerPath = (Get-Item -LiteralPath $Observer).FullName
$hashes = @{
    'win32api.pyd' = '8e09d7aa57dc33b663afd219fab21b6a70e9d98cc74a044df4d6cd94799d98c2'
    'win32process.pyd' = '6d02ff9b22afa97bdb26d99454462a612848efdc3d0beb54cea2b4912d07a14c'
    'pywintypes312.dll' = '9bd7f8c39a84d7b1ea43bfcd33c04631c60f4ff28167e82bb21987cc1c353766'
}
if (@(Get-ChildItem -LiteralPath $observerPath -Force).Count -ne 3) { throw 'Unexpected observer contents' }
foreach ($file in $hashes.Keys) {
    if ((Get-FileHash -LiteralPath (Join-Path $observerPath $file)).Hash -ne $hashes[$file]) {
        throw 'Unexpected observer digest'
    }
}
# Use the read-only process query right. The observer never opens a window handle.
$sample = @'
import sys
sys.path.append(sys.argv[1])
import win32api, win32process
process = win32api.OpenProcess(0x1000, False, int(sys.argv[2]))
try:
    print(win32process.GetGuiResources(process, 0), win32process.GetGuiResources(process, 1))
finally:
    process.Close()
'@
$python = (Get-Command python.exe -CommandType Application | Select-Object -First 1).Source
if ((& $python -I -S -c 'import sys; print(sys.implementation.cache_tag)') -ne 'cpython-312') {
    throw 'The observer requires CPython 3.12 x64'
}
$info = [System.Diagnostics.ProcessStartInfo]::new($exe.FullName)
$info.WorkingDirectory = $exe.DirectoryName
$info.UseShellExecute = $false
$info.RedirectStandardInput = $true
$info.RedirectStandardOutput = $true
$info.RedirectStandardError = $true
$info.StandardInputEncoding = [Text.Encoding]::ASCII
$info.ArgumentList.Add("--measure-$Scenario")
$info.Environment.Clear()
foreach ($key in 'SystemRoot','WINDIR','TEMP','TMP') {
    $info.Environment[$key] = [Environment]::GetEnvironmentVariable($key)
}
# Discard five startup runs before the fresh-process series.
$trials = if ($Scenario -eq 'launch') { -4..100 } else { 1 }
$expected = switch ($Scenario) {
    resize  { 0..20 | ForEach-Object { "resize $($_ * 50)" } }
    windows { 1..100 | ForEach-Object { "open $_"; "closed $_" } }
    launch  { 'open 1'; 'closed 1' }
}
$timeout = [TimeSpan]::FromSeconds(20)
foreach ($trial in $trials) {
    $child = [System.Diagnostics.Process]::Start($info)
    try {
        foreach ($marker in $expected) {
            $line = $child.StandardOutput.ReadLineAsync().WaitAsync($timeout).GetAwaiter().GetResult()
            if ($line -cne $marker) {
                if ($child.WaitForExit(500)) {
                    throw "Expected $marker, exit $($child.ExitCode) $($child.StandardError.ReadToEnd())"
                }
                throw "Unexpected sample, expected $marker"
            }
            # Give pending releases time to settle while the UI loop is still pumping.
            Start-Sleep -Milliseconds 100
            $gui = & $python -I -S -c $sample $observerPath $child.Id
            if ($gui -notmatch '^(\d+) (\d+)$') { throw 'Missing GUI counters' }
            $child.Refresh()
            $row = [pscustomobject]@{
                Scenario = $Scenario
                ProcessId = $child.Id
                Phase = $marker.Split(' ')[0]
                Cycle = if ($Scenario -eq 'launch') { $trial } else { [int]$marker.Split(' ')[1] }
                Gdi = [int]$Matches[1]
                User = [int]$Matches[2]
                Handles = $child.HandleCount
                PrivateBytes = $child.PrivateMemorySize64
            }
            if ($trial -gt 0) { $row }
            if ($row.Gdi -gt 500 -or $row.User -gt 500 -or $row.PrivateBytes -gt 512MB) {
                throw 'Resource growth exceeded the test guard'
            }
            $child.StandardInput.Write('+')
            $child.StandardInput.Flush()
        }
        $child.StandardInput.Close()
        if (!$child.WaitForExit(20000)) { throw 'Desktop exit timed out' }
        if ($child.ExitCode -ne 0 -or $child.StandardOutput.ReadToEnd().Length -ne 0) {
            throw "Unexpected exit $($child.ExitCode) $($child.StandardError.ReadToEnd())"
        }
    } finally {
        $child.StandardInput.Close()
        if (!$child.HasExited -and !$child.WaitForExit(1500)) { $child.Kill() }
        $child.Dispose()
    }
}
