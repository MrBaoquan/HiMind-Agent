#Requires -Version 7.0
[CmdletBinding()]
param(
    # 生产实例的本地端口与状态文件（默认与安装版一致）。
    [int]$LocalPort = 18181,
    [string]$ApiBase = "https://himind.andcrane.com",
    [string]$StatePath = "",
    # 更新公钥必需。开放扩展策略下可选配扩展公钥。
    [string]$UpdatePublicKeyPath = "",
    [string]$ExtensionPublicKeyPath = "",
    [string]$ArtifactManifest,
    [string]$BuildRoot,
    [string]$AgentHome,
    [string]$AgentProfile,
    [switch]$SkipFrontend,
    [switch]$SkipTests,
    [switch]$NoStart
)

$ErrorActionPreference = "Stop"

. (Join-Path $PSScriptRoot "build-support.ps1")
$Root = Split-Path -Parent $PSScriptRoot
$buildLock = $null
$oldAgentHome = [Environment]::GetEnvironmentVariable("HIMIND_AGENT_HOME", "Process")
if (-not $AgentHome) { $AgentHome = Join-Path $env:LOCALAPPDATA "HiMindAgent" }
$AgentHome = Assert-BuildPath $AgentHome
$oldAgentProfile = [Environment]::GetEnvironmentVariable('HIMIND_AGENT_PROFILE','Process')
if (-not $AgentProfile) { $AgentProfile = if ($AgentHome -eq (Join-Path $env:LOCALAPPDATA 'HiMindAgent')) { 'production' } else { 'build-acceptance' } }
$deploymentManifest = $null

