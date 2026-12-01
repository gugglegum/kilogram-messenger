# On-demand disposable laptop actor for one physical public-path case.
# Readiness (12h) is independent of the bounded active scenario (900/930s).
param([Parameter(Mandatory)][string]$Plan,[Parameter(Mandatory)][string]$PlanSha256,[switch]$ValidateOnly)
$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue'
Import-Module "$PSHOME/Modules/Microsoft.PowerShell.Utility/Microsoft.PowerShell.Utility.psd1"
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
[Diagnostics.Process]::GetCurrentProcess().PriorityClass='BelowNormal'
function Plain([string]$path){$item=Get-Item -LiteralPath $path;while($item){if($item.Attributes -band [IO.FileAttributes]::ReparsePoint){throw 'Reparse test path'};$item=if($item -is [IO.FileInfo]){$item.Directory}else{$item.Parent}}}
Plain $Plan
if((Get-FileHash -LiteralPath $Plan).Hash -ine $PlanSha256){throw 'Plan pin mismatch'}
$config=[IO.File]::ReadAllText($Plan)|ConvertFrom-Json
if($config.v -ne 1 -or $config.run -cnotmatch '^[a-z0-9-]{1,48}$' -or $config.token -cnotmatch '^[0-9a-f]{32}$' -or $config.network -cnotin @('LAN','different-networks','local-fixture')){throw 'Closed physical case schema'}
$app=[IO.Path]::GetFullPath($PSScriptRoot);$handoff=[IO.Path]::GetDirectoryName([IO.Path]::GetFullPath($Plan));$exe=Join-Path $app 'kilogram-peer.exe'
foreach($q in $config.sources.PSObject.Properties){if($q.Name -cnotmatch '^[a-zA-Z0-9.-]+$' -or (Get-FileHash -LiteralPath (Join-Path $app $q.Name)).Hash -ine $q.Value){throw 'Source/image pin mismatch'}}
if($ValidateOnly){@{passed=$true;validation_only=$true;run=$config.run;sources=$config.sources}|ConvertTo-Json -Depth 4;exit 0}
$claim=[IO.File]::Open((Join-Path $handoff 'standby.claim'),[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None)
function Save-New([string]$path,$value){$tmp=$path+'.pending';$b=[Text.UTF8Encoding]::new($false).GetBytes(($value|ConvertTo-Json -Depth 18 -Compress));$f=[IO.File]::Open($tmp,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None);try{$f.Write($b,0,$b.Length);$f.Flush($true)}finally{$f.Dispose()};[IO.File]::Move($tmp,$path)}
. ([scriptblock]::Create([IO.File]::ReadAllText((Join-Path $app 'migration-s5-l1-deadline.ps1'))))
$lifetime=[KilogramS5Deadline]::new(44460,44490,[KilogramS5Deadline]::TickNow());$active=$null;$problem=$null;$finished=$false;$activated=$false;$forced=$false
$script:childProcess=$null;$script:readTask=$null;$script:stderrTask=$null;$script:eof=$false;$script:generation=0;$script:frames=0
$script:events=[Collections.Generic.List[object]]::new();$script:messages=[Collections.Generic.List[object]]::new();$script:routes=[Collections.Generic.List[object]]::new();$script:acks=@{};$script:sendQueue=[Collections.Generic.Queue[string]]::new();$script:historyRows=[Collections.Generic.List[object]]::new();$script:historyPages=[Collections.Generic.List[object]]::new();$script:stops=[Collections.Generic.List[object]]::new();$script:log=$null
$script:closing=$false
function Check-Cancel {
 if($script:closing){return}
 $cancelPath=Join-Path $handoff 'cancel.json'
 if([IO.File]::Exists($cancelPath)){$cancel=[IO.File]::ReadAllText($cancelPath)|ConvertFrom-Json;if($cancel.run -ceq $config.run -and $cancel.token -ceq $config.token){throw 'Cancelled by test controller'}}
 if(![Console]::IsInputRedirected -and [Console]::KeyAvailable -and [Console]::ReadKey($true).Key -eq [ConsoleKey]::Q){throw 'Cancelled by user'}
}
function Write-Line([string]$line){if(!$script:childProcess -or $script:childProcess.HasExited){throw 'Own actor not running'};$b=[Text.UTF8Encoding]::new($false).GetBytes($line+"`n");$script:childProcess.StandardInput.BaseStream.Write($b,0,$b.Length);$script:childProcess.StandardInput.BaseStream.Flush()}
function Start-PeerProcess([Diagnostics.ProcessStartInfo]$info){
 # PS5/.NET Framework constructs and auto-flushes the stdin StreamWriter in
 # Process.Start. Its BOM is already sent before the first BaseStream write.
 # StandardInputEncoding does not exist there. Scope the no-BOM encoding to
 # construction and restore the caller's encoding, including its code page.
 $previous=[Console]::InputEncoding
 try{[Console]::InputEncoding=[Text.UTF8Encoding]::new($false);return [Diagnostics.Process]::Start($info)}finally{[Console]::InputEncoding=$previous}
}
function Send-Text([string]$text){$script:sendQueue.Enqueue($text);Write-Line $text}
function Pump {
 $active.CheckWork()
 Check-Cancel
 if(!$script:readTask -or $script:eof -or !$script:readTask.IsCompleted){Start-Sleep -Milliseconds 5;return}
 $line=$script:readTask.GetAwaiter().GetResult()
 if($null -eq $line){$script:eof=$true;return}
 if($line.Length -gt 262144 -or (++$script:frames) -gt 2048){throw 'Public actor output bound'}
 $event=$line|ConvertFrom-Json;$tick=[Diagnostics.Stopwatch]::GetTimestamp()
 $saved=if($event.type -cin @('recovery','invitation')){@{type=$event.type;redacted=$true}}else{$event}
 $script:log.WriteLine((@{tick=$tick;frequency=[Diagnostics.Stopwatch]::Frequency;generation=$script:generation;event=$saved}|ConvertTo-Json -Depth 15 -Compress))
 $script:events.Add($event)
 if($event.type -ceq 'confirm'){
  if($script:generation -ne 1 -or $event.value.command -cnotin @('/accept','/saved')){throw 'Unexpected repeated fixture consent'}
  Write-Line ([string]$event.value.command)
 }elseif($event.type -ceq 'recovery' -and $script:generation -ne 1){throw 'Account recreated on restart'}
 elseif($event.type -ceq 'message'){
  $script:messages.Add($event.value);$text=[string]$event.value.text
  if($text.StartsWith(('KGLAN/'+$config.token+'/'),[StringComparison]::Ordinal)){
   $suffix=$text.Substring(('KGLAN/'+$config.token+'/').Length);Send-Text ('KGLAN-REPLY/'+$config.token+'/'+$suffix)
  }
 }elseif($event.type -ceq 'result' -and $event.value.state -and $script:sendQueue.Count){$text=$script:sendQueue.Dequeue();$script:acks[$text]=$event.value}
 elseif($event.type -ceq 'history'){$script:historyRows.Add($event.value)}
 elseif($event.type -ceq 'history_page'){$script:historyPages.Add($event.value)}
 elseif($event.type -ceq 'connection'){$script:routes.Add(@{tick=$tick;generation=$script:generation;value=$event.value})}
 elseif($event.type -cin @('operation_error','history_gap')){throw ('Product refusal '+$event.type+': '+$event.text)}
 $script:readTask=$script:childProcess.StandardOutput.ReadLineAsync()
}
function Wait-Until([scriptblock]$predicate,[int]$seconds){$end=[Diagnostics.Stopwatch]::StartNew();while(!(& $predicate)){if($end.Elapsed.TotalSeconds -ge $seconds -or $script:eof){throw 'Bounded actor observation timeout/EOF'};Pump}}
function Start-Actor([string]$invitation){
 if($script:childProcess -or $script:generation -ge 2){throw 'Only initial start and one same-profile restart'}
 if($script:generation -eq 0 -and (!$invitation -or $invitation.Length -gt 16384 -or $invitation -cnotmatch '^kilogram://peer/[a-zA-Z0-9_-]+$')){throw 'One invitation required'}
 if($script:generation -gt 0 -and $invitation){throw 'Restart must reuse saved peer'}
 $script:generation++;$script:eof=$false;$mark=$script:events.Count
 $si=[Diagnostics.ProcessStartInfo]::new();$si.FileName=$exe;$si.Arguments='--jsonl --profile "'+$nodeProfile+'"'+$(if($invitation){' --join "'+$invitation+'"'}else{''});$si.UseShellExecute=$false;$si.CreateNoWindow=$true;$si.RedirectStandardInput=$true;$si.RedirectStandardOutput=$true;$si.RedirectStandardError=$true
 # Do not inherit the console code page or UTF-8 BOM from chcp/desktop state.
 # .NET Framework/PS5 has no StandardInputEncoding; Write-Line uses raw UTF-8 bytes.
 $si.StandardOutputEncoding=[Text.UTF8Encoding]::new($false);$si.StandardErrorEncoding=[Text.UTF8Encoding]::new($false)
 $script:childProcess=Start-PeerProcess $si;$active.VerifyChild($script:childProcess);$script:stderrTask=$script:childProcess.StandardError.ReadToEndAsync();$script:readTask=$script:childProcess.StandardOutput.ReadLineAsync()
 Wait-Until { @($script:events|Select-Object -Skip $mark|Where-Object{$_.type -ceq 'ready'}).Count -gt 0 } 180
 return @{pid=$script:childProcess.Id;started=$script:childProcess.StartTime.ToFileTimeUtc();generation=$script:generation;profile=$nodeProfile}
}
function Stop-Actor {
 if(!$script:childProcess){throw 'No own actor to stop'}
 Write-Line '/quit';$clock=[Diagnostics.Stopwatch]::StartNew()
 while((!$script:childProcess.HasExited -or !$script:eof) -and $clock.Elapsed.TotalSeconds -lt 40){Pump}
 if(!$script:childProcess.HasExited -or !$script:eof -or $script:childProcess.ExitCode -ne 0){throw 'Own ordinary stop unconfirmed'}
 if(!$script:stderrTask.Wait(2000)){throw 'Own stderr EOF missing'}
 [IO.File]::WriteAllText((Join-Path $caseDir ('stderr-'+$script:generation+'.log')),$script:stderrTask.GetAwaiter().GetResult(),[Text.UTF8Encoding]::new($false))
 $until=[Diagnostics.Stopwatch]::StartNew();while(@($active.Children()).Count -gt 0 -and $until.ElapsedMilliseconds -lt 2000){Start-Sleep -Milliseconds 20}
 if(@($active.Children()).Count){throw 'Own Job not empty after ordinary stop'}
 $receipt=@{generation=$script:generation;pid=$script:childProcess.Id;exit=0;stdout_eof=$true;stderr_eof=$true;empty_owned_job=$true;forced=$false};$script:stops.Add($receipt)
 $script:childProcess.Dispose();$script:childProcess=$null;$script:readTask=$null;return $receipt
}
function Read-History {
 $script:historyRows.Clear();$script:historyPages.Clear();$page=0
 do {
  $before=$script:historyPages.Count;Write-Line $(if($page -eq 0){'/history'}else{'/history more'})
  Wait-Until {$script:historyPages.Count -gt $before} 30
  $more=$script:historyPages[$before].has_more;$page++;if($page -gt 8){throw 'Small fixture history page bound'}
 }while($more)
 return ,@($script:historyRows.ToArray())
}
try {
 . ([scriptblock]::Create([IO.File]::ReadAllText((Join-Path $app 'test-usable-peer-context.ps1'))))
 $context=Get-PeerOrdinaryContext
 if($context.host -cne $config.host -or $context.sid -cne $config.sid -or $context.administrator -or $context.logon_type -ne 2 -or $context.windows_session -eq 0 -or !$context.dpapi_roundtrip -or !$context.profile_hive_loaded){throw 'Use the expected ordinary interactive desktop user; token/DPAPI gates failed'}
 $ready=@{v=1;run=$config.run;token=$config.token;context=$context;plan_sha256=$PlanSha256;sources=$config.sources;interfaces=(Get-PeerNetworkSnapshot);expires_utc=[DateTime]::UtcNow.AddHours(12).ToString('o');readiness_seconds=43200;active_seconds=900;whole_active_seconds=930;state='ready';network=$config.network}
 Save-New (Join-Path $handoff 'ready.json') $ready
 [Console]::WriteLine('Готов к тесту. Это отдельный аккаунт. Можно оставить окно до 12 часов. Q — выход. Активный тест пока НЕ начат.')
 $waiting=[Diagnostics.Stopwatch]::StartNew();$activationPath=Join-Path $handoff 'activate.json'
 while(![IO.File]::Exists($activationPath)){
  $lifetime.CheckWork();if($waiting.Elapsed.TotalSeconds -gt 43200){throw 'Readiness expired before active scenario'}
  Check-Cancel
  Start-Sleep -Milliseconds 500
 }
 $activation=[IO.File]::ReadAllText($activationPath)|ConvertFrom-Json
 if($activation.run -cne $config.run -or $activation.token -cne $config.token -or $activation.ready_started -ne $context.started){throw 'Activation binding changed'}
 $activated=$true;$active=[KilogramS5Deadline]::new(900,930,[KilogramS5Deadline]::TickNow());$caseDir=Join-Path $handoff 'active'
 if(Test-Path -LiteralPath $caseDir){throw 'Fresh active evidence required'}
 [void][IO.Directory]::CreateDirectory($caseDir);$nodeProfile=Join-Path $caseDir 'profile'
 [void][IO.Directory]::CreateDirectory((Join-Path $caseDir 'timings'))
 $env:KILOGRAM_TEST_OD2_TIMINGS='1';$env:KILOGRAM_TEST_OD2_TIMING_DIRECTORY=(Join-Path $caseDir 'timings')
 Save-New (Join-Path $caseDir 'network-at-activation.json') @{host=[Environment]::MachineName;interfaces=(Get-PeerNetworkSnapshot)}
 $script:log=[IO.StreamWriter]::new((Join-Path $caseDir 'public.jsonl'),$false,[Text.UTF8Encoding]::new($false));$script:log.AutoFlush=$true
 [Console]::WriteLine('Активная проверка началась; максимум 15 минут. Личные аккаунты не используются.')
 for($sequence=1;$sequence -le 96;$sequence++){
  $requestPath=Join-Path $handoff ('request-{0:d3}.json' -f $sequence)
  while(![IO.File]::Exists($requestPath)){Check-Cancel;if($script:childProcess){Pump}else{$active.CheckWork();Start-Sleep -Milliseconds 50}}
  $raw=[IO.File]::ReadAllText($requestPath);if($raw.Length -gt 65536){throw 'Request bound'};$request=$raw|ConvertFrom-Json
  if($request.token -cne $config.token -or $request.run -cne $config.run -or $request.sequence -ne $sequence){throw 'Request binding'}
  $value=switch -CaseSensitive ($request.op){
   'start' {Start-Actor ([string]$request.invitation)}
   'stop' {Stop-Actor}
   'send' {$text=[string]$request.text;if($text -cnotmatch ('^KGLAN-B/'+$config.token+'/[01]$')){throw 'Closed B-send fixture'};Send-Text $text;Wait-Until {$script:acks.ContainsKey($text)} 40;$ack=$script:acks[$text];if($ack.state -cnotin @('queued','materialized','delivered')){throw 'Send durable receipt missing'};$ack}
   'history' { @{rows=(Read-History)} }
   'snapshot' { @{messages=@($script:messages.ToArray());routes=@($script:routes.ToArray());generation=$script:generation;running=($null -ne $script:childProcess)} }
   'finish' {if($script:childProcess -or $script:stops.Count -ne 2){throw 'Both B ordinary scopes must close before finish'};$finished=$true;@{finished=$true}}
   default {throw 'Closed physical operation set'}
  }
  Save-New (Join-Path $handoff ('response-{0:d3}.json' -f $sequence)) @{run=$config.run;sequence=$sequence;ok=$true;value=$value}
  if($finished){break}
 }
 if(!$finished){throw 'Physical request quota exhausted'}
}catch{$problem=$_.Exception.Message;[Console]::WriteLine('Проверка остановлена: '+$problem)}
finally {
 $script:closing=$true
 if($script:childProcess -and !$script:childProcess.HasExited){try{$null=Stop-Actor}catch{if(!$problem){$problem=$_.Exception.Message}}}
 if($active){$forced=@($active.Children()).Count -gt 0;if($forced){$active.CleanupChildren(5000)};$empty=@($active.Children()).Count -eq 0;$active.Finish()}else{$empty=@($lifetime.Children()).Count -eq 0}
 if($script:log){$script:log.Dispose()}
 if(@($lifetime.Children()).Count -gt 0){$forced=$true;$lifetime.CleanupChildren(5000)};$lifetime.Finish()
 $result=@{passed=($activated -and $finished -and !$problem -and !$forced -and $empty);error=$problem;activated=$activated;finished=$finished;forced=$forced;empty_owned_job=$empty;context=$context;stops=@($script:stops.ToArray());personal_profiles_used=$false;autostart_used=$false;run=$config.run;network=$config.network;interfaces_at_end=$(if($context){Get-PeerNetworkSnapshot}else{$null})}
 Save-New (Join-Path $handoff 'result.json') $result
 $claim.Dispose()
 [Console]::WriteLine('Результат сохранён: '+$handoff)
}
if(!$result.passed){exit 1}
