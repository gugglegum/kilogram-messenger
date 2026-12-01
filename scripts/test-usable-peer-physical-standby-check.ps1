# Focused PS5 checks of the real standby parent; children are synthetic, no DPAPI/network.
param([Parameter(Mandatory)][string]$Evidence)
$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue'
$repo=Split-Path $PSScriptRoot -Parent;$Evidence=[IO.Path]::GetFullPath($Evidence)
if(!$Evidence.StartsWith((Join-Path $repo '.tmp/usable-peer-chat/'),[StringComparison]::OrdinalIgnoreCase) -or (Test-Path $Evidence)){throw 'Fresh workspace fixture required'}
[void][IO.Directory]::CreateDirectory($Evidence)
[Diagnostics.Process]::GetCurrentProcess().PriorityClass='BelowNormal'
. (Join-Path $PSScriptRoot 'migration-s5-l1-deadline.ps1')
$watch=[KilogramS5Deadline]::new(120,150,[KilogramS5Deadline]::TickNow());$results=@();$problem=$null
$source=Join-Path $PSScriptRoot 'test-usable-peer-physical-standby.ps1'
$baseline=Join-Path $Evidence 'baseline.ps1'
$old=@(& git -C $repo show '01fe02f2c7bff91cc1db0efe39415c58a05f7feb:scripts/test-usable-peer-physical-standby.ps1');if($LASTEXITCODE -ne 0){throw 'Accepted baseline source unavailable'}
[IO.File]::WriteAllText($baseline,($old -join "`n"),[Text.UTF8Encoding]::new($false))
function Json-New([string]$p,$v){[IO.File]::WriteAllText($p,($v|ConvertTo-Json -Depth 10),[Text.UTF8Encoding]::new($false))}
function Fixture([string]$name,[string]$parentSource,[string[]]$errors=@('Cancelled by user'),[bool]$unclean=$false){
 $dir=Join-Path $Evidence $name;$app=Join-Path $dir 'app';$box=Join-Path $dir 'cases';[void][IO.Directory]::CreateDirectory($app);[void][IO.Directory]::CreateDirectory($box)
 [IO.File]::Copy($parentSource,(Join-Path $app 'test-usable-peer-physical-standby.ps1'))
 $stub=@'
param([string]$Plan,[string]$PlanSha256)
$p=[IO.File]::ReadAllText($Plan)|ConvertFrom-Json
$r=@{run=$p.run;passed=$false;error=$p.fixture_error;forced=[bool]$p.fixture_forced;empty_owned_job=(!$p.fixture_forced);synthetic_child=$true;pid=$PID}
[IO.File]::WriteAllText((Join-Path (Split-Path $Plan -Parent) 'result.json'),($r|ConvertTo-Json),[Text.UTF8Encoding]::new($false))
exit 1
'@
 $receiver=Join-Path $app 'test-usable-peer-physical-receiver.ps1';[IO.File]::WriteAllText($receiver,$stub,[Text.UTF8Encoding]::new($false))
 $cases=@();$i=10
 foreach($errorText in $errors){$i++;$run='lan-20261201-'+$i;$d=Join-Path $box $run;[void][IO.Directory]::CreateDirectory($d);$plan=Join-Path $d 'plan.json';$token=('{0:x32}' -f $i);Json-New $plan @{run=$run;token=$token;fixture_error=$errorText;fixture_forced=$unclean};$cases+=@{run=$run;token=$token;sha256=(Get-FileHash $plan).Hash.ToLowerInvariant()}}
 $manifest=Join-Path $box 'manifest.json';$config=@{v=2;readiness_seconds=43200;receiver_sha256=(Get-FileHash $receiver).Hash.ToLowerInvariant();cases=$cases};Json-New $manifest $config
 return @{dir=$dir;app=$app;box=$box;manifest=$manifest;config=$config}
}
function Invoke-Parent($f,[string]$name,[bool]$validate,[bool]$expected){
 $si=[Diagnostics.ProcessStartInfo]::new();$si.FileName=Join-Path $PSHOME 'powershell.exe';$si.UseShellExecute=$false;$si.CreateNoWindow=$true;$si.RedirectStandardOutput=$true;$si.RedirectStandardError=$true
 $si.Arguments='-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "'+(Join-Path $f.app 'test-usable-peer-physical-standby.ps1')+'" -Manifest "'+$f.manifest+'" -Sha256 '+(Get-FileHash $f.manifest).Hash+$(if($validate){' -ValidateOnly'}else{''})
 $p=[Diagnostics.Process]::Start($si);$watch.VerifyChild($p);$o=$p.StandardOutput.ReadToEndAsync();$e=$p.StandardError.ReadToEndAsync()
 try{while(!$p.WaitForExit(100)){$watch.CheckWork()};if(!$o.Wait(2000) -or !$e.Wait(2000)){throw 'Parent output EOF'};$exit=$p.ExitCode;[IO.File]::WriteAllText((Join-Path $f.dir ($name+'.stdout.log')),$o.Result);[IO.File]::WriteAllText((Join-Path $f.dir ($name+'.stderr.log')),$e.Result);if(($exit -eq 0) -ne $expected){throw ('Unexpected parent verdict '+$name+': '+$exit)}}finally{$p.Dispose()}
 $script:results+=@{name=$name;exit=$exit;expected_success=$expected;actual_parent=$true;synthetic_child=$true}
}
try{
 $original=Fixture 'original' $baseline;Invoke-Parent $original 'v2-original-refusal' $true $false
 $valid=Fixture 'valid' $source;Invoke-Parent $valid 'v2-validate' $true $true
 if(Test-Path (Join-Path $valid.box 'night-standby.claim')){throw 'Validate consumed claim'}
 $actual=Fixture 'sequential' $source @('Synthetic failed case','Synthetic second failure','Cancelled by user');Invoke-Parent $actual 'sequential' $false $true
 $windowRecord=[IO.File]::ReadAllText((Join-Path $actual.box 'standby-window.json'))|ConvertFrom-Json
 if($windowRecord.readiness_seconds -ne 43200 -or $windowRecord.whole_parent_seconds -ne 44220 -or !$windowRecord.monotonic_window -or [DateTimeOffset]::Parse($windowRecord.not_after_utc).UtcDateTime -lt [DateTime]::UtcNow.AddHours(11.9)){throw 'Window must start at actual launch'}
 foreach($case in $actual.config.cases){$r=[IO.File]::ReadAllText((Join-Path $actual.box ($case.run+'/result.json')))|ConvertFrom-Json;if($r.passed -or !$r.synthetic_child -or !$r.empty_owned_job -or $r.forced){throw 'Synthetic failures must remain failed and closed'}}
 Invoke-Parent $actual 'one-use-refusal' $false $false
 foreach($kind in @('wrong-receiver','wrong-plan','duplicate','bad-duration','mixed-deadline')){
  $f=Fixture $kind $source
  switch($kind){
   'wrong-receiver' {$f.config.receiver_sha256='0'*64}
   'wrong-plan' {$f.config.cases[0].sha256='0'*64}
   'duplicate' {$f.config.cases=@($f.config.cases[0],$f.config.cases[0])}
   'bad-duration' {$f.config.readiness_seconds=43201}
   'mixed-deadline' {$f.config.not_after_utc='2020-01-01T00:00:00Z'}
  }
  Json-New $f.manifest $f.config;Invoke-Parent $f $kind $false $false
  if(Test-Path (Join-Path $f.box 'night-standby.claim')){throw 'Invalid manifest reached child/claim'}
 }
 $unclean=Fixture 'unclean' $source @('Synthetic forced flag','Must not start') $true;Invoke-Parent $unclean 'unclean-no-next' $false $false
 if(Test-Path (Join-Path $unclean.box ($unclean.config.cases[1].run+'/result.json'))){throw 'Unclean scope advanced to replacement'}
 $legacy=Fixture 'legacy' $source;$case=$legacy.config.cases[0];$oldDir=Join-Path $legacy.box $case.run;$case.run='lan-20261201-02';$d=Join-Path $legacy.box $case.run;[void][IO.Directory]::CreateDirectory($d);$plan=Join-Path $d 'plan.json';Json-New $plan @{run=$case.run;token=$case.token};$case.sha256=(Get-FileHash $plan).Hash.ToLowerInvariant();$legacy.config=@{v=1;not_after_utc=[DateTime]::UtcNow.AddHours(1).ToString('o');receiver_sha256=$legacy.config.receiver_sha256;cases=@($case)};Json-New $legacy.manifest $legacy.config;Invoke-Parent $legacy 'legacy-validation' $true $true
 # Boundary predicates extracted from actual source, with a modeled elapsed
 # stopwatch only. No global clock change or claim of a12h real-time run.
 $parseErrors=$null;$ast=[Management.Automation.Language.Parser]::ParseFile($source,[ref]$null,[ref]$parseErrors);if($parseErrors.Count){throw 'Production parse'}
 $remaining=$ast.Find({param($n)$n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Remaining-Seconds'},$true)
 $cancel=$ast.Find({param($n)$n -is [Management.Automation.Language.AssignmentStatementAst] -and $n.Left -is [Management.Automation.Language.VariableExpressionAst] -and $n.Left.VariablePath.UserPath -eq 'cancelDue'},$true)
 if(!$remaining -or !$cancel){throw 'Production boundary absent'};. ([scriptblock]::Create($remaining.Extent.Text))
 $boundary=@(@(1,$false,$false),@(0,$false,$true),@(0,$true,$false),@(-900,$true,$false),@(-930,$true,$true))
 $i=0;foreach($row in $boundary){$i++;$relative=$true;$window=[pscustomobject]@{Elapsed=[pscustomobject]@{TotalSeconds=43200-$row[0]}};$box=Join-Path $Evidence ('boundary-'+$i);[void][IO.Directory]::CreateDirectory($box);if($row[1]){Json-New (Join-Path $box 'activate.json') @{fixture=$true}};. ([scriptblock]::Create($cancel.Extent.Text));if($cancelDue -ne $row[2]){throw 'Readiness/active boundary wrong'};$results+=@{name=('boundary-'+$i);remaining=$row[0];activated=$row[1];cancel=$cancelDue;actual_predicate=$true;modeled_elapsed=$true}}
}catch{$problem=$_.Exception.Message}finally{
 $drain=[Diagnostics.Stopwatch]::StartNew();while(@($watch.Children()).Count -and $drain.ElapsedMilliseconds -lt 2000){Start-Sleep -Milliseconds 20};$forced=@($watch.Children()).Count -gt 0;if($forced){$watch.CleanupChildren(5000)};$empty=@($watch.Children()).Count -eq 0;$watch.Finish()
 $r=@{passed=(!$problem -and !$forced -and $empty);error=$problem;forced=$forced;empty_owned_job=$empty;source_sha256=(Get-FileHash $source).Hash.ToLowerInvariant();baseline_git='01fe02f2c7bff91cc1db0efe39415c58a05f7feb';cases=$results;physical_activation=$false;ordinary_DPAPI_not_exercised=$true;work_seconds=120;whole_seconds=150}
 Json-New (Join-Path $Evidence 'result.json') $r
}
if(!$r.passed){throw ('Standby checks failed: '+$problem)}
$r|ConvertTo-Json -Depth 6
