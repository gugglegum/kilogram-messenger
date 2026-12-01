param([Parameter(Mandatory)][string]$Exe,[Parameter(Mandatory)][string]$Evidence,[Parameter(Mandatory)][string]$Mailbox,[string]$Connection,[ValidateSet('LAN','different-networks','local-fixture')][string]$Network,[int]$Samples=20)
$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue'
Import-Module "$PSHOME/Modules/Microsoft.PowerShell.Utility/Microsoft.PowerShell.Utility.psd1"
[Diagnostics.Process]::GetCurrentProcess().PriorityClass='BelowNormal'
$repo=Split-Path $PSScriptRoot -Parent;$Evidence=[IO.Path]::GetFullPath($Evidence)
if(!$Evidence.StartsWith(([IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))+'\'),[StringComparison]::OrdinalIgnoreCase) -or (Test-Path -LiteralPath $Evidence)){throw 'Fresh physical test evidence required'}
if($Network -cne 'local-fixture' -and !$Connection){throw 'Physical mode requires pinned laptop connection'}
[void][IO.Directory]::CreateDirectory($Evidence)
[void][IO.Directory]::CreateDirectory((Join-Path $Evidence 'timings'))
$env:KILOGRAM_TEST_OD2_TIMINGS='1';$env:KILOGRAM_TEST_OD2_TIMING_DIRECTORY=(Join-Path $Evidence 'timings')
$app=[IO.Path]::GetDirectoryName([IO.Path]::GetFullPath($Exe))
$inputs=[ordered]@{};foreach($p in @($PSCommandPath,(Join-Path $PSScriptRoot 'test-usable-peer-physical.py'),(Join-Path $PSScriptRoot 'test-usable-peer-chat.py'),(Join-Path $PSScriptRoot 'migration-s5-l1-deadline.ps1'),$Exe,(Join-Path $app 'kilogram-cli.exe'),(Join-Path $app 'kilogram-bootstrap.exe'))){ $inputs[[IO.Path]::GetFullPath($p)]=(Get-FileHash -LiteralPath $p).Hash.ToLowerInvariant() };if($Connection){$inputs[[IO.Path]::GetFullPath($Connection)]=(Get-FileHash -LiteralPath $Connection).Hash.ToLowerInvariant()};$inputs|ConvertTo-Json|Set-Content (Join-Path $Evidence 'inputs.json') -Encoding UTF8
. "$PSScriptRoot/migration-s5-l1-deadline.ps1"
$watch=[KilogramS5Deadline]::new(900,930,[KilogramS5Deadline]::TickNow());$p=$null;$exit=$null;$primary=$null;$forced=$false
try {
 $si=[Diagnostics.ProcessStartInfo]::new();$si.FileName='C:/Users/Paul/.cache/codex-runtimes/codex-primary-runtime/dependencies/python/python.exe'
 $si.Arguments='-X utf8 -B "'+(Join-Path $PSScriptRoot 'test-usable-peer-physical.py')+'" --exe "'+[IO.Path]::GetFullPath($Exe)+'" --evidence "'+(Join-Path $Evidence 'case')+'" --mailbox "'+$Mailbox+'" --network '+$Network+' --samples '+$Samples+$(if($Connection){' --connection "'+[IO.Path]::GetFullPath($Connection)+'"'}else{''})
 $si.UseShellExecute=$false;$si.CreateNoWindow=$true;$si.RedirectStandardOutput=$true;$si.RedirectStandardError=$true
 $p=[Diagnostics.Process]::Start($si);$watch.VerifyChild($p)
 $o=[IO.FileStream]::new((Join-Path $Evidence 'stdout.log'),[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::Read);$e=[IO.FileStream]::new((Join-Path $Evidence 'stderr.log'),[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::Read)
 try{$ot=$p.StandardOutput.BaseStream.CopyToAsync($o);$et=$p.StandardError.BaseStream.CopyToAsync($e);while(!$p.WaitForExit(200)){$watch.CheckWork()};$exit=$p.ExitCode;if(!$ot.Wait(2000) -or !$et.Wait(2000)){throw 'Driver output EOF'}}finally{$o.Dispose();$e.Dispose()}
}catch{$primary=$_.Exception.Message}finally{
 $forced=@($watch.Children()).Count -gt 0;if($forced){$watch.CleanupChildren(5000)};$empty=@($watch.Children()).Count -eq 0;$watch.Finish();if($p){$p.Dispose()}
 @{passed=($exit -eq 0 -and !$primary -and !$forced -and $empty);exit=$exit;error=$primary;forced=$forced;empty_owned_job=$empty;work_seconds=900;whole_seconds=930;autostart_used=$false}|ConvertTo-Json|Set-Content (Join-Path $Evidence 'outer.json') -Encoding UTF8
}
if($primary -or $exit -ne 0 -or $forced -or !$empty){throw 'Physical driver failed; preserve evidence'}
