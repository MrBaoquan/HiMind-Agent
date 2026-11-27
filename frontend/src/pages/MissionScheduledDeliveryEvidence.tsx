import { useEffect, useState } from 'react';
import {
  agentApi,
  type MissionScheduledDelivery,
  type MissionScheduledDeliveryArtifact,
  type MissionScheduledDeliveryArtifactRef,
} from '../services/agentApi';
import { formatError } from '../types';

type DeliveryLoad = { state: 'loading' } | { state: 'error'; message: string }
  | { state: 'loaded'; delivery: MissionScheduledDelivery };

const occurrenceLabels: Record<string, string> = {
  pending: '等待启动',
  dispatching: '正在派发',
  created: '已创建任务',
  awaiting_confirmation: '等待确认',
  running: '正在执行',
  waiting: '等待处理',
  completed: '已完成',
  failed: '失败',
  skipped: '已跳过',
  canceled: '已取消',
  missed: '已错过',
};

const notificationLabels = {
  pending: '等待发送',
  dispatching: '正在交给通知通道',
  handed_off: '已交给通知通道',
  uncertain: '发送结果待核对',
  superseded: '已由新状态替代',
};

const notificationStatusLabels = {
  candidate_ready: '候选已就绪',
  needs_attention: '需要处理',
  failed: '任务失败',
  skipped: '本次触发已跳过',
  canceled: '任务已取消',
};

function PublishedArtifact({ artifact, missionId, occurrenceId }: {
  artifact: MissionScheduledDeliveryArtifactRef; missionId: string; occurrenceId: string;
}) {
  const label = artifact.kind === 'scheduled_diff' ? '已发布差异（Diff）' : '检查点产物';
  const [preview, setPreview] = useState<MissionScheduledDeliveryArtifact | null>(null);
  const [isReading, setIsReading] = useState(false);
  const [error, setError] = useState('');

  async function readArtifact() {
    setIsReading(true);
    setError('');
    try {
      const result = await agentApi.readMissionScheduledDeliveryArtifact(missionId, occurrenceId, artifact.artifact_id);
      if (result.artifact_id !== artifact.artifact_id || result.sha256 !== artifact.sha256) {
        throw new Error('产物与已发布引用不匹配');
      }
      setPreview(result);
    } catch (cause) {
      setError(formatError(cause, '无法读取已发布产物'));
    } finally {
      setIsReading(false);
    }
  }

  return <details className="mission-evidence-history mission-published-artifact">
    <summary>{label} · {artifact.size_bytes.toLocaleString()} 字节</summary>
    <article className="mission-attempt-evidence">
      <dl>
        <div><dt>产物 ID</dt><dd><code>{artifact.artifact_id}</code></dd></div>
        <div><dt>产物 SHA-256</dt><dd><code>{artifact.sha256}</code></dd></div>
      </dl>
      {preview ? <>
        {preview.truncated ? <p>这里只预览产物的开头。</p> : null}
        {preview.text ? <pre aria-label={label}>{preview.text}</pre> : <p>此产物没有文本内容。</p>}
      </> : <button type="button" className="btn" disabled={isReading} onClick={() => void readArtifact()}>
        {isReading ? '正在读取产物' : error ? '重试读取产物' : `查看${label}`}
      </button>}
      {error ? <p className="error" role="alert">{error}</p> : null}
    </article>
  </details>;
}

function OccurrenceNotification({ delivery }: { delivery: MissionScheduledDelivery }) {
  const notification = delivery.notification;
  if (!notification) return <div><dt>通知</dt><dd>尚无通知记录</dd></div>;

  const bound = Boolean(delivery.result_state === 'available' && delivery.result_sha256
    && delivery.result_sha256 === notification.result_sha256);
  const delivered = notification.channels_delivered ?? 0;
  const failed = notification.channels_failed ?? 0;
  return <div>
    <dt>通知</dt>
    <dd>{notificationLabels[notification.state]} · {notificationStatusLabels[notification.status]}</dd>
    {delivered > 0 || failed > 0 ? <dd>通道报告送达 {delivered} 个，失败 {failed} 个</dd> : null}
    {notification.state === 'handed_off' && delivered === 0 ? <dd>尚无送达回执</dd> : null}
    {delivery.result_state === 'available' ? <dd>{bound ? '已关联本次发布结果' : '与本次发布结果的关联未确认'}</dd> : null}
    {notification.attempt_id ? <dd>通知尝试 <code>{notification.attempt_id}</code></dd> : null}
  </div>;
}

