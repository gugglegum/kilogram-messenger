# Own unused static test directory only; not an installed updater.
param([Parameter(Mandatory)][string]$BuildReceipt,[Parameter(Mandatory)][string]$ExpectedCurrent,[Parameter(Mandatory)][string]$Evidence)
$ErrorActionPreference='Stop';$repo=Split-Path $PSScriptRoot -Parent
$targetDir=if($env:CARGO_TARGET_DIR){[IO.Path]::GetFullPath($env:CARGO_TARGET_DIR,$repo)}else{Join-Path $repo 'target'}
$Evidence=[IO.Path]::GetFullPath($Evidence);$allowed=[IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))+'\'
if(!$Evidence.StartsWith($allowed,[StringComparison]::OrdinalIgnoreCase) -or (Test-Path -LiteralPath $Evidence)){throw 'Fresh own stage evidence required'}
$bin=[IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat/gui-bin'))
$next=Get-Content -LiteralPath $BuildReceipt -Raw|ConvertFrom-Json;$old=Get-Content -LiteralPath $ExpectedCurrent -Raw|ConvertFrom-Json
if($next.exit -ne 0 -or $next.forced -or !$next.empty_owned_job -or !$next.source_unchanged -or $next.error){throw 'Confirmed source-bound clean build required'}
if ($next.profile -isnot [string] -or $next.profile -cnotin @('verification','verification-scale')) {
    throw 'Unexpected build profile in receipt'
}
$source=Join-Path $targetDir $next.profile
$busy=@(Get-CimInstance Win32_Process|Where-Object {$_.ExecutablePath -and ([IO.Path]::GetDirectoryName($_.ExecutablePath)).Equals($bin,[StringComparison]::OrdinalIgnoreCase)})
if($busy.Count){throw 'Own stable GUI image currently loaded; no replacements performed'}
$names=@('kilogram-windows.exe','kilogram-cli.exe','kilogram-bootstrap.exe','kilogram-peer.exe')
foreach($name in $names){if((Get-FileHash -LiteralPath (Join-Path $bin $name)).Hash.ToLowerInvariant() -cne $old.images.$name){throw 'Unexpected old bytes; preserve rather than adopt'};if((Get-FileHash -LiteralPath (Join-Path $source $name)).Hash.ToLowerInvariant() -cne $next.images.$name){throw 'New image drift'}}
[void][IO.Directory]::CreateDirectory($Evidence);$backup=Join-Path $Evidence 'prior-images';[void][IO.Directory]::CreateDirectory($backup)
foreach($name in $names){Copy-Item -LiteralPath (Join-Path $bin $name) -Destination (Join-Path $backup $name);if((Get-FileHash -LiteralPath (Join-Path $backup $name)).Hash.ToLowerInvariant() -cne $old.images.$name){throw 'Backup mismatch'}}
$completed=@();$primary=$null
try{foreach($name in $names){[IO.File]::Copy((Join-Path $source $name),(Join-Path $bin $name),$true);$completed+=$name;if((Get-FileHash -LiteralPath (Join-Path $bin $name)).Hash.ToLowerInvariant() -cne $next.images.$name){throw 'Staged copy mismatch'}}}catch{$primary=$_.Exception.Message}
@{passed=(!$primary);error=$primary;stable_directory=$bin;build_receipt_sha256=(Get-FileHash -LiteralPath $BuildReceipt).Hash.ToLowerInvariant();expected_current_sha256=(Get-FileHash -LiteralPath $ExpectedCurrent).Hash.ToLowerInvariant();completed=$completed;old=$old.images;new=$next.images;backup=$backup}|ConvertTo-Json -Depth 6|Set-Content -LiteralPath (Join-Path $Evidence 'stage.json') -Encoding UTF8
if($primary){throw 'Known partial static stage; preserved original bytes; do not launch until reconciled'}
