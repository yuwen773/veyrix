param(
    [Parameter(Mandatory)]
    [string] $Path
)

$ErrorActionPreference = 'Stop'
$cargoToml = Get-Content -Raw -LiteralPath 'Cargo.toml'
if ($cargoToml -notmatch '(?m)^\s*version\s*=\s*"([^"]+)"') {
    throw 'Failed to parse version from Cargo.toml.'
}
$version = $Matches[1]
$fileVersion = '{0}.0' -f ($version -split '[-+]')[0]

$exe = (Resolve-Path -LiteralPath $Path).Path
$vi = (Get-Item -LiteralPath $exe).VersionInfo
Write-Host "ProductName=$($vi.ProductName) ProductVersion=$($vi.ProductVersion) FileVersion=$($vi.FileVersion)"
if ($vi.ProductName -cne 'Veyrix' -or $vi.ProductVersion -cne $version -or $vi.FileVersion -cne $fileVersion) {
    throw "VERSIONINFO must match Veyrix, $version, and $fileVersion."
}
$cliVersion = & $exe --version
if ($LASTEXITCODE -ne 0 -or $cliVersion -cne "veyrix $version") {
    throw "Unexpected CLI version: $cliVersion (exit code $LASTEXITCODE)."
}
Write-Host "CLI --version: $cliVersion"
