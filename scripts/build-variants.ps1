# Builds gpufx-render, gpufx-editor and gpufx-mcp against both FFmpeg variants and runs the tests of each.
# Output: target\release (LGPL) and target\gpl\release (GPL). Each variant needs its own target
# directory because the FFmpeg DLLs are copied next to the executables.
[CmdletBinding()]
param(
    [switch]$SkipTests
)

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$packages = @('-p', 'engine', '-p', 'd3d12-backend', '-p', 'gpufx-render', '-p', 'gpufx-editor', '-p', 'gpufx-mcp')

# The tests that need effects skip themselves without this folder, and the editor would ship with no effects.
if (-not (Test-Path -LiteralPath (Join-Path $repoRoot 'external\FFmpegGpuFilter\packages\gpufx') -PathType Container)) {
    throw 'external\FFmpegGpuFilter\packages is empty: run scripts\setup-poc.ps1, or git -C external/FFmpegGpuFilter submodule update --init packages'
}

function Invoke-Cargo {
    param([string[]]$CargoArguments)

    Write-Host "cargo $($CargoArguments -join ' ')"
    & cargo @CargoArguments
    if ($LASTEXITCODE -ne 0) { throw "cargo failed ($LASTEXITCODE)" }
}

function Build-Variant {
    param(
        [string]$TargetDir,
        [string[]]$Features
    )

    $env:CARGO_TARGET_DIR = $TargetDir
    if (-not $SkipTests) {
        Invoke-Cargo (@('test') + $packages + $Features)
    }
    Invoke-Cargo (@('build', '--release', '-p', 'gpufx-render', '-p', 'gpufx-editor', '-p', 'gpufx-mcp') + $Features)
    # The editor runs gpufx-render.exe from its own folder to export.
    foreach ($name in 'gpufx-render.exe', 'gpufx-editor.exe', 'gpufx-mcp.exe') {
        $built = Join-Path $TargetDir "release\$name"
        if (-not (Test-Path -LiteralPath $built -PathType Leaf)) { throw "$built was not built" }
    }
    # The executables load the shared code from Rust dylibs and std from the toolchain's std-<hash>.dll,
    # all beside them (see crates\gpufx-shared). They must ship together with the executables of this build.
    foreach ($pattern in 'gpufx_shared.dll', 'gpufx_shared_gpu.dll', 'gpufx_shared_wgpu.dll', 'gpufx_shared_naga.dll', 'std-*.dll') {
        if (-not (Get-ChildItem -Path (Join-Path $TargetDir "release\$pattern") -File -ErrorAction SilentlyContinue)) { throw "release\$pattern is missing in $TargetDir" }
    }
    # AI background removal compiles its shaders with DXC: the release carries dxcompiler.dll and its
    # three licences. setup-poc.ps1 puts them only in third_party\ffmpeg\bin, so the GPL variant takes
    # them from there too.
    foreach ($name in 'dxcompiler.dll', 'LICENSE-dxcompiler-LLVM.txt', 'LICENSE-dxcompiler-MIT.txt', 'LICENSE-dxcompiler-MS.txt') {
        $source = Join-Path $repoRoot "third_party\ffmpeg\bin\$name"
        if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "$source is missing: run scripts\setup-poc.ps1" }
        Copy-Item -LiteralPath $source -Destination (Join-Path $TargetDir 'release') -Force
    }
    # English is built into the editor; the other languages are read from the i18n folder beside it.
    $i18n = Join-Path $TargetDir 'release\i18n'
    if (Test-Path -LiteralPath $i18n) { Remove-Item -LiteralPath $i18n -Recurse -Force }
    New-Item -ItemType Directory -Path $i18n | Out-Null
    # en.json is left out: the built-in English is the one the editor uses.
    Get-ChildItem -LiteralPath (Join-Path $repoRoot 'crates\gpufx-editor\i18n') -File -Filter '*.json' | Where-Object { $_.Name -ne 'en.json' } | Copy-Item -Destination $i18n
}

Push-Location $repoRoot
try {
    Build-Variant -TargetDir (Join-Path $repoRoot 'target') -Features @()
    Build-Variant -TargetDir (Join-Path $repoRoot 'target\gpl') -Features @('--features', 'gpufx-render/ffmpeg-gpl,gpufx-editor/ffmpeg-gpl,gpufx-mcp/ffmpeg-gpl')
}
finally {
    Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
    Pop-Location
}
