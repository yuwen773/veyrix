[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $CorePath,
    [Parameter(Mandatory)] [string] $OutputDirectory,
    [string] $TargetDirectory
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$core = (Resolve-Path -LiteralPath $CorePath).Path
if (-not [IO.Path]::IsPathRooted($OutputDirectory)) {
    $OutputDirectory = Join-Path $PWD $OutputDirectory
}
$dist = [IO.Path]::GetFullPath($OutputDirectory)
if (-not $TargetDirectory) {
    $TargetDirectory = Join-Path $root 'target/desktop-release'
}
$target = [IO.Path]::GetFullPath($TargetDirectory)
$previous = @{
    Target = $env:CARGO_TARGET_DIR
    Core = $env:VEYRIX_CORE_BINARY
    Bootstrap = $env:VEYRIX_BOOTSTRAP_BINARY
}
$env:CARGO_TARGET_DIR = $target
$payloadDirectory = Join-Path $root 'desktop/src-tauri/payload'
$staging = Join-Path $target 'portable'
Push-Location -LiteralPath $root
try {
    ./.github/scripts/Test-ReleaseBinary.ps1 -Path $core
    $version = (Get-Content -Raw desktop/src-tauri/tauri.conf.json | ConvertFrom-Json).version
    if ((& $core --version) -ne "veyrix $version") { throw 'Core and desktop versions differ.' }
    New-Item -ItemType Directory -Force -Path $payloadDirectory, $staging, $dist | Out-Null
    $payload = Join-Path $payloadDirectory 'veyrix.exe'
    Copy-Item -LiteralPath $core -Destination $payload
    $env:VEYRIX_CORE_BINARY = $payload
    cargo build --locked --release -p veyrix-desktop --target x86_64-pc-windows-msvc --features trusted-bootstrap,plugin-catalog-v2 --bin veyrix-bootstrap
    $build = Join-Path $target 'x86_64-pc-windows-msvc/release'
    $bootstrap = Join-Path $build 'veyrix-bootstrap.exe'
    $dumpbin = (Get-Command dumpbin.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
    if (-not $dumpbin) {
        $vswhere = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Microsoft Visual Studio/Installer/vswhere.exe'
        $dumpbin = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\dumpbin.exe' | Select-Object -First 1
    }
    if (-not $dumpbin) { throw 'MSVC dumpbin.exe is required to verify the bootstrap.' }
    $loadConfig = & $dumpbin /nologo /loadconfig $bootstrap
    if (-not ($loadConfig | Select-String '\b0*800\s+Dependent Load Flag\b')) {
        throw 'Bootstrap static dependencies must be restricted to System32.'
    }
    $env:VEYRIX_BOOTSTRAP_BINARY = Join-Path $payloadDirectory 'veyrix-bootstrap.exe'
    Copy-Item -LiteralPath $bootstrap -Destination $env:VEYRIX_BOOTSTRAP_BINARY

    $bundleConfig = Join-Path $target 'veyrix-bundle.json'
    @{
        bundle = @{
            active = $true
            resources = @{
                'payload/veyrix.exe' = 'payload/veyrix.exe'
                'payload/veyrix-bootstrap.exe' = 'payload/veyrix-bootstrap.exe'
            }
        }
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $bundleConfig -Encoding utf8
    npm.cmd --prefix desktop run tauri -- build --target x86_64-pc-windows-msvc --features plugin-catalog-v2 --bundles nsis --config $bundleConfig

    $installer = Join-Path $build "bundle/nsis/Veyrix_${version}_x64-setup.exe"
    node.exe desktop/scripts/check-bundle-size.mjs $installer
    Copy-Item -LiteralPath $installer -Destination $dist

    $portablePayload = Join-Path $staging 'payload'
    New-Item -ItemType Directory -Force -Path $portablePayload | Out-Null
    Copy-Item -LiteralPath (Join-Path $build 'veyrix-desktop.exe') -Destination $staging
    Copy-Item -LiteralPath $payload, $env:VEYRIX_BOOTSTRAP_BINARY -Destination $portablePayload
    Compress-Archive -LiteralPath (Join-Path $staging 'veyrix-desktop.exe'), $portablePayload `
        -DestinationPath (Join-Path $dist 'veyrix-desktop-portable-x64.zip') -Force
    $desktopAssets = @((Split-Path -Leaf $installer), 'veyrix-desktop-portable-x64.zip')
    $checksums = ($desktopAssets | ForEach-Object {
        $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $dist $_)).Hash.ToLowerInvariant()
        "$hash  $_"
    }) -join "`n"
    [IO.File]::WriteAllText((Join-Path $dist 'SHA256SUMS.txt'), $checksums + "`n")
    Get-ChildItem -LiteralPath $dist -File | Select-Object Name,Length
} finally {
    $env:CARGO_TARGET_DIR = $previous.Target
    $env:VEYRIX_CORE_BINARY = $previous.Core
    $env:VEYRIX_BOOTSTRAP_BINARY = $previous.Bootstrap
    Pop-Location
}
