#Requires -Version 7.4
# Explicit Windows host preflight. Never launched by the editor on folder open.
# Pass the returned path to RecoveryWorker::start only after successful verification.
[CmdletBinding()]
param(
    [string] $Parent = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
)
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or ![IO.Path]::IsPathFullyQualified($Parent) -or $Parent -notmatch '^[a-zA-Z]:\\') {
    throw 'Use an absolute user-local Windows directory.'
}
$base = [IO.DirectoryInfo]::new($Parent)
$drive = [IO.DriveInfo]::new($base.Root.FullName)
if ($drive.DriveType -ne 'Fixed' -or $drive.DriveFormat -ne 'NTFS') {
    throw 'Recovery storage requires a fixed NTFS volume.'
}
for ($cursor = $base; $cursor; $cursor = $cursor.Parent) {
    if (!$cursor.Exists -or ($cursor.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'The trusted parent must exist without redirected components.'
    }
}

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
try { $sid = $identity.User } finally { $identity.Dispose() }
$inherit = [Security.AccessControl.InheritanceFlags]'ContainerInherit,ObjectInherit'
$full = [Security.AccessControl.FileSystemRights]::FullControl

function Assert-PrivateEntry([IO.FileSystemInfo] $Entry, [bool] $IsRoot) {
    if (!$Entry.Exists -or ($Entry.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Missing or redirected recovery storage.'
    }
    $acl = [IO.FileSystemAclExtensions]::GetAccessControl($Entry)
    $type = [Security.Principal.SecurityIdentifier]
    $rules = $acl.GetAccessRules($true, $true, $type)
    if (!$acl.GetOwner($type).Equals($sid) -or $rules.Count -ne 1 -or
        !$rules[0].IdentityReference.Equals($sid) -or $rules[0].AccessControlType -ne 'Allow' -or
        $rules[0].FileSystemRights -ne $full -or $rules[0].PropagationFlags -ne 'None' -or
        ($Entry -is [IO.DirectoryInfo] -and $rules[0].InheritanceFlags -ne $inherit) -or
        ($IsRoot -and !$acl.AreAccessRulesProtected)) {
        throw 'Recovery access must be limited to the current account. Existing permissions were left intact.'
    }
}

$homePath = Join-Path $base.FullName 'Rustide-Recovery-v1'
$root = [IO.DirectoryInfo]::new($homePath)
if (!(Test-Path -LiteralPath $homePath)) {
    $security = [Security.AccessControl.DirectorySecurity]::new()
    $security.SetOwner($sid)
    $security.SetAccessRuleProtection($true, $false)
    $security.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $sid, $full, $inherit, [Security.AccessControl.PropagationFlags]::None,
        [Security.AccessControl.AccessControlType]::Allow))
    # Apply the descriptor at creation. Never tighten an existing directory in place.
    [IO.FileSystemAclExtensions]::Create($root, $security)
    $root.Refresh()
}
Assert-PrivateEntry $root $true
$count = 0
foreach ($store in $root.EnumerateFileSystemInfos()) {
    $count++
    if ($count -gt 256 -or $store -isnot [IO.DirectoryInfo] -or $store.Name -cnotmatch '^workspace-[0-9a-f]{32}$') {
        throw 'Review the contents of the private recovery directory.'
    }
    Assert-PrivateEntry $store $false
    $files = 0
    foreach ($entry in $store.EnumerateFileSystemInfos()) {
        $files++
        # Nine draft files, an optional review log and up to two planning banks.
        if ($files -gt 12 -or $entry -isnot [IO.FileInfo] -or $entry.Name -cnotmatch '^(journal|[0-3][ab]|attempts|plan-[ab])\z') {
            throw 'Unexpected recovery file.'
        }
        Assert-PrivateEntry $entry $false
    }
}
$root.FullName
