[CmdletBinding()]
param(
    [ValidateSet('Plan', 'Check', 'Fast', 'Integration', 'Full', 'Scale')]
    [string]$Mode = 'Fast',
    [ValidateNotNullOrEmpty()][string]$Case,
    [switch]$PlanOnly,
    [switch]$RedbControl,
    [switch]$SqlCipher,
    [switch]$Direct,
    [switch]$Deep
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$runner = Join-Path $PSScriptRoot 'run-cargo-tests-stable.ps1'
$inventory = @(Import-Csv -LiteralPath (Join-Path $PSScriptRoot 'core-v2-tests.csv'))
if ($Direct) {
    if ($env:OS -ne 'Windows_NT') { throw 'Windows DPAPI required' }
    $SqlCipher = $true
}
if ($SqlCipher -and $RedbControl) { throw 'Select only one storage provider' }
$backend = if ($SqlCipher) { 'SqlCipher' } elseif ($RedbControl) { 'Redb' } else { 'Native' }

# Plan must work without Cargo, a test executable or a writable cache.
# Require simple, globally unique test names. Check also compares the compiled paths.
$byName = @{}
foreach ($row in $inventory) {
    $id = ($row.Selector -split '::')[-1]
    if ($row.Selector -cnotmatch '^([a-z][a-z0-9_]*::)+[a-z][a-z0-9_]*$' -or
        $byName.ContainsKey($id) -or !$row.Fixture -or
        $row.Lane -cnotin @('Fast','Integration','Scale') -or
        $row.Backend -cnotin @('Native','Redb','Both','All','SqlCipher','WindowsSqlCipher','Direct')) {
        throw "Invalid or duplicate test: $($row.Selector)"
    }
    $byName[$id] = $row
}
$seen = @{}
$testPattern = '(?m)^[ \t]*#\[test\]\s*(?:#\[ignore = "(?<lane>[a-z]+)"\]\s*)?fn (?<id>[a-z][a-z0-9_]*)\('
foreach ($file in Get-ChildItem (Join-Path $root 'crates/kilogram-core-v2/src') -Recurse -Filter *.rs -File) {
    $code = [IO.File]::ReadAllText($file.FullName)
    $found = [regex]::Matches($code, $testPattern)
    if ($found.Count -ne [regex]::Matches($code, '#\s*\[\s*test\s*\]').Count) {
        throw "Unsupported test declaration in $file"
    }
    foreach ($item in $found) {
        $id = $item.Groups['id'].Value
        $tag = $item.Groups['lane'].Value
        if (!$byName.ContainsKey($id) -or $seen.ContainsKey($id)) {
            throw "Unclassified or duplicate test: $id"
        }
        $lane = $byName[$id].Lane
        $expected = if ($lane -eq 'Fast') { '' } else { $lane.ToLowerInvariant() }
        if ($tag -cne $expected) { throw "Wrong ignore marker for $id in $lane" }
        $seen[$id] = $true
    }
}
foreach ($id in $byName.Keys) {
    if (!$seen.ContainsKey($id)) { throw "Stale case: $id" }
}
$providers = @('All', $backend)
if (!$SqlCipher) { $providers += 'Both' }
if ($SqlCipher -and $env:OS -eq 'Windows_NT') { $providers += 'WindowsSqlCipher' }
if ($Direct) { $providers += 'Direct'; $backend = 'Direct' }
$active = @($inventory | Where-Object { $_.Backend -in $providers })
if (!$active.Count) { throw 'Empty test inventory' }
# libtest uses substrings for both filters and skips. Never allow ambiguous names.
foreach ($row in $active) {
    if (@($active.Selector | Where-Object { $_.Contains($row.Selector) }).Count -ne 1) {
        throw "Ambiguous test selector: $($row.Selector)"
    }
}
if ($Case -and $Mode -in @('Check','Full')) { throw "Case not allowed in $Mode" }
if (!$Case -and $Mode -in @('Integration','Scale')) { throw "$Mode requires one exact -Case" }
$selected = @($active | Where-Object {
    ($Mode -in @('Plan','Check') -or ($Mode -eq 'Full' -and $_.Lane -ne 'Scale') -or $_.Lane -eq $Mode) -and
    (!$Case -or $_.Selector -ceq $Case -or ($_.Selector -split '::')[-1] -ceq $Case)
})
if (!$selected.Count -or ($Case -and $selected.Count -ne 1)) {
    throw "No exact case '$Case' in $Mode for $backend"
}
if ($Deep -and ($Mode -ne 'Scale' -or $selected[0].Selector -notin @(
    'experimental::catalog::tests::catalog_first_screen_and_stable_reverse_cursor',
    'tests::segmented::startup_reads_only_checkpoint_and_fixed_suffix'
))) { throw 'Deep requires an explicit Scale case with a deep fixture' }
Write-Host "backend=$backend mode=$Mode deep=$Deep inventory=$($active.Count) selected=$($selected.Count)"
if ($Mode -eq 'Plan' -or $PlanOnly) {
    if ($Mode -eq 'Check') { Write-Output 'List compiled tests only. No test bodies.'; return }
    foreach ($row in $selected) {
        $processes = if ($row.Selector -eq 'sqlcipher::tests::sql_restart_unclosed') { 2 } else { 1 }
        Write-Output "$($row.Lane) $($row.Selector) processes=$processes external_owners=0 $($row.Fixture)"
    }
    return
}
if (Test-Path Env:KILOGRAM_V2_DEEP_ARCHIVE) { throw 'Clear KILOGRAM_V2_DEEP_ARCHIVE. Use -Deep explicitly.' }

function Assert-CoreTestSet([string[]]$Expected, [string[]]$Actual) {
    if ($Expected.Count -ne $Actual.Count -or
        (($Expected | Sort-Object) -join ',') -cne (($Actual | Sort-Object) -join ',')) {
        throw "Unexpected tests. Expected $($Expected -join ',') got $($Actual -join ',')"
    }
}
function Invoke-CoreHarness([hashtable]$Selection, [switch]$List) {
    # Capture the shared runner's stable image before libtest starts. A second
    # (normally fresh) Cargo invocation may not silently change the tested image.
    $image = $null
    & $runner @build @Selection 6>&1 | ForEach-Object {
        $line = [string]$_
        if ($line -cmatch '^stable_test_executable=(.+)$') {
            if ($image) { throw 'Expected a single library test executable' }
            $image = (Get-FileHash -LiteralPath $Matches[1] -Algorithm SHA256).Hash
            if ($verified.Hash -and $verified.Hash -cne $image) { throw 'Test image changed after enumeration' }
            $verified.Hash = $image
            Write-Host "test_sha256=$image"
        }
        if ($List -and $line -cmatch '^([a-z0-9_:]+): test$') {
            $Matches[1]
        } elseif ($line -notmatch '^(skipping_unchanged_test=|test .* \.\.\. ignored)') {
            Write-Host $line
            if (!$List -and $line -cmatch '^test ([a-z0-9_:]+) \.\.\. ok$') { $Matches[1] }
        }
    }
    if (!$image) { throw 'Missing stable test executable' }
}
$verified = @{ Hash = $null }
$build = @{
    Package = @('kilogram-core-v2')
    Profile = 'verification'
    LibOnly = $true
    Run = $true
    SkipCacheStatus = $true
    CargoJobs = 1
}
$build.CargoFeatures = @('experimental-store')
if ($SqlCipher) { $build.CargoFeatures = @('sqlcipher') }
if ($Direct) { $build.CargoFeatures = @('direct-tests') }
if ($RedbControl) { $build.CargoFeatures += 'redb-control' }
$process = [Diagnostics.Process]::GetCurrentProcess()
$priority = $process.PriorityClass
$affinity = $process.ProcessorAffinity
$offline = $env:CARGO_NET_OFFLINE
try {
    $env:CARGO_NET_OFFLINE = 'true'
    $mask = $affinity.ToInt64()
    $bit = if ($mask -band 4194304) { 4194304 } else { $mask -band (-$mask) }
    $process.ProcessorAffinity = [IntPtr]$bit
    Write-Host "affinity=$($process.ProcessorAffinity) test_threads=1"
    if ($Mode -ne 'Fast') {
        # Verify the real feature-dependent test list before enabling any ignored test.
        $names = @(Invoke-CoreHarness @{ Filter = '--list' } -List)
        Assert-CoreTestSet $active.Selector $names
        Write-Host "verified_names=$($names.Count)"
        if ($Mode -eq 'Check') { return }
    }
    if ($Deep) { $env:KILOGRAM_V2_DEEP_ARCHIVE = '1' }
    $selection = @{}
    if ($Mode -eq 'Fast') {
        if ($Case) { $selection.Filter = $selected[0].Selector }
    } else {
        $selection.Filter = if ($Mode -eq 'Full') { '--include-ignored' } else { '--ignored' }
        $selection.SkipTest = @($active | Where-Object {
            $_.Lane -ne 'Fast' -and $_.Selector -notin $selected.Selector
        } | ForEach-Object { $_.Selector })
    }
    $passed = @(Invoke-CoreHarness $selection)
    Assert-CoreTestSet $selected.Selector $passed
    Write-Host "verified_passed=$($passed.Count)"
} finally {
    if ($Deep) { Remove-Item Env:KILOGRAM_V2_DEEP_ARCHIVE }
    $env:CARGO_NET_OFFLINE = $offline
    $process.ProcessorAffinity = $affinity
    $process.PriorityClass = $priority
}