$Root = Split-Path -Parent $PSScriptRoot
$RepoRoot = $Root
$lockDirectory = Join-Path $AgentHome "deploy"
New-Item -ItemType Directory -Path $lockDirectory -Force | Out-Null
$deploymentLock = $null
try {
    $deploymentLock = [IO.File]::Open((Join-Path $lockDirectory "local.lock"), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
}
catch {
    throw "另一个本地部署正在运行或部署锁不可写，未停止 Agent：$($_.Exception.Message)"
}
try {
$env:HIMIND_AGENT_HOME = $AgentHome
$env:HIMIND_AGENT_PROFILE = $AgentProfile
$CargoManifest = Join-Path $RepoRoot "Cargo.toml"
if (-not (Test-Path -LiteralPath $CargoManifest -PathType Leaf)) {
    throw "找不到 Cargo 清单：$CargoManifest"
}
$CargoManifestText = Get-Content -LiteralPath $CargoManifest -Raw -Encoding UTF8
if ($CargoManifestText -notmatch '(?m)^\s*version\s*=\s*"([^"]+)"') {
    throw "无法从 Cargo.toml 读取 Agent 版本：$CargoManifest"
}
$ActiveVersion = $Matches[1]
$versionFile = Join-Path $AgentHome "active-version"
$VersionDir = Join-Path $AgentHome "versions\$ActiveVersion"
$InstalledExe = Join-Path $VersionDir "himind-agent.exe"
$InstalledMcp = Join-Path $VersionDir "himind-agent-mcp.exe"
$InstalledLauncher = Join-Path $AgentHome "himind-agent-launcher.exe"
$InstalledUpdater = Join-Path $AgentHome "himind-agent-updater.exe"
foreach ($path in @($InstalledExe,$InstalledMcp,$InstalledLauncher,$InstalledUpdater)) { [void](Assert-BuildPath $path -Within $AgentHome) }

function Resolve-DeploymentStatePath([string]$RequestedPath, [string]$AgentDirectory) {
    if (-not $RequestedPath) { $RequestedPath = Join-Path $AgentDirectory 'data/agent-state.json' }
    $path = Assert-BuildPath $RequestedPath
    # An unenrolled workbench legitimately has no materialised legacy state.
    # Agent owns creating/removing that file; deployment must not invent one.
    if (Test-Path -LiteralPath $path -PathType Container) { throw "状态路径必须是文件路径：$path" }
    $parent = Split-Path -Parent $path
    if (Test-Path -LiteralPath $parent -PathType Leaf) { throw "状态目录不是目录：$parent" }
    return $path
}
function Assert-DeploymentTrustRoots($Manifest, [string]$UpdatePublicKeyPath, [string]$ExtensionPublicKeyPath, [bool]$SignedExtensionsRequired) {
    if ($Manifest.tools.environment.HIMIND_SIGNING_PUBLIC_KEY_PATH -ne (Get-BuildFileHash $UpdatePublicKeyPath)) {
        throw 'Artifact trust root mismatch: HIMIND_SIGNING_PUBLIC_KEY_PATH'
    }
    $policyProperty = $Manifest.PSObject.Properties['extension_signature_policy']
    if ($SignedExtensionsRequired -or -not $policyProperty -or $policyProperty.Value -ne 'open') {
        $extensionHash = $Manifest.tools.environment.PSObject.Properties['HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH']
        if (-not (Test-Path -LiteralPath $ExtensionPublicKeyPath -PathType Leaf) -or
            -not $extensionHash -or $extensionHash.Value -ne (Get-BuildFileHash $ExtensionPublicKeyPath)) {
            throw 'Artifact trust root mismatch: HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH'
        }
    }
}
$StatePath = Resolve-DeploymentStatePath $StatePath $AgentHome
if (-not $UpdatePublicKeyPath) { $UpdatePublicKeyPath = Join-Path $AgentHome "trusted-keys\himind-production-2026.pem" }
if (-not $ExtensionPublicKeyPath) { $ExtensionPublicKeyPath = Join-Path $AgentHome "trusted-keys\himind-extension-production-2026.pem" }
if (-not (Test-Path $UpdatePublicKeyPath)) { $UpdatePublicKeyPath = Join-Path $RepoRoot "artifacts-codesigned\0.3.84\himind-production-2026.pem" }
if (-not (Test-Path $UpdatePublicKeyPath)) { throw "找不到 Agent 更新公钥：$UpdatePublicKeyPath" }
$signedExtensionsRequired = Test-SignedExtensionsRequired
if ($signedExtensionsRequired -and -not (Test-Path -LiteralPath $ExtensionPublicKeyPath -PathType Leaf)) {
    throw "找不到仅可信签名策略所需的扩展公钥：$ExtensionPublicKeyPath"
}

# Manifest deployments never invoke Cargo, rustc or npm. The build-root lock
# protects the frozen artifact and pins against concurrent maintenance.
if ($ArtifactManifest) {
    $ArtifactManifest = Assert-BuildPath $ArtifactManifest
    if (-not $BuildRoot) { $BuildRoot = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $ArtifactManifest)) }
    $managedRoot = Get-BuildRoot $BuildRoot -ReadOnly
    [void](Assert-BuildPath $ArtifactManifest -Within (Join-Path $managedRoot 'artifacts'))
    $buildLock = Enter-BuildLock $managedRoot
    $deploymentManifest = Read-BuildManifest $ArtifactManifest -RequireVerification -AllowLocalVerification
    if ($deploymentManifest.channel -ne 'local' -or $deploymentManifest.configuration -ne 'release' -or $deploymentManifest.version -ne $ActiveVersion) { throw 'Artifact channel/configuration/version does not match local installation' }
    Assert-DeploymentTrustRoots $deploymentManifest $UpdatePublicKeyPath $ExtensionPublicKeyPath $signedExtensionsRequired
}

function Get-ListenerPid([int]$port) {
    $connection = Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue |
        Where-Object { $_.LocalPort -eq $port } |
        Select-Object -First 1
    if ($connection) { return $connection.OwningProcess }
    return 0
}

