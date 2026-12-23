#Requires -Version 7.4
# Explicit development fixture. Never run on opening a folder.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'This fixture requires Windows.' }
$parent = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
if ($parent -cnotmatch '^[A-Za-z]:\\' -or $parent -cne $env:LOCALAPPDATA) {
    throw 'A local application data folder is required.'
}
$name = 'rustide-b6-' + [Guid]::NewGuid().ToString('N')
$root = New-Item -ItemType Directory -Path ([IO.Path]::Combine($parent, $name))
$project = New-Item -ItemType Directory -Path ([IO.Path]::Combine($root.FullName, 'project'))
function Write-SyntheticFile([string] $Path, [string] $Text) {
    $file = [IO.File]::Open($Path, [IO.FileMode]::CreateNew)
    try {
        $file.Write([Text.Encoding]::UTF8.GetBytes($Text))
        $file.Flush($true)
    } finally { $file.Dispose() }
}
Write-SyntheticFile ([IO.Path]::Combine($project.FullName, 'practice.txt')) "Synthetic document`r`nSecond line`r`n"
Write-SyntheticFile ([IO.Path]::Combine($root.FullName, 'fixture')) 'Rustide synthetic project v1'
$project.FullName
