#Requires -Version 7.4
# Disposable Windows preflight regression. Rust checks the stored contents.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
if (!$IsWindows) { throw 'This check requires Windows.' }
$preflight = Join-Path $PSScriptRoot 'Initialize-RecoveryHome.ps1'
# TEMP itself can be shared. Stay in a fresh fixture below the same profile
# directory the host uses, never in the account's actual recovery directory.
$base = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
if (!$base) { throw 'Local application data is unavailable.' }
$sample = & (Join-Path $PSScriptRoot 'New-SyntheticProject.ps1')
if ($sample -isnot [string] -or [IO.Path]::GetFileName($sample) -cne 'project') {
    throw 'Expected one synthetic project.'
}
$ownerFolder = [IO.Directory]::GetParent($sample)
if ($ownerFolder.Parent.FullName -cne $base -or $ownerFolder.Name -cnotmatch '^rustide-b6-[0-9a-f]{32}\z') {
    throw 'Unexpected synthetic project location.'
}
$marker = [IO.Path]::Combine($ownerFolder.FullName, 'fixture')
$document = [IO.Path]::Combine($sample, 'practice.txt')
if ([IO.File]::ReadAllText($marker) -cne 'Rustide synthetic project v1' -or
    [IO.File]::ReadAllText($document) -cne "Synthetic document`r`nSecond line`r`n") {
    throw 'The practice document or its marker is incorrect.'
}
$examples = @{'src\main.rs' = 'let harbor ='; 'config\demo.yaml' = 'harbor:'; 'demo.toml' = '[harbor]'}
foreach ($entry in $examples.GetEnumerator()) {
    $path = Join-Path $sample $entry.Key
    if (![IO.File]::ReadAllText($path).Contains($entry.Value)) { throw 'Missing workspace search sample.' }
}
foreach ($name in $examples.Keys) { [IO.File]::Delete((Join-Path $sample $name)) }
foreach ($name in 'src', 'config') { [IO.Directory]::Delete((Join-Path $sample $name)) }
[IO.File]::Delete($document)
[IO.File]::Delete($marker)
[IO.Directory]::Delete($sample)
$ownerFolder.Delete()

$fixture = [IO.DirectoryInfo]::new([IO.Path]::Combine($base, 'rustide-test-' + [guid]::NewGuid().ToString('N')))
$parent = [IO.DirectoryInfo]::new([IO.Path]::Combine($fixture.FullName, 'parent'))
$homePath = Join-Path $parent.FullName 'Rustide-Recovery-v1'
$store = Join-Path $homePath ('workspace-' + ('0' * 32))
$created = [Collections.Generic.List[string]]::new()

function Add-FixtureFile([string] $Name) {
    $path = Join-Path $store $Name
    [IO.File]::Open($path, [IO.FileMode]::CreateNew).Dispose()
    $created.Add($path)
}

function Assert-Preflight([string] $ExpectedFailure, [string] $Path = $parent.FullName) {
    try {
        $result = & $preflight -Parent $Path
    } catch {
        if ($ExpectedFailure -and $_.Exception.Message.StartsWith($ExpectedFailure)) { return }
        throw
    }
    if ($ExpectedFailure -or $result -isnot [string] -or $result -cne $homePath) { throw 'Unexpected preflight result.' }
}

function Assert-UntrustedGrant([IO.DirectoryInfo] $Directory, [Security.AccessControl.FileSystemRights] $Right) {
    # A non-inheriting grant to the null SID exercises unknown trustees
    # without granting another user access to the disposable directory.
    $nullSid = [Security.Principal.SecurityIdentifier]::new([Security.Principal.WellKnownSidType]::NullSid, $null)
    $acl = [IO.FileSystemAclExtensions]::GetAccessControl($Directory)
    $rule = [Security.AccessControl.FileSystemAccessRule]::new($nullSid, $Right, 'Allow')
    $acl.AddAccessRule($rule)
    [IO.FileSystemAclExtensions]::SetAccessControl($Directory, $acl)
    try {
        $access = [Security.AccessControl.AccessControlSections]::Access
        $before = [IO.FileSystemAclExtensions]::GetAccessControl($Directory)
        Assert-Preflight 'Untrusted write access'
        $after = [IO.FileSystemAclExtensions]::GetAccessControl($Directory)
        if ($after.GetSecurityDescriptorSddlForm($access) -cne $before.GetSecurityDescriptorSddlForm($access)) {
            throw 'Preflight changed the parent access rules.'
        }
    } finally {
        $acl.RemoveAccessRuleSpecific($rule)
        [IO.FileSystemAclExtensions]::SetAccessControl($Directory, $acl)
    }
}