function Stop-Agent([int]$processId) {
    if (-not $processId) { return }
    $process = Get-Process -Id $processId -ErrorAction SilentlyContinue
    if (-not $process) { return }
    $children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $processId" -ErrorAction Stop)
    try {
        Stop-Process -Id $processId -Force -ErrorAction Stop
    }
    catch {
        if (Get-Process -Id $processId -ErrorAction SilentlyContinue) {
            throw "无法停止 Agent（pid=$processId）：$($_.Exception.Message)"
        }
        return
    }
    if (-not $process.WaitForExit(10000)) {
        $remaining = Get-Process -Id $processId -ErrorAction SilentlyContinue
        if ($remaining -and -not $remaining.HasExited) {
            throw "旧实例（pid=$processId）在 10 秒内没有退出"
        }
    }
    # Stop the parent first so WebView cannot recreate a child during teardown.
    foreach ($child in $children) {
        Stop-Agent ([int]$child.ProcessId)
    }
}

function Get-InstalledAgentProcesses {
    $prefix = [IO.Path]::GetFullPath($AgentHome).TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
    return @(Get-CimInstance Win32_Process -ErrorAction Stop | Where-Object {
        $_.ExecutablePath -and
        $_.ExecutablePath.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) -and
        $_.Name -match '^himind-agent(?:-launcher|-mcp|-updater)?\.exe$'
    })
}

function Stop-InstalledAgentProcesses {
    for ($attempt = 0; $attempt -lt 4; $attempt++) {
        $remaining = @(Get-InstalledAgentProcesses)
        if ($remaining.Count -eq 0) { return }
        foreach ($item in $remaining) {
            Stop-Agent ([int]$item.ProcessId)
        }
    }
    $remaining = @(Get-InstalledAgentProcesses)
    if ($remaining.Count) {
        throw "本机 Agent 进程仍占用安装目录：$($remaining.ProcessId -join ', ')"
    }
}

function Copy-InstalledExeWithRetry([Parameter(Mandatory = $true)][string]$Source, [Parameter(Mandatory = $true)][string]$Destination) {
    for ($attempt = 0; $attempt -lt 8; $attempt++) {
        try {
            Copy-Item -LiteralPath $Source -Destination $Destination -Force -ErrorAction Stop
            return
        }
        catch {
            if ($attempt -eq 7) { throw }
            Stop-InstalledAgentProcesses
            Start-Sleep -Milliseconds 500
        }
    }
}

