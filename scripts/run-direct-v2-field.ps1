# Windows PowerShell 5.1. Called by the pinned, machine-local launcher.
# Exchange uses the existing trusted channel only while both PCs are at home.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('listen','dial')] [string]$Role,
    [Parameter(Mandatory)][string]$Root,
    [Parameter(Mandatory)][string]$Worker,
    [Parameter(Mandatory)][string]$RegularHash,
    [Parameter(Mandatory)][string]$ProbeHash,
    [Parameter(Mandatory)][string]$HomeIPv4,
    [Parameter(Mandatory)][scriptblock]$Exchange,
    [ValidateSet('auto','euc1','use1','usw1','aps1',IgnoreCase=$false)][string]$Relay,
    [switch]$KeepRoute,
    [switch]$Rehearse
)
$ErrorActionPreference = 'Stop'
if ($KeepRoute -and (!$Relay -or $Rehearse)) { throw 'Сохранение текущего маршрута предусмотрено для полевой проверки ретрансляции.' }
$listener = $Role -eq 'listen'
$oneSeries = $Relay -and $Rehearse
$mode = if ($Rehearse) { 'rehearsal' } else { 'field' }
$probe = Join-Path $Root 'probe.bin'
$backup = Join-Path $Root 'restore.bin'
$utf = [Text.UTF8Encoding]::new($false)

