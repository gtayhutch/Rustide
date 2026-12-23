#Requires -Version 7.4
# Exercise the native storage checks as an ordinary user on a hosted runner.
[CmdletBinding(DefaultParameterSetName='Build')]
param(
    [Parameter(ParameterSetName='Build')][switch] $Release,
    [Parameter(ParameterSetName='Run', Mandatory)][guid] $Run
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

if ($PSCmdlet.ParameterSetName -eq 'Run') {
    $dir = Join-Path $env:LOCALAPPDATA "rustide-test-$Run"
    $log = Join-Path $dir 'output.log'
    $status = 'failed'
    try {
        $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
        $principal = [Security.Principal.WindowsPrincipal]::new($identity)
        if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or
            $identity.User -ne $identity.Owner) {
            throw 'Tests require a non-administrator token with the user as default owner.'
        }
        $env:RUSTIDE_TEST_PREFLIGHT = '1'
        Set-Location -LiteralPath $dir
        & .\test.exe --quiet 2>&1 | Set-Content -LiteralPath $log
        if ($LASTEXITCODE -ne 0 -or !(Select-String -LiteralPath $log -Quiet -Pattern '^test result: ok\. [1-9]\d* passed; 0 failed;')) {
            throw 'Missing a successful desktop test result.'
        }
        $status = 'passed'
    } catch {
        Add-Content -LiteralPath $log -Value $_.Exception.Message
    }
    New-Item -ItemType File -Path (Join-Path $dir $status) | Out-Null
    return
}

$flags = @('test', '--locked', '--offline', '-p', 'rustide-desktop',
           '--no-run', '--message-format=json-render-diagnostics')
if ($Release) { $flags += '--release' }
$tests = @(cargo @flags | ForEach-Object {
    $item = $_ | ConvertFrom-Json
    if ($item.executable -and $item.profile.test) { $item }
})
if ($tests.Count -ne 1 -or $tests[0].target.name -cne 'rustide-desktop') {
    throw 'Review the changed desktop test targets.'
}

# Basic User keeps the profile. Never create accounts, supply credentials or
# change machine policy. Only the disposable test binary needs to run here.
$id = [guid]::NewGuid()
$dir = (New-Item -ItemType Directory -Path (Join-Path $env:LOCALAPPDATA "rustide-test-$id")).FullName
try {
    Copy-Item -LiteralPath $tests[0].executable -Destination (Join-Path $dir 'test.exe')
    $command = '"\"{0}\pwsh.exe\" -NoLogo -NoProfile -NonInteractive -WindowStyle Hidden -File \"{1}\" -Run {2}"' -f $PSHOME, $PSCommandPath, $id
    $process = Start-Process -FilePath "$env:WINDIR\System32\runas.exe" -WindowStyle Hidden `
        -ArgumentList '/trustlevel:0x20000', $command -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw 'Could not start Basic User tests.' }
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    while (!(Test-Path -LiteralPath (Join-Path $dir 'passed'))) {
        if (Test-Path -LiteralPath (Join-Path $dir 'failed')) { throw 'Desktop tests failed.' }
        if ($deadline.Elapsed.TotalMinutes -gt 3) { throw 'Desktop test deadline exceeded.' }
        Start-Sleep -Milliseconds 250
    }
} finally {
    $log = Join-Path $dir 'output.log'
    if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log | Write-Host }
    foreach ($name in 'test.exe', 'output.log', 'passed', 'failed') {
        $path = Join-Path $dir $name
        if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path }
    }
    [IO.Directory]::Delete($dir)
}