function Start-Agent {
    $arguments = @("--api", $ApiBase, "--local-app", "--local-port", "$LocalPort", "--show", "--state", "`"$StatePath`"")
    $logDirectory = Join-Path $AgentHome "logs"
    New-Item -ItemType Directory -Path $logDirectory -Force | Out-Null
    $logStamp = (Get-Date -Format "yyyyMMdd-HHmmss") + "-" + [Guid]::NewGuid().ToString("N").Substring(0, 8)
    $stdoutPath = Join-Path $logDirectory "deploy-agent-$logStamp.stdout.log"
    $stderrPath = Join-Path $logDirectory "deploy-agent-$logStamp.stderr.log"
    $process = Start-Process -FilePath $InstalledExe -ArgumentList $arguments -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdoutPath -RedirectStandardError $stderrPath
    Write-Host "已启动：pid=$($process.Id)"
    Write-Host "启动日志：$stdoutPath；$stderrPath"
    return $process
}

function Wait-AgentHealthy([int]$timeoutSeconds = 40) {
    $deadline = (Get-Date).AddSeconds($timeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 700
        try {
            $health = Invoke-RestMethod "http://127.0.0.1:$LocalPort/health" -TimeoutSec 2
            if ($health.status -eq "online") { return $health }
        }
        catch {
            # 启动中，继续等
        }
    }
    return $null
}

if (-not $ArtifactManifest) {
    if ($SkipFrontend -or $SkipTests) { throw 'Local deployment requires verified artifacts; use build.ps1 for explicit unverified development builds' }
    . (Join-Path $PSScriptRoot 'build-pipeline.ps1')
    $savedKeys = @{}
    foreach ($name in @('HIMIND_SIGNING_PUBLIC_KEY_PATH','HIMIND_SIGNING_KEY_ID','HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH','HIMIND_EXTENSION_SIGNING_KEY_ID')) { $savedKeys[$name] = [Environment]::GetEnvironmentVariable($name,'Process') }
    try {
        $env:HIMIND_SIGNING_PUBLIC_KEY_PATH = $UpdatePublicKeyPath
        $env:HIMIND_SIGNING_KEY_ID = 'himind-production-2026'
        if ($ExtensionPublicKeyPath -and (Test-Path $ExtensionPublicKeyPath)) {
            $env:HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH = $ExtensionPublicKeyPath
            $env:HIMIND_EXTENSION_SIGNING_KEY_ID = 'himind-extension-production-2026'
        } else {
            Remove-Item Env:HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH -ErrorAction SilentlyContinue
            Remove-Item Env:HIMIND_EXTENSION_SIGNING_KEY_ID -ErrorAction SilentlyContinue
        }
        $built = Invoke-AgentBuildPipeline -Repository $RepoRoot -BuildRoot $BuildRoot -Mode candidate -Build
        $ArtifactManifest = $built.manifest
    }
    finally { Exit-BuildEnvironment $savedKeys }
    $managedRoot = Get-BuildRoot $BuildRoot -ReadOnly
    $buildLock = Enter-BuildLock $managedRoot
    $deploymentManifest = Read-BuildManifest $ArtifactManifest -RequireVerification -AllowLocalVerification
    Assert-DeploymentTrustRoots $deploymentManifest $UpdatePublicKeyPath $ExtensionPublicKeyPath $signedExtensionsRequired
}
$artifactDirectory = Split-Path -Parent $ArtifactManifest
$BuiltExe = Join-Path $artifactDirectory 'himind-agent.exe'
$BuiltMcp = Join-Path $artifactDirectory 'himind-agent-mcp.exe'
$BuiltLauncher = Join-Path $artifactDirectory 'himind-agent-launcher.exe'
$BuiltUpdater = Join-Path $artifactDirectory 'himind-agent-updater.exe'
# Account for Agent binaries, backup copies and replacement headroom on their
# actual volume. Never stop a running process before this check.
$binaryBytes = [long](($deploymentManifest.artifacts | Measure-Object bytes -Sum).Sum)
Assert-BuildCapacity @(@{Path=$AgentHome;Bytes=($binaryBytes*3)},@{Path=$env:TEMP;Bytes=32MB}) | Out-Host

# 3) 预备、停服、替换、校验和失败恢复都由同一脚本执行，不依赖调用方会话。
function Invoke-LocalDeployment {
    $runningPid = Get-ListenerPid $LocalPort
    $wasRunning = [bool]$runningPid
    $stamp = (Get-Date -Format "yyyyMMdd-HHmmss") + "-" + [Guid]::NewGuid().ToString("N").Substring(0, 8)
    $hadActiveVersion = Test-Path -LiteralPath $versionFile -PathType Leaf
    $previousActiveVersion = if ($hadActiveVersion) { [IO.File]::ReadAllBytes($versionFile) } else { $null }
    $recoveryExe = $InstalledExe
    if ($hadActiveVersion) {
        $previousVersion = [Text.Encoding]::ASCII.GetString($previousActiveVersion).Trim()
        if ($previousVersion -notmatch '^[0-9A-Za-z][0-9A-Za-z.+_-]*$') {
            throw "已安装 active-version 格式无效，未停止 Agent"
        }
        $recoveryExe = Join-Path $AgentHome "versions\$previousVersion\himind-agent.exe"
    }
    if ($wasRunning) {
        # Do not terminate an unrelated application that happens to own LocalPort.
        $previousHealth = Invoke-RestMethod "http://127.0.0.1:$LocalPort/health" -TimeoutSec 3
        if ([string]$previousHealth.executable_path -ne $recoveryExe) {
            throw "端口 $LocalPort 不属于预期 Agent：$($previousHealth.executable_path)；未停止进程"
        }
    }
    $artifacts = @(
        @{ Source = $BuiltExe; Target = $InstalledExe; Backup = "$InstalledExe.bak-$stamp"; Touched = $false },
        @{ Source = $BuiltMcp; Target = $InstalledMcp; Backup = "$InstalledMcp.bak-$stamp"; Touched = $false },
        @{ Source = $BuiltLauncher; Target = $InstalledLauncher; Backup = "$InstalledLauncher.bak-$stamp"; Touched = $false },
        @{ Source = $BuiltUpdater; Target = $InstalledUpdater; Backup = "$InstalledUpdater.bak-$stamp"; Touched = $false }
    )
    $stopAttempted = $false
    $versionTouched = $false
    $process = $null
    $rollbackErrors = [System.Collections.Generic.List[string]]::new()
    $pinTouched = $false
    $pinPath = $null
    $priorPinBytes = $null
    try {
        # All large copies and backups finish while the gateway is still available.
        foreach ($artifact in $artifacts) {
            $artifact.Had = Test-Path -LiteralPath $artifact.Target -PathType Leaf
            $artifact.Hash = (Get-FileHash -LiteralPath $artifact.Source -Algorithm SHA256).Hash
            if ($artifact.Had) {
                Copy-Item -LiteralPath $artifact.Target -Destination $artifact.Backup -ErrorAction Stop
            }
        }

        $stopAttempted = $true
        if ($runningPid) {
            Write-Host "停止旧实例：pid=$runningPid（端口 $LocalPort）"
            Stop-Agent $runningPid
        }
        # MCP and launcher processes may belong to another client process tree.
        Stop-InstalledAgentProcesses

        New-Item -ItemType Directory -Path $VersionDir -Force | Out-Null
        foreach ($artifact in $artifacts) {
            $artifact.Touched = $true
            Copy-InstalledExeWithRetry -Source $artifact.Source -Destination $artifact.Target
            $installedHash = (Get-FileHash -LiteralPath $artifact.Target -Algorithm SHA256).Hash
            if ($installedHash -ne $artifact.Hash) {
                throw "安装文件 SHA-256 不一致：$($artifact.Target)"
            }
            Write-Host "已安装：$($artifact.Target) sha256=$installedHash（备份 $($artifact.Backup)）"
        }

        $versionTouched = $true
        Set-Content -LiteralPath $versionFile -Value $ActiveVersion -Encoding ASCII -NoNewline

        if (-not $NoStart) {
            $process = Start-Agent
            $health = Wait-AgentHealthy
            if (-not $health) {
                throw "健康检查超时，端口 $LocalPort 未返回 online"
            }
            if ([string]$health.version -ne $ActiveVersion -or [string]$health.build.channel -ne "local") {
                throw "Agent 版本或构建来源不符：version=$($health.version) channel=$($health.build.channel)"
            }
            if ([string]$health.executable_path -ne $InstalledExe -or (Get-ListenerPid $LocalPort) -ne $process.Id) {
                throw "健康检查未命中新启动的 Agent 进程"
            }
            if ($deploymentManifest -and (-not $health.build.commit -or -not $deploymentManifest.commit.StartsWith([string]$health.build.commit))) { throw 'Installed Git identity differs from artifact manifest' }
        }
        if ($deploymentManifest) {
            $pinPath = Join-Path $managedRoot ('pins/' + (Get-BuildHash $AgentHome.ToLowerInvariant()) + '.json')
            $previousManifest = $null
            if (Test-Path -LiteralPath $pinPath) {
                $priorPinBytes = [IO.File]::ReadAllBytes($pinPath)
                $priorPin = Get-Content -LiteralPath $pinPath -Raw | ConvertFrom-Json
                $previousManifest = if ($priorPin.current_manifest -eq $ArtifactManifest) { $priorPin.previous_manifest } else { $priorPin.current_manifest }
            }
            $pinTouched = $true
            Write-BuildJson $pinPath @{current_manifest=$ArtifactManifest;previous_manifest=$previousManifest;agent_home=$AgentHome}
        }
        Write-Host "部署完成：version=$ActiveVersion runtime_policy=external-clients port=$LocalPort started=$(-not $NoStart)"
        # Keep backups for explicit rollback; cleanup must never trigger rollback.
        Write-Host "Agent 备份：$($artifacts[0].Backup)"
    }
    catch {
        $deploymentError = $_
        Write-Warning "本地部署失败，正在恢复：$($deploymentError.Exception.Message)"
        function Invoke-RecoveryStep([string]$name, [scriptblock]$action) {
            try { & $action }
            catch {
                $rollbackErrors.Add("${name}：$($_.Exception.Message)")
                Write-Warning "恢复步骤失败（$name）：$($_.Exception.Message)"
            }
        }
        # Each recovery step is independent. A locked file must not prevent the
        # script from restoring other files and trying to bring the service back.
        if (@($artifacts | Where-Object { $_.Touched }).Count -gt 0) {
            Invoke-RecoveryStep "停止部署进程" {
                if ($process) { Stop-Agent $process.Id }
                Stop-InstalledAgentProcesses
            }
        }
        foreach ($artifact in $artifacts) {
            if (-not $artifact.Touched) { continue }
            Invoke-RecoveryStep "恢复 $($artifact.Target)" {
                if ($artifact.Had) {
                    Copy-InstalledExeWithRetry -Source $artifact.Backup -Destination $artifact.Target
                    if ((Get-FileHash -LiteralPath $artifact.Backup).Hash -ne (Get-FileHash -LiteralPath $artifact.Target).Hash) {
                        throw "恢复文件 SHA-256 不一致"
                    }
                }
                elseif (Test-Path -LiteralPath $artifact.Target -PathType Leaf) {
                    Remove-Item -LiteralPath $artifact.Target -Force
                }
            }
        }
        if ($versionTouched) {
            Invoke-RecoveryStep "恢复 active-version" {
                if ($hadActiveVersion) { [IO.File]::WriteAllBytes($versionFile, $previousActiveVersion) }
                elseif (Test-Path -LiteralPath $versionFile -PathType Leaf) { Remove-Item -LiteralPath $versionFile -Force }
            }
        }
        if ($pinTouched) {
            Invoke-RecoveryStep '恢复部署 pin' {
                if ($null -ne $priorPinBytes) { [IO.File]::WriteAllBytes($pinPath, $priorPinBytes) }
                elseif (Test-Path -LiteralPath $pinPath -PathType Leaf) { Remove-Item -LiteralPath $pinPath -Force }
            }
        }
        # NoStart applies only to a successful deployment. Failure restores the
        # availability that existed before stopping, even when NoStart was given.
        if ($wasRunning -and $stopAttempted) {
            Invoke-RecoveryStep "恢复 Agent 可用性" {
                $existingHealth = $null
                try { $existingHealth = Invoke-RestMethod "http://127.0.0.1:$LocalPort/health" -TimeoutSec 2 } catch {}
                if (-not $existingHealth -or $existingHealth.status -ne "online") {
                    $deploymentExe = $InstalledExe
                    try {
                        $InstalledExe = $recoveryExe
                        [void](Start-Agent)
                    }
                    finally { $InstalledExe = $deploymentExe }
                    if (-not (Wait-AgentHealthy)) { throw "恢复后的 Agent 健康检查失败" }
                }
            }
        }
        $detail = if ($rollbackErrors.Count) { "；恢复尚有错误：$($rollbackErrors -join '；')" } else { "；已恢复部署前状态" }
        throw "本地部署失败：$($deploymentError.Exception.Message)$detail"
    }
}

Invoke-LocalDeployment
}
finally {
    if ($deploymentLock) { $deploymentLock.Dispose() }
    if ($buildLock) { $buildLock.Dispose() }
    Exit-BuildEnvironment @{HIMIND_AGENT_HOME=$oldAgentHome}
    Exit-BuildEnvironment @{HIMIND_AGENT_PROFILE=$oldAgentProfile}
}
