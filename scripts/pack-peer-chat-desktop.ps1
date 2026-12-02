# Portable manual launch only; no installer, profile copying or field deployment.
param([Parameter(Mandatory)][string]$Out,[Parameter(Mandatory)][string]$BuildReceipt)
$ErrorActionPreference='Stop';$repo=Split-Path $PSScriptRoot -Parent;$Out=[IO.Path]::GetFullPath($Out)
if(!$Out.StartsWith(([IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))+'\'),[StringComparison]::OrdinalIgnoreCase) -or (Test-Path -LiteralPath $Out)){throw 'Fresh own portable kit required'}
$receipt=Get-Content -LiteralPath $BuildReceipt -Raw|ConvertFrom-Json
if($receipt.exit -ne 0 -or !$receipt.source_unchanged -or $receipt.error -or $receipt.forced -or !$receipt.empty_owned_job){throw 'Confirmed source-bound clean build required'}
$names=@('kilogram-windows.exe','kilogram-peer.exe','kilogram-cli.exe','kilogram-bootstrap.exe');$source=Join-Path $repo 'target/verification-scale'
foreach($name in $names){if((Get-FileHash -LiteralPath (Join-Path $source $name)).Hash.ToLowerInvariant() -cne $receipt.images.$name){throw 'Image differs from receipt'}}
$kit=Join-Path $Out 'Kilogram';$app=Join-Path $kit 'app';[void][IO.Directory]::CreateDirectory($app)
foreach($name in $names){[IO.File]::Copy((Join-Path $source $name),(Join-Path $app $name),$false)}
[IO.File]::WriteAllText((Join-Path $kit 'Start-Kilogram.cmd'),"@echo off`r`nstart `"`" /D `"%~dp0app`" `"%~dp0app\kilogram-windows.exe`"`r`nexit /b %errorlevel%`r`n",[Text.UTF8Encoding]::new($false))
[IO.File]::Copy((Join-Path $repo 'ai-docs/usable-peer-chat-desktop-guide.md'),(Join-Path $kit 'README.md'),$false)
$files=[ordered]@{};foreach($file in @(Get-ChildItem -LiteralPath $kit -File -Recurse|Sort-Object FullName)){$files[$file.FullName.Substring($kit.Length+1).Replace('\','/')]=(Get-FileHash -LiteralPath $file.FullName).Hash.ToLowerInvariant()}
@{v=1;candidate=$true;build_receipt_sha256=(Get-FileHash -LiteralPath $BuildReceipt).Hash.ToLowerInvariant();source_inventory_sha256=$receipt.source_inventory_sha256;files=$files;accounts_keys_history_included=$false;manual_only=$true}|ConvertTo-Json -Depth 5|Set-Content -LiteralPath (Join-Path $kit 'SHA256.json') -Encoding UTF8
Add-Type -AssemblyName System.IO.Compression.FileSystem
[IO.Compression.ZipFile]::CreateFromDirectory($kit,(Join-Path $Out 'Kilogram-Desktop.zip'))
Get-FileHash -LiteralPath (Join-Path $Out 'Kilogram-Desktop.zip') -Algorithm SHA256
