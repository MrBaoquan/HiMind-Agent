import { useEffect, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import { managedSessions, type ManagedConversationUsage, type ManagedTokenUsage } from '../services/managedSessions';

function TokenRows({ usage }: { usage: ManagedTokenUsage }) {
  return <>
    <div><dt>输入</dt><dd>{usage.input.toLocaleString()}</dd></div>
    <div><dt>输出</dt><dd>{usage.output.toLocaleString()}</dd></div>
    {usage.cache_read != null ? <div><dt>其中缓存读取</dt><dd>{usage.cache_read.toLocaleString()}</dd></div> : null}
    {usage.cache_write != null && usage.cache_write > 0
      ? <div><dt>其中缓存写入</dt><dd>{usage.cache_write.toLocaleString()}</dd></div> : null}
    {usage.reasoning != null && usage.reasoning > 0
      ? <div><dt>其中推理</dt><dd>{usage.reasoning.toLocaleString()}</dd></div> : null}
  </>;
}

export function ConversationUsage({ session, refresh }: { session: string; refresh: string }) {
  const [snapshot, setSnapshot] = useState<ManagedConversationUsage>();
  const [failed, setFailed] = useState(false);
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    let stale = false;
    setFailed(false);
    void managedSessions.conversationUsage(session).then(value => {
      if (!stale) setSnapshot(value);
    }, () => {
      if (!stale) setFailed(true);
    });
    return () => { stale = true; };
  }, [session, refresh, retry]);

  const context = snapshot?.context;
  const turn = snapshot?.tokens.turn;
  const cumulative = snapshot?.tokens.session;
  const first = snapshot?.performance?.latest_first_output;
  const latest = snapshot?.performance?.latest_speed;
  const average = snapshot?.performance?.average_speed;
  const speed = (value: number) => `${value.toLocaleString(undefined, { maximumFractionDigits: 1 })} tok/s`;
  return <section className="conversation-usage" aria-label="会话用量">
    <dl className="conversation-usage-facts">
      <div><dt>上下文占用</dt><dd>{context
        ? `${context.used_tokens.toLocaleString()}${context.window_tokens ? ` / ${context.window_tokens.toLocaleString()}` : ''}`
        : '—'}</dd></div>
    </dl>
    {turn ? <section aria-label="本轮 Token">
      <h4>本轮 Token</h4><dl className="conversation-usage-facts"><TokenRows usage={turn} /></dl>
    </section> : null}
    {cumulative ? <section aria-label="会话已记录 Token">
      <h4>会话已记录 Token</h4><dl className="conversation-usage-facts"><TokenRows usage={cumulative} /></dl>
      <small>Codex · {cumulative.requests} 次响应</small>
    </section> : snapshot ? <small>暂无可归属的模型用量</small> : null}
    {first || latest || average ? <section aria-label="输出性能">
      <h4>输出性能</h4>
      <dl className="conversation-usage-facts">
        {first ? <div title={first.model}><dt>最近首段正文</dt><dd>{first.ms.toLocaleString()} ms</dd></div> : null}
        {latest ? <div title={latest.model}><dt>最近输出速度</dt><dd>{speed(latest.tps)}</dd></div> : null}
        {average ? <div><dt>会话加权平均</dt><dd>{speed(average.tps)}</dd></div> : null}
      </dl>
      <small>Codex · 网关流式观测{average ? ` · ${average.samples} 个速度样本` : ''}</small>
      {first || latest ? <small title="首段从网关发起上游请求计时。速度基于首段到最后一段正文的流式区间。">
        {[first?.model, latest?.model].filter((model, index, models) => model && models.indexOf(model) === index).join(' · ')}
      </small> : null}
    </section> : null}
    {failed ? <button type="button" className="conversation-toolbar-option" onClick={() => setRetry(value => value + 1)}>
      重新读取用量 <RefreshCw size={13} aria-hidden="true" />
    </button> : null}
  </section>;
}
