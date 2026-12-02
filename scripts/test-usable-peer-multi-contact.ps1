param([Parameter(Mandatory)][string]$Exe,[Parameter(Mandatory)][string]$Evidence,[ValidateRange(1,12)][int]$Samples=4,[switch]$Smoke,[switch]$Continuity,[switch]$BindOutage,[switch]$RequireLatency,[switch]$InvitationReopen,[switch]$LegacyPrepare,[string]$LegacyResume,[ValidateSet('eof','ctrlc')][string]$LegacyReadback,[ValidateSet('symmetric','approval-seed','approval-gaps')][string]$Correction,[string]$GapFixtures)
$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue'
[Diagnostics.Process]::GetCurrentProcess().PriorityClass='BelowNormal'
$repo=Split-Path $PSScriptRoot -Parent;$Evidence=[IO.Path]::GetFullPath($Evidence);$Exe=[IO.Path]::GetFullPath($Exe)
if(!$Evidence.StartsWith(([IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))+'\'),[StringComparison]::OrdinalIgnoreCase) -or (Test-Path -LiteralPath $Evidence)){throw 'Fresh disposable evidence required'}
[void][IO.Directory]::CreateDirectory($Evidence)
$pins=[ordered]@{};foreach($path in @($PSCommandPath,(Join-Path $PSScriptRoot 'test-usable-peer-multi-contact.py'),(Join-Path $PSScriptRoot 'test-usable-peer-chat.py'),(Join-Path $PSScriptRoot 'migration-s5-l1-deadline.ps1'),$Exe,(Join-Path (Split-Path $Exe) 'kilogram-cli.exe'),(Join-Path (Split-Path $Exe) 'kilogram-bootstrap.exe'))){$pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()}
if($GapFixtures){$manifest=Join-Path ([IO.Path]::GetFullPath($GapFixtures)) 'fixtures.json';$pins[$manifest]=(Get-FileHash -LiteralPath $manifest).Hash.ToLowerInvariant()}
$pins|ConvertTo-Json -Depth 3|Set-Content (Join-Path $Evidence 'inputs.json') -Encoding UTF8
$snapshot=Join-Path $Evidence 'source-snapshot';[void][IO.Directory]::CreateDirectory($snapshot);foreach($path in $pins.Keys){if($path.EndsWith('.py') -or $path.EndsWith('.ps1')){Copy-Item -LiteralPath $path -Destination (Join-Path $snapshot ([IO.Path]::GetFileName($path)))}}
@{samples=$Samples;smoke=[bool]$Smoke;continuity=[bool]$Continuity;bind_outage=[bool]$BindOutage;legacy_prepare=[bool]$LegacyPrepare;legacy_resume=$LegacyResume;correction=$Correction;gap_fixtures=$GapFixtures;connection_observation_seconds=240;message_observation_seconds=30;physical_network=$false;latency_gate=[bool]$RequireLatency;p95_ms=500;max_ms=2000}|ConvertTo-Json|Set-Content (Join-Path $Evidence 'invocation.json') -Encoding UTF8
$snapshot=Join-Path $Evidence 'source-snapshot';[void][IO.Directory]::CreateDirectory($snapshot)
foreach($name in @('test-usable-peer-multi-contact.ps1','test-usable-peer-multi-contact.py','test-usable-peer-chat.py')){Copy-Item -LiteralPath (Join-Path $PSScriptRoot $name) -Destination (Join-Path $snapshot $name)}
. "$PSScriptRoot/migration-s5-l1-deadline.ps1"
$guard=[KilogramS5Deadline]::new(900,930,[KilogramS5Deadline]::TickNow());$process=$null;$exit=$null;$primary=$null
try {
 $si=[Diagnostics.ProcessStartInfo]::new();$si.FileName='C:/Users/Paul/.cache/codex-runtimes/codex-primary-runtime/dependencies/python/python.exe'
 $si.Arguments='-X utf8 -B "'+(Join-Path $PSScriptRoot 'test-usable-peer-multi-contact.py')+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'case')+'" --seconds 840 --samples '+$Samples+$(if($Smoke){' --smoke'}else{''})
 if($LegacyPrepare){$si.Arguments+=' --legacy-prepare'}
 if($Continuity){$si.Arguments+=' --continuity'}
 if($RequireLatency){$si.Arguments+=' --require-latency'}
 if($BindOutage){$si.Arguments+=' --bind-outage'}
 if($InvitationReopen){$si.Arguments+=' --invitation-reopen'}
 if($Correction){$si.Arguments+=' --correction '+$Correction}
 if($GapFixtures){
  $GapFixtures=[IO.Path]::GetFullPath($GapFixtures)
  if(!$GapFixtures.StartsWith(([IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))+'\'),[StringComparison]::OrdinalIgnoreCase)){throw 'Only disposable real CAS fixtures'}
  $si.Arguments+=' --gap-fixtures "'+$GapFixtures+'"'
 }
 if($LegacyReadback){if(!$LegacyResume){throw 'Readback requires the explicit disposable legacy fixture'};$si.Arguments+=' --legacy-readback '+$LegacyReadback}
 if($LegacyResume){$LegacyResume=[IO.Path]::GetFullPath($LegacyResume);if(!$LegacyResume.StartsWith(([IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))+'\'),[StringComparison]::OrdinalIgnoreCase)){throw 'Only disposable original profiles'};$si.Arguments+=' --legacy-resume "'+$LegacyResume+'"'}
 $si.WorkingDirectory=$repo;$si.UseShellExecute=$false;$si.CreateNoWindow=$true;$si.RedirectStandardOutput=$true;$si.RedirectStandardError=$true
 $si.EnvironmentVariables['KILOGRAM_TEST_ACCOUNT_STAGES']='1'
 $process=[Diagnostics.Process]::Start($si);$guard.VerifyChild($process)
 $o=[IO.File]::Create((Join-Path $Evidence 'stdout.log'));$e=[IO.File]::Create((Join-Path $Evidence 'stderr.log'))
 try{$ot=$process.StandardOutput.BaseStream.CopyToAsync($o);$et=$process.StandardError.BaseStream.CopyToAsync($e);while(!$process.WaitForExit(200)){$guard.CheckWork()};$exit=$process.ExitCode;if(!$ot.Wait(2000) -or !$et.Wait(2000)){throw 'Controller EOF'}}finally{$o.Dispose();$e.Dispose()}
}catch{$primary=$_.Exception.Message}finally{
 $first=@($guard.Children());$drain=[Diagnostics.Stopwatch]::StartNew();while(@($guard.Children()).Count -gt 0 -and $drain.ElapsedMilliseconds -lt 2000){Start-Sleep -Milliseconds 20}
 $last=@($guard.Children());$forced=$last.Count -gt 0;if($forced){$guard.CleanupChildren(6000)};$empty=@($guard.Children()).Count -eq 0;$guard.Finish();if($process){$process.Dispose()}
 @{passed=($exit -eq 0 -and !$primary -and !$forced -and $empty);exit=$exit;error=$primary;forced_cleanup=$forced;empty_owned_job=$empty;first=$first;last=$last;work_seconds=900;whole_seconds=930}|ConvertTo-Json -Depth 4|Set-Content (Join-Path $Evidence 'outer.json') -Encoding UTF8
}
if($exit -ne 0 -or $primary -or $forced -or !$empty){throw 'Public account check failed; preserve evidence'}
