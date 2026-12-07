param([switch]$InspectOnly, [switch]$Restart)
$ErrorActionPreference = 'Stop'
$buildRoot = 'G:/HiMindAgentBuilds/conversation-native-extensions'
$desktop = Join-Path $buildRoot desktop
$package = Join-Path $desktop package
$workspaceRoot = Join-Path $desktop workspace
$evidence = Join-Path (Get-Location).Path '.himind/long-tasks/conversation-native-extensions/evidence'
$binaryRoot = Join-Path $desktop 'app'
$executable = Join-Path $binaryRoot 'himind-agent.exe'
$port = 18482
$cdpPort = 9493
$profile = 'conversation-native-extensions'
$healthUrl = "http://127.0.0.1:$port/health"
if (!$InspectOnly) {
    New-Item -ItemType Directory -Force -Path $binaryRoot | Out-Null
    $source = Join-Path $buildRoot 'slots/dev/target/debug'
    Copy-Item -LiteralPath (Join-Path $source 'himind-agent.exe') -Destination $executable -Force
    Copy-Item -LiteralPath (Join-Path $source 'himind-agent-mcp.exe') -Destination $binaryRoot -Force
    if (!(Test-Path -LiteralPath $executable -PathType Leaf)) { throw "Development binary missing: $executable" }
    if (Get-NetTCPConnection -State Listen -LocalPort $port,$cdpPort -ErrorAction SilentlyContinue) {
        throw 'An acceptance port is already occupied'
    }
    $env:HIMIND_AGENT_HOME = Join-Path $desktop 'agent-home'
    $env:HIMIND_AGENT_PROFILE = $profile
    $env:HIMIND_AGENT_ALLOW_PARALLEL_INSTANCE = '1'
    $env:WEBVIEW2_USER_DATA_FOLDER = Join-Path $desktop 'webview'
    $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=$cdpPort"
    $env:CODEX_HOME = Join-Path $desktop 'codex-home'
    $env:TEMP = Join-Path $desktop 'temp'
    $env:TMP = $env:TEMP
    New-Item -ItemType Directory -Force -Path $env:TEMP,$env:CODEX_HOME | Out-Null
    $setupLog = Join-Path $evidence $(if ($Restart) {'desktop-restart.txt'} else {'desktop-setup.txt'})
    "Repository $((Get-Location).Path) profile $profile API $port CDP $cdpPort" | Set-Content -LiteralPath $setupLog
    Get-FileHash -LiteralPath $executable,(Join-Path (Split-Path -Parent $executable) 'himind-agent-mcp.exe') | Out-String | Add-Content -LiteralPath $setupLog
    $commands = @(
        ,@('plugin', 'import-local', (Join-Path $package 'plugins/work-log'))
        ,@('skill', '--workspace', $workspaceRoot, 'import-local', (Join-Path $package 'skills/work-log'))
        ,@('workflow', 'install', (Join-Path $package 'workflows/daily-work-log'))
    )
    foreach ($arguments in $(if (!$Restart) { $commands })) {
        "$executable $($arguments -join ' ')" | Add-Content -LiteralPath $setupLog
        $startInfo = [Diagnostics.ProcessStartInfo]::new($executable)
        $startInfo.UseShellExecute = $false
        $startInfo.CreateNoWindow = $true
        $startInfo.RedirectStandardOutput = $true
        $startInfo.RedirectStandardError = $true
        $startInfo.WorkingDirectory = $workspaceRoot
        foreach ($argument in $arguments) { $startInfo.ArgumentList.Add($argument) }
        $child = [Diagnostics.Process]::Start($startInfo)
        $stdout = $child.StandardOutput.ReadToEndAsync()
        $stderr = $child.StandardError.ReadToEndAsync()
        $child.WaitForExit()
        $stdout.Result, $stderr.Result, "Exit code $($child.ExitCode)" | Add-Content -LiteralPath $setupLog
        if ($child.ExitCode) { throw "Isolated fixture setup failed. Read $setupLog" }
    }
    $arguments = @('--profile', $profile, '--local-app', '--local-port', "$port")
    "$executable $($arguments -join ' ')" | Add-Content -LiteralPath $setupLog
    $process = Start-Process -FilePath $executable -ArgumentList $arguments -WorkingDirectory $workspaceRoot -WindowStyle Normal -PassThru -RedirectStandardOutput (Join-Path $evidence 'desktop.stdout.txt') -RedirectStandardError (Join-Path $evidence 'desktop.stderr.txt')
    "PID $($process.Id)" | Add-Content -LiteralPath $setupLog
}
$deadline = (Get-Date).AddSeconds(35)
do {
    try { $health = Invoke-RestMethod -Uri $healthUrl -TimeoutSec 2 }
    catch { Start-Sleep -Milliseconds 600 }
} while (!$health -and (Get-Date) -lt $deadline)
if (!$health -or $health.profile -ne $profile -or $health.local_port -ne $port -or [IO.Path]::GetFullPath($health.executable_path) -ne [IO.Path]::GetFullPath($executable)) {
    throw "Unexpected acceptance instance health identity: $($health | ConvertTo-Json -Depth 5 -Compress)"
}
$health | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $evidence 'desktop-health.json')
$ownerProcessId = Get-NetTCPConnection -State Listen -LocalPort $port | Select-Object -First 1 -ExpandProperty OwningProcess
$uiaProbe = Join-Path $desktop 'desktop-uia.ps1'
& powershell.exe -NoProfile -File $uiaProbe -ProcessId $ownerProcessId *>&1 | Out-File -LiteralPath (Join-Path $evidence 'desktop-uia.txt') -Encoding utf8
"UIA exit code $LASTEXITCODE" | Add-Content -LiteralPath (Join-Path $evidence 'desktop-uia.txt')
$health | Select-Object status,version,profile,local_port,executable_path
