#Requires -Version 7.4
# Explicit host check before a replacement in a stable, trusted directory.
# The editor never invokes this on open. Keep Rust's identity and byte checks.
[CmdletBinding()]
param([string] $Path, [switch] $Isolated)
if ($Isolated) { $env:PSModulePath = [IO.Path]::Combine($PSHOME, 'Modules') }
$ErrorActionPreference = 'Stop'

function Test-PlainReplacement {
    if (!$IsWindows -or $Path -cnotmatch '^[A-Za-z]:\\' -or $Path.Length -gt 32767) {
        return $false
    }
    $drive = [IO.DriveInfo]::new($Path.Substring(0, 3))
    if ($drive.DriveType -ne 'Fixed' -or $drive.DriveFormat -ne 'NTFS') { return $false }
    $parent = $drive.RootDirectory
    foreach ($part in $Path.Substring(3).Split('\')) {
        if (!$part -or $part -match '[\x00-\x1f/:*?"<>|]|[ .]\z' -or
            $part -match '^(con|prn|aux|nul|conin\$|conout\$|(?:com|lpt)[0-9¹²³]) *(?:\.|\z)' -or
            !$parent.Exists -or ($parent.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            return $false
        }
        $parent = [IO.DirectoryInfo]::new([IO.Path]::Combine($parent.FullName, $part))
    }
    $file = [IO.FileInfo]::new($Path)
    # Match the Rust allowlist of ordinary attributes, including hidden files.
    if (!$file.Exists -or ([int]$file.Attributes -band (-bnot 0x20a6))) { return $false }
    $literal = 'Microsoft.PowerShell.Core\FileSystem::' + $Path
    $item = Microsoft.PowerShell.Management\Get-Item -LiteralPath $literal -Force
    if ($item -isnot [IO.FileInfo] -or $item.LinkType) { return $false }
    $streams = @(Microsoft.PowerShell.Management\Get-Item -LiteralPath $literal -Stream '*' -Force |
        Microsoft.PowerShell.Utility\Select-Object -First 2)
    if ($streams.Count -ne 1 -or $streams[0].Stream -cne ':$DATA') { return $false }

    $acl = [IO.FileSystemAclExtensions]::GetAccessControl($file)
    $sidType = [Security.Principal.SecurityIdentifier]
    if ($acl.AreAccessRulesProtected -or $acl.GetAccessRules($true, $false, $sidType).Count) {
        return $false
    }
    # Inherited permissions may be stale after a move. Compare owner, group
    # and DACL against an empty, exclusively created sibling in this directory.
    $probe = [IO.Path]::Combine($file.DirectoryName, [IO.Path]::GetRandomFileName())
    $handle = [IO.FileStream]::new($probe, [IO.FileMode]::CreateNew, [IO.FileAccess]::ReadWrite,
        [IO.FileShare]::None, 4096, [IO.FileOptions]::DeleteOnClose)
    try {
        $fresh = [IO.FileSystemAclExtensions]::GetAccessControl($handle)
        return [Convert]::ToBase64String($acl.GetSecurityDescriptorBinaryForm()) -ceq
            [Convert]::ToBase64String($fresh.GetSecurityDescriptorBinaryForm())
    } finally {
        $handle.Dispose()
    }
}

try { $eligible = Test-PlainReplacement } catch { $eligible = $false }
if ($eligible -isnot [bool] -or !$eligible) {
    throw 'Replacement requires a plain local file with inherited permissions.'
}
