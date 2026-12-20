#Requires -Version 7.4
# Disposable Windows preflight regression. Rust checks the journal contents.
$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'This check requires Windows.' }
$preflight = Join-Path $PSScriptRoot 'Initialize-RecoveryHome.ps1'
$parent = [IO.Directory]::CreateTempSubdirectory('rustide-preflight-')
$homePath = Join-Path $parent.FullName 'Rustide-Recovery-v1'
$store = Join-Path $homePath ('workspace-' + ('0' * 32))
$created = [Collections.Generic.List[string]]::new()

function Add-FixtureFile([string] $Name) {
    $path = Join-Path $store $Name
    [IO.File]::Open($path, [IO.FileMode]::CreateNew).Dispose()
    $created.Add($path)
}

function Assert-Preflight([string] $ExpectedFailure) {
    try {
        $result = & $preflight -Parent $parent.FullName
    } catch {
        if ($ExpectedFailure -and $_.Exception.Message.StartsWith($ExpectedFailure)) { return }
        throw
    }
    if ($ExpectedFailure -or $result -cne $homePath) { throw 'Unexpected preflight result.' }
}

try {
    Assert-Preflight
    [void][IO.Directory]::CreateDirectory($store)
    foreach ($name in 'journal','0a','0b','1a','1b','2a','2b','3a','3b') {
        Add-FixtureFile $name
    }
    Assert-Preflight
    Add-FixtureFile 'attempts.bak'
    Assert-Preflight 'Unexpected recovery file.'
    [IO.File]::Delete((Join-Path $store 'attempts.bak'))
    Add-FixtureFile 'attempts'
    Assert-Preflight

    # An additional explicit rule for the current account violates the
    # single-rule policy without granting another account access.
    $log = [IO.FileInfo]::new((Join-Path $store 'attempts'))
    $acl = [IO.FileSystemAclExtensions]::GetAccessControl($log)
    $owner = $acl.GetOwner([Security.Principal.SecurityIdentifier])
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $owner, [Security.AccessControl.FileSystemRights]::Read, 'Allow'))
    [IO.FileSystemAclExtensions]::SetAccessControl($log, $acl)
    Assert-Preflight 'Recovery access must be limited'
    'Windows recovery preflight passed with and without review metadata. Unknown files and unexpected permissions were refused.'
} finally {
    foreach ($path in $created) { [IO.File]::Delete($path) }
    foreach ($directory in $store, $homePath, $parent.FullName) {
        if ([IO.Directory]::Exists($directory)) { [IO.Directory]::Delete($directory) }
    }
}
