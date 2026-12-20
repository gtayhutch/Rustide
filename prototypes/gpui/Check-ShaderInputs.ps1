#Requires -Version 7.4
# Static Windows x64 review. No dependency build, shader compilation or loading.
param([string] $ReferenceArchive)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Assert-ShaderSourceSet([string] $Root, [string[]] $Names, [string] $Expected) {
    # Ordinally sorted UTF-8 lines of relative path, space, lowercase SHA-256, LF.
    [Array]::Sort($Names, [StringComparer]::Ordinal)
    $lines = foreach ($name in $Names) {
        $file = Get-Item -LiteralPath (Join-Path $Root $name)
        if ($file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Unexpected source type for $name."
        }
        $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        "$name $hash"
    }
    $bytes = [Text.Encoding]::UTF8.GetBytes(($lines -join "`n") + "`n")
    if ([Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)) -ne $Expected) {
        throw "Review changed source bytes under $Root."
    }
}

# Cargo can inject shader overrides through configuration. Check before metadata.
$directories = @($env:CARGO_HOME ?? (Join-Path $HOME '.cargo'))
for ($p = Get-Item -LiteralPath $PSScriptRoot; $p; $p = $p.Parent) {
    $directories += Join-Path $p.FullName '.cargo'
}
foreach ($dir in $directories) {
    foreach ($name in 'config', 'config.toml') {
        if (Test-Path -LiteralPath (Join-Path $dir $name)) { throw 'Review Cargo configuration first.' }
    }
}
foreach ($name in 'WindowsSdkDir','WindowsSDKVersion') {
    if (Test-Path "Env:$name") { throw "Review SDK environment override $name." }
}
& "$PSScriptRoot/Check-Graph.ps1"
& "$PSScriptRoot/Check-ShaderTools.ps1"
Push-Location $PSScriptRoot
try {
    $graph = cargo metadata --format-version 1 --locked --offline | ConvertFrom-Json -AsHashtable
    $renderer = @($graph.packages | Where-Object name -CEQ gpui_renderer_d3d11)
    $helper = @($graph.packages | Where-Object name -CEQ find-msvc-tools)
    $rev = 'ae352876787d0f3ec39592b7ba8fc6186eb4700e'
    if ($renderer.Count -ne 1 -or $renderer[0].source -cne "git+https://github.com/zed-industries/gpui?rev=$rev#$rev" -or
        $helper.Count -ne 1 -or $helper[0].version -cne '0.1.18') {
        throw 'D3D11 source identity changed.'
    }
    $chain = @(cargo tree --locked --offline --target x86_64-pc-windows-msvc -i find-msvc-tools --edges normal,build --prefix none --format '{p}|{f}')
    if ($chain.Count -ne 4 -or $chain[0] -cne 'find-msvc-tools v0.1.18|' -or
        $chain[1] -cnotlike 'gpui_renderer_d3d11 v0.3.0 *|' -or $chain[2] -cnotlike 'gpui_platform_windows v0.3.0 *|d3d11') {
        throw 'Review D3D11 build dependencies.'
    }
} finally {
    Pop-Location
}

$finder = Split-Path $helper[0].manifest_path
$helperFiles = @('Cargo.toml','src/com.rs','src/find_tools.rs','src/lib.rs','src/registry.rs',
    'src/setup_config.rs','src/tool.rs','src/vs_instances.rs','src/winapi.rs','src/windows_link.rs',
    'src/windows_sys_bindings.rs','src/windows_sys.rs')
Assert-ShaderSourceSet $finder $helperFiles 'f03ef371f3d9827679e6ef22627e79d663eaf7ccb1a168d8515f98f6801b4c8d'
$root = Split-Path $renderer[0].manifest_path
$rendererFiles = @('Cargo.toml','build.rs','src/directx_devices.rs','src/directx_renderer.rs',
    'src/shaders.hlsl','src/gpui_renderer_d3d11.rs','src/directx_atlas.rs','src/headless.rs')
$inputs = @('Cargo.toml') + @($rendererFiles | ForEach-Object { 'crates/gpui_renderer_d3d11/' + $_ })
Assert-ShaderSourceSet (Split-Path (Split-Path $root)) $inputs 'b73e977625d2b88469629c96355d390f37a8e10578e35e61716a74679ead0a82'
$types = @('atlas','color','geometry','path','path/winding','platform','scene','transformation') |
    ForEach-Object { 'crates/gpui/src/' + $_ + '.rs' }
Assert-ShaderSourceSet (Split-Path (Split-Path $root)) $types 'dbc21a89ce84711fd5a20940a465ab21c641f67b4f9ff4cac286f5cc3dbf1529'

