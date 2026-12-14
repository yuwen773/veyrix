[CmdletBinding()]
param(
    [string]$RepositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
)

$ErrorActionPreference = 'Stop'

$root = [IO.Path]::GetFullPath($RepositoryRoot)
$pluginSource = [IO.Path]::GetFullPath((Join-Path $root 'plugins\traffic-monitor'))
if (Test-Path -LiteralPath $pluginSource) {
    throw "Official traffic plugin source must not live in the Veyrix host repository: $pluginSource"
}

$candidateFiles = @(
    (Join-Path $root 'Cargo.toml'),
    (Join-Path $root '.github\workflows'),
    (Join-Path $root '.github\scripts'),
    (Join-Path $root 'crates'),
    (Join-Path $root 'desktop\src-tauri'),
    (Join-Path $root 'desktop\scripts')
)

$hits = foreach ($candidate in $candidateFiles) {
    if (-not (Test-Path -LiteralPath $candidate)) {
        continue
    }
    Get-ChildItem -LiteralPath $candidate -Recurse -File -ErrorAction Stop |
        Where-Object {
            $_.FullName -notmatch '[\\/](target|node_modules|dist)[\\/]' -and
            $_.FullName -ne $PSCommandPath
        } |
        Select-String -Pattern 'plugins[/\\]traffic-monitor'
}

if ($hits) {
    $detail = $hits | ForEach-Object {
        "$($_.Path):$($_.LineNumber):$($_.Line.Trim())"
    }
    throw "Plugin source build reference found in the host repository:`n$($detail -join "`n")"
}

Write-Host 'Plugin source boundary: host repository contains no traffic plugin build path.'
