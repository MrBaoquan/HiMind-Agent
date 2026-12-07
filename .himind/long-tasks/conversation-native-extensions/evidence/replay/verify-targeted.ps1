$workspace = (Get-Location).Path
$buildRoot = 'G:/HiMindAgentBuilds/conversation-native-extensions'
$evidence = Join-Path $workspace '.himind/long-tasks/conversation-native-extensions/evidence'
. (Join-Path $workspace 'scripts/build-support.ps1')
$buildLock = Enter-BuildLock $buildRoot
$previous = Enter-BuildEnvironment $buildRoot dev
try {
    $env:HIMIND_BUILD_CHANNEL = 'local'
    $env:HIMIND_BUILD_COMMIT = (git rev-parse HEAD).Trim()
    $env:CARGO_BUILD_JOBS = '6'
    $diffIdentity = (git diff --binary HEAD | git hash-object --stdin).Trim()
    $sourceHashes = (git ls-files --modified --others --exclude-standard | ForEach-Object { "$_ $((Get-FileHash -LiteralPath $_).Hash)" })
    $sourceHashes | Set-Content -LiteralPath (Join-Path $evidence 'frozen-source-hashes.txt')
    $log = Join-Path $evidence 'desktop-build-final.txt'
    "Directory $workspace`nInput diff hash $diffIdentity`ncargo build --locked --bin himind-agent --bin himind-agent-mcp" | Set-Content -LiteralPath $log
    $watch = [Diagnostics.Stopwatch]::StartNew()
    & cargo build --locked --bin himind-agent --bin himind-agent-mcp *>> $log
    $exitCode=$LASTEXITCODE
    "Exit code $exitCode | elapsed $($watch.Elapsed)" | Add-Content -LiteralPath $log
    $log = Join-Path $evidence 'rust-targeted-final.txt'
    "Directory $workspace`nInput diff hash $diffIdentity`ncargo test --locked --bin himind-agent --no-run" | Set-Content -LiteralPath $log
    $watch.Restart()
    $testCargoJson = Join-Path $buildRoot 'desktop/test-compile.jsonl'
    & cargo test --locked --bin himind-agent --no-run --message-format=json > $testCargoJson 2>> $log
    $exitCode=$LASTEXITCODE
    "Exit code $exitCode | elapsed $($watch.Elapsed)" | Add-Content -LiteralPath $log
    if ($exitCode -ne 0) { exit $exitCode }
    $unitExe = (Get-Content -LiteralPath $testCargoJson | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'himind-agent' -and $_.profile.test -and $_.executable } | Select-Object -Last 1).executable
    if (!$unitExe) { throw 'Agent test executable missing' }
    $filters = @('session_service::conversation_skills::tests::','session_service::runtime::codex::tests::native_adapter_preserves_two_turns','session_service::runtime::codex_events::tests::','session_service::runtime::claude::tests::','session_service::requests::tests::','session_service::workflow_artifacts::tests::','app::personal_im_chat::tests::','skill::codex::tests::','approval::policy::tests::','capability::service::tests::')
    $failed=$false
    foreach ($filter in $filters) {
        $matches = @(& $unitExe $filter --list | Where-Object { $_ -match ': test$' }).Count
        if (!$matches) { "zero tests for $filter" | Add-Content -LiteralPath $log; continue }
        $watch.Restart()
        "$unitExe $filter --test-threads=1 ($matches matched)" | Add-Content -LiteralPath $log
        & $unitExe $filter --test-threads=1 *>> $log
        $exitCode=$LASTEXITCODE
        "Exit code $exitCode | elapsed $($watch.Elapsed)" | Add-Content -LiteralPath $log
        if ($exitCode -ne 0) { $failed=$true }
    }
    if ($failed) { exit 1 }
} finally {
    Exit-BuildEnvironment $previous
    $buildLock.Dispose()
}
