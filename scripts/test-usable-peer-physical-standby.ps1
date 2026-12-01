# On-demand ordinary-desktop continuation, never installed or started at logon.
param([Parameter(Mandatory)][string]$Manifest,[Parameter(Mandatory)][string]$Sha256,[switch]$ValidateOnly)
$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue'
Import-Module "$PSHOME/Modules/Microsoft.PowerShell.Utility/Microsoft.PowerShell.Utility.psd1"
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
[Diagnostics.Process]::GetCurrentProcess().PriorityClass='BelowNormal'
if((Get-FileHash -LiteralPath $Manifest).Hash -ine $Sha256){throw 'Standby manifest pin changed'}
$config=[IO.File]::ReadAllText($Manifest)|ConvertFrom-Json
$relative=$config.v -eq 2;$window=[Diagnostics.Stopwatch]::StartNew()
if($relative){
 if($config.v -isnot [int] -or $config.readiness_seconds -isnot [int] -or $config.readiness_seconds -ne 43200 -or $config.PSObject.Properties.Name -contains 'not_after_utc'){throw 'Relative12h standby manifest required'}
 $deadline=[DateTime]::UtcNow.AddSeconds($config.readiness_seconds)
}elseif($config.v -eq 1){
 $deadline=[DateTimeOffset]::Parse($config.not_after_utc).UtcDateTime
 if($deadline -gt [DateTime]::UtcNow.AddHours(9)){throw 'Bounded legacy standby manifest required'}
}else{throw 'Unsupported standby manifest'}
if($config.cases.Count -lt 1 -or $config.cases.Count -gt 8){throw 'Bounded standby cases required'}
function Remaining-Seconds {if($relative){return 43200-$window.Elapsed.TotalSeconds};return ($deadline-[DateTime]::UtcNow).TotalSeconds}
$base=Split-Path -Parent $Manifest;$receiver=Join-Path $PSScriptRoot 'test-usable-peer-physical-receiver.ps1'
if((Get-FileHash -LiteralPath $receiver).Hash -ine $config.receiver_sha256){throw 'Receiver pin changed'}
$seen=@{}
foreach($case in $config.cases){
 $pattern=if($relative){'^lan-[0-9]{8}-[0-9]{2}$'}else{'^lan-20261201-0[2-9]$'}
 if($case.run -cnotmatch $pattern -or $seen.ContainsKey([string]$case.run)){throw 'Closed unique case name'}
 $seen[[string]$case.run]=$true
 $plan=Join-Path $base ($case.run+'/plan.json')
 if((Get-FileHash -LiteralPath $plan).Hash -ine $case.sha256){throw 'Case plan pin changed'}
 $parsed=[IO.File]::ReadAllText($plan)|ConvertFrom-Json
 if($parsed.run -cne $case.run -or $parsed.token -cne $case.token){throw 'Case binding changed'}
}
if($ValidateOnly){@{passed=$true;validation_only=$true;not_after_utc=$deadline.ToString('o');relative_window=$relative;readiness_seconds=$(if($relative){43200}else{$null});whole_parent_seconds=$(if($relative){44220}else{$null});cases=$config.cases.Count}|ConvertTo-Json;exit 0}
$claim=[IO.File]::Open((Join-Path $base 'night-standby.claim'),[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None)
try {
 if($relative){
  $parent=[Diagnostics.Process]::GetCurrentProcess()
  $record=@{pid=$parent.Id;started=$parent.StartTime.ToFileTimeUtc();manifest_sha256=$Sha256;receiver_sha256=$config.receiver_sha256;readiness_seconds=43200;not_after_utc=$deadline.ToString('o');whole_parent_seconds=44220;whole_until_utc=$deadline.AddSeconds(1020).ToString('o');monotonic_window=$true;cases=$config.cases.Count}
  $bytes=[Text.UTF8Encoding]::new($false).GetBytes(($record|ConvertTo-Json -Compress))
  $f=[IO.File]::Open((Join-Path $base 'standby-window.json'),[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::Read)
  try{$f.Write($bytes,0,$bytes.Length);$f.Flush($true)}finally{$f.Dispose();$parent.Dispose()}
 }
 foreach($case in $config.cases){
  if((Remaining-Seconds) -le $(if($relative){0}else{960})){break}
  $box=Join-Path $base $case.run;$plan=Join-Path $box 'plan.json'
  if(Test-Path -LiteralPath (Join-Path $box 'standby.claim')){throw 'One-use case already consumed'}
  if((Get-FileHash -LiteralPath $receiver).Hash -ine $config.receiver_sha256 -or (Get-FileHash -LiteralPath $plan).Hash -ine $case.sha256){throw 'Source/plan changed before launch'}
  $si=[Diagnostics.ProcessStartInfo]::new();$si.FileName=Join-Path $PSHOME 'powershell.exe';$si.UseShellExecute=$false
  $si.Arguments='-NoProfile -ExecutionPolicy Bypass -File "'+$receiver+'" -Plan "'+$plan+'" -PlanSha256 '+$case.sha256
  $child=[Diagnostics.Process]::Start($si)
  try {
   while(!$child.WaitForExit(500)){
    # Reserve ordinary child cleanup before the human authorization ends.
    # Relative readiness is separate from the existing900/930s active budget.
    # At12h cancel an unactivated waiter; a timely activated case may finish,
    # with a final90s reserve at the12h+1020s outer boundary.
    $cancelDue=if($relative){((Remaining-Seconds) -le 0 -and ![IO.File]::Exists((Join-Path $box 'activate.json'))) -or (Remaining-Seconds) -le -930}else{(Remaining-Seconds) -le 90}
    if($cancelDue){
     $cancel=Join-Path $box 'cancel.json'
     if(![IO.File]::Exists($cancel)){[IO.File]::WriteAllText($cancel,(@{run=$case.run;token=$case.token}|ConvertTo-Json -Compress),[Text.UTF8Encoding]::new($false))}
     if(!$child.WaitForExit(60000)){throw 'Own receiver did not close; preserve scope, no next case'}
     break
    }
   }
   $result=[IO.File]::ReadAllText((Join-Path $box 'result.json'))|ConvertFrom-Json
   if($result.run -cne $case.run -or !$result.empty_owned_job -or $result.forced){throw 'Previous owned scope not conclusively closed; no next case'}
   if($result.error -eq 'Cancelled by user'){break}
  }finally{$child.Dispose()}
 }
}finally{$claim.Dispose()}
[Console]::WriteLine('Night test window finished. No autostart was installed.')
