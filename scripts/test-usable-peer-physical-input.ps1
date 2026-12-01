# Run in an owned console: cmd /c "chcp 65001 >nul & powershell.exe ... -File ..."
# Actual PS5 production process construction and input writer, no network.
param([Parameter(Mandatory)][string]$Evidence,[ValidateSet('physical','probe')][string]$Receiver='physical')
$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue'
Import-Module "$PSHOME/Modules/Microsoft.PowerShell.Utility/Microsoft.PowerShell.Utility.psd1"
if($PSVersionTable.PSVersion.Major -ne 5 -or [Console]::InputEncoding.CodePage -ne 65001 -or [Console]::InputEncoding.GetPreamble().Length -ne 3){throw 'Use actual Windows PS5 after CMD chcp65001'}
$root=Split-Path -Parent $PSScriptRoot;$Evidence=[IO.Path]::GetFullPath($Evidence)
if(!$Evidence.StartsWith(([IO.Path]::GetFullPath((Join-Path $root '.tmp/usable-peer-chat'))+'\'),[StringComparison]::OrdinalIgnoreCase) -or (Test-Path -LiteralPath $Evidence)){throw 'Fresh workspace evidence required'}
[void][IO.Directory]::CreateDirectory($Evidence)
$source=Join-Path $PSScriptRoot $(if($Receiver -eq 'physical'){'test-usable-peer-physical-receiver.ps1'}else{'test-usable-peer-receiver.ps1'})
$parseErrors=$null;$ast=[Management.Automation.Language.Parser]::ParseFile($source,[ref]$null,[ref]$parseErrors)
if($parseErrors.Count){throw 'Production receiver did not parse'}
foreach($name in @('Start-PeerProcess',$(if($Receiver -eq 'physical'){'Write-Line'}else{'Send-Input'}))){
 $function=$ast.Find({param($n)$n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name},$true)
 if(!$function){throw 'Production function missing'}
 . ([scriptblock]::Create($function.Extent.Text))
}
$python='C:/Users/Paul/.cache/codex-runtimes/codex-primary-runtime/dependencies/python/python.exe'
$fixture=Join-Path $Evidence 'stdin.py'
$pythonSource=@'
import sys,json
raw=sys.stdin.buffer.readline()
second=sys.stdin.buffer.readline()
out=dict(bytes=list(raw),text=raw.rstrip(b'\r\n').decode('utf-8'),second=second.rstrip(b'\r\n').decode('utf-8'),unicode='\u041f\u0440\u0438\u0432\u0435\u0442')
sys.stdout.buffer.write((json.dumps(out,ensure_ascii=False)+'\n').encode('utf-8'));sys.stdout.buffer.flush()
sys.stderr.buffer.write('\u041f\u0440\u0438\u0432\u0435\u0442'.encode('utf-8'));sys.stderr.buffer.flush()
'@
[IO.File]::WriteAllText($fixture,$pythonSource,[Text.UTF8Encoding]::new($false))
. (Join-Path $PSScriptRoot 'migration-s5-l1-deadline.ps1')
$guard=[KilogramS5Deadline]::new(20,30,[KilogramS5Deadline]::TickNow());$script:childProcess=$null;$rows=@();$primary=$null;$forced=$false
$unicode=-join ([char[]]@(0x041f,0x0440,0x0438,0x0432,0x0435,0x0442))
try {
 foreach($corrected in @($false,$true)){
  $si=[Diagnostics.ProcessStartInfo]::new($python,('-B "'+$fixture+'"'));$si.UseShellExecute=$false;$si.CreateNoWindow=$true
  $si.RedirectStandardInput=$true;$si.RedirectStandardOutput=$true;$si.RedirectStandardError=$true
  $si.StandardOutputEncoding=[Text.UTF8Encoding]::new($false);$si.StandardErrorEncoding=[Text.UTF8Encoding]::new($false)
  $script:childProcess=if($corrected){Start-PeerProcess $si}else{[Diagnostics.Process]::Start($si)}
  $guard.VerifyChild($script:childProcess)
  $output=$script:childProcess.StandardOutput.ReadLineAsync();$stderr=$script:childProcess.StandardError.ReadToEndAsync()
  if($corrected){
   if($Receiver -eq 'physical'){Write-Line '/accept';Write-Line $unicode}
   else{$script:child=$script:childProcess;Send-Input '/accept';Send-Input $unicode}
  }else{$script:childProcess.StandardInput.WriteLine('/accept');$script:childProcess.StandardInput.WriteLine($unicode);$script:childProcess.StandardInput.Flush()}
  while(!$script:childProcess.WaitForExit(100)){$guard.CheckWork()}
  if(!$output.Wait(2000) -or !$stderr.Wait(2000)){throw 'Output EOF deadline'}
  $raw=$output.GetAwaiter().GetResult();$reply=$raw|ConvertFrom-Json
  $expected=if($corrected){'/accept'}else{([string][char]0xfeff)+'/accept'}
  if($reply.text -cne $expected -or $reply.second -cne $unicode -or $reply.unicode -cne $unicode -or $stderr.GetAwaiter().GetResult() -cne $unicode -or $script:childProcess.ExitCode -ne 0){throw 'Original/fixed bytes or UTF8 input/output mismatch'}
  if([Console]::InputEncoding.CodePage -ne 65001 -or [Console]::InputEncoding.GetPreamble().Length -ne 3){throw 'Caller encoding was not restored'}
  $rows+=@{corrected=$corrected;bytes=@($reply.bytes);stdout_utf8=$true;stderr_utf8=$true;caller_encoding_restored=$true;exit=$script:childProcess.ExitCode}
  $script:childProcess.Dispose();$script:childProcess=$null
 }
}catch{$primary=$_.Exception.Message}finally{
 $first=@($guard.Children());$drain=[Diagnostics.Stopwatch]::StartNew()
 while(@($guard.Children()).Count -gt 0 -and $drain.ElapsedMilliseconds -lt 2000){Start-Sleep -Milliseconds 20}
 $last=@($guard.Children());$forced=$last.Count -gt 0;if($forced){$guard.CleanupChildren(5000)};$empty=@($guard.Children()).Count -eq 0;$guard.Finish()
 if($script:childProcess){$script:childProcess.Dispose()}
 $receipt=@{passed=(!$primary -and !$forced -and $empty -and $rows.Count -eq 2);receiver=$Receiver;error=$primary;forced=$forced;empty_owned_job=$empty;first_owned_pids=$first;last_owned_pids=$last;drain_ms=$drain.ElapsedMilliseconds;source_sha256=(Get-FileHash -LiteralPath $source).Hash.ToLowerInvariant();ps_version=$PSVersionTable.PSVersion.ToString();code_page=[Console]::InputEncoding.CodePage;cases=$rows}
 $receipt|ConvertTo-Json -Depth 7|Set-Content -LiteralPath (Join-Path $Evidence 'result.json') -Encoding UTF8
}
if(!$receipt.passed){throw ('Physical input regression failed: '+$primary)}
$receipt|ConvertTo-Json -Depth 7
