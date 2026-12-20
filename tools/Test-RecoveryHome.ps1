#Requires -Version 7.4
# Disposable Windows preflight regression. Rust checks the stored contents.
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
    # Check private names and ACLs for every subset. Rust separately rejects
    # impossible generations, including a lone second planning bank.
    foreach ($withReviews in $false, $true) {
        if ($withReviews) { Add-FixtureFile 'attempts' }
        Assert-Preflight
        Add-FixtureFile 'plan-a'
        Assert-Preflight
        Add-FixtureFile 'plan-b'
        Assert-Preflight
        [IO.File]::Delete((Join-Path $store 'plan-a'))
        Assert-Preflight
        [IO.File]::Delete((Join-Path $store 'plan-b'))
    }
    [IO.File]::Delete((Join-Path $store 'attempts'))
    foreach ($name in 'attempts.bak', 'plan-c', 'plan-a.bak', 'Plan-b') {
        Add-FixtureFile $name
        Assert-Preflight 'Unexpected recovery file.'
        [IO.File]::Delete((Join-Path $store $name))
    }

    # An additional explicit rule for the current account violates the
    # single-rule policy without granting another account access.
    foreach ($name in 'attempts', 'plan-a', 'plan-b') {
        Add-FixtureFile $name
        $file = [IO.FileInfo]::new((Join-Path $store $name))
        $acl = [IO.FileSystemAclExtensions]::GetAccessControl($file)
        $owner = $acl.GetOwner([Security.Principal.SecurityIdentifier])
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            $owner, [Security.AccessControl.FileSystemRights]::Read, 'Allow'))
        [IO.FileSystemAclExtensions]::SetAccessControl($file, $acl)
        Assert-Preflight 'Recovery access must be limited'
        $file.Delete()
    }
    'Windows recovery preflight passed for all review and planning layouts. Unknown files and unexpected permissions were refused.'
} finally {
    foreach ($path in $created) { [IO.File]::Delete($path) }
    foreach ($directory in $store, $homePath, $parent.FullName) {
        if ([IO.Directory]::Exists($directory)) { [IO.Directory]::Delete($directory) }
    }
}
