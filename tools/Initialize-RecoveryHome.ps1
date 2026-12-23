#Requires -Version 7.4
# Explicit Windows host preflight. Never launched by the editor on folder open.
# Pass the returned path to RecoveryWorker::start only after successful verification.
[CmdletBinding()]
param(
    [string] $Parent = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData),
    [switch] $Isolated
)
if ($Isolated) { $env:PSModulePath = [IO.Path]::Combine($PSHOME, 'Modules') }
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
if (!$IsWindows -or $Parent.Length -gt 32767 -or $Parent -cnotmatch '^[A-Za-z]:\\') {
    throw 'Use an absolute user-local Windows directory.'
}
# Check the spelling before DirectoryInfo can collapse a component. Use only
# a trusted local drive letter and a long path supplied by the host.
$parts = $Parent.Substring(3).Split('\')
foreach ($part in $parts) {
    if (!$part -or $part.IndexOfAny([IO.Path]::GetInvalidFileNameChars()) -ge 0 -or
        $part -match '[. ]\z|~[0-9]+(?:\.|\z)' -or
        $part.Split('.')[0].TrimEnd() -match '^(CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(?:COM|LPT)[1-9\u00b9\u00b2\u00b3])\z') {
        throw 'Use a Windows parent path without aliases.'
    }
}
$drive = [IO.DriveInfo]::new($Parent.Substring(0, 3))
if ($drive.DriveType -ne 'Fixed' -or $drive.DriveFormat -ne 'NTFS') {
    throw 'Recovery storage requires a fixed NTFS volume.'
}

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
try { $sid = $identity.User } finally { $identity.Dispose() }
$inherit = [Security.AccessControl.InheritanceFlags]'ContainerInherit,ObjectInherit'
$full = [Security.AccessControl.FileSystemRights]::FullControl
$unavailable = [IO.FileAttributes]'ReparsePoint,Offline'
$trusted = @(
    $sid.Value
    'S-1-5-18' # Local System
    'S-1-5-32-544' # Administrators
    'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464' # TrustedInstaller
)

function Get-EntryDescriptor([IO.FileSystemInfo] $Entry) {
    $acl = [IO.FileSystemAclExtensions]::GetAccessControl($Entry)
    # Inspect ACE types and masks directly. Never treat an absent DACL as
    # a list containing no grants, or skip unrecognized kinds of grants.
    $descriptor = [Security.AccessControl.RawSecurityDescriptor]::new($acl.GetSecurityDescriptorBinaryForm(), 0)
    if (!$descriptor.DiscretionaryAcl.Count) { throw 'A recovery path requires an explicit access policy.' }
    $descriptor
}

function Assert-TrustedParent([IO.DirectoryInfo] $Directory) {
    if (!$Directory.Exists -or ($Directory.Attributes -band $unavailable)) {
        throw 'The trusted parent must exist without redirected components.'
    }
    $descriptor = Get-EntryDescriptor $Directory
    if ($descriptor.Owner.Value -notin $trusted) { throw 'Untrusted recovery path owner.' }
    $allowed = [int][Security.AccessControl.FileSystemRights]'ReadAndExecute,Synchronize'
    if (!$Directory.Parent) {
        # Default NTFS system drive policy allows creating sibling directories
        # at the volume root. The entire selected chain must already exist.
        $allowed = $allowed -bor [int][Security.AccessControl.FileSystemRights]::CreateDirectories
    }
    foreach ($ace in $descriptor.DiscretionaryAcl) {
        if ($ace.AceType -notin 'AccessAllowed','AccessDenied') { throw 'Unsupported recovery path rule.' }
        if ($ace.AceType -eq 'AccessDenied' -or ($ace.AceFlags -band [Security.AccessControl.AceFlags]::InheritOnly)) {
            continue
        }
        if ($ace.SecurityIdentifier.Value -notin $trusted -and ($ace.AccessMask -band (-bnot $allowed))) {
            throw 'Untrusted write access to the recovery path.'
        }
    }
}

$base = $drive.RootDirectory
Assert-TrustedParent $base
foreach ($part in $parts) {
    $base = [IO.DirectoryInfo]::new([IO.Path]::Combine($base.FullName, $part))
    Assert-TrustedParent $base
}

function Assert-PrivateEntry([IO.FileSystemInfo] $Entry, [bool] $IsRoot) {
    if (!$Entry.Exists -or ($Entry.Attributes -band $unavailable) -or $Entry.LinkType) {
        throw 'Missing or redirected recovery storage.'
    }
    $descriptor = Get-EntryDescriptor $Entry
    $protected = $descriptor.ControlFlags.HasFlag([Security.AccessControl.ControlFlags]::DiscretionaryAclProtected)
    $flags = [Security.AccessControl.AceFlags]::None
    if (!$IsRoot) { $flags = [Security.AccessControl.AceFlags]::Inherited }
    if ($Entry -is [IO.DirectoryInfo]) {
        $flags = $flags -bor [Security.AccessControl.AceFlags]'ContainerInherit,ObjectInherit'
    }
    $rule = $descriptor.DiscretionaryAcl[0]
    if (!$descriptor.Owner.Equals($sid) -or $descriptor.DiscretionaryAcl.Count -ne 1 -or
        $protected -ne $IsRoot -or $rule.AceType -ne 'AccessAllowed' -or
        !$rule.SecurityIdentifier.Equals($sid) -or $rule.AccessMask -ne [int]$full -or $rule.AceFlags -ne $flags) {
        throw 'Recovery access must be limited to the current account. Existing permissions were left intact.'
    }
}

$homePath = [IO.Path]::Combine($base.FullName, 'Rustide-Recovery-v1')
$root = [IO.DirectoryInfo]::new($homePath)
try {
    [void][IO.File]::GetAttributes($homePath)
} catch [IO.FileNotFoundException] {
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
    if ($count -gt 256 -or $store -isnot [IO.DirectoryInfo] -or $store.Name -cnotmatch '^workspace-[0-9a-f]{32}\z') {
        throw 'Review the contents of the private recovery directory.'
    }
    Assert-PrivateEntry $store $false
    $files = 0
    foreach ($entry in $store.EnumerateFileSystemInfos()) {
        $files++
        # Nine draft files, an optional review log and up to two planning banks.
        if ($files -gt 13 -or $entry -isnot [IO.FileInfo] -or $entry.Name -cnotmatch '^(journal|[0-3][ab]|attempts|outcomes|plan-[ab])\z') {
            throw 'Unexpected recovery file.'
        }
        Assert-PrivateEntry $entry $false
    }
}
$root.FullName
