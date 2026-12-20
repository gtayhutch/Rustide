# Run from PowerShell 7 after fetching the locked sources. No dependency is built.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Push-Location $PSScriptRoot
try {
    # Inspect the caller's environment before even asking Cargo for metadata.
    # This check cannot constrain a separate process or a later Cargo config.
    foreach ($name in 'ICU4X_DATA_DIR','STRUM_DEBUG','GPUI_SHADERS_DIR','GPUI_FXC_PATH',
                      'RUSTC_WRAPPER','RUSTC_WORKSPACE_WRAPPER','RUSTC_BOOTSTRAP',
                      'RUSTC','RUSTFLAGS','CARGO_ENCODED_RUSTFLAGS','CARGO_BUILD_RUSTC_WRAPPER',
                      'CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS','CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER') {
        if (Test-Path "Env:$name") { throw "Unreviewed host override: $name" }
    }
    $pin = (Get-Content rust-toolchain.toml -Raw) -match '(?m)^channel = "([0-9.]+)"'
    if (!$pin) { throw 'Expected an exact stable toolchain pin.' }
    $compiler = $Matches[1]
    if ((rustc -V).Split(' ')[1] -ne $compiler -or (cargo -V).Split(' ')[1] -ne $compiler) {
        throw "Run with rustc and Cargo $compiler. Check rustup overrides."
    }
    $graph = cargo metadata --format-version 1 --locked --offline | ConvertFrom-Json -AsHashtable
    if ($LASTEXITCODE) { throw 'Locked metadata failed.' }
    $packages = @{}
    foreach ($package in $graph.packages) {
        if (!$package.source) {
            if ($package.id -ne $graph.resolve.root) { throw "Unreviewed path package $($package.name)" }
            continue
        }
        $key = "$($package.name) v$($package.version)"
        if ($packages.ContainsKey($key)) { throw "Ambiguous source for $key" }
        if ($package.rust_version -and [version]$package.rust_version -gt [version]$compiler) {
            throw "$key requires Rust $($package.rust_version)"
        }
        $packages[$key] = $package
    }
    $inventory = Import-Csv inventory.csv
    if ($packages.Count -ne $inventory.Count) { throw 'Lockfile inventory size changed. Review the new graph.' }
    foreach ($row in $inventory) {
        $key = "$($row.package) v$($row.version)"
        if ($packages[$key].source -cne $row.source) { throw "Source changed for $key" }
    }

    # Cargo can unify additional features through transitive edges. Inspect the
    # selected features on each native target even when both dependencies opt out.
    foreach ($target in 'x86_64-pc-windows-msvc','aarch64-apple-darwin','x86_64-apple-darwin') {
        $tree = cargo tree --target $target --prefix none --format '{p}|{f}' --locked --offline
        if ($LASTEXITCODE) { throw "Tree failed for $target" }
        $selected = @{}
        foreach ($line in $tree) {
            if ($line -notmatch '^([^ ]+ v[^ ]+?) *(?:\(.*\))?\|([^ ]*)') { continue }
            $key = $Matches[1]
            $features = $Matches[2]
            if ($key -like 'rustide-gpui-probe v*') { continue }
            if (!$packages.ContainsKey($key)) { throw "Unexpected package $key on $target" }
            if ($key -match '^gpui(_platform)? v' -and $features) { throw "Unexpected features on $key for $target" }
            if (!$selected.ContainsKey($key)) { $selected[$key] = @{} }
            if (!$features) { $features = '(none)' }
            $selected[$key][$features] = $true
        }
        $renderer = if ($target -like '*windows*') { 'gpui_renderer_d3d11' } else { 'gpui_renderer_metal' }
        $platform = 'gpui_platform'
        if ($target -like '*windows*') {
            $platform = 'gpui_platform_windows'
            if ($selected.Keys -match '^(gpui_platform|embed-resource|vswhom|vswhom-sys) v') {
                throw 'Windows SDK fallback or platform selector returned to the graph.'
            }
            $backend = @($selected.Keys -like 'gpui_platform_windows v*')
            if ($backend.Count -ne 1 -or $selected[$backend[0]].Count -ne 1 -or
                !$selected[$backend[0]].ContainsKey('d3d11')) {
                throw 'Expected exactly the d3d11 feature on the direct Windows backend.'
            }
        }
        foreach ($required in 'gpui',$platform,'accesskit',$renderer) {
            if (!($selected.Keys -like "$required v*")) { throw "Missing $required on $target" }
        }
        if ($selected.Keys -match '^(image|ttf-parser|paste) v') { throw "Recheck codecs or advisories on $target" }
        $unknown = 0
        foreach ($row in $inventory) {
            $key = "$($row.package) v$($row.version)"
            if ($selected.ContainsKey($key) -ne [bool]$row.$target) { throw "Target selection changed for $key on $target" }
            if ($row.$target) {
                $expected = $row.$target.Split(';')
                if (Compare-Object $expected @($selected[$key].Keys) -CaseSensitive) { throw "Features changed for $key on $target" }
            }
            if ($row.$target -and !$packages[$key].rust_version) { $unknown++ }
        }
        "$target selected $($selected.Count) external packages, $unknown without declared Rust minimums"
    }
} finally {
    Pop-Location
}
