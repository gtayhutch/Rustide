# PowerShell 7. With no arguments, build only the dependency-free fixture.
# Supply -Executable to inspect an existing native probe after admission.
param(
    [string]$Executable,
    [string]$ManifestTool = "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.0.26100.0\x64\mt.exe"
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# MSVC can reorder elements and change namespace prefixes. Compare expanded
# names and values while retaining parentage, duplicates and extra attributes.
function Get-ManifestRecord([System.Xml.XmlElement]$Node, [string]$Parent) {
    $path = "$Parent/{$($Node.NamespaceURI)}$($Node.LocalName)"
    $path
    foreach ($attribute in $Node.Attributes) {
        if ($attribute.NamespaceURI -ne 'http://www.w3.org/2000/xmlns/') {
            "$path/@{$($attribute.NamespaceURI)}$($attribute.LocalName)=$($attribute.Value)"
        }
    }
    foreach ($child in $Node.ChildNodes) {
        if ($child -is [System.Xml.XmlElement]) {
            Get-ManifestRecord $child $path
        } elseif ($child -is [System.Xml.XmlText]) {
            "$path=$($child.Value.Trim())"
        }
    }
}

function Read-ManifestRecord([string]$Path) {
    $xml = [xml]::new()
    $xml.XmlResolver = $null
    $xml.Load($Path)
    Get-ManifestRecord $xml.DocumentElement ''
}

if ($Executable) { $Executable = (Resolve-Path -LiteralPath $Executable).Path }
$ManifestTool = (Resolve-Path -LiteralPath $ManifestTool).Path
$signature = Get-AuthenticodeSignature -LiteralPath $ManifestTool
if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation,') {
    throw 'Expected a valid Microsoft-signed Windows SDK manifest tool.'
}

Push-Location $PSScriptRoot
try {
    $graph = cargo metadata --format-version 1 --locked --offline | ConvertFrom-Json -AsHashtable
    $backend = @($graph.packages | Where-Object name -eq 'gpui_platform_windows')
    if ($backend.Count -ne 1) { throw 'Expected one locked Windows backend.' }
    $reference = Join-Path (Split-Path $backend[0].manifest_path) 'resources/gpui.manifest.xml'
    $expected = @(Read-ManifestRecord $reference)
    if (Compare-Object $expected @(Read-ManifestRecord "$PSScriptRoot/windows.manifest") -CaseSensitive) {
        throw 'Local Windows manifest differs from the pinned GPUI settings.'
    }

    if ($Executable) {
        $binaries = @($Executable)
    } else {
        $fixture = cargo metadata --no-default-features --format-version 1 --locked --offline | ConvertFrom-Json -AsHashtable
        if ($fixture.packages.Count -ne 1 -or $fixture.packages[0].name -ne 'rustide-gpui-probe') {
            throw 'Manifest fixture unexpectedly includes dependencies.'
        }
        $binaries = foreach ($profile in 'dev','release') {
            $output = cargo build --bin rustide-gpui-probe --no-default-features --locked --offline --profile $profile --message-format=json
            if ($LASTEXITCODE) { throw "Manifest fixture failed to link in $profile." }
            $artifacts = @($output | ConvertFrom-Json | Where-Object { $_.reason -eq 'compiler-artifact' -and $_.executable })
            if ($artifacts.Count -ne 1) { throw "Expected one $profile executable." }
            $artifacts[0].executable
        }
    }
    foreach ($binary in $binaries) {
        $xmlPath = [System.IO.Path]::GetTempFileName()
        try {
            & $ManifestTool -nologo "-inputresource:$binary;#1" "-out:$xmlPath"
            if ($LASTEXITCODE) { throw 'Could not read application manifest resource 1.' }
            if (Compare-Object $expected @(Read-ManifestRecord $xmlPath) -CaseSensitive) {
                throw 'Embedded manifest differs from the pinned GPUI settings.'
            }
            "Verified embedded manifest in $binary"
        } finally {
            Remove-Item -LiteralPath $xmlPath
        }
    }
} finally {
    Pop-Location
}
