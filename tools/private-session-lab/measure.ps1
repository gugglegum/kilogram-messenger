[CmdletBinding()]
param([ValidateRange(1, 15)][int]$Rounds = 5)

$ErrorActionPreference = 'Stop'
$executable = Join-Path $PSScriptRoot 'target/release/kilogram-private-session-lab.exe'
if (!(Test-Path -LiteralPath $executable -PathType Leaf)) { throw 'Build the release binary first.' }
$hash = (Get-FileHash -LiteralPath $executable).Hash
for ($round = 1; $round -le $Rounds; $round++) {
    # Alternate which library starts first. Each run gets a fresh process.
    $engines = 'olm', 'signal', 'mls'
    $engines = foreach ($i in 0..2) { $engines[($round - 1 + $i) % 3] }
    foreach ($engine in $engines) {
        $start = [System.Diagnostics.ProcessStartInfo]::new($executable, $engine)
        $start.UseShellExecute = $false
        $start.CreateNoWindow = $true
        $start.RedirectStandardOutput = $true
        $process = [System.Diagnostics.Process]::Start($start)
        try {
            $output = $process.StandardOutput.ReadToEndAsync()
            $timer = [System.Diagnostics.Stopwatch]::StartNew()
            $peak = 0L
            while (!$process.WaitForExit(10)) {
                if ($timer.ElapsedMilliseconds -gt 30000) {
                    $process.Kill()
                    throw "Timed out in $engine"
                }
                $process.Refresh()
                try {
                    $peak = [Math]::Max($peak, $process.PeakWorkingSet64)
                } catch [System.InvalidOperationException] {
                    if (!$process.HasExited) { throw }
                }
            }
            if ($process.ExitCode -ne 0) { throw "Run failed in $engine" }
            $rows = @($output.Result.Trim() -split '\r?\n' | ForEach-Object { ConvertFrom-Json $_ })
            if ($rows.Count -ne 4 -or @($rows | Where-Object engine -CNE $engine).Count) {
                throw "Unexpected output from $engine"
            }
            [pscustomobject]@{
                round = $round
                engine = $engine
                cpu_ms = $process.TotalProcessorTime.TotalMilliseconds
                sampled_peak_bytes = if ($peak) { $peak } else { $null }
                samples = $rows
                sha256 = $hash
            }
        } finally {
            $process.Dispose()
        }
    }
}
