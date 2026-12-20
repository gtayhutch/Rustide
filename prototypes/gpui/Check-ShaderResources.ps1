# Called by Check-ShaderInputs.ps1 only after matching the pinned archive hash.
# Inspect the Shader Model 4.1 RDEF part as bytes. No graphics API is invoked.
param(
    [Parameter(Mandatory)][string] $Name,
    [Parameter(Mandatory)][byte[]] $Rdef
)
$ErrorActionPreference = 'Stop'
if ($Rdef.Length -lt 28 -or $Rdef.Length -gt 16384) { throw 'Unexpected RDEF size.' }
function Read-Word([int] $Offset) {
    [BitConverter]::ToUInt32($Rdef, $Offset)
}
function Read-Label([int] $Offset) {
    $start = Read-Word $Offset
    $end = [Array]::IndexOf($Rdef, [byte]0, [int]$start)
    if ($end -le $start -or $end - $start -gt 64) { throw 'Invalid RDEF name.' }
    [Text.Encoding]::ASCII.GetString($Rdef, $start, $end - $start)
}

# Reflected name, byte width and field offsets expected from the pinned Rust
# definitions. Mono and subpixel share a layout. The animation ID occupies pad.
$layout = @{
    GlobalParams = '48 gamma_ratios@0 global_viewport_size@16 grayscale_enhanced_contrast@24 subpixel_enhanced_contrast@28 is_bgr@32 depth_scale@36 global_pad@40'
    BatchParams = '16 batch_start_index@0 batch_pad@4'
    quads = '160 order@0 border_style@4 bounds@8 content_mask@24 background@40 border_color@112 corner_radii@128 border_widths@144'
    shadows = '112 order@0 blur_radius@4 bounds@8 corner_radii@24 content_mask@40 color@56 shape_bounds@72 shape_corner_radii@88 inset@104 pad@108'
    underlines = '64 order@0 wave_thickness@4 bounds@8 content_mask@24 color@40 thickness@56 wavy@60'
    mono_sprites = '112 order@0 pad@4 tile@8 bounds@40 content_mask@56 color@72 transformation@88'
    poly_sprites = '96 order@0 pad@4 tile@8 grayscale@40 opacity@44 bounds@48 content_mask@64 corner_radii@80'
    path_tiles = '56 paint@0 curve_start@4 curve_count@8 backdrop@12 top_left@16 bottom_right@24 reference@32 curves_top_left@40 curves_bottom_right@48'
    path_curves = '40 p0@0 p1@8 a@16 b@24 sign@32 pad@36'
    path_paints = '112 bounds@0 content_mask@16 color@32 even_odd@104 pad@108'
}
$vs = 'GlobalParams BatchParams'
$sprite = "t_sprite mono_sprites $vs"
$sampling = 's_sprite t_sprite GlobalParams'
$required = @{
    quad_vs = "quads $vs"
    quad_ps = 'quads'
    opaque_quad_vs = "quads $vs"
    opaque_quad_ps = ''
    shadow_vs = "shadows $vs"
    shadow_ps = 'shadows'
    underline_vs = "underlines $vs"
    underline_ps = 'underlines'
    path_tile_vs = "path_tiles path_paints $vs"
    path_tile_ps = 'path_tiles path_curves path_paints'
    monochrome_sprite_vs = $sprite
    monochrome_sprite_ps = $sampling
    subpixel_sprite_vs = $sprite
    subpixel_sprite_ps = $sampling
    polychrome_sprite_vs = "t_sprite poly_sprites $vs"
    polychrome_sprite_ps = 's_sprite t_sprite poly_sprites'
}
$key = [IO.Path]::GetFileNameWithoutExtension($Name)
$buffers = Read-Word 0
$resources = Read-Word 8
if (!$required.ContainsKey($key) -or $buffers -gt 4 -or $resources -gt 4) {
    throw 'Unexpected shader resource counts.'
}
$bindings = for ($i = 0; $i -lt $resources; $i++) {
    $row = (Read-Word 12) + 32*$i
    $label = Read-Label $row
    $kind, $register = switch -CaseSensitive ($label) {
        GlobalParams { 0, 0 }
        BatchParams { 0, 1 }
        t_sprite { 2, 0 }
        s_sprite { 3, 0 }
        path_curves { 5, 2 }
        path_paints { 5, 3 }
        default { 5, 1 }
    }
    if ((Read-Word ($row+4)) -ne $kind -or (Read-Word ($row+20)) -ne $register -or
        (Read-Word ($row+24)) -ne 1) { throw "Unexpected register in $Name." }
    $label
}
if (($bindings -join ' ') -cne $required[$key]) { throw "Unexpected resource list in $Name." }

$expected = @($bindings | Where-Object { $_ -and $layout.ContainsKey($_) })
$found = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
for ($i = 0; $i -lt $buffers; $i++) {
    $row = (Read-Word 4) + 24*$i
    $label = Read-Label $row
    $count = Read-Word ($row+4)
    $table = Read-Word ($row+8)
    $width = Read-Word ($row+12)
    $kind = Read-Word ($row+20)
    if (!$found.Add($label) -or $label -cnotin $expected -or $count -gt 16) {
        throw "Unexpected reflected buffer in $Name."
    }
    if ($label -cin 'GlobalParams','BatchParams') {
        if ($kind -ne 0) { throw 'Expected a constant buffer.' }
        $stride = 24
        $offset = 4
    } else {
        if ($kind -ne 3 -or $count -ne 1 -or (Read-Label $table) -cne '$Element' -or
            (Read-Word ($table+4)) -ne 0 -or (Read-Word ($table+8)) -ne $width) {
            throw 'Expected one structured element.'
        }
        $type = Read-Word ($table+16)
        $count = [BitConverter]::ToUInt16($Rdef, $type+10)
        $table = Read-Word ($type+12)
        if ($count -gt 16) { throw 'Invalid member count.' }
        $stride = 12
        $offset = 8
    }
    $fields = for ($j = 0; $j -lt $count; $j++) {
        $field = $table + $stride*$j
        "$(Read-Label $field)@$(Read-Word ($field+$offset))"
    }
    if ("$width $($fields -join ' ')" -cne $layout[$label]) { throw "Layout changed for $label in $Name." }
}
if ($found.Count -ne $expected.Count) { throw "Missing buffer reflection in $Name." }
