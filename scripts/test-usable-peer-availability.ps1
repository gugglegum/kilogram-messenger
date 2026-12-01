# Public connection/confirmation/read-only interaction using existing stable test images.
param([Parameter(Mandatory)][string]$Exe,[Parameter(Mandatory)][string]$Evidence,[switch]$Baseline,[switch]$RendezvousOnly)
$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue'
[Diagnostics.Process]::GetCurrentProcess().PriorityClass='BelowNormal'
$repo=Split-Path $PSScriptRoot -Parent;$Evidence=[IO.Path]::GetFullPath($Evidence);$Exe=[IO.Path]::GetFullPath($Exe)
if(!$Evidence.StartsWith(([IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))+'\'),[StringComparison]::OrdinalIgnoreCase) -or (Test-Path -LiteralPath $Evidence)){throw 'Fresh own evidence required'}
if($Exe -cne (Join-Path $repo '.tmp\usable-peer-chat\bin\kilogram-peer.exe')){throw 'Use the separate existing stable test path; preserve released field kits'}
[void][IO.Directory]::CreateDirectory($Evidence)
[void][IO.Directory]::CreateDirectory((Join-Path $Evidence 'timings'))
$pins=[ordered]@{}
foreach($path in @($PSCommandPath,(Join-Path $PSScriptRoot 'test-usable-peer-availability.py'),(Join-Path $PSScriptRoot 'test-usable-peer-chat.py'),(Join-Path $PSScriptRoot 'migration-s5-l1-deadline.ps1'),$Exe,(Join-Path (Split-Path $Exe) 'kilogram-cli.exe'),(Join-Path (Split-Path $Exe) 'kilogram-bootstrap.exe'))){$pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()}
$pins|ConvertTo-Json|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8
@{scenario='unavailable-network-local-history-recovery';baseline=[bool]$Baseline;rendezvous_only=[bool]$RendezvousOnly;signed_disposable_interval_seconds=120;physical_network=$false;latency_gate=$false}|ConvertTo-Json|Set-Content -LiteralPath (Join-Path $Evidence 'invocation.json') -Encoding UTF8
. "$PSScriptRoot/migration-s5-l1-deadline.ps1"
$guard=[KilogramS5Deadline]::new(900,930,[KilogramS5Deadline]::TickNow());$p=$null;$exit=$null;$primary=$null;$forced=$false;$empty=$false
try {
    $si=[Diagnostics.ProcessStartInfo]::new();$si.FileName='C:/Users/Paul/.cache/codex-runtimes/codex-primary-runtime/dependencies/python/python.exe'
    $si.Arguments='-X utf8 -B "'+(Join-Path $PSScriptRoot 'test-usable-peer-availability.py')+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'case')+'"'
    if($Baseline){$si.Arguments+=' --baseline'}
    if($RendezvousOnly){$si.Arguments+=' --rendezvous-only'}
    $si.WorkingDirectory=$repo;$si.UseShellExecute=$false;$si.CreateNoWindow=$true;$si.RedirectStandardInput=$true;$si.RedirectStandardOutput=$true;$si.RedirectStandardError=$true
    $si.EnvironmentVariables['KILOGRAM_TEST_OD2_TIMINGS']='1'
    $si.EnvironmentVariables['KILOGRAM_TEST_OD2_TIMING_DIRECTORY']=(Join-Path $Evidence 'timings')
    $p=[Diagnostics.Process]::Start($si);$guard.VerifyChild($p);$p.StandardInput.Close()
    $o=[IO.File]::Create((Join-Path $Evidence 'stdout.log'));$e=[IO.File]::Create((Join-Path $Evidence 'stderr.log'))
    try {
        $ot=$p.StandardOutput.BaseStream.CopyToAsync($o);$et=$p.StandardError.BaseStream.CopyToAsync($e)
        while(!$p.WaitForExit(250)){$guard.CheckWork()}
        if(!$ot.Wait(2000) -or !$et.Wait(2000)){throw 'Driver output EOF'}
        $exit=$p.ExitCode
    }finally{$o.Dispose();$e.Dispose()}
}catch{$primary=$_.Exception.Message}finally{
    $remaining=@($guard.Children());$forced=$remaining.Count -gt 0
    if($forced){$guard.CleanupChildren(5000)}
    $empty=@($guard.Children()).Count -eq 0;$guard.Finish();if($p){$p.Dispose()}
    @{passed=($exit -eq 0 -and !$primary -and !$forced -and $empty);exit=$exit;error=$primary;remaining_before_cleanup=$remaining;forced_cleanup=$forced;empty_owned_job=$empty;work_seconds=900;whole_seconds=930}|ConvertTo-Json|Set-Content -LiteralPath (Join-Path $Evidence 'outer.json') -Encoding UTF8
}
if($exit -ne 0 -or $primary -or $forced -or !$empty){throw 'Public availability exercise failed; preserve evidence'}