$source = Join-Path $root 'src/shaders.hlsl'
$digest = (Get-FileHash -Algorithm SHA256 -LiteralPath $source).Hash.ToLowerInvariant()
$hlsl = Get-Content -Raw -LiteralPath $source
$rust = Get-Content -Raw -LiteralPath (Join-Path $root 'src/directx_renderer.rs')
$objects = [ordered]@{}
foreach ($module in 'quad','opaque_quad','shadow','path_tile','underline','monochrome_sprite','subpixel_sprite','polychrome_sprite') {
    foreach ($stage in 'vertex','fragment') {
        $suffix = if ($stage -eq 'vertex') { 'vs' } else { 'ps' }
        $entry = $module + '_' + $stage
        $stem = $module + '_' + $suffix
        if ([regex]::Matches($hlsl, "(?m)^\w+ $entry\(").Count -ne 1 -or
            [regex]::Matches($rust, ('compiled_shader!\("' + $stem + '"\)')).Count -ne 1) {
            throw "Missing or duplicated shader mapping for $entry."
        }
        $objects["$stem.cso"] = if ($stage -eq 'vertex') { 0x10041 } else { 0x41 }
    }
}
"29 source files match. $($objects.Count) shader mappings verified. HLSL SHA-256 $digest"
if (!$PSBoundParameters.ContainsKey('ReferenceArchive')) { return }

# Only this exact upstream archive may be decoded. Never extract its contents.
$archive = Get-Item -LiteralPath $ReferenceArchive
if ($archive.Length -ne 16966 -or ($archive.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'Unexpected shader reference file.'
}
$raw = [IO.File]::ReadAllBytes($archive.FullName)
$hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($raw))
if ($hash -ne '517e2ecefd285b5917f67728807d420261b6cb19eafe1b4e462955d929ea0f64') {
    throw 'Unexpected shader reference archive hash.'
}
$compressed = [IO.MemoryStream]::new($raw)
$gzip = [IO.Compression.GZipStream]::new($compressed, [IO.Compression.CompressionMode]::Decompress)
$tar = [System.Formats.Tar.TarReader]::new($gzip)
try {
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    while ($item = $tar.GetNextEntry()) {
        if ($item.EntryType -ne 'RegularFile' -or !$seen.Add($item.Name) -or $item.Length -gt 16384) {
            throw 'Unexpected shader reference member.'
        }
        $data = [byte[]]::new($item.Length)
        $item.DataStream.ReadExactly($data, 0, $data.Length)
        if ($item.Name -ceq 'shaders.sha256') {
            if ([Text.Encoding]::ASCII.GetString($data) -cne "$digest`n") { throw 'Source digest mismatch.' }
            continue
        }
        if ($item.Name -cnotin $objects.Keys -or $data.Length -lt 32 -or
            [Text.Encoding]::ASCII.GetString($data, 0, 4) -cne 'DXBC' -or
            [BitConverter]::ToUInt32($data, 24) -ne $data.Length) {
            throw 'Unexpected DXBC container.'
        }
        $count = [BitConverter]::ToUInt32($data, 28)
        if ($count -gt 32 -or 32+4*$count -gt $data.Length) { throw 'Invalid DXBC table.' }
        $programs = 0
        $definitions = 0
        for ($i = 0; $i -lt $count; $i++) {
            $offset = [BitConverter]::ToUInt32($data, 32+4*$i)
            if ($offset -lt 32+4*$count -or $offset -gt $data.Length-8) { throw 'Invalid DXBC offset.' }
            $size = [BitConverter]::ToUInt32($data, $offset+4)
            if ($size -gt $data.Length-$offset-8) { throw 'Invalid DXBC part length.' }
            if ([Text.Encoding]::ASCII.GetString($data, $offset, 4) -ceq 'RDEF') {
                $definitions++
                if ($size -lt 28) { throw 'Truncated reflection.' }
                & "$PSScriptRoot/Check-ShaderResources.ps1" -Name $item.Name -Rdef $data[($offset+8)..($offset+7+$size)]
            }
            if ([Text.Encoding]::ASCII.GetString($data, $offset, 4) -cin 'SHDR','SHEX') {
                $programs++
                if ($size -lt 8 -or [BitConverter]::ToUInt32($data, $offset+8) -ne $objects[$item.Name]) {
                    throw 'Unexpected shader stage or profile.'
                }
            }
        }
        if ($programs -ne 1) { throw 'Expected one program per shader.' }
        if ($definitions -ne 1) { throw 'Expected one resource definition per shader.' }
    }
    if ($seen.Count -ne 17) { throw 'Incomplete shader reference.' }
    'Verified all 16 programs, profiles, resource registers, buffer sizes and top-level offsets.'
} finally {
    $tar.Dispose()
    $gzip.Dispose()
    $compressed.Dispose()
}