if ($fixture.Exists) { throw 'The fixture already exists.' }
$fixture.Create()
try {
    $parent.Create()
    # Verify this profile before varying the synthetic ACLs.
    Assert-Preflight
    [IO.Directory]::Delete($homePath)
    foreach ($suffix in '.', ' ', '\.', '\..\parent', '\NUL.txt', ':stream', '\ALIAS~1', '/child') {
        Assert-Preflight 'Use a Windows parent path without aliases' ($parent.FullName + $suffix)
    }
    $redirect = Join-Path $fixture.FullName 'redirect'
    [void](New-Item -ItemType Junction -Path $redirect -Target $parent.FullName)
    try {
        Assert-Preflight 'The trusted parent must exist' $redirect
    } finally {
        [IO.Directory]::Delete($redirect)
    }
    Assert-UntrustedGrant $fixture DeleteSubdirectoriesAndFiles
    Assert-UntrustedGrant $parent CreateDirectories
    if ([IO.Directory]::Exists($homePath)) { throw 'A refused preflight created a recovery home.' }

    # An ordinary directory at the expected name is never adopted or repaired.
    $existing = [IO.Directory]::CreateDirectory($homePath)
    Assert-Preflight 'Recovery access must be limited'
    if ([IO.FileSystemAclExtensions]::GetAccessControl($existing).AreAccessRulesProtected) {
        throw 'Preflight changed the existing recovery home.'
    }
    $existing.Delete()

    Assert-Preflight
    [void][IO.Directory]::CreateDirectory($store)
    foreach ($name in 'journal','0a','0b','1a','1b','2a','2b','3a','3b') {
        Add-FixtureFile $name
    }
    Assert-UntrustedGrant $fixture ChangePermissions
    Assert-UntrustedGrant $parent DeleteSubdirectoriesAndFiles
    $aliasPath = Join-Path $parent.FullName 'alias'
    [void](New-Item -ItemType HardLink -Path $aliasPath -Target (Join-Path $store 'journal'))
    try {
        Assert-Preflight 'Missing or redirected recovery storage'
    } finally {
        [IO.File]::Delete($aliasPath)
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
        Add-FixtureFile 'outcomes'
        Assert-Preflight
        [IO.File]::Delete((Join-Path $store 'outcomes'))
        [IO.File]::Delete((Join-Path $store 'plan-a'))
        Assert-Preflight
        [IO.File]::Delete((Join-Path $store 'plan-b'))
    }
    [IO.File]::Delete((Join-Path $store 'attempts'))
    foreach ($name in 'attempts.bak', 'outcomes.bak', 'Outcomes', 'plan-c', 'plan-a.bak', 'Plan-b') {
        Add-FixtureFile $name
        Assert-Preflight 'Unexpected recovery file.'
        [IO.File]::Delete((Join-Path $store $name))
    }

    # An additional explicit rule for the current account violates the
    # single-rule policy without granting another account access.
    foreach ($name in 'attempts', 'outcomes', 'plan-a', 'plan-b') {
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
    # A private file must inherit the store policy, even when its single
    # explicit rule would appear to grant the same rights to the same user.
    $file = [IO.FileInfo]::new((Join-Path $store 'journal'))
    $acl = [IO.FileSystemAclExtensions]::GetAccessControl($file)
    $acl.SetAccessRuleProtection($true, $true)
    [IO.FileSystemAclExtensions]::SetAccessControl($file, $acl)
    Assert-Preflight 'Recovery access must be limited'
    'Windows recovery preflight passed. Rejected unsafe parents, links, aliases, unknown files and unexpected permissions.'
} finally {
    foreach ($path in $created) { [IO.File]::Delete($path) }
    foreach ($directory in $store, $homePath, $parent.FullName, $fixture.FullName) {
        if ([IO.Directory]::Exists($directory)) { [IO.Directory]::Delete($directory) }
    }
}
