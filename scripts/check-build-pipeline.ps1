#Requires -Version 7.0
[CmdletBinding()]
param([string]$FixtureRoot)
$ErrorActionPreference = 'Stop'
$previousKeys=@{}
foreach($name in @('HIMIND_SIGNING_PUBLIC_KEY_PATH','HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH','HIMIND_SIGNING_KEY_ID','HIMIND_EXTENSION_SIGNING_KEY_ID')){$previousKeys[$name]=[Environment]::GetEnvironmentVariable($name,'Process')}
try {
. (Join-Path $PSScriptRoot 'build-pipeline.ps1')
if (-not $FixtureRoot) { $FixtureRoot = Join-Path (Split-Path -Parent $PSScriptRoot) 'target\build-pipeline-tests' }
$fixture = Assert-BuildPath (Join-Path $FixtureRoot ([Guid]::NewGuid().ToString('N'))) -Within $FixtureRoot
$repository = Join-Path $fixture 'source with spaces 源码'
$storage = Join-Path $fixture 'managed'
foreach ($path in @('src','frontend','icons','integrations\vscode-himind-ai')) { [IO.Directory]::CreateDirectory((Join-Path $repository $path)) | Out-Null }
function Write-Fixture([string]$Relative, [string]$Text) { [IO.File]::WriteAllText((Join-Path $repository $Relative), ($Text.TrimEnd() + "`n"), [Text.UTF8Encoding]::new($false)) }
function Assert-Pipeline([bool]$Condition, [string]$Message) { if (-not $Condition) { throw $Message } }
function Assert-PipelineRejected([scriptblock]$Action, [string]$Message) {
    $rejected = $false
    try { & $Action | Out-Null } catch { $rejected = $true }
    Assert-Pipeline $rejected $Message
}
Write-Fixture '.gitignore' "**/node_modules/`n**/dist/`n/target/`n"
Write-Fixture 'Cargo.toml' @'
[package]
name = "himind-agent"
version = "0.0.0"
edition = "2021"
[features]
mcp-console = []
[[bin]]
name = "himind-agent"
path = "src/main.rs"
[[bin]]
name = "himind-agent-mcp"
path = "src/mcp.rs"
[[bin]]
name = "himind-agent-launcher"
path = "src/launcher.rs"
[[bin]]
name = "himind-agent-updater"
path = "src/updater.rs"
'@
Write-Fixture 'Cargo.lock' @'
version = 4
[[package]]
name = "himind-agent"
version = "0.0.0"
'@
Write-Fixture 'src\main.rs' @'
fn main() {
    println!("{}", include_str!("../frontend/dist/index.html"));
    println!("{}", include_str!(concat!(env!("OUT_DIR"), "/embedded-build.json")));
    println!("{}", include_str!(concat!(env!("OUT_DIR"), "/embedded-update-public-key.pem")));
    println!("{}", env!("HIMIND_FIXTURE_BUILD_SCRIPT_MARKER"));
}
#[test]
fn verifies_fixture() {
    let python = std::path::PathBuf::from(std::env::var_os("HIMIND_HOST_PYTHON").unwrap());
    assert!(python.is_absolute());
    assert!(std::env::var_os("PYTHONHOME").is_none());
    assert!(std::env::var_os("PYTHONPATH").is_none());
    assert!(std::env::var_os("PYTHONOPTIMIZE").is_none());
    assert!(std::env::var_os("PYTHONINSPECT").is_none());
    assert!(std::env::var_os("PYTHONIOENCODING").is_none());
    assert!(std::process::Command::new(python)
        .args(["-I", "-c", "import sqlite3; assert sqlite3.connect(':memory:').execute('select 42').fetchone() == (42,)"])
        .status().unwrap().success());
}
'@
# Exercise the real key/Git watch code with only Tauri packaging replaced by
# a marker in this dependency-free fixture. Actual Agent packaging runs separately.
Write-Fixture 'build.rs' ('mod tauri_build { pub fn build() { println!("cargo:rustc-env=HIMIND_FIXTURE_BUILD_SCRIPT_MARKER=build-script-a"); } }' + "`n" + [IO.File]::ReadAllText((Join-Path (Split-Path -Parent $PSScriptRoot) 'build.rs')))
& rustfmt --edition 2021 (Join-Path $repository 'build.rs')
Copy-Item -LiteralPath (Join-Path (Split-Path -Parent $PSScriptRoot) 'icons/icon.ico') -Destination (Join-Path $repository 'icons/icon.ico')
$keyPath=Join-Path $fixture 'fixture-public-key.pem'
[IO.File]::WriteAllText($keyPath,'fixture-public-key')
$env:HIMIND_SIGNING_PUBLIC_KEY_PATH=$keyPath
$env:HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH=$keyPath
$env:HIMIND_SIGNING_KEY_ID='fixture-update'
$env:HIMIND_EXTENSION_SIGNING_KEY_ID='fixture-extension'
foreach ($file in @('mcp','launcher','updater')) { Write-Fixture "src\$file.rs" "fn main() {`n    println!(`"fixture` temporary` binary`");`n}`n" }
Write-Fixture 'frontend\package.json' '{"name":"build-fixture-ui","version":"1.0.0","scripts":{"build":"node build.cjs","check:ui":"node check.cjs"}}'
Write-Fixture 'frontend\package-lock.json' '{"name":"build-fixture-ui","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{"":{"name":"build-fixture-ui","version":"1.0.0"}}}'
Write-Fixture 'frontend\input.txt' 'first interface'
Write-Fixture 'frontend\build.cjs' 'const fs=require("fs");fs.mkdirSync("dist",{recursive:true});fs.writeFileSync("dist/index.html",fs.readFileSync("input.txt"));'
Write-Fixture 'frontend\check.cjs' 'if(!require("fs").readFileSync("input.txt","utf8").length)throw Error("empty input");'
Write-Fixture 'integrations\vscode-himind-ai\package.json' '{"name":"build-fixture-extension","version":"1.0.0","scripts":{"test":"node -e \"if(2+2!==4)process.exit(1)\""}}'
Write-Fixture 'integrations\vscode-himind-ai\package-lock.json' '{"name":"build-fixture-extension","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{"":{"name":"build-fixture-extension","version":"1.0.0"}}}'
& rustfmt --edition 2021 (Join-Path $repository 'src/main.rs')
& git init -q $repository
& git -C $repository add .
& git -C $repository -c user.name=HiMindFixture -c user.email=fixture@example.invalid commit -qm fixture
if ($LASTEXITCODE) { throw 'Fixture Git initialization failed' }
$checks = [Collections.Generic.List[string]]::new()
Write-Fixture 'README.md' 'Documentation-only development edit'
$docs = Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -BaseRef HEAD
Assert-Pipeline ($docs.result -eq 'PASS' -and $docs.steps.Count -eq 0 -and -not $docs.manifest -and -not $docs.full_tests) 'Docs-only affected started application checks'
Remove-Item -LiteralPath (Join-Path $repository 'README.md')
$checks.Add('docs-only-affected-no-application-toolchain')
$pythonVariable = [Environment]::GetEnvironmentVariable('HIMIND_HOST_PYTHON','Process')
$pythonHome = [Environment]::GetEnvironmentVariable('PYTHONHOME','Process')
$pythonPath = [Environment]::GetEnvironmentVariable('PYTHONPATH','Process')
$pythonOptimize = [Environment]::GetEnvironmentVariable('PYTHONOPTIMIZE','Process')
$pythonInspect = [Environment]::GetEnvironmentVariable('PYTHONINSPECT','Process')
$pythonIO = [Environment]::GetEnvironmentVariable('PYTHONIOENCODING','Process')
$uvRoot = [Environment]::GetEnvironmentVariable('UV_PYTHON_INSTALL_DIR','Process')
$appData = $env:APPDATA
$originalPath = $env:PATH
$windowsApps = Join-Path $fixture 'WindowsApps'
[IO.Directory]::CreateDirectory($windowsApps) | Out-Null
$alias = Join-Path $windowsApps 'python.exe'
# A real executable under the alias path ensures the path rule is exercised.
Copy-Item -LiteralPath (Get-Command pwsh -CommandType Application | Select-Object -First 1).Source -Destination $alias
try {
    $env:HIMIND_HOST_PYTHON = $alias
    $preflight = Get-BuildMachineReport $repository $storage -RequirePython
    Assert-Pipeline (-not $preflight.ready -and ($preflight.issues -join ' ') -match 'no fallback') 'Explicit Store alias did not fail preflight'
    $env:HIMIND_HOST_PYTHON = $pythonVariable
    $env:PATH = "$windowsApps;$originalPath"
    $env:PYTHONHOME = (Join-Path $fixture 'missing-python-home')
    $env:PYTHONPATH = (Join-Path $fixture 'unused-python-path')
    $env:PYTHONOPTIMIZE = '2'
    $env:PYTHONINSPECT = '1'
    $env:PYTHONIOENCODING = 'ascii'
    $pythonProbe = Join-Path $fixture 'Python probe 含空格.py'
    [IO.File]::WriteAllText($pythonProbe, @'
import os, sqlite3, subprocess, sys
assert os.path.samefile(sys.executable, os.environ["HIMIND_HOST_PYTHON"])
assert all(key not in os.environ for key in ("PYTHONHOME", "PYTHONPATH", "PYTHONOPTIMIZE", "PYTHONINSPECT", "PYTHONIOENCODING"))
assert sys.flags.optimize == sys.flags.inspect == 0 and sys.flags.utf8_mode and sys.argv[1:] == ["text with spaces"]
assert sqlite3.connect(":memory:").execute("select 42").fetchone() == (42,)
assert subprocess.check_output([sys.executable, "-c", "print(chr(20013))"]).decode("utf-8").strip() == chr(20013)
sys.exit(7)
'@)
    $runner = Join-Path $PSScriptRoot 'run-python.ps1'
    & pwsh -NoProfile -File $runner $pythonProbe 'text with spaces'
    Assert-Pipeline ($LASTEXITCODE -eq 7) 'Repository Python runner lost the interpreter, environment, arguments, or exit status'
    $checks.Add('repository-python-runner-uses-verified-interpreter-and-preserves-exit-code')

    # Resolve a custom uv tree with no minor-version junction, no uv on PATH,
    # a broken newer patch, and a Store placeholder.
    $selected = Resolve-BuildPython -Repository $repository
    $uvFixture = Join-Path $fixture 'custom uv 含空格'
    $newer = Join-Path $uvFixture 'cpython-3.12.999999999-windows-x86_64-none'
    [IO.Directory]::CreateDirectory($newer) | Out-Null
    [IO.File]::WriteAllText((Join-Path $newer 'python.exe'), 'broken installation')
    New-Item -ItemType Junction -Path (Join-Path $uvFixture 'cpython-3.12.9-windows-x86_64-none') -Target (Split-Path -Parent $selected.path) | Out-Null
    $env:UV_PYTHON_INSTALL_DIR = $uvFixture
    $env:HIMIND_HOST_PYTHON = $null
    $env:APPDATA = $fixture
    $env:PATH = "$windowsApps;$env:SystemRoot\System32"
    $custom = Resolve-BuildPython -Repository $repository
    Assert-Pipeline ($custom.path -eq $selected.path) 'Custom uv directory without a minor-version junction did not find the verified patch'
    $checks.Add('managed-python-without-version-junction-or-uv-on-path')

    # A junction that resolves into the repository must be rejected before launch.
    $link = Join-Path $fixture 'linked Python override'
    New-Item -ItemType Junction -Path $link -Target $repository | Out-Null
    Copy-Item -LiteralPath $selected.path -Destination (Join-Path $repository 'python.exe')
    try {
        $env:HIMIND_HOST_PYTHON = Join-Path $link 'python.exe'
        Assert-PipelineRejected { Resolve-BuildPython -Repository $repository } 'Linked in-worktree Python was accepted'
        Assert-Pipeline ((Resolve-BuildPythonPath -Path $env:HIMIND_HOST_PYTHON) -eq (Join-Path $repository 'python.exe')) 'Preflight did not resolve the linked checkout before probing'
        $checks.Add('python-preflight-resolves-links-before-checking-the-worktree-boundary')
    }
    finally {
        Remove-Item -LiteralPath (Join-Path $repository 'python.exe')
        Exit-BuildEnvironment @{HIMIND_HOST_PYTHON=$pythonVariable;UV_PYTHON_INSTALL_DIR=$uvRoot;APPDATA=$appData;PATH="$windowsApps;$originalPath"}
    }

    $cold = Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode candidate -Build -Configuration debug
    Assert-Pipeline ($env:PYTHONHOME -eq (Join-Path $fixture 'missing-python-home') -and
        $env:PYTHONPATH -eq (Join-Path $fixture 'unused-python-path') -and $env:PYTHONOPTIMIZE -eq '2' -and
        $env:PYTHONINSPECT -eq '1' -and $env:PYTHONIOENCODING -eq 'ascii' -and
        [Environment]::GetEnvironmentVariable('HIMIND_HOST_PYTHON','Process') -eq $pythonVariable) 'Verification did not restore the caller Python environment'
    $checks.Add('python-preflight-rejects-store-alias-and-binds-real-child-without-global-changes')
}
finally {
    Exit-BuildEnvironment @{HIMIND_HOST_PYTHON=$pythonVariable;PYTHONHOME=$pythonHome;PYTHONPATH=$pythonPath;PYTHONOPTIMIZE=$pythonOptimize;PYTHONINSPECT=$pythonInspect;PYTHONIOENCODING=$pythonIO;UV_PYTHON_INSTALL_DIR=$uvRoot;APPDATA=$appData;PATH=$originalPath}
}
Assert-Pipeline ($cold.result -eq 'PASS' -and $cold.full_tests) 'Cold fixture failed'
Assert-Pipeline ($cold.machine.ready -and $cold.machine.tool_versions.node -and $cold.machine.tool_versions.rustc) 'Candidate omitted its successful machine/toolchain compatibility report'
[void](Read-BuildManifest $cold.manifest -RequireVerification)
$coldManifest = Read-BuildManifest $cold.manifest -RequireVerification
Assert-Pipeline ($cold.machine.python.executable_sha256 -eq (Get-BuildFileHash $cold.machine.python.path) -and
    $coldManifest.tools.python.runtime_sha256 -eq $cold.machine.python.runtime_sha256) 'Candidate omitted the tested interpreter identity'
Assert-Pipeline ((Get-BuildHash $coldManifest.runtime) -eq (Get-BuildHash (Get-AgentRuntimePolicy))) 'Candidate omitted external-clients runtime policy'
$legacyPath = Join-Path (Split-Path -Parent $cold.manifest) 'legacy-bundled-manifest.json'
$legacyManifest = Get-Content -LiteralPath $cold.manifest -Raw | ConvertFrom-Json -AsHashtable
foreach ($legacyPolicy in @($null, @{directory='legacy-runtime';package_sha256=('a'*64)}, @{schema='himind.agent-runtime-policy.v1';mode='external-clients';bundled=$true})) {
    $legacyManifest.runtime = $legacyPolicy
    Write-BuildJson $legacyPath $legacyManifest
    Assert-PipelineRejected { Read-BuildManifest $legacyPath } 'Legacy/bundled receipt was accepted'
}
$checks.Add('external-clients-default-and-legacy-bundled-receipt-rejected')
$checks.Add('actual-rust-npm-cold-candidate')
$hot = Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode candidate -Build -Configuration debug
Assert-Pipeline (@($hot.steps | Where-Object {$_.disposition -ne 'REUSED'}).Count -eq 0) 'Unchanged candidate repeated build/test/install'
$checks.Add('identical-candidate-all-steps-reused')
$childScript=Join-Path $fixture 'second-process.ps1'
$pipelinePath=(Join-Path $PSScriptRoot 'build-pipeline.ps1').Replace("'","''")
[IO.File]::WriteAllText($childScript,("`$ErrorActionPreference='Stop'`n. '$pipelinePath'`n`$r=Invoke-AgentBuildPipeline -Repository '"+$repository.Replace("'","''")+"' -BuildRoot '"+$storage.Replace("'","''")+"' -Mode candidate -Build -Configuration debug`nWrite-BuildJson '"+(Join-Path $fixture 'second-process.json').Replace("'","''")+"' `$r"))
& pwsh -NoProfile -File $childScript *> (Join-Path $fixture 'second-process.log')
if($LASTEXITCODE){throw 'Cross-process candidate failed'}
$child=Get-Content (Join-Path $fixture 'second-process.json') -Raw|ConvertFrom-Json
Assert-Pipeline (@($child.steps | Where-Object disposition -ne 'REUSED').Count -eq 0) 'Different PowerShell process missed identical receipts'
$checks.Add('independent-powershell-process-all-reused')

$firstManifest = Read-BuildManifest $hot.manifest -RequireVerification
$executable = Join-Path (Split-Path -Parent $hot.manifest) 'himind-agent.exe'
$executableHash = Get-BuildFileHash $executable
$rustInput = Join-Path $repository 'src\main.rs'
$stamp = [IO.File]::GetLastWriteTimeUtc($rustInput)
[IO.File]::WriteAllText($rustInput, [IO.File]::ReadAllText($rustInput).Replace('println!("{}", include_str!("../frontend/dist/index.html"));','println!("changed {}", include_str!("../frontend/dist/index.html"));'))
[IO.File]::SetLastWriteTimeUtc($rustInput, $stamp)
$rust = Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode candidate -Build -Configuration debug
Assert-Pipeline (($rust.steps | Where-Object {$_.step -eq 'frontend-dependencies'}).disposition -eq 'REUSED') 'Rust-only edit reinstalled UI dependencies'
Assert-Pipeline (($rust.steps | Where-Object {$_.step -eq 'rust-tests-ALL'}).disposition -eq 'EXECUTED') 'Rust change did not execute tests'
Assert-Pipeline ($rust.build_input_hash -ne $hot.build_input_hash) 'Dirty content preserved timestamp but reused old build identity'
Assert-Pipeline ((@(& (Join-Path (Split-Path -Parent $rust.manifest) 'himind-agent.exe')) -join "`n") -match 'changed first interface') 'Preserved-timestamp Rust edit produced stale executable'
$checks.Add('rust-content-delta-without-npm-reinstall')
# Running a cached build script again must not substitute for recompiling it.
# Worktree snapshots can preserve an older mtime despite changed script bytes.
$buildScriptInput = Join-Path $repository 'build.rs'
$buildScriptStamp = [IO.File]::GetLastWriteTimeUtc($buildScriptInput)
$buildScriptBefore = [IO.File]::ReadAllText($buildScriptInput)
$buildScriptBeforeHash = Get-BuildFileHash $buildScriptInput
Assert-Pipeline ($buildScriptBefore.Contains('build-script-a')) 'Fixture build-script marker missing'
[IO.File]::WriteAllText($buildScriptInput, $buildScriptBefore.Replace('build-script-a', 'build-script-b'))
[IO.File]::SetLastWriteTimeUtc($buildScriptInput, $buildScriptStamp)
$buildScript = Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode candidate -Build -Configuration debug
Assert-Pipeline ($buildScript.build_input_hash -ne $rust.build_input_hash) 'Build-script content change reused old build identity'
Assert-Pipeline (($buildScript.steps | Where-Object step -eq 'rust-tests-ALL').disposition -eq 'EXECUTED' -and
    ($buildScript.steps | Where-Object step -eq 'rust-build').disposition -eq 'EXECUTED') 'Build-script change skipped Rust validation or build'
$buildScriptOutput = @(& (Join-Path (Split-Path -Parent $buildScript.manifest) 'himind-agent.exe')) -join "`n"
Write-BuildJson (Join-Path $fixture 'build-script-content-observation.json') @{
    source=$buildScriptInput;preserved_mtime_utc=$buildScriptStamp.ToString('o');
    before_sha256=$buildScriptBeforeHash;after_sha256=Get-BuildFileHash $buildScriptInput;
    previous_build_input=$rust.build_input_hash;current_build_input=$buildScript.build_input_hash;
    actual_output=$buildScriptOutput;expected_marker='build-script-b';result=$buildScript
}
Assert-Pipeline ($buildScriptOutput.Contains('build-script-b') -and -not $buildScriptOutput.Contains('build-script-a')) 'Preserved-timestamp build.rs edit ran a stale compiled build script'
$scriptDepInfo = @(Get-ChildItem -Path (Join-Path $storage 'slots/verify/target/debug/build/himind-agent-*/build_script_build-*.d'))
Assert-Pipeline ($scriptDepInfo.Count -gt 0) 'Build-script compile dep-info missing'
foreach ($depInfo in $scriptDepInfo) {
    Assert-Pipeline ([IO.File]::ReadAllText($depInfo.FullName) -match '(?m)^# env-dep:HIMIND_BUILD_INPUT_HASH=[a-f0-9]{64}\r?$') 'Build-script compile dep-info omitted content identity dependency'
}
# Return to A with another input change, so the pipeline must run Cargo rather
# than returning the previously frozen A artifact from its own receipt cache.
[IO.File]::WriteAllText($buildScriptInput, $buildScriptBefore)
[IO.File]::SetLastWriteTimeUtc($buildScriptInput, $buildScriptStamp)
[IO.File]::AppendAllText($rustInput, "`n// Exercise a return to the previous build script through Cargo.`n")
$buildScriptReturn = Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode candidate -Build -Configuration debug
Assert-Pipeline (($buildScriptReturn.steps | Where-Object step -eq 'rust-build').disposition -eq 'EXECUTED') 'Reverse build-script check reused an artifact instead of running Cargo'
$buildScriptReturnOutput = @(& (Join-Path (Split-Path -Parent $buildScriptReturn.manifest) 'himind-agent.exe')) -join "`n"
Write-BuildJson (Join-Path $fixture 'build-script-content-return-observation.json') @{
    preserved_mtime_utc=$buildScriptStamp.ToString('o');actual_output=$buildScriptReturnOutput;
    expected_marker='build-script-a';result=$buildScriptReturn;
    dep_info=@($scriptDepInfo | ForEach-Object { @{path=$_.FullName;sha256=Get-BuildFileHash $_.FullName} })
}
Assert-Pipeline ($buildScriptReturnOutput.Contains('build-script-a') -and -not $buildScriptReturnOutput.Contains('build-script-b')) 'Return to preserved-timestamp build.rs ran a stale compiled script'
$checks.Add('build-script-content-with-preserved-timestamp')
Write-Fixture 'frontend\input.txt' 'second interface'
$ui = Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode candidate -Build -Configuration debug
Assert-Pipeline (($ui.steps | Where-Object {$_.step -eq 'frontend-build'}).disposition -eq 'EXECUTED') 'UI changed without frontend build'
$newExecutable = Join-Path (Split-Path -Parent $ui.manifest) 'himind-agent.exe'
Assert-Pipeline ((Get-BuildFileHash $newExecutable) -ne $executableHash) 'New interface was not embedded into rebuilt binary'
$checks.Add('ui-delta-rebuilt-embedded-binary')
[IO.File]::WriteAllText($newExecutable, 'damaged binary')
$repaired = Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode candidate -Build -Configuration debug
Assert-Pipeline (($repaired.steps | Where-Object {$_.step -eq 'rust-build'}).disposition -eq 'EXECUTED') 'Damaged artifact reused'
[void](Read-BuildManifest $repaired.manifest -RequireVerification)
$checks.Add('damaged-artifact-recreated')
$keyStamp=[IO.File]::GetLastWriteTimeUtc($keyPath)
[IO.File]::WriteAllText($keyPath,'rotated-fixture-key')
[IO.File]::SetLastWriteTimeUtc($keyPath,$keyStamp)
$keyResult=Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode candidate -Build -Configuration debug
Assert-Pipeline ((@(& (Join-Path (Split-Path -Parent $keyResult.manifest) 'himind-agent.exe')) -join "`n") -match 'rotated-fixture-key') 'Key content rotated but old key embedded'
$checks.Add('public-key-content-with-preserved-timestamp')
# A new commit changes embedded build metadata, while semantic test inputs stay
# identical. Preserve both facts instead of calling an old binary a new build.
& git -C $repository add .
& git -C $repository -c user.name=HiMindFixture -c user.email=fixture@example.invalid commit -qm baseline
$baselineCommit = [string](& git -C $repository rev-parse HEAD)
$committed = Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode candidate -Build -Configuration debug
Assert-Pipeline (($committed.steps | Where-Object step -eq 'rust-tests-ALL').disposition -eq 'REUSED') 'Commit-only change invalidated semantic tests'
Write-Fixture 'README.md' 'New docs commit with unchanged executable inputs'
& git -C $repository add README.md
& git -C $repository -c user.name=HiMindFixture -c user.email=fixture@example.invalid commit -qm docs
$docsCandidate = Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode candidate -Build -Configuration debug
Assert-Pipeline (($docsCandidate.steps | Where-Object step -eq 'rust-tests-ALL').disposition -eq 'REUSED') 'Docs commit reran Rust tests'
Assert-Pipeline ($docsCandidate.build_input_hash -ne $committed.build_input_hash -and ($docsCandidate.steps | Where-Object step -eq 'rust-build').disposition -eq 'EXECUTED') 'Docs commit reused obsolete binary metadata'
$docsCommit = [string](& git -C $repository rev-parse HEAD)
Assert-Pipeline ((@(& (Join-Path (Split-Path -Parent $docsCandidate.manifest) 'himind-agent.exe')) -join "`n").Contains($docsCommit.Substring(0,7))) 'Binary omitted new docs commit'
$checks.Add('cross-commit-test-reuse-with-fresh-binary-identity')

# Explicit task baselines include committed, staged, unstaged, deleted and new
# files together, rather than silently checking only the latest dirty delta.
Write-Fixture 'frontend/input.txt' 'staged interface'
& git -C $repository add frontend/input.txt
Write-Fixture 'frontend/input.txt' 'incremental local interface'
Write-Fixture 'frontend/untracked.txt' 'new input'
Remove-Item -LiteralPath (Join-Path $repository 'frontend/check.cjs')
$cumulative = Get-BuildChanges $repository (Get-BuildSource $repository) @{} $baselineCommit
foreach ($path in @('README.md','frontend/input.txt','frontend/untracked.txt','frontend/check.cjs')) {
    Assert-Pipeline ($cumulative.changed -contains $path) "Cumulative baseline missed $path"
}
& git -C $repository restore --source=HEAD -- frontend/check.cjs
$uiAffected = Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -BaseRef HEAD
Assert-Pipeline ($uiAffected.result -eq 'PASS' -and @($uiAffected.steps | Where-Object step -like 'rust-*').Count -eq 0 -and @($uiAffected.steps | Where-Object step -eq 'frontend-checks').Count -eq 1) 'UI-only affected selected Rust checks'
$checks.Add('cumulative-baseline-and-ui-only-selection')

$local = Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode local -Build -BaselineManifest $docsCandidate.manifest -Configuration debug
Assert-Pipeline ($local.result -eq 'PASS' -and -not $local.full_tests -and $local.baseline.rust_tests -eq 'REUSED_FROM_COMPLETE_BASELINE') 'Local run falsely claimed complete current tests'
Assert-Pipeline (@($local.steps | Where-Object step -like 'rust-tests-*').Count -eq 0) 'Local run repeated full Rust suite'
Assert-PipelineRejected { Read-BuildManifest $local.manifest -RequireVerification } 'Release gate accepted incremental local evidence'
[void](Read-BuildManifest $local.manifest -RequireVerification -AllowLocalVerification)
$checks.Add('local-ui-build-combined-coverage-release-rejection')
$localManifest = Read-BuildManifest $local.manifest
$baselineRecord = @{path=$docsCandidate.manifest;sha256=Get-BuildFileHash $docsCandidate.manifest}
$localSource = Get-BuildSource $repository
$badFiles = [ordered]@{}
foreach ($name in $localSource.files.Keys) { $badFiles[$name] = $localSource.files[$name] }
$badFiles['src/main.rs']='changed'
Assert-PipelineRejected { Assert-LocalVerificationBaseline $badFiles $localManifest.tools 'local' 'debug' (Get-AgentRuntimePolicy) $baselineRecord } 'Local gate covered changed Rust'
$badFiles['src/main.rs']=$localSource.files['src/main.rs']
$badFiles['scripts/verify.ps1']='changed'
Assert-PipelineRejected { Assert-LocalVerificationBaseline $badFiles $localManifest.tools 'local' 'debug' (Get-AgentRuntimePolicy) $baselineRecord } 'Local gate covered changed build scripts'
Assert-PipelineRejected { Assert-LocalVerificationBaseline $localSource.files @{rustc='changed'} 'local' 'debug' (Get-AgentRuntimePolicy) $baselineRecord } 'Local gate ignored changed tools'
Assert-PipelineRejected { Assert-LocalVerificationBaseline $localSource.files $localManifest.tools 'local' 'release' (Get-AgentRuntimePolicy) $baselineRecord } 'Local gate ignored changed configuration'
Assert-PipelineRejected { Assert-LocalVerificationBaseline $localSource.files $localManifest.tools 'local' 'debug' @{package='changed'} $baselineRecord } 'Local gate ignored changed Runtime'
Assert-PipelineRejected { Assert-LocalVerificationBaseline $localSource.files $localManifest.tools 'release' 'debug' (Get-AgentRuntimePolicy) $baselineRecord } 'Local gate allowed release channel'
Assert-PipelineRejected { Assert-LocalVerificationBaseline $localSource.files $localManifest.tools 'local' 'debug' (Get-AgentRuntimePolicy) @{path=$local.manifest;sha256=Get-BuildFileHash $local.manifest} } 'Local baseline chain accepted'
# Retention verifies the pinned local receipt and must preserve its complete
# baseline artifacts while allowing unrelated old artifacts to be collected.
Write-BuildJson (Join-Path $storage 'pins/local-fixture.json') @{current_manifest=$local.manifest;previous_manifest=$null}
1..3 | ForEach-Object {
    $extra=Join-Path $storage ('artifacts/'+('f'*62)+$_.ToString('00'))
    [IO.Directory]::CreateDirectory($extra) | Out-Null
    Write-BuildJson (Join-Path $extra 'build-manifest.json') @{fixture=$true}
    (Get-Item $extra).LastWriteTimeUtc=[DateTime]::UtcNow.AddMinutes($_)
}
$cacheText = & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'build-cache.ps1') -BuildRoot $storage
if ($LASTEXITCODE) { throw 'Local baseline retention plan failed' }
$cachePlan = $cacheText | ConvertFrom-Json
$baselineDirectory = Split-Path -Parent $docsCandidate.manifest
Assert-Pipeline ($cachePlan.protected -contains $baselineDirectory -and @($cachePlan.deletions | Where-Object path -eq $baselineDirectory).Count -eq 0) 'Cleanup lost pinned local baseline'
$checks.Add('pinned-local-retains-complete-baseline')
$baselineBytes = [IO.File]::ReadAllBytes($docsCandidate.manifest)
try {
    [IO.File]::AppendAllText($docsCandidate.manifest,' ')
    Assert-PipelineRejected { Read-BuildManifest $local.manifest -RequireVerification -AllowLocalVerification } 'Modified baseline manifest accepted'
} finally { [IO.File]::WriteAllBytes($docsCandidate.manifest,$baselineBytes) }
$baselineVerification = (Read-BuildManifest $docsCandidate.manifest).verification.path
$baselineReceiptBytes = [IO.File]::ReadAllBytes($baselineVerification)
try {
    $oldInventory = Get-Content -LiteralPath $baselineVerification -Raw | ConvertFrom-Json -AsHashtable
    $oldInventory.Remove('source_files')
    Write-BuildJson $baselineVerification $oldInventory
    $noInventoryManifest = Get-Content -LiteralPath $docsCandidate.manifest -Raw | ConvertFrom-Json -AsHashtable
    $noInventoryManifest.verification.sha256=Get-BuildFileHash $baselineVerification
    Write-BuildJson $docsCandidate.manifest $noInventoryManifest
    Assert-PipelineRejected { Assert-LocalVerificationBaseline $localSource.files $localManifest.tools 'local' 'debug' (Get-AgentRuntimePolicy) @{path=$docsCandidate.manifest;sha256=Get-BuildFileHash $docsCandidate.manifest} } 'Legacy baseline without inventory accepted'
} finally {
    [IO.File]::WriteAllBytes($docsCandidate.manifest,$baselineBytes)
    [IO.File]::WriteAllBytes($baselineVerification,$baselineReceiptBytes)
}
$checks.Add('local-baseline-input-tamper-legacy-and-chain-rejections')
& git -C $repository restore --staged --worktree -- frontend/input.txt
Remove-Item -LiteralPath (Join-Path $repository 'frontend/untracked.txt')
# A linked checkout uses a .git file; native Cargo must watch its real branch ref.
$linked=Join-Path $fixture 'linked checkout'
& git -C $repository worktree add -b fixture-linked $linked HEAD 2>&1 | Out-Host
[IO.Directory]::CreateDirectory((Join-Path $linked 'frontend/dist'))|Out-Null
Copy-Item (Join-Path $repository 'frontend/dist/index.html') (Join-Path $linked 'frontend/dist/index.html')
$toolEnv=Initialize-BuildToolchain
$previousTarget=[Environment]::GetEnvironmentVariable('CARGO_TARGET_DIR','Process')
try {
    $env:CARGO_TARGET_DIR=Join-Path $fixture 'git-watch-target'
    Invoke-BuildCommand 'cargo' @('build','--locked','--bin','himind-agent') $linked (Join-Path $fixture 'git-watch-first.log')
    [IO.File]::WriteAllText((Join-Path $linked 'README.md'),'new Git identity')
    & git -C $linked add README.md
    & git -C $linked -c user.name=HiMindFixture -c user.email=fixture@example.invalid commit -qm git-watch
    $newCommit=& git -C $linked rev-parse --short HEAD
    Invoke-BuildCommand 'cargo' @('build','--locked','--bin','himind-agent') $linked (Join-Path $fixture 'git-watch-second.log')
    Assert-Pipeline ((@(& (Join-Path $env:CARGO_TARGET_DIR 'debug/himind-agent.exe')) -join "`n").Contains($newCommit)) 'Linked branch commit remained stale in native Cargo output'
} finally {
    Exit-BuildEnvironment @{CARGO_TARGET_DIR=$previousTarget}
    Exit-BuildEnvironment $toolEnv
}
$checks.Add('native-cargo-linked-worktree-git-watch')
$quick = @()
1..20 | ForEach-Object {
    $quick += Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode quick -SkipIntegration
}
$slots = @(Get-ChildItem -LiteralPath (Join-Path $storage 'slots') -Directory)
Assert-Pipeline ($slots.Count -eq 2) 'Quick calls created unbounded target directories'
Assert-Pipeline (@($quick[-1].steps | Where-Object {$_.step -ne 'rust-check' -and $_.disposition -ne 'REUSED'}).Count -eq 0) 'Unchanged quick repeated install/build/tests'
$checkLog = Join-Path (Split-Path -Parent ($quick[-1].steps | Where-Object step -eq 'rust-check').path) 'rust-check.log'
Assert-Pipeline (-not (Select-String -LiteralPath $checkLog -Pattern 'Compiling |Checking ' -Quiet)) 'Unchanged quick compiled again'
# Dist corruption must be detected even when no source file changed.
[IO.File]::WriteAllText((Join-Path $repository 'frontend/dist/index.html'),'damaged dist')
$distRepair=Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode quick -SkipIntegration
Assert-Pipeline (($distRepair.steps|Where-Object step -eq 'frontend-build').disposition -eq 'EXECUTED') 'Unchanged quick reused damaged dist'
Assert-Pipeline ([IO.File]::ReadAllText((Join-Path $repository 'frontend/dist/index.html')).Contains('second interface')) 'Dist not repaired'
$checks.Add('unchanged-quick-dist-corruption-repaired')
[IO.Directory]::CreateDirectory((Join-Path $repository 'frontend/node_modules'))|Out-Null
[IO.File]::WriteAllText((Join-Path $repository 'frontend/node_modules/tampered'),'bad dependency')
$dependencyRepair=Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode quick -SkipIntegration
Assert-Pipeline (($dependencyRepair.steps|Where-Object step -eq 'frontend-dependencies').disposition -eq 'EXECUTED') 'Corrupted dependency reused'
Assert-Pipeline (-not(Test-Path (Join-Path $repository 'frontend/node_modules/tampered'))) 'npm ci did not restore dependencies'
$checks.Add('corrupt-dependency-tree-reinstalled')
$checks.Add('twenty-quick-calls-two-stable-slots')
$selectionEnvironment = Enter-BuildEnvironment $storage 'dev'
$selectionToolchain = Initialize-BuildToolchain
try {
Assert-PipelineRejected { Invoke-SelectedRustTests $repository (Join-Path $fixture 'zero-selection') 'missing-tests' 'no_such_test_867294' } 'Zero matching tests counted as passed'
} finally {
    Exit-BuildEnvironment $selectionToolchain
    Exit-BuildEnvironment $selectionEnvironment
}
$checks.Add('zero-matching-rust-filter-rejected')
$checkScript = Join-Path $repository 'frontend/check.cjs'
$originalCheck = [IO.File]::ReadAllBytes($checkScript)
$originalRust = [IO.File]::ReadAllBytes($rustInput)
try {
    [IO.File]::WriteAllText($checkScript, ([Text.Encoding]::UTF8.GetString($originalCheck) + "`nrequire('fs').appendFileSync('../src/main.rs', '\n// source changed during checks\n');"))
    $driftFailure = $null
    try { Invoke-AgentBuildPipeline -Repository $repository -BuildRoot $storage -Mode candidate } catch { $driftFailure = $_.Exception.Message }
    Assert-Pipeline ($driftFailure -like '*Source changed during operation*') "Expected source drift rejection: $driftFailure"
    $latest = Get-ChildItem -LiteralPath (Join-Path $storage 'evidence') -Directory | Sort-Object Name -Descending | Select-Object -First 1
    $failedResult = Get-Content -LiteralPath (Join-Path $latest.FullName 'result.json') -Raw | ConvertFrom-Json
    foreach ($step in @($failedResult.steps | Where-Object disposition -eq 'EXECUTED')) {
        $pointerPath = Join-Path $storage "state/$($step.step).json"
        Assert-Pipeline (-not (Test-Path -LiteralPath $pointerPath) -or (Get-Content -LiteralPath $pointerPath -Raw | ConvertFrom-Json).path -ne $step.path) 'Source drift left a reusable receipt from the failed run'
    }
    $dependencyPointer = Get-Content -LiteralPath (Join-Path $storage 'state/frontend-dependencies.json') -Raw | ConvertFrom-Json
    Assert-Pipeline (Test-Path -LiteralPath $dependencyPointer.path) 'Source drift removed earlier trusted evidence'
    $checks.Add('source-drift-invalidates-only-current-run-receipts')
} finally {
    [IO.File]::WriteAllBytes($checkScript, $originalCheck)
    [IO.File]::WriteAllBytes($rustInput, $originalRust)
}
$report = @{passed=$true;checks=$checks.ToArray();fixture=$fixture;cold=$cold;hot=$hot;rust=$rust;ui=$ui;docs=$docs;docs_candidate=$docsCandidate;affected_ui=$uiAffected;local=$local;quick_last=$quick[-1]}
Write-BuildJson (Join-Path $fixture 'report.json') $report
@{passed=$true;checks=$checks.ToArray();report=(Join-Path $fixture 'report.json')} | ConvertTo-Json -Depth 6

} finally { Exit-BuildEnvironment $previousKeys }
