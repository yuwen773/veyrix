param(
    [ValidateRange(5, 120)]
    [int]$TimeoutSeconds = 20
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$exitCode = 2

Push-Location $root
try {
    cargo build --locked --offline -p veyrix-desktop --example plugin_webview_spike --features plugin-platform-spike
    if ($LASTEXITCODE -ne 0) {
        throw "plugin WebView spike build failed with exit code $LASTEXITCODE"
    }

    $metadata = cargo metadata --offline --no-deps --format-version 1 | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) {
        throw "cargo metadata failed with exit code $LASTEXITCODE"
    }

    $executable = Join-Path $metadata.target_directory "debug/examples/plugin_webview_spike.exe"
    if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
        throw "plugin WebView spike executable not found: $executable"
    }

    $runId = [guid]::NewGuid().ToString("N")
    $stdout = Join-Path $env:TEMP "veyrix-plugin-webview-spike-$runId.out.log"
    $stderr = Join-Path $env:TEMP "veyrix-plugin-webview-spike-$runId.err.log"
    Remove-Item -LiteralPath $stdout, $stderr -Force -ErrorAction SilentlyContinue

    $process = Start-Process `
        -FilePath $executable `
        -RedirectStandardOutput $stdout `
        -RedirectStandardError $stderr `
        -PassThru `
        -WindowStyle Hidden

    $timedOut = $false
    try {
        Wait-Process -Id $process.Id -Timeout $TimeoutSeconds
    }
    catch {
        $timedOut = $true
        if (-not $process.HasExited) {
            Stop-Process -Id $process.Id -Force
        }
        Wait-Process -Id $process.Id -ErrorAction SilentlyContinue
    }

    $diagnostics = if (Test-Path -LiteralPath $stderr) {
        Get-Content -LiteralPath $stderr -Raw
    }
    else {
        ""
    }

    if ($timedOut) {
        throw "plugin WebView spike timed out after $TimeoutSeconds seconds.`n$diagnostics"
    }
    if ($process.ExitCode -ne 0) {
        throw "plugin WebView spike failed with exit code $($process.ExitCode).`n$diagnostics"
    }
    if (-not $diagnostics.Contains("veyrix:plugin-acl-pass")) {
        throw "plugin WebView spike did not report the ACL pass marker.`n$diagnostics"
    }
    if (-not $diagnostics.Contains("plugin spike result: passed=true")) {
        throw "plugin WebView spike did not report a passing boundary result.`n$diagnostics"
    }

    Write-Output "OBSERVED veyrix:plugin-acl-pass"
    Write-Output "OBSERVED plugin spike result: passed=true"
    Remove-Item -LiteralPath $stdout, $stderr -Force -ErrorAction SilentlyContinue
    Write-Output "PASS plugin WebView ACL isolation"
    $exitCode = 0
}
catch {
    [Console]::Error.WriteLine($_.Exception.Message)
}
finally {
    Pop-Location
}

exit $exitCode
