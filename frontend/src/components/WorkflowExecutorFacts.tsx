import { useEffect, useState } from 'react';
import { agentApi, type WorkflowRunSnapshot } from '../services/agentApi';
import { BusyIndicator } from './BusyIndicator';

/** Original ledger facts only. Never promote a planned pin or event payload. */
export function WorkflowExecutorFacts({ snapshot }: { snapshot: WorkflowRunSnapshot }) {
  const steps = snapshot.run.steps.filter(step => step.runtime_provider);
  return <div className="workflow-executor-facts">
    {steps.length ? steps.map(step => {
      const record = snapshot.step_executors?.[step.step_id];
      const binding = record?.state === 'bound' && record.binding.instance.provider_id === step.runtime_provider ? record.binding : null;
      const initialized = binding && record?.state === 'bound' && record.protocol_initialized;
      const state = binding ? initialized ? '协议握手已记录' : '启动配置已解析'
        : record?.state === 'unbound' ? '未记录' : snapshot.step_executors == null ? '版本未提供' : '待核对';
      return <details className="workflow-executor-record" key={step.step_id}>
        <summary>{step.title || step.step_id} · {state}</summary>
        <dl>
          <div><dt>原运行</dt><dd><code>{snapshot.run.run_id}</code></dd></div>
          <div><dt>执行步骤</dt><dd><code>{step.step_id}</code></dd></div>
          <div><dt>执行器类型</dt><dd><code>{step.runtime_provider}</code></dd></div>
          {binding ? <>
            <div><dt>配置实例</dt><dd><code>{binding.instance.instance_id}</code></dd></div>
            <div><dt>执行方式</dt><dd>{binding.instance.execution_type === 'app_server' ? 'AppServer' : binding.instance.execution_type === 'acp' ? 'ACP' : 'CLI'}</dd></div>
            <div><dt>程序路径</dt><dd><code>{binding.instance.executable}</code></dd></div>
            <div><dt>配置来源</dt><dd>{binding.instance.configuration_source}</dd></div>
            <div><dt>填写的版本</dt><dd>{binding.version.configured || '未填写'}</dd></div>
            <div><dt>{binding.version.source === 'cli_version' ? '实测 CLI 版本' : '协议报告版本'}</dt><dd>{binding.version.reported_version || '未报告'}</dd></div>
            <div><dt>报告身份</dt><dd>{binding.version.reported_name || '未报告'}</dd></div>
            <div><dt>记录时间</dt><dd><time dateTime={binding.observed_at}>{new Date(binding.observed_at).toLocaleString('zh-CN', { hour12: false })}</time></dd></div>
            <div><dt>启动文件摘要</dt><dd><code>{binding.instance.executable_sha256}</code></dd></div>
            <div><dt>配置摘要</dt><dd><code>{binding.instance.configuration_sha256}</code></dd></div>
          </> : null}
        </dl>
        <p>{binding ? `${initialized ? '协议握手已记录' : '仅解析了启动配置，尚未记录协议握手'}；不据此推断认证、任务成功或当前进程存活。摘要仅覆盖启动文件。`
          : record?.state === 'unbound' ? '此步骤未记录具体实例；保留原历史，不按当前配置补绑。'
            : snapshot.step_executors == null ? '此版本未提供原运行的实例记录，无法核对具体程序。'
              : '原运行实例记录暂不可用，请重新读取后核对。'}</p>
      </details>;
    }) : <p>此运行未记录执行器步骤。</p>}
  </div>;
}

/** Read on user expansion, once per expansion/retry; no background polling. */
export function RunExecutorFacts({ runId, title }: { runId: string; title: string }) {
  const [open, setOpen] = useState(false);
  const [revision, setRevision] = useState(0);
  const [snapshot, setSnapshot] = useState<WorkflowRunSnapshot | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');
  useEffect(() => {
    if (!open) return;
    let active = true;
    setLoading(true); setError('');
    void agentApi.workflowRun(runId).then(value => {
      if (value.run.run_id !== runId) throw new Error('Original run mismatch');
      if (active) setSnapshot(value);
    }).catch(() => { if (active) { setSnapshot(null); setError('原运行实例记录读取失败，请重新读取后核对。'); } })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [open, runId, revision]);
  const current = snapshot?.run.run_id === runId ? snapshot : null;
  return <details className="workflow-executor-record" onToggle={event => setOpen(event.currentTarget.open)}>
    <summary>{title}</summary>
    <p>原运行：<code>{runId}</code></p>
    {open ? <div aria-busy={loading}>
      {loading ? <p role="status"><BusyIndicator size={12} />正在读取实例记录</p> : error ? <p role="status">{error}</p> : current ? <WorkflowExecutorFacts snapshot={current} /> : null}
      <button className="btn" type="button" disabled={loading} onClick={() => setRevision(value => value + 1)}>重新读取实例记录</button>
    </div> : null}
  </details>;
}
