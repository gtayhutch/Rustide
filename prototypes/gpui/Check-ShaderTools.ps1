# PowerShell 7. Reproduce the first fxc candidate for this Windows x64
# assessment. This reads SDK files without invoking the compiler or Cargo.
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'This shader tool snapshot covers Windows x64 only.'
}
foreach ($name in 'GPUI_SHADERS_DIR','GPUI_FXC_PATH') {
    if (Test-Path "Env:$name") { throw "Unreviewed shader override: $name" }
}

# find-msvc-tools 0.1.18 reads the 32-bit registry view, then chooses the
# lexically greatest 10.* directory containing ucrt, before SDK fallbacks.
$machine = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine','Registry32')
try {
    $key = $machine.OpenSubKey('SOFTWARE\Microsoft\Windows Kits\Installed Roots')
    if (!$key) { throw 'Missing Windows Kits registry key.' }
    try {
        if ($key.GetValueKind('KitsRoot10') -ne 'String') { throw 'Expected REG_SZ for KitsRoot10.' }
        $root = $key.GetValue('KitsRoot10')
    } finally {
        $key.Dispose()
    }
} finally {
    $machine.Dispose()
}
if (![IO.Path]::IsPathFullyQualified($root)) { throw 'Expected an absolute Windows Kits root.' }
$version = ''
foreach ($dir in Get-ChildItem -LiteralPath (Join-Path $root 'lib') -Directory -Force) {
    if ($dir.Name.StartsWith('10.', [StringComparison]::Ordinal) -and
        [string]::CompareOrdinal($dir.Name, $version) -gt 0 -and
        (Test-Path -LiteralPath (Join-Path $dir.FullName 'ucrt') -PathType Container)) {
        $version = $dir.Name
    }
}
if ($version -cne '10.0.26100.0') { throw "Review the changed UCRT selection '$version'." }

# Stop on a missing or changed first candidate. Never search PATH or try
# another SDK. The adjacent DLL is an input candidate, not a loader trace.
$hashes = [ordered]@{
    'fxc.exe' = '005EFF830845789C7EFB2831A0B41950EE6954E9BCD93BAF50DE67AD537728B2'
    'd3dcompiler_47.dll' = '1557ADAB24404308657D7902FDAC82CE07A120987A849ACAB690AB402FECF449'
}
foreach ($file in $hashes.Keys) {
    $path = Join-Path $root "bin\$version\x64\$file"
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash -cne $hashes[$file]) {
        throw "Review changed shader tool bytes for $file."
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $path
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '^CN=Microsoft Corporation,') {
        throw "Review the signature for $file."
    }
    "$version x64 $file matches the reviewed SHA-256 and Microsoft signature."
}
