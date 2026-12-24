# Dot-source only in the supervising build process after migration-s5-l1-deadline.ps1.
# No machine-wide lookup or changes. A different toolset must be reviewed separately.
function Stop-OwnedBuildVctip {
    param(
        [Parameter(Mandatory)]$BuildJob,
        [Parameter(Mandatory)][Diagnostics.Process]$Candidate,
        [Parameter(Mandatory)][int]$BuildPid
    )
    $image = 'C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.44.35207\bin\HostX64\x64\VCTIP.EXE'
    $expected = 'e175c981ca866689bf8f8d9bd5ba1e71e2eb1c9d389de555744b0cb439250996'
    if ($Candidate.HasExited -or $Candidate.ProcessName -ine 'vctip') { return }
    $BuildJob.VerifyChild($Candidate)
    if ($Candidate.MainModule.FileName -ine $image) { return }
    $created = $Candidate.StartTime.ToUniversalTime()
    $started = $created.ToFileTimeUtc()
    $held = $BuildJob.RetainCrashTarget($Candidate, $started, $image, $BuildPid)
    try {
        # Keep the image open read-only through the handle-based membership/identity recheck.
        $file = [IO.File]::Open($image, 'Open', 'Read', 'Read')
        try {
            $digest = (Get-FileHash -InputStream $file -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($digest -cne $expected) { return }
            $at = [DateTime]::UtcNow
            $code = $held.Execute($digest, $Candidate.Id, $started, $image)
            [ordered]@{ pid = $Candidate.Id; image = $image; sha256 = $digest; started = $created.ToString('o')
                requested = $at.ToString('o'); age_ms = ($at - $created).TotalMilliseconds; exit = $code }
        } finally { $file.Dispose() }
    } finally { $held.Dispose() }
}
