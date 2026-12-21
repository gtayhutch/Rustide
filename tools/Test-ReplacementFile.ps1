#Requires -Version 7.4
$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'This test requires Windows.' }
$preflight = Join-Path $PSScriptRoot 'Assert-ReplacementFile.ps1'
$base = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
$root = [IO.Directory]::CreateDirectory((Join-Path $base ('rustide-replacement-' + [guid]::NewGuid())))
$file = Join-Path $root.FullName 'plain [a]'
$link = Join-Path $root.FullName 'alias'
$redirect = Join-Path $root.FullName 'redirect'
$sub = Join-Path $root.FullName 'sub'
$moved = Join-Path $sub 'moved'
$stream = $file + ':custom'

function Assert-Refused([string] $Candidate) {
    try {
        & $preflight -Path $Candidate
    } catch {
        if ($_.Exception.Message -ceq 'Replacement requires a plain local file with inherited permissions.') {
            return
        }
        throw
    }
    throw 'Replacement preflight should have refused this case.'
}

try {
    [IO.File]::WriteAllText($file, 'original')
    & $preflight -Path $file
    Assert-Refused ($file + '.')
    Assert-Refused ($file + ' ')
    Assert-Refused $root.FullName
    Assert-Refused $link
    Assert-Refused 'relative'

    [IO.File]::WriteAllText($stream, 'extra')
    Assert-Refused $file
    Assert-Refused $stream
    if ([IO.File]::ReadAllText($stream) -cne 'extra') { throw 'A stream changed.' }
    [IO.File]::Delete($stream)
    & $preflight -Path $file

    [void](New-Item -ItemType HardLink -Path $link -Target $file)
    Assert-Refused $file
    [IO.File]::Delete($link)
    [void][IO.Directory]::CreateDirectory($sub)
    [IO.File]::Move($file, $moved)
    & $preflight -Path $moved
    [void](New-Item -ItemType Junction -Path $redirect -Target $sub)
    Assert-Refused (Join-Path $redirect 'moved')
    [IO.Directory]::Delete($redirect)
    [IO.File]::Move($moved, $file)
    & $preflight -Path $file

    # An inherited-only DACL can still mismatch after a same-volume move.
    $folder = [IO.DirectoryInfo]::new($sub)
    $acl = [IO.FileSystemAclExtensions]::GetAccessControl($folder)
    $acl.SetAccessRuleProtection($true, $false)
    $owner = $acl.GetOwner([Security.Principal.SecurityIdentifier])
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $owner, 'FullControl', 'ContainerInherit, ObjectInherit', 'None', 'Allow'))
    [IO.FileSystemAclExtensions]::SetAccessControl($folder, $acl)
    [IO.File]::Move($file, $moved)
    Assert-Refused $moved
    [IO.File]::Move($moved, $file)
    $folder.Delete()

    $info = [IO.FileInfo]::new($file)
    $acl = [IO.FileSystemAclExtensions]::GetAccessControl($info)
    $acl.SetAccessRuleProtection($true, $true)
    [IO.FileSystemAclExtensions]::SetAccessControl($info, $acl)
    Assert-Refused $file
    if (![IO.FileSystemAclExtensions]::GetAccessControl($info).AreAccessRulesProtected -or
        [IO.File]::ReadAllText($file) -cne 'original' -or $root.GetFileSystemInfos().Length -ne 1) {
        throw 'A preflight altered its fixture or left a probe behind.'
    }
    'Windows replacement eligibility passed.'
} finally {
    if ([IO.Directory]::Exists($redirect)) { [IO.Directory]::Delete($redirect) }
    if ([IO.Directory]::Exists($sub)) {
        [IO.File]::Delete($moved)
        [IO.Directory]::Delete($sub)
    }
    [IO.File]::Delete($link)
    [IO.File]::Delete($file)
    [IO.Directory]::Delete($root.FullName)
}
