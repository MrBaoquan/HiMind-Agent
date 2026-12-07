$ErrorActionPreference='Stop'
$desktop='G:/HiMindAgentBuilds/conversation-native-extensions/desktop'
$source=Join-Path $desktop 'package/workflows/daily-work-log'
$target=Join-Path $desktop 'package/workflows/daily-work-log-collect-acceptance'
if (Test-Path -LiteralPath $target) { throw 'Acceptance derivative exists' }
Copy-Item -LiteralPath $source -Destination $target -Recurse
$manifestPath=Join-Path $target 'workflow.json'
$manifest=Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json -AsHashtable -Depth 100
$manifest.id='com.himind.workflow.daily-work-log-collect-acceptance'
$manifest.name='每日工作日志（采集验收）'
$manifest.release_notes='隔离验收，复用每日工作日志原包的采集步骤、输入和素材摘要输出。'
$manifest.entrypoints=@($manifest.entrypoints[0])
$manifest.exits=@($manifest.exits[0])
$manifest.default_exitpoint='collected'
$manifest.capabilities=@('work-log.material.collect')
$manifest.dependencies.runtimes=@()
$manifest.supported_runtimes=@()
$manifest.steps=@($manifest.steps[0])
$manifest.artifacts=@($manifest.artifacts[0])
ConvertTo-Json -Depth 100 -InputObject $manifest | Set-Content -LiteralPath $manifestPath -Encoding utf8
$viewPath=Join-Path $target 'ui/workflow-view.json'
$view=Get-Content -LiteralPath $viewPath -Raw | ConvertFrom-Json -AsHashtable -Depth 100
$view.title=$manifest.name
$view.actions=@('collect')
ConvertTo-Json -Depth 100 -InputObject $view | Set-Content -LiteralPath $viewPath -Encoding utf8
$env:HIMIND_AGENT_HOME=Join-Path $desktop 'agent-home'
$env:HIMIND_AGENT_PROFILE='conversation-native-extensions'
$env:HIMIND_AGENT_ALLOW_PARALLEL_INSTANCE='1'
$env:TEMP=Join-Path $desktop 'temp'
$env:TMP=$env:TEMP
$executable=Join-Path $desktop 'app/himind-agent.exe'
$receipt=Join-Path (Get-Location).Path '.himind/long-tasks/conversation-native-extensions/evidence/workflow-collect-package.txt'
"Read-only derivative of dd0685727a6ffb8a1138b18f46062decd2331e28, daily-work-log v0.10.7. Copied WL-COLLECT and its schema unmodified." | Set-Content -LiteralPath $receipt
"pwsh -NoProfile -File $PSCommandPath" | Add-Content -LiteralPath $receipt
Get-FileHash -LiteralPath $manifestPath,(Join-Path $target 'artifacts/session-digest.schema.json') | Format-List | Out-String | Add-Content -LiteralPath $receipt
"$executable workflow install $target" | Add-Content -LiteralPath $receipt
$child=Start-Process -FilePath $executable -ArgumentList @('workflow','install',$target) -WorkingDirectory (Join-Path $desktop 'workspace') -WindowStyle Hidden -PassThru -Wait -RedirectStandardOutput "$receipt.stdout" -RedirectStandardError "$receipt.stderr"
Get-Content "$receipt.stdout","$receipt.stderr" | Add-Content -LiteralPath $receipt
"Exit code $($child.ExitCode)" | Add-Content -LiteralPath $receipt
exit $child.ExitCode
