# On-demand ordinary-desktop continuation, never installed or started at logon.
param([Parameter(Mandatory)][string]$Manifest,[Parameter(Mandatory)][string]$Sha256,[switch]$ValidateOnly)
$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue'
Import-Module "$PSHOME/Modules/Microsoft.PowerShell.Utility/Microsoft.PowerShell.Utility.psd1"
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
[Diagnostics.Process]::GetCurrentProcess().PriorityClass='BelowNormal'
if((Get-FileHash -LiteralPath $Manifest).Hash -ine $Sha256){throw 'Standby manifest pin changed'}
$config=[IO.File]::ReadAllText($Manifest)|ConvertFrom-Json
$deadline=[DateTimeOffset]::Parse($config.not_after_utc).UtcDateTime
if($config.v -ne 1 -or $config.cases.Count -lt 1 -or $config.cases.Count -gt 8 -or $deadline -gt [DateTime]::UtcNow.AddHours(9)){throw 'Bounded standby manifest required'}
$base=Split-Path -Parent $Manifest;$receiver=Join-Path $PSScriptRoot 'test-usable-peer-physical-receiver.ps1'
if((Get-FileHash -LiteralPath $receiver).Hash -ine $config.receiver_sha256){throw 'Receiver pin changed'}
foreach($case in $config.cases){
 if($case.run -cnotmatch '^lan-20261201-0[2-9]$'){throw 'Closed case name'}
 $plan=Join-Path $base ($case.run+'/plan.json')
 if((Get-FileHash -LiteralPath $plan).Hash -ine $case.sha256){throw 'Case plan pin changed'}
 $parsed=[IO.File]::ReadAllText($plan)|ConvertFrom-Json
 if($parsed.run -cne $case.run -or $parsed.token -cne $case.token){throw 'Case binding changed'}
}
if($ValidateOnly){@{passed=$true;validation_only=$true;not_after_utc=$config.not_after_utc;cases=$config.cases.Count}|ConvertTo-Json;exit 0}
$claim=[IO.File]::Open((Join-Path $base 'night-standby.claim'),[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None)
try {
 foreach($case in $config.cases){
  if([DateTime]::UtcNow.AddSeconds(960) -ge $deadline){break}
  $box=Join-Path $base $case.run;$plan=Join-Path $box 'plan.json'
  if(Test-Path -LiteralPath (Join-Path $box 'standby.claim')){throw 'One-use case already consumed'}
  if((Get-FileHash -LiteralPath $receiver).Hash -ine $config.receiver_sha256 -or (Get-FileHash -LiteralPath $plan).Hash -ine $case.sha256){throw 'Source/plan changed before launch'}
  $si=[Diagnostics.ProcessStartInfo]::new();$si.FileName=Join-Path $PSHOME 'powershell.exe';$si.UseShellExecute=$false
  $si.Arguments='-NoProfile -ExecutionPolicy Bypass -File "'+$receiver+'" -Plan "'+$plan+'" -PlanSha256 '+$case.sha256
  $child=[Diagnostics.Process]::Start($si)
  try {
   while(!$child.WaitForExit(500)){
    # Reserve ordinary child cleanup before the human authorization ends.
    if([DateTime]::UtcNow.AddSeconds(90) -ge $deadline){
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
