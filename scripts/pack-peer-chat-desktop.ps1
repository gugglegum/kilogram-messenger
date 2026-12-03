# Portable manual launch only; no installer, profile copying or field deployment.
param([Parameter(Mandatory)][string]$Out,[Parameter(Mandatory)][string]$BuildReceipt)
$ErrorActionPreference='Stop';$repo=Split-Path $PSScriptRoot -Parent;$Out=[IO.Path]::GetFullPath($Out)
if(!$Out.StartsWith(([IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))+'\'),[StringComparison]::OrdinalIgnoreCase) -or (Test-Path -LiteralPath $Out)){throw 'Fresh own portable kit required'}
$receipt=Get-Content -LiteralPath $BuildReceipt -Raw|ConvertFrom-Json
if($receipt.exit -ne 0 -or !$receipt.source_unchanged -or $receipt.error -or $receipt.forced -or !$receipt.empty_owned_job){throw 'Confirmed source-bound clean build required'}
$names=@('kilogram-windows.exe','kilogram-peer.exe','kilogram-cli.exe','kilogram-bootstrap.exe');$source=Join-Path $repo 'target/verification-scale'
foreach($name in $names){if((Get-FileHash -LiteralPath (Join-Path $source $name)).Hash.ToLowerInvariant() -cne $receipt.images.$name){throw 'Image differs from receipt'}}
$inventoryPath=Join-Path (Split-Path $BuildReceipt -Parent) 'source-inventory.json'
if((Get-FileHash -LiteralPath $inventoryPath).Hash.ToLowerInvariant() -cne $receipt.source_inventory_sha256){throw 'Source inventory receipt mismatch'}
$inputs=Get-Content -LiteralPath $inventoryPath -Raw|ConvertFrom-Json
$fontRoot=Join-Path $repo 'apps/kilogram-windows/assets/fonts'
$fontFiles=@('NotoSansCJKsc-Regular.otf','NotoEmoji.ttf','OFL-CJK.txt','OFL-Emoji.txt','NOTICE.md','provenance.json')
foreach($name in $fontFiles){$relative='apps/kilogram-windows/assets/fonts/'+$name;$pin=$inputs.PSObject.Properties[$relative];if(!$pin -or (Get-FileHash -LiteralPath (Join-Path $fontRoot $name)).Hash.ToLowerInvariant() -cne $pin.Value){throw 'Font/notice differs from compiled source inventory'}}
$fontProvenance=Get-Content -LiteralPath (Join-Path $fontRoot 'provenance.json') -Raw|ConvertFrom-Json
foreach($entry in $fontProvenance.fonts){if($entry.file -cnotin @('NotoSansCJKsc-Regular.otf','NotoEmoji.ttf') -or (Get-FileHash -LiteralPath (Join-Path $fontRoot $entry.file)).Hash.ToLowerInvariant() -cne $entry.sha256){throw 'Embedded font provenance mismatch'}}
$kit=Join-Path $Out 'Kilogram';$app=Join-Path $kit 'app';[void][IO.Directory]::CreateDirectory($app)
foreach($name in $names){[IO.File]::Copy((Join-Path $source $name),(Join-Path $app $name),$false)}
[IO.File]::WriteAllText((Join-Path $kit 'Start-Kilogram.cmd'),"@echo off`r`nstart `"`" /D `"%~dp0app`" `"%~dp0app\kilogram-windows.exe`"`r`nexit /b %errorlevel%`r`n",[Text.UTF8Encoding]::new($false))
[IO.File]::Copy((Join-Path $repo 'ai-docs/usable-peer-chat-desktop-guide.md'),(Join-Path $kit 'README.md'),$false)
$licenses=Join-Path $kit 'licenses/fonts';[void][IO.Directory]::CreateDirectory($licenses)
foreach($name in @('OFL-CJK.txt','OFL-Emoji.txt','NOTICE.md','provenance.json')){[IO.File]::Copy((Join-Path $fontRoot $name),(Join-Path $licenses $name),$false)}
$chooserLicense='apps/kilogram-windows/assets/licenses/rfd-MIT.txt'
$chooserPin=$inputs.PSObject.Properties[$chooserLicense]
if($chooserPin){
    $chooserLicensePath=Join-Path $repo $chooserLicense
    if((Get-FileHash -LiteralPath $chooserLicensePath).Hash.ToLowerInvariant() -cne $chooserPin.Value){throw 'File chooser license differs from the source inventory'}
    [IO.File]::Copy($chooserLicensePath,(Join-Path $kit 'licenses/rfd-MIT.txt'),$false)
}
$files=[ordered]@{};foreach($file in @(Get-ChildItem -LiteralPath $kit -File -Recurse|Sort-Object FullName)){$files[$file.FullName.Substring($kit.Length+1).Replace('\','/')]=(Get-FileHash -LiteralPath $file.FullName).Hash.ToLowerInvariant()}
$manifest=@{v=1;candidate=$true;build_receipt_sha256=(Get-FileHash -LiteralPath $BuildReceipt).Hash.ToLowerInvariant();source_inventory_sha256=$receipt.source_inventory_sha256;files=$files;embedded_fonts=$fontProvenance.fonts;font_loading='Unmodified bytes embedded in GUI; no runtime file/network/system-font lookup';accounts_keys_history_included=$false;manual_only=$true}
if($chooserPin){$manifest.file_chooser=@{name='rfd';version='0.16.1';crate_sha256='f4fe518b6db89699d59862e4d1e3a0226316090f4e4ec09f7dd686be25634c7c';license='licenses/rfd-MIT.txt'}}
$manifest|ConvertTo-Json -Depth 7|Set-Content -LiteralPath (Join-Path $kit 'SHA256.json') -Encoding UTF8
Add-Type -AssemblyName System.IO.Compression.FileSystem
[IO.Compression.ZipFile]::CreateFromDirectory($kit,(Join-Path $Out 'Kilogram-Desktop.zip'))
Get-FileHash -LiteralPath (Join-Path $Out 'Kilogram-Desktop.zip') -Algorithm SHA256
