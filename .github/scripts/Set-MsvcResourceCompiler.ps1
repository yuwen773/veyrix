$ErrorActionPreference = 'Stop'
$rc = (Get-Command rc.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
if (-not $rc) {
    $sdkBin = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Windows Kits/10/bin'
    $sdk = Get-ChildItem -LiteralPath $sdkBin -Directory -Filter '10.*' |
        Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName 'x64/rc.exe') -PathType Leaf } |
        Sort-Object { [version] $_.Name } -Descending |
        Select-Object -First 1
    if (-not $sdk) {
        throw 'Windows SDK x64 rc.exe was not found.'
    }
    $rc = Join-Path $sdk.FullName 'x64/rc.exe'
}
"RC=$rc" | Out-File -FilePath $env:GITHUB_ENV -Encoding utf8 -Append
Write-Host "Using resource compiler: $rc"
