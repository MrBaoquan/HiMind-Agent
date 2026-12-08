$ErrorActionPreference='Stop'
$desktop='G:/HiMindAgentBuilds/conversation-native-extensions/desktop'
$source=Join-Path $desktop 'package/workflows/daily-work-log'
$target=Join-Path $desktop 'package/workflows/daily-work-log-report-acceptance'
if (Test-Path -LiteralPath $target) { throw 'Acceptance derivative exists' }
Copy-Item -LiteralPath $source -Destination $target -Recurse
$manifestPath=Join-Path $target 'workflow.json'
$manifest=Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json -AsHashtable -Depth 100
$manifest.id='com.himind.workflow.daily-work-log-report-acceptance'
$manifest.name='每日工作日志（日报验收）'
$manifest.release_notes='隔离验收使用原Workflow的日报步骤和产物，输入来自已保存且经人工审阅的测试日志。'
$manifest.entrypoints=@(@{id='report';at_step='WL-REPORT';label='只生成日报';requires=@()})
$manifest.default_entrypoint='report'
$manifest.exits=@($manifest.exits[-1])
$manifest.default_exitpoint='reported'
$manifest.capabilities=@('work-log.report.render')
$manifest.dependencies.runtimes=@()
$manifest.supported_runtimes=@()
$manifest.steps=@($manifest.steps[-1])
$manifest.steps[0].depends_on=@()
$manifest.steps[0].input.Remove('narrative_step')
$manifest.artifacts=@($manifest.artifacts[-1])
ConvertTo-Json -Depth 100 -InputObject $manifest | Set-Content -LiteralPath $manifestPath -Encoding utf8
$viewPath=Join-Path $target 'ui/workflow-view.json'
$view=Get-Content -LiteralPath $viewPath -Raw | ConvertFrom-Json -AsHashtable -Depth 100
$view.title=$manifest.name
$view.sections[0].fields=@($view.sections[0].fields[0])
$view.actions=@('report')
ConvertTo-Json -Depth 100 -InputObject $view | Set-Content -LiteralPath $viewPath -Encoding utf8
$env:HIMIND_AGENT_HOME=Join-Path $desktop 'agent-home'
$env:HIMIND_AGENT_PROFILE='conversation-native-extensions'
$env:HIMIND_AGENT_ALLOW_PARALLEL_INSTANCE='1'
$env:TEMP=Join-Path $desktop 'temp'
$env:TMP=$env:TEMP
$executable=Join-Path $desktop 'app/himind-agent.exe'
$receipt=Join-Path (Get-Location).Path '.himind/long-tasks/conversation-native-extensions/evidence/workflow-report-package.txt'
"Derivative of dd0685727a6ffb8a1138b18f46062decd2331e28, daily-work-log v0.10.7. Reuses WL-REPORT capability and package artifact. Removes graph dependencies and AI narrative input." | Set-Content -LiteralPath $receipt
"pwsh -NoProfile -File $PSCommandPath" | Add-Content -LiteralPath $receipt
Get-FileHash -LiteralPath $manifestPath,(Join-Path $target 'artifacts/work-log-report.schema.json') | Format-List | Out-String | Add-Content -LiteralPath $receipt
"$executable workflow install $target" | Add-Content -LiteralPath $receipt
$child=Start-Process -FilePath $executable -ArgumentList @('workflow','install',$target) -WorkingDirectory (Join-Path $desktop 'workspace') -WindowStyle Hidden -PassThru -Wait -RedirectStandardOutput "$receipt.stdout" -RedirectStandardError "$receipt.stderr"
Get-Content "$receipt.stdout","$receipt.stderr" | Add-Content -LiteralPath $receipt
"Exit code $($child.ExitCode)" | Add-Content -LiteralPath $receipt
exit $child.ExitCode
