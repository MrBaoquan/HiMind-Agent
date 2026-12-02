import { useEffect, useState } from 'react';
import { FolderOpen, HardDriveDownload, PackagePlus, RefreshCw, ShieldCheck, Trash2 } from 'lucide-react';
import { agentApi, type AgentEnvironmentDeclaration, type AgentEnvironmentMigrateResult, type AgentEnvironmentStatus } from '../services/agentApi';
import { BusyIndicator } from '../components/BusyIndicator';
import { useConfirm } from '../components/ConfirmDialog';
import { Pill } from '../components/Common';

/**
 * 数据与诊断 → 运行环境。
 *
 * 这一屏回答三件事：插件要的工具现在从哪来、缺的怎么补、这些文件放在哪（以及能不能换地方）。
 * 安装与校验都由宿主进程完成，界面只负责展示判定结果和发起动作。
 */
export function EnvironmentPage() {
  const confirm = useConfirm();
  const [status, setStatus] = useState<AgentEnvironmentStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState('');
  const [feedback, setFeedback] = useState('');
  const [plan, setPlan] = useState<AgentEnvironmentMigrateResult | null>(null);

  useEffect(() => {
    let alive = true;
    agentApi.environmentStatus()
      .then(result => { if (alive) setStatus(result); })
      .catch(error => { if (alive) setFeedback(`读取运行环境失败：${failureText(error)}`); })
      .finally(() => { if (alive) setLoading(false); });
    return () => { alive = false; };
  }, []);

  async function reload() {
    setBusy('reload');
    try {
      setStatus(await agentApi.environmentStatus());
    } catch (error) {
      setFeedback(`读取运行环境失败：${failureText(error)}`);
    } finally {
      setBusy('');
    }
  }

  async function install(pluginId: string, environmentId: string) {
    setBusy(`install:${environmentId}`);
    setFeedback('');
    try {
      const result = await agentApi.installEnvironment(pluginId, environmentId);
      await reload();
      if (result.state === 'satisfied') {
        setFeedback(`${environmentId} 已就绪，无需重复安装。`);
      } else {
        setFeedback(`${environmentId} 已安装到 ${result.installed?.directory ?? '托管目录'}。`);
      }    } catch (error) {
      setFeedback(`安装 ${environmentId} 失败：${failureText(error)}`);
    } finally {
      setBusy('');
    }
  }

  async function verify(id: string) {
    setBusy(`verify:${id}`);
    setFeedback('');
    try {
      const result = await agentApi.verifyEnvironment(id);
      const bad = result.entries.filter(entry => entry.state === 'corrupt');
      await reload();
      setFeedback(bad.length === 0
        ? `${id} 校验通过：${result.entries.length} 个版本的文件都与安装记录一致。`
        : `${id} 有 ${bad.length} 个版本被改动：${bad.map(entry => entry.version).join('、')}`);
    } catch (error) {
      setFeedback(`校验 ${id} 失败：${failureText(error)}`);
    } finally {
      setBusy('');
    }
  }

  async function remove(id: string, version: string) {
    const accepted = await confirm({
      title: `移除 ${id} ${version}？`,
      description: '只删这一个版本。仍被插件声明时会拒绝。',
      confirmText: '移除',
    });
    if (!accepted) return;
    setBusy(`remove:${id}`);
    setFeedback('');
    try {
      await agentApi.removeEnvironment(id, version);
      await reload();
      setFeedback(`已移除 ${id} ${version}。`);
    } catch (error) {
      setFeedback(`移除失败：${failureText(error)}`);
    } finally {
      setBusy('');
    }
  }

  async function chooseRoot() {
    setBusy('root');
    setFeedback('');
    try {
      const picked = await agentApi.pickStorageLocation();
      if (picked.canceled) return;
      const planned = await agentApi.migrateEnvironmentRoot(picked.path, true);
      if (planned.state === 'planned' && planned.blocker) {
        setFeedback(`这个位置不能用：${planned.blocker}`);
        return;
      }
      setPlan(planned);
    } catch (error) {
      setFeedback(`无法预检目标位置：${failureText(error)}`);
    } finally {
      setBusy('');
    }
  }

  async function migrate() {
    if (!plan?.target) return;
    const accepted = await confirm({
      title: '迁移运行环境？',
      description: '复制并逐文件校验后切换环境根，旧目录保留。',
      confirmText: '开始迁移',
    });
    if (!accepted) return;
    setBusy('migrate');
    setFeedback('');
    try {
      const result = await agentApi.migrateEnvironmentRoot(plan.target);
      setPlan(null);
      await reload();
      setFeedback(`已迁移到 ${result.target ?? plan.target}，旧目录保留。`);
    } catch (error) {
      setFeedback(`迁移失败：${failureText(error)}`);
    } finally {
      setBusy('');
    }
  }

  if (loading) {
    return <div className="page-loading"><BusyIndicator size={15} />正在检查运行环境</div>;
  }
  if (!status) {
    return <section className="card settings-section"><div className="card-body"><div className="inline-feedback visible" role="status">{feedback || '读取运行环境失败。'}</div></div></section>;
  }

  const rootLabel = status.root.source === 'default'
    ? '默认位置'
    : status.root.source === 'pointer'
      ? '已更换'
      : status.root.source === 'environment'
        ? '环境变量指定'
        : '启动参数指定';

  return <div className="environment-page">
    <section className="card settings-section">
      <div className="card-header"><span>环境位置</span><Pill kind={status.root.source === 'default' ? 'neutral' : 'success'}>{rootLabel}</Pill></div>
      <div className="storage-summary">
        <div className="storage-row"><div className="label-text">当前目录</div><div className="setting-control label-desc" title={status.root.path}>{status.root.path}</div></div>
        {status.root.previous ? <div className="storage-row"><div className="label-text">旧目录</div><div className="setting-control label-desc" title={status.root.previous}>{status.root.previous}</div></div> : null}
      </div>
      <div className="card-body storage-toolbar">
        <div className="actions-row">
          <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void agentApi.openFolder(status.root.path)}>
            <FolderOpen size={15} />打开目录
          </button>
          <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void chooseRoot()}>
            {busy === 'root' ? <BusyIndicator size={15} /> : <HardDriveDownload size={15} />}更换位置
          </button>
          <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void reload()}>
            {busy === 'reload' ? <BusyIndicator size={15} /> : <RefreshCw size={15} />}重新检查
          </button>
        </div>
      </div>
      {plan ? <div className="card-body storage-pending">
        <div className="label-text">迁移到 {plan.target}</div>
        <div className="label-desc">将复制 {formatBytes(plan.bytes ?? 0)}（{plan.files ?? 0} 个文件），逐文件校验后切换环境根。</div>
        <div className="actions-row">
          <button type="button" className="btn btn-primary" disabled={Boolean(busy)} onClick={() => void migrate()}>
            {busy === 'migrate' ? <BusyIndicator size={15} /> : <HardDriveDownload size={15} />}开始迁移
          </button>
          <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => setPlan(null)}>取消</button>
        </div>
      </div> : null}
      {feedback ? <div className="card-body"><div className="inline-feedback visible" role="status">{feedback}</div></div> : null}
    </section>

    {status.missing.length > 0 ? <section className="card settings-section">
      <div className="card-header"><span>缺失的工具</span><Pill kind="warn">{status.missing.length} 项</Pill></div>
      <div className="card-body setting-list">
        {status.missing.map(item => {
          const owner = installSource(status, item.id);
          return <div className="setting-row" key={item.id}>
            <div>
              <div className="label-text">{item.id}</div>
              <div className="label-desc">需要 {item.constraint || '任意版本'}；使用方：{item.required_by.join('、') || '未声明'}</div>
            </div>
            <div className="setting-control actions-row">
              {owner ? <button type="button" className="btn btn-primary" disabled={Boolean(busy)} onClick={() => void install(owner.pluginId, owner.declaration.id)}>
                {busy === `install:${item.id}` ? <BusyIndicator size={15} /> : <PackagePlus size={15} />}安装 {owner.declaration.source?.version || ''}
              </button> : <span className="label-desc">没有携带来源，请手动安装到系统 PATH</span>}
            </div>
          </div>;
        })}
      </div>
    </section> : null}

    <section className="card settings-section">
      <div className="card-header"><span>已解析的工具</span><Pill kind={status.tools.length > 0 ? 'success' : 'neutral'}>{status.tools.length} 项</Pill></div>
      {status.tools.length === 0
        ? <div className="card-body"><div className="label-desc">暂无插件声明运行环境。</div></div>
        : <div className="card-body setting-list">
          {status.tools.map(tool => <div className="setting-row" key={tool.id}>
            <div>
              <div className="label-text">{tool.id} <span className="label-desc">{tool.version || '版本未知'}</span></div>
              <div className="label-desc" title={tool.path}>{sourceLabel(tool.source)}{tool.store_version ? ` · ${tool.store_version}` : ''} · {tool.path}</div>
            </div>
            <div className="setting-control actions-row">
              {tool.source === 'store' ? <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void verify(tool.id)}>
                {busy === `verify:${tool.id}` ? <BusyIndicator size={15} /> : <ShieldCheck size={15} />}校验
              </button> : null}
              {tool.source === 'store' && tool.store_version ? <button type="button" className="btn btn-danger-quiet" disabled={Boolean(busy)} onClick={() => void remove(tool.id, tool.store_version!)}>
                {busy === `remove:${tool.id}` ? <BusyIndicator size={15} /> : <Trash2 size={15} />}移除
              </button> : null}
            </div>
          </div>)}
        </div>}
    </section>

    <section className="card settings-section">
      <div className="card-header">使用方</div>
      <div className="card-body setting-list">
        {status.plugins.filter(plugin => plugin.environment.length > 0).map(plugin => <div className="setting-row" key={plugin.id}>
          <div>
            <div className="label-text">{plugin.name || plugin.id}</div>
            <div className="label-desc">{plugin.environment.map(item => `${item.id} ${item.constraint ?? ''}`.trim()).join('、')}</div>
          </div>
        </div>)}
        {status.plugins.every(plugin => plugin.environment.length === 0) ? <div className="label-desc">还没有插件声明运行环境。</div> : null}
      </div>
    </section>
  </div>;
}

function installSource(status: AgentEnvironmentStatus, id: string): { pluginId: string; declaration: AgentEnvironmentDeclaration } | null {
  for (const plugin of status.plugins) {
    for (const declaration of plugin.environment) {
      if (declaration.id === id && declaration.source) {
        return { pluginId: plugin.id, declaration };
      }
    }
  }
  return null;
}

function sourceLabel(source: string): string {
  if (source === 'store') return '托管';
  if (source === 'path') return '系统 PATH';
  if (source === 'external') return '外部应用';
  return source;
}

function formatBytes(bytes: number): string {
  if (!bytes) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit += 1; }
  return `${value >= 10 || unit === 0 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

function failureText(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === 'string') return error;
  return '未知错误';
}
