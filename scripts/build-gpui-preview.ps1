[CmdletBinding()]
param(
    [switch]$Offline,
    [switch]$TestModel
)

$ErrorActionPreference = 'Stop'
$app = Join-Path (Split-Path -Parent $PSScriptRoot) 'apps/kilogram-gpui'
. (Join-Path $PSScriptRoot 'cargo-resource-policy.ps1')
$process = [System.Diagnostics.Process]::GetCurrentProcess()
$priority = $process.PriorityClass
$oldTarget = $env:CARGO_TARGET_DIR
Push-Location -LiteralPath $app
try {
    $jobs = Set-KilogramCargoResourcePolicy -RequestedJobs 1
    $env:CARGO_TARGET_DIR = Join-Path $app 'target'
    if ($TestModel) {
        # The preview fixture is pure std. Running these tests never builds GPUI.
        $folder = Join-Path $env:CARGO_TARGET_DIR 'verification'
        [void][System.IO.Directory]::CreateDirectory($folder)
        $tests = Join-Path $folder 'kilogram-preview-model-tests.exe'
        rustc --edition 2024 --test src/story.rs -o $tests
        if ($LASTEXITCODE -ne 0) { throw 'Preview model test build failed.' }
        & $tests --test-threads=1
        if ($LASTEXITCODE -ne 0) { throw 'Preview model test failed.' }
    } else {
        $options = @('build', '--locked', '--profile', 'verification', '--jobs', $jobs)
        if ($Offline) { $options += '--offline' }
        cargo @options
        if ($LASTEXITCODE -ne 0) { throw 'GPUI preview build failed.' }
        Get-Item -LiteralPath (Join-Path $env:CARGO_TARGET_DIR 'verification/kilogram-gpui.exe')
    }
} finally {
    $env:CARGO_TARGET_DIR = $oldTarget
    $process.PriorityClass = $priority
    Pop-Location
}