export function MissionScheduledDeliveryEvidence({ missionId, occurrenceId }: {
  missionId: string; occurrenceId: string;
}) {
  const [load, setLoad] = useState<DeliveryLoad>({ state: 'loading' });
  const [refresh, setRefresh] = useState(0);

  useEffect(() => {
    let active = true;
    let inFlight = false;

    async function readDelivery() {
      if (inFlight) return;
      inFlight = true;
      try {
        const delivery = await agentApi.missionScheduledDelivery(missionId);
        if (!active) return;
        if (!delivery || delivery.mission_id !== missionId || delivery.occurrence_id !== occurrenceId) {
          setLoad({ state: 'error', message: '未找到与当前任务匹配的定时触发记录。' });
        } else if (delivery.result_state === 'available' && !delivery.result_refs) {
          setLoad({ state: 'error', message: '本次发布缺少结果引用。' });
        } else {
          setLoad({ state: 'loaded', delivery });
        }
      } catch (cause) {
        if (active) setLoad({ state: 'error', message: formatError(cause, '定时交付读取失败') });
      } finally {
        inFlight = false;
      }
    }

    void readDelivery();
    const timer = window.setInterval(() => {
      if (document.visibilityState !== 'hidden') void readDelivery();
    }, 5000);
    return () => { active = false; window.clearInterval(timer); };
  }, [missionId, occurrenceId, refresh]);

  const delivery = load.state === 'loaded' ? load.delivery : null;
  const refs = delivery?.result_state === 'available' ? delivery.result_refs : null;
  const publicationLabel = delivery?.result_state === 'available' ? '已发布'
    : delivery?.result_state === 'publication_pending' ? '等待发布'
      : delivery?.reason_code === 'publication_needs_attention' ? '发布需要处理' : '无可用发布结果';
  return <section className="mission-detail-panel mission-evidence-record" aria-label="定时触发与发布">
    <h3>定时触发与发布</h3>
    <dl className="task-facts">
      <div><dt>触发 ID</dt><dd><code>{occurrenceId}</code></dd></div>
      <div><dt>协作任务 ID</dt><dd><code>{missionId}</code></dd></div>
      {delivery ? <>
        <div><dt>触发状态</dt><dd>{occurrenceLabels[delivery.occurrence_status ?? ''] ?? '状态待核对'}</dd></div>
        <div><dt>结果发布</dt><dd>{publicationLabel}</dd></div>
        <OccurrenceNotification delivery={delivery}/>
        {refs ? <div>
          <dt>检查点</dt>
          <dd><code>{refs.checkpoint.checkpoint_id}</code></dd>
          <dd>基线 <code>{refs.checkpoint.baseline_head}</code></dd>
          <dd>候选树 <code>{refs.checkpoint.tree_digest}</code></dd>
        </div> : null}
      </> : null}
    </dl>
    {load.state === 'loading' ? <p role="status">正在读取定时交付</p> : null}
    {load.state === 'error' ? <div>
      <p className="error" role="alert">{load.message}</p>
      <button type="button" className="btn" onClick={() => {
        setLoad({ state: 'loading' });
        setRefresh(value => value + 1);
      }}>重新读取定时交付</button>
    </div> : null}
    {refs?.artifacts.map(artifact => <PublishedArtifact
      key={JSON.stringify([artifact.artifact_id, artifact.sha256])}
      artifact={artifact}
      missionId={missionId}
      occurrenceId={occurrenceId}
    />)}
  </section>;
}