function Assert-Image($File, $Expected) {
    if (((Get-Item -LiteralPath $File).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        (Get-FileHash -LiteralPath $File -Algorithm SHA256).Hash -ne $Expected) {
        throw 'Неожиданная версия файла. Копии сохранены для проверки.'
    }
}
function Restore-Client {
    if (Test-Path -LiteralPath $backup) {
        Assert-Image $Worker $ProbeHash
        Assert-Image $backup $RegularHash
        if (Test-Path -LiteralPath $probe) { throw 'Путь диагностики уже занят.' }
        [IO.File]::Replace($backup, $Worker, $probe)
    }
    Assert-Image $Worker $RegularHash
    Assert-Image $probe $ProbeHash
}

# Connect only selects the local source address of this UDP socket. No send.
function Test-PhysicalRoute {
    $udp = [Net.Sockets.UdpClient]::new([Net.Sockets.AddressFamily]::InterNetwork)
    try {
        $udp.Connect([Net.IPAddress]::Parse('1.1.1.1'),1)
        return $udp.Client.LocalEndPoint.Address.ToString() -eq $HomeIPv4
    } catch { return $false } finally { $udp.Dispose() }
}
function Save-Environment($Stage) {
    $policy = New-Object -ComObject HNetCfg.FwPolicy2
    $row = [ordered]@{
        stage=$Stage; mode=$mode; role=$Role; sha256=$ProbeHash; relay=$Relay; keepRoute=[bool]$KeepRoute
        homeRoute=Test-PhysicalRoute; profiles=$policy.CurrentProfileTypes
        private=$policy.FirewallEnabled(2); public=$policy.FirewallEnabled(4)
    }
    [IO.File]::AppendAllText((Join-Path $run 'environment.jsonl'), (($row | ConvertTo-Json -Compress) + [Environment]::NewLine), $utf)
    if ($listener -and $KeepRoute) {
        if ($Stage -eq 'start') { $script:startRoute = $row.homeRoute }
        if ($row.homeRoute -ne $script:startRoute) { throw 'Выходной интерфейс ПК изменился во время проверки.' }
    } elseif ($listener -and !$Rehearse -and !$row.homeRoute) {
        throw 'На ПК маршрут изменился или по-прежнему выбран туннель. Результат без VPN не подтверждён.'
    }
}
function Test-Wifi($Stage) {
    $up = @()
    foreach ($nic in [Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()) {
        if ($nic.OperationalStatus -ne 'Up' -or $nic.NetworkInterfaceType -eq 'Loopback') { continue }
        $cfg = $nic.GetIPProperties()
        $gateways = @($cfg.GatewayAddresses | Where-Object { $_.Address.AddressFamily -eq 'InterNetwork' })
        if (!$gateways.Count) { continue }
        if ($nic.NetworkInterfaceType -ne 'Wireless80211' -or $gateways.Count -ne 1) { return $false }
        $addrs = @($cfg.UnicastAddresses | Where-Object {
            $_.Address.AddressFamily -eq 'InterNetwork' -and !$_.Address.ToString().StartsWith('169.254.')
        })
        if (!$addrs.Count) { return $false }
        $here = @($addrs | Where-Object { $_.Address.ToString() -eq $HomeIPv4 }).Count -eq 1
        $gw = $gateways[0].Address.ToString()
        if (!$script:wifi -and $here) { $script:wifi = $nic.Id; $script:gateway = $gw }
        if ($nic.Id -ne $script:wifi) { return $false }
        if ($Stage -eq 'mobile' -and !$Rehearse) { $up += (!$here -and $gw -ne $script:gateway) }
        else { $up += ($here -and $gw -eq $script:gateway) }
    }
    return $up.Count -eq 1 -and $up[0]
}
function Wait-Wifi($Stage, $Prompt) {
    if ($Rehearse) { return }
    do {
        [void](Read-Host $Prompt)
        if ($proc.HasExited) { throw 'Срок проверки истёк.' }
        Start-Sleep -Seconds 2
        if (Test-Wifi $Stage) { return }
        Write-Host 'Смена сети не подтверждена. Проверь подключение и повтори ввод.'
    } while ($true)
}
function Start-ProbeProcess([Diagnostics.ProcessStartInfo]$Info) {
    $plain = [Text.UTF8Encoding]::new($false)
    if ($Info.PSObject.Properties['StandardInputEncoding']) {
        $Info.StandardInputEncoding = $plain
        return [Diagnostics.Process]::Start($Info)
    }
    # Windows PowerShell 5.1 constructs the stdin writer from Console.InputEncoding.
    # With chcp 65001 the default instance writes EF BB BF before the first ID.
    $previous = [Console]::InputEncoding
    if (!$previous.GetPreamble().Length) { return [Diagnostics.Process]::Start($Info) }
    try {
        [Console]::InputEncoding = $plain
        return [Diagnostics.Process]::Start($Info)
    } finally { [Console]::InputEncoding = $previous }
}
function Read-Row($Seconds, $Step) {
    $task = $proc.StandardOutput.ReadLineAsync()
    if (!$task.Wait($Seconds*1000)) {
        throw "Этап «$Step». Программа не ответила за $Seconds с."
    }
    if ($null -eq $task.Result) {
        if ($proc.WaitForExit(1500)) {
            # Only classify known diagnostics. Do not copy arbitrary stderr or IDs to the console.
            if ($errors.IsCompleted -and $errors.Result -match 'Invalid symbol 239, offset 0') {
                throw "Этап «$Step». Лишний префикс UTF-8 во входных данных."
            }
            throw "Этап «$Step». Программа завершилась с кодом $($proc.ExitCode) до получения ответа."
        }
        throw "Этап «$Step». Закрыт канал вывода программы."
    }
    if (!$task.Result -or $task.Result.Length -gt 1500) { throw "Этап «$Step». Некорректная длина ответа." }
    return (ConvertFrom-Json -InputObject $task.Result)
}
function Save-Row($Data) {
    if ($Data.ids) { throw 'Неожиданный ключ в журнале.' }
    $line = $Data | ConvertTo-Json -Depth 4 -Compress
    [IO.File]::AppendAllText((Join-Path $run 'results.jsonl'), ($line + [Environment]::NewLine), $utf)
}
function Invoke-Stage($Stage) {
    if (!(Test-Wifi $Stage)) { throw 'Неожиданная сеть.' }
    Save-Environment $Stage
    $proc.StandardInput.WriteLine($Stage)
    for ($i=0; $i -lt 48; $i++) {
        $row = Read-Row 40 $Stage
        if (!(Test-Wifi $Stage)) { throw 'Сеть сменилась во время измерения.' }
        Save-Row $row
        if ($row.event -eq 'echo') {
            $via = if ($row.path -eq 'relay') { 'ретранслятор' } elseif ($row.path -in 'ipv4','ipv6') { 'напрямую' } else { 'уточняется' }
            Write-Host "  Ответ получен. Путь при получении — $via."
        }
        if ($row.event -in 'echo_error','echo_timeout','timeout','dial_error') {
            Write-Host "  Проба $($row.stage) без ответа. Проверка продолжается."
        }
        if ($row.completed -eq $Stage) { return [bool]$row.ok }
    }
    throw 'Лишние результаты проверки.'
}
function Invoke-Dial($Keys) {
    $peer = & $Exchange 'dial' $session $Keys
    if ($peer -cnotmatch '^[a-zA-Z0-9_-]{43}$') { throw 'Недопустимый идентификатор ПК.' }
    $proc.StandardInput.WriteLine($peer)
    Write-Host 'Проверяю домашнее соединение. Пока не переключай Wi-Fi.'
    $first = Invoke-Stage 'home'
    if ($oneSeries) {
        $proc.StandardInput.WriteLine('stop')
        Write-Host "Серия через ретранслятор $Relay завершена. Все ответы получены — $first."
        return
    }
    if (!$first) { Write-Host 'Домашняя проверка неполная. Продолжаю диагностику.' }
    Wait-Wifi 'mobile' 'Теперь переключись на точку доступа телефона. После подключения нажми Enter'
    Write-Host 'Проверяю связь. Не меняй сеть примерно минуту, до следующей подсказки.'
    $middle = Invoke-Stage 'mobile'
    Wait-Wifi 'back' 'Верни домашний Wi-Fi и после подключения нажми Enter'
    $last = Invoke-Stage 'back'
    Write-Host "Полные серии ответов. Дома — $first, второй этап — $middle, возврат — $last."
}
function Invoke-Listen($Key) {
    $incoming = & $Exchange 'wait' $session ''
    if ($incoming -cnotmatch '^([a-zA-Z0-9_-]{43} ){4}[a-zA-Z0-9_-]{43}$') { throw 'Недопустимые идентификаторы ноутбука.' }
    $proc.StandardInput.WriteLine($incoming)
    do {
        $row = Read-Row 25 'подготовка приёмника'
        Save-Row $row
    } until ($row.event -eq 'ready')
    & $Exchange 'ready' $session $Key
    Write-Host 'Связь с ноутбуком подготовлена. Следуй подсказкам на ноутбуке.'
    Write-Host 'Когда ноутбук закончит, это окно завершит проверку автоматически.'
    Write-Host 'Если на ноутбуке ошибка или проверка уже закончена, нажми Enter здесь для завершения.'
    # Allow for setup, a 50 s sample schedule and the last stream deadline.
    $limit = if ($oneSeries) { [DateTime]::UtcNow.AddSeconds(95) } else { [DateTime]::UtcNow.AddMinutes(16) }
    $finalStage = if ($oneSeries) { 'home' } else { 'back' }
    $expected = if ($oneSeries) { 5 } else { 3 }
    $backCount = 0
    $seen = @{}
    $abort = $false
    $pending = $proc.StandardOutput.ReadLineAsync()
    while (!$abort -and [DateTime]::UtcNow -lt $limit) {
        if (!$pending.Wait(500)) {
            if (!$Rehearse -and ![Console]::IsInputRedirected -and [Console]::KeyAvailable) {
                $abort = [Console]::ReadKey($true).Key -eq 'Enter'
            }
            continue
        }
        if (!$pending.Result -or $pending.Result.Length -gt 1500) { throw 'Приёмник остановлен.' }
        $row = ConvertFrom-Json -InputObject $pending.Result
        Save-Row $row
        if ($row.event -eq 'accept' -and !$seen[$row.stage]) {
            $seen[$row.stage] = $true
            Save-Environment $row.stage
            Write-Host "  Подключение подтверждено ($($row.stage))."
        }
        if ($row.stage -eq $finalStage -and $row.event -eq 'reply') {
            $backCount++
            if ($backCount -eq $expected) { $limit = [DateTime]::UtcNow.AddSeconds(12) }
        }
        $pending = $proc.StandardOutput.ReadLineAsync()
    }
    Save-Environment 'finish'
    $proc.StandardInput.WriteLine('stop')
    do {
        if (!$pending.Wait(10000) -or !$pending.Result) { throw 'Не удалось получить итог приёмника.' }
        $row = ConvertFrom-Json -InputObject $pending.Result
        Save-Row $row
        if ($row.event -eq 'end') { break }
        $pending = $proc.StandardOutput.ReadLineAsync()
    } while ($true)
    if ($backCount -lt $expected) { Write-Host 'Последняя серия неполная. Частичные данные сохранены.' }
}

if ($RegularHash -eq $ProbeHash -or (Split-Path -Leaf $Worker) -ne 'kilogram-direct-v2.exe') { throw 'Неверный комплект.' }
foreach ($path in @($Root, (Split-Path -Parent $Worker))) {
    if ((Get-Item -LiteralPath $path).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Неожиданная ссылка.' }
}
$lease = [IO.File]::Open((Join-Path $Root 'test.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
try {
    if (Get-Process -Name 'Kilogram','kilogram-direct-v2' -ErrorAction SilentlyContinue) { throw 'Сначала закрой Kilogram.' }
    Restore-Client
    if ($listener -and !$Rehearse -and !$KeepRoute -and !(Test-PhysicalRoute)) {
        throw 'Обычный выход через домашний адаптер не подтверждён. Проверь, что TUN выключен. Проверка не началась.'
    }
    if (!$listener -and !(Test-Wifi 'home')) { throw 'Начни в домашней сети Wi-Fi.' }
    $session = & $Exchange 'start' $mode ''
    if ($session -cnotmatch '^[a-f0-9]{32}$') { throw 'Неверный номер запуска.' }
    $run = Join-Path $Root $session
    if ($listener) { [void](New-Item -ItemType Directory -Path $run -ErrorAction Stop) }
    if (((Get-Item -LiteralPath $run).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        (Test-Path -LiteralPath (Join-Path $run 'environment.jsonl'))) { throw 'Каталог запуска уже использован.' }
    Save-Environment 'start'
    $proc = $null
    try {
        [IO.File]::Replace($probe, $Worker, $backup)
        Assert-Image $Worker $ProbeHash
        Assert-Image $backup $RegularHash
        $psi = New-Object Diagnostics.ProcessStartInfo
        $psi.FileName = $Worker
        $psi.Arguments = "link-check $Role"
        if ($Relay) { $psi.Arguments += " $Relay" }
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardInput = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $proc = Start-ProbeProcess $psi
        $errors = $proc.StandardError.ReadToEndAsync()
        if ($proc.StandardInput.Encoding.GetPreamble().Length) {
            throw 'Кодировка управляющего канала добавляет префикс перед идентификатором.'
        }
        $ids = (Read-Row 10 'получение идентификаторов').ids -join ' '
        if ($listener) {
            if ($ids -cnotmatch '^[a-zA-Z0-9_-]{43}$') { throw 'Неверный ключ.' }
            Invoke-Listen $ids
        } else {
            if ($ids -cnotmatch '^([a-zA-Z0-9_-]{43} ){4}[a-zA-Z0-9_-]{43}$') { throw 'Неверные ключи.' }
            Invoke-Dial $ids
        }
        $proc.StandardInput.Close()
        if (!$proc.WaitForExit(12000) -or $proc.ExitCode -ne 0) { throw 'Диагностика завершилась с ошибкой.' }
    } finally {
        if ($proc) {
            if (!$proc.HasExited) {
                $proc.StandardInput.Close()
                if (!$proc.WaitForExit(15000)) { $proc.Kill(); $proc.WaitForExit() }
            }
            $proc.Dispose()
        }
        Restore-Client
        Write-Host 'Обычная версия Kilogram восстановлена.'
    }
    [IO.File]::WriteAllText((Join-Path $run 'exit.ok'), '0')
    if ($oneSeries) { Write-Host 'Проверка ретранслятора закончена.' }
    elseif ($listener -and $KeepRoute) { Write-Host 'Проверка на ПК закончена.' }
    elseif ($listener) { Write-Host 'Готово на ПК. После завершения обоих окон верни VPN и сообщи результат в чат.' }
    else { Write-Host 'Готово на ноутбуке. Оставь домашний Wi-Fi и дождись завершения на ПК.' }
} finally {
    $lease.Dispose()
}
