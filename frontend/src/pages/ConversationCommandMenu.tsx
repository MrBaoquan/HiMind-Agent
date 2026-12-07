import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type MouseEvent } from 'react';
import { BookOpen, ChartPie, FileText, Minimize2, RefreshCw, ScanLine, Shield, SlidersHorizontal, Terminal } from 'lucide-react';
import { managedSessions, type ManagedAcpCommand, type ManagedNativeCommand, type ManagedSkill, type SkillCatalogScope } from '../services/managedSessions';

const actions = [
  { id: 'model', label: '选择模型', description: '打开模型选择器', icon: SlidersHorizontal },
  { id: 'permissions', label: '权限', description: '查看或选择对话权限', icon: Shield },
  { id: 'executor', label: '执行器', description: '选择对话执行器', icon: ScanLine },
  { id: 'skills', label: '技能', description: '浏览当前对话可用的技能', icon: BookOpen },
] as const;
type ActionId = (typeof actions)[number]['id'];
type Action = { id: ActionId | 'snippets' | 'document'; label: string; description: string; icon: typeof FileText };
const nativeActions = {
  context: { label: '查看上下文', description: 'Codex · 查看最近报告的上下文用量', icon: ChartPie },
  compact: { label: '压缩上下文', description: 'Codex · 会话空闲时压缩上下文', icon: Minimize2 },
} satisfies Record<ManagedNativeCommand, { label: string; description: string; icon: typeof ChartPie }>;
type Trigger = { kind: 'action' | 'file' | 'skill'; start: number; end: number; query: string; whole?: boolean };
type Candidate = { type: 'action'; action: Action } | { type: 'native'; command: ManagedNativeCommand } | { type: 'acp'; command: ManagedAcpCommand } | { type: 'file'; path: string } | { type: 'skill'; skill: ManagedSkill };
type SkillResult = { scopeKey: string; skills: ManagedSkill[] | null; loadedAt?: number; failed?: boolean };

const currencyQuery = /^\.?[0-9][0-9,._]*(?:[kKmMbBtT]|[eE][0-9]+)?[.,;:!?)]*$/;
const skillSourceName: Record<ManagedSkill['scope'], string> = {
  user: '个人技能',
  repo: '项目技能',
  system: '系统技能',
  admin: '组织技能',
};

