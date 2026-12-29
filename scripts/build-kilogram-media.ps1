# Windows desktop framework supplied by Windows 10 and 11. No installer.
$ErrorActionPreference = 'Stop'
$app = Join-Path (Split-Path -Parent $PSScriptRoot) 'apps/kilogram-gpui'
$framework = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319'
$out = Join-Path $app 'target/verification'
[void][System.IO.Directory]::CreateDirectory($out)
$references = @("PresentationCore","PresentationFramework","WindowsBase","WindowsFormsIntegration") | ForEach-Object {
    "/reference:$framework\WPF\$_.dll"
}
& "$framework/csc.exe" /nologo /target:winexe /platform:x64 /codepage:65001 /warnaserror+ $references /reference:System.Xaml.dll /reference:System.Windows.Forms.dll /reference:System.Drawing.dll "/out:$out\Kilogram.Media.exe" "$app\windows\Media.cs"
if ($LASTEXITCODE) { throw 'Media build failed' }
