# Offline regression for the Windows desktop launcher. No Kilogram profile,
# network or external test computer is required.
$ErrorActionPreference = 'Stop'
$source = Join-Path $PSScriptRoot 'run-direct-v2-field.ps1'
$errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($source, [ref]$null, [ref]$errors)
if ($errors.Count) { throw 'Invalid controller source' }
# Load the actual functions without invoking the runner or swapping the EXE.
foreach ($name in 'Start-ProbeProcess','Read-Row') {
    $def = @($ast.FindAll({
        param($node)
        $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name
    }, $false))
    if ($def.Count -ne 1) { throw "Missing or ambiguous $name" }
    . ([scriptblock]::Create($def[0].Extent.Text))
}
$child = @'
$pipe = [Console]::OpenStandardInput()
$bytes = New-Object IO.MemoryStream
$pipe.CopyTo($bytes)
[Console]::WriteLine('{"bytes":"' + [BitConverter]::ToString($bytes.ToArray()) + '"}')
exit 7
'@
$psi = New-Object Diagnostics.ProcessStartInfo
$psi.FileName = (Get-Process -Id $PID).Path
$psi.Arguments = '-NoLogo -NoProfile -NonInteractive -EncodedCommand ' + [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($child))
$psi.UseShellExecute = $false
$psi.CreateNoWindow = $true
$psi.RedirectStandardInput = $true
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$original = [Console]::InputEncoding
try {
    foreach ($bom in $true,$false) {
        [Console]::InputEncoding = [Text.UTF8Encoding]::new($bom)
        $proc = Start-ProbeProcess $psi
        try {
            $errors = $proc.StandardError.ReadToEndAsync()
            if ([bool][Console]::InputEncoding.GetPreamble().Length -ne $bom) { throw 'Console encoding changed' }
            $line = ((@('A' * 43) * 5) -join ' ')
            $expected = [BitConverter]::ToString([Text.Encoding]::ASCII.GetBytes($line + $proc.StandardInput.NewLine))
            $proc.StandardInput.WriteLine($line)
            $proc.StandardInput.Close()
            if ((Read-Row 10 'test').bytes -cne $expected) { throw "Unexpected stdin bytes for BOM=$bom" }
            try {
                Read-Row 5 'exit-check'
                throw 'Expected EOF'
            } catch {
                if ($_.Exception.Message -notlike '*exit-check* 7 *') { throw }
            }
        } finally {
            if (!$proc.HasExited) { $proc.Kill(); $proc.WaitForExit() }
            $proc.Dispose()
        }
        Write-Output "PASS stdin and EOF, BOM=$bom"
    }
} finally { [Console]::InputEncoding = $original }