function detectTrigger(value: string, caret: number): Trigger | null {
  const before = value.slice(0, caret);
  const file = /(?:^|\s)@([^\s@`"<>]*)$/u.exec(before);
  const skill = /(?:^|\s)\$([^\s$]*)$/u.exec(before);
  const match = file ?? skill ?? /(?:^|\s)\/([\p{L}\p{N}_-]*)$/u.exec(before);
  if (!match) return null;

  const start = caret - match[1].length - 1;
  const remainingWord = /^[^\s]*/.exec(value.slice(caret))?.[0] ?? '';
  if (!file && !skill && /[/\\.]/.test(remainingWord)
    || file && /[@`"<>]/.test(remainingWord)
    || skill && /[$/\\]/.test(remainingWord)) return null;
  if (skill && (currencyQuery.test(match[1] + remainingWord) || !/^[\p{L}\p{N}_.:-]*$/u.test(match[1]))) return null;

  return {
    kind: file ? 'file' : skill ? 'skill' : 'action',
    start,
    end: caret + remainingWord.length,
    query: match[1].toLowerCase(),
    whole: !value.slice(0, start).trim() && !value.slice(caret + remainingWord.length).trim(),
  };
}

export function useConversationCommandMenu(
  available: readonly ActionId[],
  workspace: string | undefined,
  skillScope: SkillCatalogScope | undefined,
  save: (value: string) => void,
  attachFile: (workspace: string, path: string, stillCurrent: () => boolean) => Promise<boolean>,
  attachSkill: (scope: SkillCatalogScope, skill: ManagedSkill, stillCurrent: () => boolean) => Promise<boolean>,
  nativeCommands?: { allowed: readonly ManagedNativeCommand[]; run: (command: ManagedNativeCommand) => void },
  acp?: { session: string; providerLabel: string; busy: boolean },
  local?: { snippets?: () => void; document?: () => void },
) {
  const id = useId();
  const [trigger, setTrigger] = useState<Trigger | null>(null);
  const [index, setIndex] = useState(0);
  const composing = useRef(false);
  const anchor = useRef<HTMLTextAreaElement | null>(null);
  const rows = useRef<HTMLDivElement | null>(null);
  const [fileResult, setFileResult] = useState<{ workspace: string; query: string; paths: string[] | null }>();
  const [skillResult, setSkillResult] = useState<SkillResult>();
  const [skillRefresh, setSkillRefresh] = useState(0);
  const refreshRequested = useRef(false);
  const cachedSkills = useRef(new Map<string, SkillResult>());
  const [acpCatalog, setAcpCatalog] = useState<{ session: string; commands?: ManagedAcpCommand[]; issue?: string }>();
  const pickedAcp = useRef<{ session: string; command: ManagedAcpCommand } | null>(null);
  const acpSession = acp?.session;
  const acpBusy = acp?.busy;
  const acpOpen = trigger?.kind === 'action' && trigger.whole === true;
  const currentAcp = acpCatalog?.session === acpSession ? acpCatalog : undefined;

  const fileQuery = trigger?.kind === 'file' ? trigger.query : undefined;
  const currentFiles = fileResult?.workspace === workspace && fileResult?.query === fileQuery ? fileResult : undefined;
  const skillQuery = trigger?.kind === 'skill' ? trigger.query : undefined;
  const skillMenuOpen = skillQuery !== undefined;
  const scopeKey = skillScope ? JSON.stringify(skillScope) : '';
  const skillsAvailable = skillScope?.runtime_provider === 'personal.codex' || skillScope?.runtime_provider === 'personal.claude';
  const currentSkills = skillResult?.scopeKey === scopeKey ? skillResult : undefined;
  const currentScopeKey = useRef(scopeKey);
  currentScopeKey.current = scopeKey;
  const localActions = [
    ...(local?.snippets ? [{ id: 'snippets', label: '常用提示', description: '插入项目提示片段', icon: FileText }] as const : []),
    ...(local?.document ? [{ id: 'document', label: '导入文档文本', description: 'PDF 或纯文本', icon: FileText }] as const : []),
  ];
  const matches: Candidate[] = trigger?.kind === 'action' ? [
    ...[...actions.filter(action => action.id === 'skills' ? skillsAvailable : available.includes(action.id)), ...localActions]
      .filter(action =>
        [action.id, action.label, action.description].some(value => value.toLowerCase().includes(trigger.query)))
      .map(action => ({ type: 'action' as const, action })),
    ...(nativeCommands?.allowed ?? []).filter(command => {
      const { label, description } = nativeActions[command];
      return [command, label, description].some(value => value.toLowerCase().includes(trigger.query));
    }).map(command => ({ type: 'native' as const, command })),
    ...(acpOpen ? currentAcp?.commands ?? [] : []).filter(command =>
      [command.name, command.description].some(value => value.toLowerCase().includes(trigger.query)))
      .map(command => ({ type: 'acp' as const, command })),
  ]
    : trigger?.kind === 'skill' ? (currentSkills?.skills ?? [])
      .filter(skill => [skill.name, skill.display_name, skill.description].some(value => value.toLowerCase().includes(trigger.query)))
      .map(skill => ({ type: 'skill', skill }))
      : (currentFiles?.paths ?? []).map(path => ({ type: 'file', path }));
  const focused = Math.min(index, Math.max(0, matches.length - 1));
  const visible = Boolean(trigger && (trigger.kind === 'file' ? workspace : trigger.kind === 'skill'
    ? skillsAvailable : available.length || skillsAvailable || localActions.length || nativeCommands?.allowed.length || acpOpen && acpSession));

  useEffect(() => {
    if (!acpSession || !acpOpen || acpBusy) return;
    let disposed = false;
    const timer = setTimeout(() => {
      setAcpCatalog({ session: acpSession });
      void managedSessions.acpCommands(acpSession).then(commands => {
        if (!disposed) setAcpCatalog({ session: acpSession, commands });
      }).catch(() => {
        if (!disposed) setAcpCatalog({ session: acpSession, issue: '无法读取执行器指令' });
      });
    }, 140);
    return () => { disposed = true; clearTimeout(timer); };
  }, [acpSession, acpOpen, acpBusy]);

  useEffect(() => {
    if (!workspace || fileQuery === undefined) return;
    let disposed = false;
    const timer = setTimeout(() => {
      void managedSessions.searchFiles(workspace, fileQuery).then(paths => {
        if (!disposed) setFileResult({ workspace, query: fileQuery, paths });
      }).catch(() => {
        if (!disposed) setFileResult({ workspace, query: fileQuery, paths: null });
      });
    }, 140);
    return () => { disposed = true; clearTimeout(timer); };
  }, [fileQuery, workspace]);

  useEffect(() => {
    if (!scopeKey || !skillsAvailable || !skillMenuOpen) return;
    const scope: SkillCatalogScope = JSON.parse(scopeKey);
    const cached = cachedSkills.current.get(scopeKey);
    if (!refreshRequested.current && cached?.loadedAt && Date.now() - cached.loadedAt < 60_000) {
      setSkillResult(cached);
      return;
    }
    const forceReload = refreshRequested.current || Boolean(cached?.loadedAt);
    refreshRequested.current = false;
    setSkillResult({ scopeKey, skills: null });
    let disposed = false;
    const timer = setTimeout(() => {
      void managedSessions.skills(scope, forceReload).then(skills => {
        const result: SkillResult = { scopeKey, skills, loadedAt: Date.now() };
        if (!disposed) {
          cachedSkills.current.set(scopeKey, result);
          setSkillResult(result);
        }
      }).catch(() => {
        const result: SkillResult = { scopeKey, skills: [], failed: true, loadedAt: Date.now() };
        if (!disposed) {
          cachedSkills.current.set(scopeKey, result);
          setSkillResult(result);
        }
      });
    }, 140);
    return () => { disposed = true; clearTimeout(timer); };
  }, [skillMenuOpen, skillRefresh, skillsAvailable, scopeKey]);

  const close = useCallback(() => setTrigger(null), []);
  function refreshSkillCatalog() {
    if (!scopeKey || !skillsAvailable) return;
    refreshRequested.current = true;
    cachedSkills.current.delete(scopeKey);
    setSkillRefresh(value => value + 1);
  }
  function update(input: HTMLTextAreaElement, reset: boolean) {
    anchor.current = input;
    if (composing.current) return;
    setTrigger(input.selectionStart === input.selectionEnd ? detectTrigger(input.value, input.selectionStart) : null);
    if (reset) setIndex(0);
  }
  async function select(item: Candidate) {
    const input = anchor.current;
    const current = input && detectTrigger(input.value, input.selectionStart);
    const itemKind = item.type === 'file' ? 'file' : item.type === 'skill' ? 'skill' : 'action';
    if (!input || !current || current.kind !== itemKind || current.query !== trigger?.query) return;
    if (item.type === 'file' || item.type === 'skill') {
      const original = input.value;
      close();
      const stillCurrent = () => input.isConnected && document.activeElement === input && input.value === original
        && (item.type !== 'skill' || currentScopeKey.current === scopeKey);
      const attached = item.type === 'file'
        ? Boolean(workspace && await attachFile(workspace, item.path, stillCurrent))
        : Boolean(skillScope && !item.skill.blocked_reason && await attachSkill(skillScope, item.skill, stillCurrent));
      if (!attached) return;
      if (!stillCurrent()) return;
      save(original.slice(0, current.start) + original.slice(current.end));
      requestAnimationFrame(() => {
        if (input.isConnected && document.activeElement === input) {
          input.setSelectionRange(current.start, current.start);
        }
      });
      return;
    }
    if (item.type === 'native') {
      save(input.value.slice(0, current.start) + input.value.slice(current.end));
      close();
      nativeCommands?.run(item.command);
      return;
    }
    if (item.type === 'acp') {
      if (!current.whole || !acp || acp.busy) return;
      const invocation = `/${item.command.name}${item.command.argument_hint == null ? '' : ' '}`;
      pickedAcp.current = { session: acp.session, command: item.command };
      save(invocation);
      close();
      requestAnimationFrame(() => {
        if (input.isConnected && document.activeElement === input) input.setSelectionRange(invocation.length, invocation.length);
      });
      return;
    }
    if (item.action.id === 'skills') {
      const caret = current.start + 1;
      save(`${input.value.slice(0, current.start)}$${input.value.slice(current.end)}`);
      setIndex(0);
      setTrigger({ kind: 'skill', start: current.start, end: caret, query: '' });
      requestAnimationFrame(() => {
        if (input.isConnected && document.activeElement === input) input.setSelectionRange(caret, caret);
      });
      return;
    }
    if (item.action.id === 'snippets' || item.action.id === 'document') {
      save(input.value.slice(0, current.start) + input.value.slice(current.end));
      close();
      local?.[item.action.id]?.();
      return;
    }
    const selector = {
      model: '.conversation-composer-model-menu > summary',
      permissions: '.conversation-toolbar-menu.is-permission > summary',
      executor: '.conversation-toolbar-menu.is-executor > summary',
    }[item.action.id];
    const target = input.form?.querySelector<HTMLElement>(selector);
    if (!target || target.getAttribute('aria-disabled') === 'true') return;
    save(input.value.slice(0, current.start) + input.value.slice(current.end));
    close();
    target.click();
    target.focus({ preventScroll: true });
  }
  function onKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (composing.current || event.nativeEvent.isComposing || event.keyCode === 229) return true;
    if (!visible) return false;
    if (event.key === 'Escape') {
      event.preventDefault();
      close();
      return true;
    }
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      if (matches.length) setIndex((focused + (event.key === 'ArrowDown' ? 1 : matches.length - 1)) % matches.length);
      return true;
    }
    if (event.key === 'Enter' && !event.shiftKey && !event.altKey && !event.ctrlKey && !event.metaKey) {
      if (!matches.length) return false;
      event.preventDefault();
      if (!event.repeat) select(matches[focused]);
      return true;
    }
    return false;
  }
  useLayoutEffect(() => {
    rows.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' });
  }, [focused, visible]);

  const heading = fileQuery !== undefined ? '工作区文件' : skillQuery !== undefined ? '技能' : '对话指令';
  const listLabel = fileQuery !== undefined ? '工作区文件' : skillQuery !== undefined ? '技能' : '对话指令';

  return {
    close,
    onKeyDown,
    clearAcpSelection(session: string) {
      if (pickedAcp.current?.session === session) pickedAcp.current = null;
    },
    resolveAcpCommand(content: string) {
      const match = /^\/([a-zA-Z0-9_-]+)(?: +([^\r\n]*))?$/.exec(content.trim());
      const picked = pickedAcp.current;
      return match && picked && picked.session === acpSession && match[1] === picked.command.name
        ? picked.command : undefined;
    },
    inputProps: {
      'aria-controls': visible ? id : undefined,
      'aria-activedescendant': visible && matches.length ? `${id}-${focused}` : undefined,
      onCompositionStart: () => { composing.current = true; close(); },
      onCompositionEnd: () => { composing.current = false; },
      onBlur: close,
      onClick: (event: MouseEvent<HTMLTextAreaElement>) => update(event.currentTarget, true),
    },
    onChange: (input: HTMLTextAreaElement, inputType?: string) => {
      save(input.value);
      if (inputType === 'insertFromPaste' || inputType === 'insertFromDrop') close();
      else update(input, true);
      const enteredName = /^\/([a-zA-Z0-9_-]+)(?:\s|$)/.exec(input.value.trimStart())?.[1];
      if (pickedAcp.current && enteredName !== pickedAcp.current.command.name) {
        pickedAcp.current = null;
      }
    },
    menu: visible ? <div className="conversation-command-popup">
      <div className="conversation-command-heading">
        <span>{heading}</span>
        {skillQuery !== undefined ? <button type="button" className="btn btn-icon" aria-label="刷新技能列表" title="刷新技能列表"
          onMouseDown={event => event.preventDefault()} onClick={refreshSkillCatalog}><RefreshCw size={13} aria-hidden="true" /></button> : null}
      </div>
      <div id={id} ref={rows} role="listbox" aria-label={listLabel}>
        {matches.map((item, position) => {
          const key = item.type === 'action' ? item.action.id : item.type === 'native' ? `native:${item.command}` : item.type === 'acp' ? `acp:${item.command.name}`
            : item.type === 'skill' ? item.skill.id : item.path;
          const NativeIcon = item.type === 'native' ? nativeActions[item.command].icon : null;
          return <div key={key} id={`${id}-${position}`} role="option" aria-selected={position === focused}
            aria-disabled={item.type === 'acp' && acp?.busy || item.type === 'skill' && Boolean(item.skill.blocked_reason) || undefined}
            onMouseEnter={() => setIndex(position)} onMouseDown={event => event.preventDefault()} onClick={() => select(item)}>
            {item.type === 'action' ? <><item.action.icon size={15} aria-hidden="true" /><span>{item.action.label}<small>{item.action.description}</small></span><kbd>/{item.action.id}</kbd></>
              : item.type === 'native' && NativeIcon ? <><NativeIcon size={15} aria-hidden="true" /><span>{nativeActions[item.command].label}<small>{nativeActions[item.command].description}</small></span><kbd>/{item.command}</kbd></>
                : item.type === 'acp' ? <><Terminal size={15} aria-hidden="true" /><span>/{item.command.name}<small>{[acp?.providerLabel, item.command.description].filter(Boolean).join(' · ')}</small></span>{item.command.argument_hint ? <kbd>{item.command.argument_hint}</kbd> : null}</>
                : item.type === 'skill' ? <><BookOpen size={15} aria-hidden="true" /><span>{item.skill.display_name}<small>{[item.skill.source ?? skillSourceName[item.skill.scope], item.skill.version && `v${item.skill.version}`,
                  item.skill.delivery === 'guidance' ? '本轮指导' : 'Codex 原生', item.skill.blocked_reason ?? item.skill.description].filter(Boolean).join(' · ')}</small></span><kbd>${item.skill.name}</kbd></>
                : item.type === 'file' ? <><FileText size={15} aria-hidden="true" /><span title={item.path}>{item.path}</span></> : null}
          </div>;
        })}
      </div>
      {acpOpen && acpSession && (acpBusy || currentAcp?.issue || !currentAcp?.commands)
        ? <div className="conversation-command-empty" role="status">{acpBusy ? '会话空闲后可运行执行器指令' : currentAcp?.issue ?? '正在读取执行器指令…'}</div> : null}
      {!matches.length ? <div className="conversation-command-empty" role="status">{fileQuery !== undefined
        ? !currentFiles ? '正在查找…' : currentFiles.paths ? '没有匹配的文件' : '无法读取工作区文件'
        : skillQuery !== undefined ? !currentSkills || currentSkills.skills === null ? '正在读取技能…'
          : currentSkills.failed ? '无法读取技能' : '没有匹配的技能'
          : '没有匹配的指令'}</div> : null}
    </div> : null,
  };
}
