#Requires -Version 7.4
# Explicit development fixture. Never run on opening a folder.
[CmdletBinding()]
param([switch] $Review)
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
$sample = if ($Review) {
    "services:`r`n  web:`r`n    depends_on:`r`n      db:`r`n        condition: service_started`r`n  db:`r`n    image: postgres`r`n"
} else { "Synthetic document`r`nSecond line`r`n" }
Write-SyntheticFile ([IO.Path]::Combine($project.FullName, 'practice.txt')) $sample
Write-SyntheticFile ([IO.Path]::Combine($root.FullName, 'fixture')) 'Rustide synthetic project v1'
$source = New-Item -ItemType Directory -Path ([IO.Path]::Combine($project.FullName, 'src'))
$config = New-Item -ItemType Directory -Path ([IO.Path]::Combine($project.FullName, 'config'))
Write-SyntheticFile ([IO.Path]::Combine($source.FullName, 'main.rs')) @'
// A small offline sample
fn main() {
    let harbor = "North Pier";
    let ships = 12;
    println!("{harbor} has {ships} ships");
}
'@
Write-SyntheticFile ([IO.Path]::Combine($config.FullName, 'demo.yaml')) @'
# Local sample
harbor:
  name: "North Pier"
  ships: 12
  open: true
'@
Write-SyntheticFile ([IO.Path]::Combine($project.FullName, 'demo.toml')) @'
# Local sample
[harbor]
name = "North Pier"
ships = 12
open = true
'@
$project.FullName
