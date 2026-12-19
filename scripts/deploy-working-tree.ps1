#Requires -Version 7.0
<#
.SYNOPSIS
Build the current working tree and install it into the local production Agent.

.DESCRIPTION
Development install path. It compiles the four release binaries from the working
tree and installs them on this machine without producing a verified candidate.

This is NOT a release or candidate receipt:
  * no full test suite is executed;
  * the impact plan selects targeted Rust tests only;
  * the resulting binaries carry no verification manifest.

Use it while developing. Before a formal release, or after finishing a large
feature module, run the complete candidate pipeline (`scripts/build.ps1`) and
install the audited manifest with `scripts/deploy-local.ps1`.

Safety behaviour that is kept:
  * the machine and toolchain are validated first;
  * changed Rust files are format-checked and targeted tests compile the crate;
  * targeted tests must match at least one case;
  * the listening process is proven to belong to the installed Agent before it
    is stopped;
  * all four binaries and the shortcut icon are backed up before replacement;
  * any failure restores the backups and restarts the previous build;
  * the installed binaries, process identity, Dashboard worker, runtime and MCP
    stdio boundary are verified after installation.

.PARAMETER BaseRef
Cumulative baseline commit for the impact analysis and targeted test selection.
Defaults to the last successful development snapshot, like `verify.ps1`.

.PARAMETER TestFilter
Explicit Cargo test filters to run instead of the impact plan's selectors.
Each filter must match at least one test.

.PARAMETER SkipTests
Compile and install without running any targeted test. The impact selectors are
still reported in the record. Use only for changes already covered elsewhere.

.PARAMETER SkipFrontend
Reuse the existing `frontend/dist` instead of rebuilding it. The directory must
already exist and is recorded by hash.

.PARAMETER NoStart
Install the binaries without starting the Agent.

.PARAMETER DryRun
Print the resolved plan and exit without compiling or installing.

.EXAMPLE
pwsh -File scripts/deploy-working-tree.ps1 -BaseRef HEAD -TestFilter api::client::tests

