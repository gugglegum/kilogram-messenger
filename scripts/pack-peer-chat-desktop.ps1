# Portable manual launch only; no installer, profile copying or field deployment.
param([Parameter(Mandatory)][string]$Out,[Parameter(Mandatory)][string]$BuildReceipt)
$ErrorActionPreference='Stop';$repo=Split-Path $PSScriptRoot -Parent;$Out=[IO.Path]::GetFullPath($Out)
$targetDir=if($env:CARGO_TARGET_DIR){[IO.Path]::GetFullPath($env:CARGO_TARGET_DIR,$repo)}else{Join-Path $repo 'target'}
if(!$Out.StartsWith(([IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))+'\'),[StringComparison]::OrdinalIgnoreCase) -or (Test-Path -LiteralPath $Out)){throw 'Fresh own portable kit required'}
$receipt=Get-Content -LiteralPath $BuildReceipt -Raw|ConvertFrom-Json
if($receipt.exit -ne 0 -or !$receipt.source_unchanged -or $receipt.error -or $receipt.forced -or !$receipt.empty_owned_job){throw 'Confirmed source-bound clean build required'}
if ($receipt.profile -isnot [string] -or $receipt.profile -cnotin @('verification','verification-scale')) {
    throw 'Unexpected build profile in receipt'
}
$names=@('kilogram-windows.exe','kilogram-peer.exe','kilogram-cli.exe','kilogram-bootstrap.exe');$source=Join-Path $targetDir $receipt.profile
foreach($name in $names){if((Get-FileHash -LiteralPath (Join-Path $source $name)).Hash.ToLowerInvariant() -cne $receipt.images.$name){throw 'Image differs from receipt'}}
$inventoryPath=Join-Path (Split-Path $BuildReceipt -Parent) 'source-inventory.json'
if((Get-FileHash -LiteralPath $inventoryPath).Hash.ToLowerInvariant() -cne $receipt.source_inventory_sha256){throw 'Source inventory receipt mismatch'}
$inputs=Get-Content -LiteralPath $inventoryPath -Raw|ConvertFrom-Json
$lockPath=Join-Path $repo 'Cargo.lock'
if((Get-FileHash -LiteralPath $lockPath).Hash.ToLowerInvariant() -cne $inputs.'Cargo.lock'){throw 'Dependency lockfile differs from compiled inventory'}
$lockText=Get-Content -LiteralPath $lockPath -Raw
$fs4=[regex]::Match($lockText,'(?m)^name = "fs4"\r?\nversion = "([^"]+)"\r?\nsource = "[^"]+"\r?\nchecksum = "([0-9a-f]{64})"')
if($lockText -match '(?m)^name = "fs4"\r?$'){
    if(!$fs4.Success -or $fs4.Groups[1].Value -cne '1.1.0' -or
        $fs4.Groups[2].Value -cne '7e72ed92b67c146290f88e9c89d60ca163ea417a446f61ffd7b72df3e7f1dfd5'){throw 'fs4 release differs from the dependency notice'}
    $fs4Notice=Join-Path $PSScriptRoot 'peer-chat-notices/fs4-MIT.txt'
    $fs4Bytes=[Text.Encoding]::UTF8.GetBytes([IO.File]::ReadAllText($fs4Notice).Replace("`r`n","`n"))
    $stream=[IO.MemoryStream]::new($fs4Bytes)
    try { $fs4NoticeHash=(Get-FileHash -InputStream $stream).Hash.ToLowerInvariant() }
    finally { $stream.Dispose() }
    if($fs4NoticeHash -cne '7b63ecd5f1902af1b63729947373683c32745c16a10e8e6292e2e2dcd7e90ae0'){throw 'fs4 MIT notice differs from the verified release'}
}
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
if($fs4.Success){[IO.File]::WriteAllBytes((Join-Path $kit 'licenses/fs4-MIT.txt'),$fs4Bytes)}
$chooserLicense='apps/kilogram-windows/assets/licenses/rfd-MIT.txt'
$chooserPin=$inputs.PSObject.Properties[$chooserLicense]
if($chooserPin){
    $chooserLicensePath=Join-Path $repo $chooserLicense
    if((Get-FileHash -LiteralPath $chooserLicensePath).Hash.ToLowerInvariant() -cne $chooserPin.Value){throw 'File chooser license differs from the source inventory'}
    [IO.File]::Copy($chooserLicensePath,(Join-Path $kit 'licenses/rfd-MIT.txt'),$false)
}
$groupLicense='apps/kilogram-windows/assets/licenses/OpenMLS-MIT.txt'
$groupLicensePin=$inputs.PSObject.Properties[$groupLicense]
if($groupLicensePin){
    foreach($notice in @($groupLicense,'apps/kilogram-windows/assets/licenses/tls-codec-MIT.txt')){
        $noticePath=Join-Path $repo $notice;$pin=$inputs.PSObject.Properties[$notice]
        if(!$pin -or (Get-FileHash -LiteralPath $noticePath).Hash.ToLowerInvariant() -cne $pin.Value){throw 'Group dependency license differs from the source inventory'}
        [IO.File]::Copy($noticePath,(Join-Path $kit ('licenses/'+(Split-Path $notice -Leaf))),$false)
    }
    $noticeBlobs=[ordered]@{
        'MPL-2.0.txt'='ee6256cdb62a765749a71aae3abea32884301cd1'
        'libcrux-Apache-2.0.txt'='b9000b9bdcba593e73aa283f9a7a7b4cc16e3d26'
    }
    foreach($name in $noticeBlobs.Keys){
        $relative="scripts/peer-chat-group-notices/$name";$notice=Join-Path $repo $relative
        $blob=& git -C $repo hash-object "--path=$relative" -- $notice
        if($LASTEXITCODE -ne 0 -or $blob -cne $noticeBlobs[$name]){throw 'Group dependency license changed'}
        [IO.File]::Copy($notice,(Join-Path $kit "licenses/$name"),$false)
    }
    $groupNotices=Join-Path $PSScriptRoot 'peer-chat-group-notices/THIRD-PARTY-NOTICES.md'
    if((Get-FileHash -LiteralPath $groupNotices).Hash.ToLowerInvariant() -cne '4c71d44aca03fcc6c06edd870416988c8ccde227619a5a0d716dee2d68f803c6'){throw 'Dependency source notice changed'}
    [IO.File]::Copy($groupNotices,(Join-Path $kit 'licenses/THIRD-PARTY-NOTICES.md'),$false)
}
$imageDecoderPins=[ordered]@{
    'image'=@('0.25.10','85ab80394333c02fe689eaf900ab500fbd0c2213da414687ebf995a65d5a6104')
    'png'=@('0.18.1','60769b8b31b2a9f263dae2776c37b1b28ae246943cf719eb6946a1db05128a61')
    'zune-core'=@('0.5.3','d56377fd46368984a170bc5aac5567e52ca5da874caa60bea39fcbca78fb658b')
    'zune-jpeg'=@('0.5.15','27bc9d5b815bc103f142aa054f561d9187d191692ec7c2d1e2b4737f8dbd7296')
}
foreach($name in $imageDecoderPins.Keys){
    $version,$digest=$imageDecoderPins[$name]
    $identity='(?m)^name = "'+[regex]::Escape($name)+'"\r?\nversion = "'+[regex]::Escape($version)+'"\r?\nsource = "registry\+https://github\.com/rust-lang/crates\.io-index"\r?\nchecksum = "'+$digest+'"'
    if($lockText -cnotmatch $identity){throw ('Image decoder release differs from its notice: '+$name)}
}
$imageNotice=Join-Path $PSScriptRoot 'peer-chat-image-notices/IMAGE-DECODER-NOTICES.md'
$imageNoticeBytes=[Text.Encoding]::UTF8.GetBytes([IO.File]::ReadAllText($imageNotice).Replace("`r`n","`n"))
$imageNoticeStream=[IO.MemoryStream]::new($imageNoticeBytes)
try { $imageNoticeHash=(Get-FileHash -InputStream $imageNoticeStream).Hash.ToLowerInvariant() }
finally { $imageNoticeStream.Dispose() }
if($imageNoticeHash -cne '8fc2cfed73f41a235e9c106417938f242eb2fa801ec96758bd1123f9151aee55'){throw 'Image decoder license notices drifted'}
[IO.File]::WriteAllBytes((Join-Path $kit 'licenses/IMAGE-DECODER-NOTICES.md'),$imageNoticeBytes)
$notificationPins=[ordered]@{
    'windows'=@('0.62.2','527fadee13e0c05939a6a05d5bd6eec6cd2e3dbd648b9f8e447c6518133d8580')
    'windows-core'=@('0.62.2','b8e83a14d34d0623b51dce9581199302a221863196a1dde71a7663a4c2be9deb')
    'windows-implement'=@('0.60.2','053e2e040ab57b9dc951b72c264860db7eb3b0200ba345b4e4c3b14f67855ddf')
    'raw-window-handle'=@('0.6.2','20675572f6f24e9e76ef639bc5552774ed45f1c30e2951e1e99c59888861c539')
}
foreach($name in $notificationPins.Keys){
    $version,$digest=$notificationPins[$name]
    $identity='(?m)^name = "'+[regex]::Escape($name)+'"\r?\nversion = "'+[regex]::Escape($version)+'"\r?\nsource = "registry\+https://github\.com/rust-lang/crates\.io-index"\r?\nchecksum = "'+$digest+'"'
    if($lockText -cnotmatch $identity){throw ('Windows notification bindings differ from their notices: '+$name)}
}
$notificationNotice=Join-Path $PSScriptRoot 'peer-chat-notices/WINDOWS-NOTIFICATION-NOTICES.md'
$notificationNoticeBytes=[Text.Encoding]::UTF8.GetBytes([IO.File]::ReadAllText($notificationNotice).Replace("`r`n","`n"))
$notificationNoticeStream=[IO.MemoryStream]::new($notificationNoticeBytes)
try { $notificationNoticeHash=(Get-FileHash -InputStream $notificationNoticeStream).Hash.ToLowerInvariant() }
finally { $notificationNoticeStream.Dispose() }
if($notificationNoticeHash -cne 'b89e83754323dc62db32bcb53d35ff69262037e3ce18210b7175534fdb9bcaa7'){throw 'Windows notification license notices drifted'}
[IO.File]::WriteAllBytes((Join-Path $kit 'licenses/WINDOWS-NOTIFICATION-NOTICES.md'),$notificationNoticeBytes)
$mainlineNotice = $null
if ($lockText -cmatch '(?m)^name = "mainline"\r?$') {
    if ($lockText -cnotmatch '(?m)^name = "mainline"\r?\nversion = "8\.0\.1"\r?\ndependencies = \[') {
        throw 'Mainline dependency differs from the verified local release'
    }
    $vendor = 'crates/vendor/mainline-8.0.1/'
    $noticeDirectory = Join-Path $kit 'licenses/mainline'
    [void][IO.Directory]::CreateDirectory($noticeDirectory)
    $mainlineFiles = @{
        'LICENSE' = '4df210bc5016ad0c7c42584bbf9431fd125a6b521eb55c52d7ae2fdf0c468b70'
        'UPSTREAM.md' = '7c746d187616752cdc94f4fdf138f4c13bb9d143ccdb969657e085bdf9397130'
    }
    foreach ($name in $mainlineFiles.Keys) {
        $relative = $vendor + $name
        $notice = Join-Path $repo $relative
        $compiled = $inputs.PSObject.Properties[$relative]
        if (!$compiled -or (Get-FileHash -LiteralPath $notice).Hash.ToLowerInvariant() -cne $compiled.Value) {
            throw 'Mainline notice differs from the compiled inventory'
        }
        $bytes = [Text.Encoding]::UTF8.GetBytes([IO.File]::ReadAllText($notice).Replace("`r`n", "`n"))
        $stream = [IO.MemoryStream]::new($bytes)
        try { $noticeHash = (Get-FileHash -InputStream $stream).Hash.ToLowerInvariant() }
        finally { $stream.Dispose() }
        if ($noticeHash -cne $mainlineFiles[$name]) { throw 'Mainline upstream notice changed' }
        [IO.File]::WriteAllBytes((Join-Path $noticeDirectory $name), $bytes)
    }
    $mainlineNotice = @{
        version = '8.0.1'
        crate_sha256 = '43e632c9dd114af78fdccb1169f01b89ccc10590df11e55f07cc56c857537de6'
        license = 'licenses/mainline/LICENSE'
        provenance = 'licenses/mainline/UPSTREAM.md'
    }
}
$files=[ordered]@{};foreach($file in @(Get-ChildItem -LiteralPath $kit -File -Recurse|Sort-Object FullName)){$files[$file.FullName.Substring($kit.Length+1).Replace('\','/')]=(Get-FileHash -LiteralPath $file.FullName).Hash.ToLowerInvariant()}
$manifest=@{v=1;candidate=$true;build_receipt_sha256=(Get-FileHash -LiteralPath $BuildReceipt).Hash.ToLowerInvariant();source_inventory_sha256=$receipt.source_inventory_sha256;files=$files;embedded_fonts=$fontProvenance.fonts;font_loading='Unmodified bytes embedded in GUI; no runtime file/network/system-font lookup';accounts_keys_history_included=$false;manual_only=$true}
if($chooserPin){$manifest.file_chooser=@{name='rfd';version='0.16.1';crate_sha256='f4fe518b6db89699d59862e4d1e3a0226316090f4e4ec09f7dd686be25634c7c';license='licenses/rfd-MIT.txt'}}
if($groupLicensePin){$manifest.openmls=@{core='0.9.2';provider='0.6.0';license='licenses/OpenMLS-MIT.txt';upstream_license_blob='1f2a3262d0b84159455c08a64dc086027f43824c';tls_codec='0.5.0';tls_codec_license='licenses/tls-codec-MIT.txt';source_notices='licenses/THIRD-PARTY-NOTICES.md'}}
if($fs4.Success){$manifest.fs4=@{version=$fs4.Groups[1].Value;crate_sha256=$fs4.Groups[2].Value;license='licenses/fs4-MIT.txt'}}
$manifest.image_decoders=@{archives=$imageDecoderPins;license='licenses/IMAGE-DECODER-NOTICES.md'}
$manifest.windows_notifications=@{archives=$notificationPins;license='licenses/WINDOWS-NOTIFICATION-NOTICES.md';registration='explicit opt-in';windows_service_qualified=$false}
if ($mainlineNotice) { $manifest.mainline = $mainlineNotice }
$manifest|ConvertTo-Json -Depth 7|Set-Content -LiteralPath (Join-Path $kit 'SHA256.json') -Encoding UTF8
Add-Type -AssemblyName System.IO.Compression.FileSystem
[IO.Compression.ZipFile]::CreateFromDirectory($kit,(Join-Path $Out 'Kilogram-Desktop.zip'))
Get-FileHash -LiteralPath (Join-Path $Out 'Kilogram-Desktop.zip') -Algorithm SHA256
