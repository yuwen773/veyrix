[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$oldConfig = $env:TAURI_CONFIG
$oldTarget = $env:CARGO_TARGET_DIR
if (-not $env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR = Join-Path $root 'target/csp-spike'
}
Push-Location $root
try {
    npm.cmd --prefix desktop run build:csp-spike
    foreach ($test in @(
        @{ Name = 'Allowed custom IPC'; Override = '{"build":{"frontendDist":"../dist-csp"}}'; Exit = 0 },
        @{
            Name = 'Blocked custom IPC with Tauri fallback'
            Override = '{"build":{"frontendDist":"../dist-csp"},"app":{"security":{"csp":"default-src ''self''; connect-src ''none''; img-src ''self'' data:; style-src ''self'' ''unsafe-inline''"}}}'
            Exit = 1
        }
    )) {
        $env:TAURI_CONFIG = $test.Override
        cargo build --locked -p veyrix-desktop --features csp-spike
        $exe = Join-Path $env:CARGO_TARGET_DIR 'debug/veyrix-desktop.exe'
        $app = Start-Process -FilePath $exe -WindowStyle Hidden -PassThru
        try {
            if (-not $app.WaitForExit(20000)) {
                $app.Kill()
                throw "CSP test timed out: $($test.Name)"
            }
            if ($app.ExitCode -ne $test.Exit) {
                throw "Unexpected CSP result for $($test.Name): $($app.ExitCode)"
            }
            Write-Output "PASS $($test.Name)"
        } finally {
            $app.Dispose()
        }
    }
} finally {
    $env:TAURI_CONFIG = $oldConfig
    $env:CARGO_TARGET_DIR = $oldTarget
    Pop-Location
}