.EXAMPLE
pwsh -File scripts/deploy-working-tree.ps1 -SkipTests
#>
[CmdletBinding()]
param(
    [string]$Repository = (Split-Path -Parent $PSScriptRoot),
    [string]$BuildRoot,
    [string]$AgentHome,
    [string]$AgentProfile = 'production',
    [int]$LocalPort = 18181,
    [string]$ApiBase = 'https://himind.andcrane.com',
    [string]$StatePath,
    [string]$BaseRef,
    [string[]]$TestFilter = @(),
    [switch]$SkipTests,
    [switch]$SkipFrontend,
    [switch]$NoStart,
    [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
. (Join-Path $Repository 'scripts/build-pipeline.ps1')
# `pwsh -File` flattens array arguments, so accept both an in-session array and
# a single comma-separated string: -TestFilter 'a,b'.
$TestFilter = @($TestFilter | ForEach-Object { "$_" -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
$utf8 = [Text.UTF8Encoding]::new($false)
$timer = [Diagnostics.Stopwatch]::StartNew()
$Repository = Assert-BuildPath $Repository
$storageRoot = Get-BuildRoot $BuildRoot
if (-not $AgentHome) { $AgentHome = Join-Path $env:LOCALAPPDATA 'HiMindAgent' }
$AgentHome = Assert-BuildPath $AgentHome
if (-not $StatePath) { $StatePath = Join-Path $AgentHome 'data/agent-state.json' }
$buildRootLock = $null
$deploymentLock = $null
$buildEnvironment = $null
$previousMode = $null
$activeVersion = $null
$activeAgentExecutable = $null
$installStarted = $false
$result = [ordered]@{
    schema = 'himind.dev-install.v1'
    result = 'FAILED'
    scope = 'Unverified working-tree development install. Not a candidate and not a deployable receipt.'
    started_utc = [DateTime]::UtcNow.ToString('o')
    repository = $Repository
    agent_home = $AgentHome
    version = $null
    previous_active_version = $null
    evidence = $null
    backups = @()
    checks = @()
    error = $null
    rollback = $null
}
$checks = [Collections.Generic.List[object]]::new()
function Assert-Check([string]$Name, [bool]$Passed, $Detail) {
    $checks.Add([pscustomobject]@{ name = $Name; passed = $Passed; detail = $Detail })
    if (-not $Passed) { throw "Development install check failed: $Name" }
}
function Get-ListenerPid([int]$Port) {
    $connection = Get-NetTCPConnection -State Listen -LocalPort $Port -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($connection) { return $connection.OwningProcess }
    return 0
}
function Stop-AgentTree([int]$ProcessId) {
    if (-not $ProcessId) { return }
    if (-not (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)) { return }
    $children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $ProcessId" -ErrorAction Stop)
    Stop-Process -Id $ProcessId -Force -ErrorAction SilentlyContinue
    foreach ($child in $children) { Stop-AgentTree ([int]$child.ProcessId) }
}
function Stop-InstalledAgentProcesses {
    $prefix = [IO.Path]::GetFullPath($AgentHome).TrimEnd('\','/') + [IO.Path]::DirectorySeparatorChar
    for ($attempt = 0; $attempt -lt 4; $attempt++) {
        $remaining = @(Get-CimInstance Win32_Process -ErrorAction Stop | Where-Object {
            $_.ExecutablePath -and
            $_.ExecutablePath.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) -and
            $_.Name -match '^himind-agent(?:-launcher|-mcp|-updater)?\.exe$'
        })
        if (-not $remaining.Count) { return }
        foreach ($item in $remaining) { Stop-AgentTree ([int]$item.ProcessId) }
        Start-Sleep -Milliseconds 300
    }
    throw 'Installed Agent processes still hold the installation directory'
}
function Start-AgentProcess([string]$Executable, [string]$Evidence) {
    $logDirectory = Join-Path $AgentHome 'logs'
    [void][IO.Directory]::CreateDirectory($logDirectory)
    $stamp = (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [Guid]::NewGuid().ToString('N').Substring(0,8)
    $stdout = Join-Path $logDirectory "deploy-agent-$stamp.stdout.log"
    $stderr = Join-Path $logDirectory "deploy-agent-$stamp.stderr.log"
    $arguments = @('--api', $ApiBase, '--local-app', '--local-port', "$LocalPort", '--show', '--state', "`"$StatePath`"")
    if ($previousMode) { $arguments += @('--mode', $previousMode) }
    $process = Start-Process -FilePath $Executable -ArgumentList $arguments -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    [pscustomobject]@{ process = $process; stdout = $stdout; stderr = $stderr }
}
function Wait-AgentHealthy([int]$Seconds = 60) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 700
        try {
            $health = Invoke-RestMethod "http://127.0.0.1:$LocalPort/health" -TimeoutSec 2
            if ($health.status -eq 'online') { return $health }
        } catch { }
    }
    return $null
}
function Test-AgentServiceHealth($Health, [string]$PreviousMode) {
    if (-not $Health.local_service_online -or ($PreviousMode -and $Health.mode -ne $PreviousMode)) { return $false }
    switch ($Health.mode) {
        'connected' { return $Health.dashboard_worker_expected -and $Health.dashboard_worker_state -eq 'online' }
        'independent' { return -not $Health.dashboard_worker_expected -and $Health.dashboard_worker_state -eq 'not_applicable' }
        default { return $false }
    }
}
function Get-McpToolInventory {
    $tools = [Collections.Generic.List[string]]::new()
    $cursors = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $parameters = @{}
    do {
        $page = Invoke-Rpc 'tools/list' $parameters
        foreach ($tool in $page.tools) { $tools.Add([string]$tool.name) }
        $cursor = [string]$page.nextCursor
        if ($cursor -and (-not $cursors.Add($cursor) -or $cursors.Count -gt 64)) {
            throw 'MCP tools/list did not complete within the cursor limit'
        }
        $parameters = @{ cursor = $cursor }
    } while ($cursor)
    return [pscustomobject]@{ names = @($tools.ToArray()); pages = ($cursors.Count + 1) }
}
function Invoke-Captured([string]$File, [string[]]$Arguments, [hashtable]$Environment = @{}) {
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $File
    $info.WorkingDirectory = $Repository
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.RedirectStandardInput = $true
    $info.StandardOutputEncoding = $utf8
    $info.StandardErrorEncoding = $utf8
    $info.Environment['HIMIND_AGENT_HOME'] = $AgentHome
    $info.Environment['HIMIND_AGENT_PROFILE'] = $AgentProfile
    foreach ($name in $Environment.Keys) { $info.Environment[$name] = [string]$Environment[$name] }
    foreach ($argument in $Arguments) { $info.ArgumentList.Add($argument) }
    return [Diagnostics.Process]::Start($info)
}
function Invoke-AgentCli([string]$Name, [string]$Executable, [string[]]$Arguments, [string]$Evidence) {
    $process = Invoke-Captured $Executable $Arguments
    $outTask = $process.StandardOutput.ReadToEndAsync()
    $errTask = $process.StandardError.ReadToEndAsync()
    try {
        if (-not $process.WaitForExit(90000)) { $process.Kill(); throw "CLI timeout: $Name" }
        $output = $outTask.GetAwaiter().GetResult()
        [IO.File]::WriteAllText((Join-Path $Evidence "$Name.stdout.json"), $output, $utf8)
        [IO.File]::WriteAllText((Join-Path $Evidence "$Name.stderr.log"), $errTask.GetAwaiter().GetResult(), $utf8)
        if ($process.ExitCode -ne 0) { throw "CLI failed ($Name, exit=$($process.ExitCode))" }
        return ($output | ConvertFrom-Json)
    } finally { $process.Dispose() }
}

try {
    $source = Get-BuildSource $Repository
    $result.source_commit = $source.commit
    $result.source_hash = $source.hash
    $changedPaths = @(
        & git -C $Repository --work-tree=$Repository -c core.quotePath=false diff --name-only HEAD
        & git -C $Repository --work-tree=$Repository -c core.quotePath=false ls-files --others --exclude-standard
    ) | Where-Object { $_ } | Sort-Object -Unique
    $result.changed = @($changedPaths)
    $version = ((Select-String -LiteralPath (Join-Path $Repository 'Cargo.toml') -Pattern '(?m)^\s*version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value)
    $result.version = $version
    $plan = Invoke-AgentBuildPipeline -Repository $Repository -BuildRoot $storageRoot -Mode affected -BaseRef $BaseRef -Explain
    $selectors = @($plan.impact.selectors | Where-Object { $_ -and $_ -ne 'ALL' })
    $result.impact = $plan.impact
    $result.plan = $plan.plan
    # Impact selectors are only a starting point. An unknown/shared change must
    # be covered explicitly, never silently installed without any test.
    # Always keep this an array: an if-statement that yields @() collapses to
    # $null, and StrictMode then rejects $filters.Count.
    $filters = @()
    if ($TestFilter.Count) { $filters = @($TestFilter) }
    elseif (-not $SkipTests) { $filters = @($selectors) }
    if ($filters -contains 'ALL' -or @($filters | Where-Object { $_.StartsWith('-') }).Count) {
        throw 'Use explicit Cargo test name filters. ALL and command options are unsupported in a development install.'
    }
    $result.test_filters = $filters
    $result.full_tests = $false
    if ($DryRun) {
        $result.result = 'DRY-RUN'
        return [pscustomobject]$result
    }
    if (-not $filters.Count -and -not $SkipTests) {
        throw 'The impact plan selected no targeted test filter for these changes. Pass -TestFilter <cargo filter> or -SkipTests after covering the change elsewhere.'
    }
    $machine = Assert-BuildMachineReady $Repository $storageRoot -RequirePython:($filters.Count -gt 0)
    $result.machine = @{ tools = $machine.tool_versions; os = $machine.host; python = $machine.python }

    $stamp = [DateTime]::UtcNow.ToString('yyyyMMddTHHmmss') + '-' + $source.hash.Substring(0, 12)
    $evidence = Join-Path $storageRoot "dev-install\$stamp"
    [void][IO.Directory]::CreateDirectory($evidence)
    $result.evidence = $evidence
    $buildRootLock = Enter-BuildLock $storageRoot

    # --- Pre-build gates -----------------------------------------------------
    $changedScripts = @($changedPaths | Where-Object { $_ -match '\.ps1$' -and (Test-Path -LiteralPath (Join-Path $Repository $_)) })
    foreach ($script in $changedScripts) {
        $parseErrors = $null
        [void][Management.Automation.Language.Parser]::ParseFile((Join-Path $Repository $script), [ref]$null, [ref]$parseErrors)
        if ($parseErrors.Count) { throw "PowerShell syntax errors in ${script}:`n$($parseErrors | Out-String)" }
    }
    Assert-Check 'powershell-syntax' $true @{ files = $changedScripts }

    # --- Frontend ------------------------------------------------------------
    $distDirectory = Join-Path $Repository 'frontend/dist'
    if ($SkipFrontend) {
        if (-not (Test-Path -LiteralPath (Join-Path $distDirectory 'index.html'))) { throw 'frontend/dist is missing and -SkipFrontend was requested' }
    } else {
        # The fixture runner redirects Vite output away from the directory Tauri embeds.
        $serviceUiRuntimeRoot = [Environment]::GetEnvironmentVariable('SERVICE_UI_RUNTIME_ROOT', 'Process')
        try {
            Remove-Item Env:SERVICE_UI_RUNTIME_ROOT -ErrorAction SilentlyContinue
            Invoke-BuildCommand 'npm.cmd' @('run','build') (Join-Path $Repository 'frontend') (Join-Path $evidence 'frontend-build.log')
        }
        finally {
            if ($null -ne $serviceUiRuntimeRoot) {
                [Environment]::SetEnvironmentVariable('SERVICE_UI_RUNTIME_ROOT', $serviceUiRuntimeRoot, 'Process')
            }
        }
        if ($plan.plan.frontend) {
            Invoke-BuildCommand 'npm.cmd' @('run','check:ui') (Join-Path $Repository 'frontend') (Join-Path $evidence 'frontend-checks.log')
        }
    }
    $frontOutputHash = Get-BuildHash (Get-BuildTree $distDirectory)
    $result.frontend = @{ dist_hash = $frontOutputHash; rebuilt = (-not $SkipFrontend) }

    # --- Build environment, gates and binaries --------------------------------
    # The toolchain environment must be active before any Cargo command: the
    # managed target directory plus MSVC INCLUDE/LIB are required by native
    # dependencies (zstd-sys and friends), not only by the final release build.
    $previousChannel = [Environment]::GetEnvironmentVariable('HIMIND_BUILD_CHANNEL','Process')
    $keys = @{
        HIMIND_BUILD_CHANNEL = 'local'
        HIMIND_SIGNING_PUBLIC_KEY_PATH = Join-Path $AgentHome 'trusted-keys\himind-production-2026.pem'
        HIMIND_SIGNING_KEY_ID = 'himind-production-2026'
    }
    $extensionKey = $env:HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH
    if (-not $extensionKey) {
        $extensionKey = Join-Path $AgentHome 'trusted-keys\himind-extension-production-2026.pem'
    }
    if (Test-Path -LiteralPath $extensionKey -PathType Leaf) {
        $keys.HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH = $extensionKey
        if (-not $env:HIMIND_EXTENSION_SIGNING_KEY_ID) {
            $keys.HIMIND_EXTENSION_SIGNING_KEY_ID = 'himind-extension-production-2026'
        }
    } elseif ((Test-SignedExtensionsRequired) -or $env:HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH) {
        throw "找不到扩展公钥：$extensionKey"
    }
    foreach ($pair in $keys.GetEnumerator()) {
        if ($pair.Key -like '*_PATH' -and -not (Test-Path -LiteralPath $pair.Value)) { throw "Missing configured public key: $($pair.Value)" }
        [Environment]::SetEnvironmentVariable($pair.Key, $pair.Value, 'Process')
    }
    $buildEnvironment = Enter-BuildEnvironment -Root $storageRoot -Slot verify
    $null = Initialize-BuildToolchain
    try {
        $changedRust = @($changedPaths | Where-Object { $_ -match '\.rs$' -and (Test-Path -LiteralPath (Join-Path $Repository $_)) })
        if ($changedRust.Count) {
            Invoke-BuildCommand 'rustfmt' (@('--check','--edition','2021','--config','skip_children=true') + $changedRust) $Repository (Join-Path $evidence 'rust-format.log')
        }
        Assert-Check 'rust-format' $true @{ files = $changedRust }
        # Targeted tests compile the crate, so they are the fast compile gate.
        # A separate `cargo check` would only duplicate that work in another profile.
        if ($filters.Count) {
            $testEvidence = Join-Path $evidence 'tests'
            [void][IO.Directory]::CreateDirectory($testEvidence)
            foreach ($filter in $filters) {
                $name = 'rust-tests-' + ($filter -replace '[^A-Za-z0-9-]', '_')
                Invoke-SelectedRustTests $Repository $testEvidence $name $filter
                $selection = [IO.File]::ReadAllText((Join-Path $testEvidence "$name.selection.json")) | ConvertFrom-Json
                Assert-Check ("targeted-tests-" + $filter) ([int]$selection.matched -gt 0) @{ filter = $filter; matched = [int]$selection.matched; log = (Join-Path $testEvidence "$name.log") }
            }
        } else {
            Write-Warning 'No targeted tests were executed (-SkipTests). Record that the change is covered elsewhere.'
        }
        Invoke-BuildCommand 'cargo' @('build','--locked','--release','--bin','himind-agent','--bin','himind-agent-launcher','--bin','himind-agent-updater') $Repository (Join-Path $evidence 'build-agent.log')
        Invoke-BuildCommand 'cargo' @('build','--locked','--features','mcp-console','--release','--bin','himind-agent-mcp') $Repository (Join-Path $evidence 'build-mcp.log')
        $releaseDirectory = Join-Path $env:CARGO_TARGET_DIR 'release'
        $artifactDirectory = Join-Path $evidence 'artifacts'
        [void][IO.Directory]::CreateDirectory($artifactDirectory)
        $artifacts = [ordered]@{}
        foreach ($name in @('himind-agent.exe','himind-agent-mcp.exe','himind-agent-launcher.exe','himind-agent-updater.exe','himind-agent.ico')) {
            $sourcePath = if ($name -eq 'himind-agent.ico') { Join-Path $Repository 'icons/icon.ico' } else { Join-Path $releaseDirectory $name }
            if (-not (Test-Path -LiteralPath $sourcePath -PathType Leaf)) { throw "Missing built binary: $sourcePath" }
            $target = Join-Path $artifactDirectory $name
            Copy-Item -LiteralPath $sourcePath -Destination $target -Force
            $artifacts[$name] = [pscustomobject]@{ file = $name; path = $target; bytes = (Get-Item -LiteralPath $target).Length; sha256 = (Get-BuildFileHash $target) }
        }
    }
    finally {
        if ($buildEnvironment) { Exit-BuildEnvironment $buildEnvironment; $buildEnvironment = $null }
        [Environment]::SetEnvironmentVariable('HIMIND_BUILD_CHANNEL', $previousChannel, 'Process')
    }
    $result.artifacts = @($artifacts.Values)
    if (-not $version) { throw 'Cannot read the Agent version from Cargo.toml' }
    $result.build = @{ channel = 'local'; configuration = 'release'; features = @{ 'himind-agent-mcp' = @('mcp-console') }; frontend_dist_hash = $frontOutputHash }
    Write-BuildJson (Join-Path $evidence 'build-record.json') $result
    Write-Host "Built $version from $($source.commit.Substring(0,7)) ($($source.hash.Substring(0,12)))"

    # --- Install -------------------------------------------------------------
    $deployDirectory = Join-Path $AgentHome 'deploy'
    [void][IO.Directory]::CreateDirectory($deployDirectory)
    $deploymentLock = [IO.File]::Open((Join-Path $deployDirectory 'local.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    $versionFile = Join-Path $AgentHome 'active-version'
    $activeVersion = ([IO.File]::ReadAllText($versionFile)).Trim()
    $activeVersionNumber = $null
    $builtVersionNumber = $null
    $activeVersionValid = [Version]::TryParse($activeVersion, [ref]$activeVersionNumber)
    $builtVersionValid = [Version]::TryParse($version, [ref]$builtVersionNumber)
    if (-not $activeVersionValid -or -not $builtVersionValid) {
        throw "Cannot safely compare installed and working-tree versions: active='$activeVersion' built='$version'"
    }
    Assert-Check 'active-version' ($builtVersionNumber -ge $activeVersionNumber) @{ active = $activeVersion; built = $version }
    $activeAgentExecutable = Join-Path (Join-Path $AgentHome "versions/$activeVersion") 'himind-agent.exe'
    if (-not (Test-Path -LiteralPath $activeAgentExecutable -PathType Leaf)) {
        throw "The active Agent binary is missing: $activeAgentExecutable"
    }
    $result.previous_active_version = $activeVersion
    $versionDirectory = Join-Path $AgentHome "versions/$version"
    $targets = [ordered]@{
        'himind-agent.exe' = Join-Path $versionDirectory 'himind-agent.exe'
        'himind-agent-mcp.exe' = Join-Path $versionDirectory 'himind-agent-mcp.exe'
        'himind-agent-launcher.exe' = Join-Path $AgentHome 'himind-agent-launcher.exe'
        'himind-agent-updater.exe' = Join-Path $AgentHome 'himind-agent-updater.exe'
        'himind-agent.ico' = Join-Path $AgentHome 'himind-agent.ico'
    }
    $iconPreviouslyInstalled = Test-Path -LiteralPath $targets['himind-agent.ico'] -PathType Leaf
    $before = $null
    try { $before = Invoke-RestMethod "http://127.0.0.1:$LocalPort/health" -TimeoutSec 5 } catch { }
    $result.before = $before
    $runningPid = Get-ListenerPid $LocalPort
    if ($runningPid) {
        $owner = Get-CimInstance Win32_Process -Filter "ProcessId=$runningPid"
        Assert-Check 'port-owner' ($owner.ExecutablePath -eq $activeAgentExecutable) $owner.ExecutablePath
        if ($before) {
            Assert-Check 'previous-version' ($before.version -eq $activeVersion -and $before.executable_path -eq $activeAgentExecutable) @{ version = $before.version; path = $before.executable_path }
            Assert-Check 'previous-profile' ($before.profile -eq $AgentProfile) $before.profile
            Assert-Check 'previous-mode' ($before.mode -in @('connected', 'independent')) $before.mode
            $previousMode = [string]$before.mode
        }
    }
    $currentSource = Get-BuildSource $Repository
    Assert-Check 'source-unchanged' ($currentSource.hash -eq $source.hash -and $currentSource.commit -eq $source.commit) $currentSource.hash
    $stamp = (Get-Date -Format 'yyyyMMdd-HHmmss') + '-dev'
    $backups = @()
    foreach ($name in $targets.Keys) {
        $target = $targets[$name]
        if (Test-Path -LiteralPath $target -PathType Leaf) {
            $backup = "$target.bak-$stamp"
            Copy-Item -LiteralPath $target -Destination $backup -Force
            Assert-Check ("backup-" + $name) ((Get-BuildFileHash $backup) -eq (Get-BuildFileHash $target)) $backup
            $backups += [pscustomobject]@{ name = $name; target = $target; backup = $backup }
        }
    }
    $result.backups = @($backups)
    $env:HIMIND_AGENT_HOME = $AgentHome
    $env:HIMIND_AGENT_PROFILE = $AgentProfile
    $installStarted = $true
    Stop-InstalledAgentProcesses
    foreach ($name in $targets.Keys) {
        $target = $targets[$name]
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $target))
        try {
            Copy-Item -LiteralPath $artifacts[$name].path -Destination $target -Force -ErrorAction Stop
        } catch {
            # An external MCP client (DeepSeek Harness, Codex, ...) can respawn
            # the console companion right after Stop-InstalledAgentProcesses.
            # Windows keeps the running image open but allows renaming it, so
            # park the in-use copy and put the new one at the original path.
            if ($_.Exception.Message -notmatch 'being used by another process|cannot access the file') { throw }
            if (Test-Path -LiteralPath $target -PathType Leaf) {
                Move-Item -LiteralPath $target -Destination "$target.replaced-$stamp" -Force
            }
            Copy-Item -LiteralPath $artifacts[$name].path -Destination $target -Force
        }
        Assert-Check ("installed-" + $name) ((Get-BuildFileHash $target) -eq $artifacts[$name].sha256) @{ path = $target; sha256 = (Get-BuildFileHash $target) }
    }
    Set-Content -LiteralPath $versionFile -Value $version -Encoding ASCII -NoNewline
    $result.active_version = $version
    if ($NoStart) {
        $result.result = 'PASS'
        Write-Host 'Installed without starting the Agent (-NoStart).'
        return [pscustomobject]$result
    }
    $started = Start-AgentProcess $targets['himind-agent.exe'] $evidence
    $result.logs = @{ stdout = $started.stdout; stderr = $started.stderr }
    $health = Wait-AgentHealthy 60
    if (-not $health) { throw 'Installed Agent did not become healthy within 60s' }
    Write-BuildJson (Join-Path $evidence 'http-health.json') $health
    Assert-Check 'http-identity' ($health.status -eq 'online' -and $health.version -eq $version -and $health.build.channel -eq 'local' -and $health.build.commit -and $source.commit.StartsWith([string]$health.build.commit) -and $health.profile -eq $AgentProfile) @{ version = $health.version; build = $health.build; profile = $health.profile }
    $listenerPid = Get-ListenerPid $LocalPort
    Assert-Check 'listener-is-new-process' ($listenerPid -eq $started.process.Id -and $health.executable_path -eq $targets['himind-agent.exe']) @{ pid = $listenerPid; path = $health.executable_path }
    $deadline = (Get-Date).AddSeconds(60)
    while ((Get-Date) -lt $deadline -and $health.dashboard_worker_expected -and $health.dashboard_worker_state -ne 'online') {
        Start-Sleep -Milliseconds 800
        $health = Invoke-RestMethod "http://127.0.0.1:$LocalPort/health" -TimeoutSec 5
    }
    Write-BuildJson (Join-Path $evidence 'http-health-settled.json') $health
    Assert-Check 'dashboard-worker' (Test-AgentServiceHealth $health $previousMode) @{ mode = $health.mode; previous_mode = $previousMode; worker = $health.dashboard_worker_state; reason = $health.dashboard_worker_reason_code; error = $health.dashboard_worker_error }
    Assert-Check 'update-trust' ($health.agent_update_signature_required -and $health.agent_update_trusted_key_ids -contains 'himind-production-2026') $health.agent_update_trusted_key_ids
    $common = @('--profile', $AgentProfile, '--state', $StatePath, '--mode', $health.mode, '--api', $ApiBase)
    $runtimeStatus = Invoke-AgentCli 'runtime-status' $targets['himind-agent.exe'] ($common + @('runtime','status')) $evidence
    Assert-Check 'builtin-runtime-retired' ($runtimeStatus.status -eq 'retired') @{ provider = $runtimeStatus.provider; status = $runtimeStatus.status }
    $providers = @(Invoke-AgentCli 'runtime-providers' $targets['himind-agent.exe'] ($common + @('runtime','providers')) $evidence)
    Assert-Check 'external-runtime-ready' (@($providers | Where-Object { $_.provider -ne 'himind.builtin' -and $_.status -eq 'ready' }).Count -ge 1) @($providers | Select-Object provider,status,version)
    $catalog = Invoke-RestMethod "http://127.0.0.1:$LocalPort/capabilities" -TimeoutSec 30
    Assert-Check 'capability-catalog' (@($catalog.items).Count -gt 0) @{ count = @($catalog.items).Count }
    # JSON-RPC responses carry optional fields (error, structuredContent, ...).
    # The repository helpers enable StrictMode, where reading an absent property
    # throws. Keep permissive access for protocol payloads only.
    Set-StrictMode -Off
    # Exercise the freshly installed versioned companion directly. Existing
    # external MCP clients may have restarted a singleton service from the
    # previous version while the Agent was being replaced; that service must
    # not make this build's stdio identity check report the old server version.
    $mcp = Invoke-Captured $targets['himind-agent-mcp.exe'] ($common + @('--mcp')) @{ HIMIND_MCP_TRANSPORT = 'direct' }
    $mcpErrors = $mcp.StandardError.ReadToEndAsync()
    $script:rpcId = 0
    function Invoke-Rpc([string]$Method, $Parameters) {
        $script:rpcId++
        $id = $script:rpcId
        $request = @{ jsonrpc = '2.0'; id = $id; method = $Method; params = $Parameters }
        $mcp.StandardInput.WriteLine(($request | ConvertTo-Json -Depth 15 -Compress))
        $mcp.StandardInput.Flush()
        $deadline = [DateTime]::UtcNow.AddSeconds(60)
        while ([DateTime]::UtcNow -lt $deadline) {
            $remaining = [int][Math]::Max(1, ($deadline - [DateTime]::UtcNow).TotalMilliseconds)
            $lineTask = $mcp.StandardOutput.ReadLineAsync()
            if (-not $lineTask.Wait($remaining)) { throw "MCP response timeout: $Method" }
            $line = $lineTask.GetAwaiter().GetResult()
            if ($null -eq $line) { throw "MCP exited before response: $Method" }
            if ([string]::IsNullOrWhiteSpace($line)) { continue }
            $message = $line | ConvertFrom-Json
            if ($message.id -ne $id) { continue }
            if ($message.error) { throw "MCP protocol error: $($message.error.message)" }
            return $message.result
        }
        throw "MCP response deadline: $Method"
    }
    function Invoke-McpTool([string]$Name, $Arguments) {
        $rpc = Invoke-Rpc 'tools/call' @{ name = $Name; arguments = $Arguments }
        if ($rpc.isError) { throw "MCP tool error ($Name)" }
        if ($null -ne $rpc.structuredContent) { return $rpc.structuredContent }
        return (@($rpc.content | Where-Object type -eq 'text')[0].text | ConvertFrom-Json)
    }
    try {
        $initialized = Invoke-Rpc 'initialize' @{ protocolVersion = '2025-11-25'; capabilities = @{}; clientInfo = @{ name = 'himind-dev-install'; version = '1.0.0' } }
        Assert-Check 'mcp-initialize' ($initialized.serverInfo.name -eq 'himind-agent' -and $initialized.serverInfo.version -eq $version) $initialized.serverInfo
        $mcp.StandardInput.WriteLine('{"jsonrpc":"2.0","method":"notifications/initialized"}')
        $mcp.StandardInput.Flush()
        $tools = Get-McpToolInventory
        Assert-Check 'mcp-bootstrap-tools' ($tools.names -contains 'system.health' -and $tools.names -contains 'system.capability.activate') @{ count = $tools.names.Count; pages = $tools.pages }
        $mcpHealth = Invoke-McpTool 'system.health' @{}
        Write-BuildJson (Join-Path $evidence 'mcp-health.json') $mcpHealth
        Assert-Check 'mcp-identity' ($mcpHealth.version -eq $version -and $mcpHealth.build.channel -eq 'local' -and $source.commit.StartsWith([string]$mcpHealth.build.commit) -and (Split-Path -Parent $mcpHealth.executable_path) -eq $versionDirectory) $mcpHealth.build
        Assert-Check 'mcp-stdio-boundary' ($mcpHealth.mcp_transport -eq 'stdio' -and -not $mcpHealth.local_service_expected -and -not $mcpHealth.dashboard_worker_expected -and $mcpHealth.dashboard_worker_state -eq 'not_applicable') @{ transport = $mcpHealth.mcp_transport; state = $mcpHealth.dashboard_worker_state }
        foreach ($id in @('ai.client.status','mcp.server.list')) {
            $contract = Invoke-McpTool 'system.capability.describe' @{ id = $id }
            Assert-Check ("mcp-contract-" + $id) ($contract.id -eq $id) @{ risk = $contract.riskLevel }
        }
        [void](Invoke-McpTool 'system.capability.activate' @{ ids = @('ai.client.status','mcp.server.list') })
        $clients = Invoke-McpTool 'system.capability.invoke' @{ id = 'ai.client.status'; arguments = @{} }
        Assert-Check 'mcp-ai-client-status' (@($clients.targets).Count -gt 0) @($clients.targets | Select-Object target,state,client_detected)
    }
    finally {
        try { $mcp.StandardInput.Close() } catch { }
        if (-not $mcp.WaitForExit(5000)) { $mcp.Kill() }
        if ($mcpErrors.Wait(3000)) { [IO.File]::WriteAllText((Join-Path $evidence 'mcp.stderr.log'), $mcpErrors.GetAwaiter().GetResult(), $utf8) }
        $mcp.Dispose()
    }
    $result.result = 'PASS'
    Write-Host "Installed and verified $version from $($source.commit.Substring(0,7)). Worker=$($health.dashboard_worker_state)"
} catch {
    $result.error = $_.Exception.Message
    if (($installStarted -or @($result.backups).Count -gt 0) -and $result.result -eq 'FAILED') {
        Write-Warning "Install failed; restoring the previous binaries: $($_.Exception.Message)"
        $rollback = [ordered]@{ attempted = $true; restored = @(); restarted = $false; health = $null; error = $null }
        try {
            Stop-InstalledAgentProcesses
            foreach ($backup in $result.backups) {
                Copy-Item -LiteralPath $backup.backup -Destination $backup.target -Force
                if ((Get-BuildFileHash $backup.target) -ne (Get-BuildFileHash $backup.backup)) { throw "Restored hash mismatch: $($backup.target)" }
                $rollback.restored += $backup.name
            }
            if ($installStarted -and -not $iconPreviouslyInstalled -and (Test-Path -LiteralPath $targets['himind-agent.ico'] -PathType Leaf)) {
                if ((Get-BuildFileHash $targets['himind-agent.ico']) -eq $artifacts['himind-agent.ico'].sha256) {
                    Remove-Item -LiteralPath $targets['himind-agent.ico']
                }
            }
            if ($activeVersion) {
                Set-Content -LiteralPath $versionFile -Value $activeVersion -Encoding ASCII -NoNewline
                if (([IO.File]::ReadAllText($versionFile)).Trim() -ne $activeVersion) { throw 'Restored active-version mismatch' }
            }
            $started = Start-AgentProcess $activeAgentExecutable $result.evidence
            $rollbackHealth = Wait-AgentHealthy 60
            $rollback.restarted = [bool]$rollbackHealth
            $rollback.health = $rollbackHealth
        } catch {
            $rollback.error = $_.Exception.Message
        }
        $result.rollback = $rollback
    }
    throw
} finally {
    if ($buildEnvironment) { Exit-BuildEnvironment $buildEnvironment }
    if ($deploymentLock) { $deploymentLock.Dispose() }
    if ($buildRootLock) { $buildRootLock.Dispose() }
    $timer.Stop()
    $result.checks = @($checks)
    $result.passed = @($checks | Where-Object passed).Count
    $result.failed = @($checks | Where-Object { -not $_.passed }).Count
    $result.duration_ms = $timer.ElapsedMilliseconds
    $result.finished_utc = [DateTime]::UtcNow.ToString('o')
    $result.verified_manifest = $false
    if ($result.evidence) { Write-BuildJson (Join-Path $result.evidence 'result.json') $result }
    if (-not $DryRun) {
    [pscustomobject]@{
        result = $result.result
        version = $result.version
        commit = $result.source_commit
        evidence = $result.evidence
        passed = $result.passed
        failed = $result.failed
        duration_ms = $result.duration_ms
        error = $result.error
        rollback = $result.rollback
    } | ConvertTo-Json -Depth 8
    }
}
