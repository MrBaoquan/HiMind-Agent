import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { agentApi, type WorkflowCenterSnapshot, type WorkspaceRegistrySnapshot } from '../services/agentApi';
import type { MissionCatalog } from '../pages/useMissionCatalog';
import { projectResults, publicationCandidates, publicationSignature, type PublicationRead, type ResultLinksSnapshot } from './results';

export function useResultCatalog({ enabled, workflows, workflowError, workflowLoading = false, refreshWorkflows, missions, registry }: { enabled: boolean; workflows: WorkflowCenterSnapshot | null; workflowError: string; workflowLoading?: boolean; refreshWorkflows: () => Promise<unknown>; missions: MissionCatalog; registry: WorkspaceRegistrySnapshot | null }) {
  const [links, setLinks] = useState<ResultLinksSnapshot | null>(null);
  const [linkError, setLinkError] = useState(''); const [linkLoading, setLinkLoading] = useState(false);
  const [localRegistry, setLocalRegistry] = useState(registry); const [registryError, setRegistryError] = useState('');
  const registryRef = useRef(registry); registryRef.current = registry;
  const pending = useRef<Promise<void> | null>(null);
  const [publications, setPublications] = useState<Record<string, PublicationRead>>({});
  const publicationRef = useRef(publications); publicationRef.current = publications;
  const [publicationLoading, setPublicationLoading] = useState(false); const [publicationLimit, setPublicationLimit] = useState(32);
  // Requests from a superseded read still occupy slots until the owner replies.
  const slots = useRef({ active: 0, waiting: [] as (() => void)[] });
  const enterPublication = useCallback(async () => { if (slots.current.active < 4) slots.current.active++; else await new Promise<void>(resolve => slots.current.waiting.push(resolve)); }, []);
  const leavePublication = useCallback(() => { const next = slots.current.waiting.shift(); if (next) next(); else slots.current.active--; }, []);
  const [refreshRevision, setRefreshRevision] = useState(0); const lastForcedRevision = useRef(0);
  const candidates = publicationCandidates(missions.missions);
  const candidateRef = useRef(candidates); candidateRef.current = candidates;
  const candidateKey = candidates.map(mission => `${mission.mission_id}:${publicationSignature(mission)}`).sort().join('\n');
  const readLinks = useCallback(() => {
    if (pending.current) return pending.current;
    setLinkLoading(true);
    const promise = Promise.allSettled([agentApi.workResultLinks(), registryRef.current ? Promise.resolve(registryRef.current) : agentApi.workspaceRegistry()]).then(([result, projects]) => {
      if (result.status === 'fulfilled' && result.value.schema_version === 'work.result-links.v1' && Array.isArray(result.value.items)) { setLinks(result.value); setLinkError(''); }
      else setLinkError('会话交付引用读取失败，保留上次记录。');
      if (projects.status === 'fulfilled') { setLocalRegistry(projects.value); setRegistryError(''); }
      else setRegistryError('项目归属暂不可确认，仅显示已确认的范围。');
    }).finally(() => { pending.current = null; setLinkLoading(false); });
    pending.current = promise; return promise;
  }, []);
  useEffect(() => { if (enabled) void readLinks(); }, [enabled, readLinks]);
  useEffect(() => {
    if (!enabled) return;
    let stopped = false;
    const force = refreshRevision !== lastForcedRevision.current; lastForcedRevision.current = refreshRevision;
    const selected = candidateRef.current.slice(0, publicationLimit).filter(mission => force || publicationRef.current[mission.mission_id]?.signature !== publicationSignature(mission) || publicationRef.current[mission.mission_id]?.error);
    if (!selected.length) { setPublicationLoading(false); return; }
    setPublicationLoading(true); let index = 0;
    const worker = async () => {
      while (!stopped && index < selected.length) {
        const mission = selected[index++]; const signature = publicationSignature(mission);
        await enterPublication();
        if (stopped) { leavePublication(); return; }
        try {
          const value = await agentApi.missionScheduledDelivery(mission.mission_id);
          if (!stopped) setPublications(previous => ({ ...previous, [mission.mission_id]: { signature, value } }));
        } catch {
          if (!stopped) setPublications(previous => ({ ...previous, [mission.mission_id]: { signature, value: previous[mission.mission_id]?.value || null, error: '正式结果读取失败，保留上次记录。' } }));
        } finally { leavePublication(); }
      }
    };
    void Promise.all(Array.from({ length: Math.min(4, selected.length) }, worker)).finally(() => { if (!stopped) setPublicationLoading(false); });
    return () => { stopped = true; };
  }, [enabled, candidateKey, publicationLimit, refreshRevision, enterPublication, leavePublication]);
  const projects = registry || localRegistry;
  const items = useMemo(() => projectResults({ workflows, missions: missions.missions, links, publications, registry: projects, linksStale: Boolean(linkError), workflowsStale: Boolean(workflowError), missionsStale: Boolean(missions.error) }), [workflows, workflowError, missions.missions, missions.error, links, publications, projects, linkError]);
  const unreadPublications = candidates.filter(mission => publications[mission.mission_id]?.signature !== publicationSignature(mission)).length;
  const publicationErrors = candidates.filter(mission => publications[mission.mission_id]?.error).length;
  const issues = [workflowError, missions.error, linkError, registryError,
    !links && linkLoading ? '正在读取会话交付引用。' : links && !links.complete ? `会话交付引用已读取 ${links.items.length} / ${links.total} 项${links.unknown_links ? `，${links.unknown_links} 项来源无法确认` : ''}。` : '',
    (workflows?.runs.length || 0) >= 200 ? '运行来源仅包含最近 200 项记录。' : '', missions.missions.length >= 500 ? '任务来源仅包含最近 500 项记录。' : '',
    unreadPublications ? `${unreadPublications} 份正式结果状态尚未读取。` : '', publicationErrors ? `${publicationErrors} 份正式结果来源读取失败。` : '',
  ].filter(Boolean);
  const loading = linkLoading || publicationLoading || missions.loading || workflowLoading;
  const ready = Boolean(links || linkError) && !loading && candidates.slice(0, publicationLimit).every(mission => publications[mission.mission_id]?.signature === publicationSignature(mission));
  return { items, registry: projects, loading, ready, issues,
    hasMorePublications: candidates.length > publicationLimit, loadMorePublications: () => setPublicationLimit(value => value + 32),
    refresh: () => { setRefreshRevision(value => value + 1); return Promise.all([readLinks(), missions.refresh(), refreshWorkflows()]); } };
}
